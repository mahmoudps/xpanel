//! The in-place migrations of this server, as the engine's journal records them. The engine's own
//! command (`xpanel-ctl inplace`) reads and changes the journal; the agent runs it with an argument
//! array and answers with the `details` of its outcome. A read answers at once. A verification, a
//! rollback and a cleanup run as host jobs whose command is its own transient unit, so it keeps
//! going when a rollback stops xPanel and this agent with it.

use std::sync::Arc;

use axum::Router;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, StoredMessage};

use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::host_call::{self as call, HostCall, invalid, refused};
use crate::host_jobs::{JobPlan, JobStep};
use crate::routes::AgentAppState;

pub(crate) const CTL: &str = "/opt/xpanel/current/rust/bin/xpanel-ctl";
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
/// Every account's mapping is in a run's answer; the API takes up to 8 MiB from the agent.
const ANSWER_LIMIT_BYTES: usize = 8 * 1024 * 1024 - 64 * 1024;
/// Within the agent's time for a read route.
const READ_TIMEOUT_MS: u64 = 12_000;
/// Within the agent's time for a change route; the dry run only checks paths and lists them.
const DRY_RUN_TIMEOUT_MS: u64 = 150_000;
/// A rollback reinstalls packages and restores settings; a cleanup ends with the final checks.
const JOB_TIMEOUT_SECS: u64 = 6 * 3600;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/inplace/runs", call::get(list))
        .route("/host/inplace/runs/{id}", call::get(view))
        .route("/host/inplace/runs/{id}/{action}", call::post(act))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Verify,
    Rollback,
    Cleanup,
}

impl Action {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "verify" => Self::Verify,
            "rollback" => Self::Rollback,
            "cleanup" => Self::Cleanup,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Verify => "verify",
            Self::Rollback => "rollback",
            Self::Cleanup => "cleanup",
        }
    }

    /// The run state the command leaves when it did what it was asked.
    fn reached(self, state: &str) -> bool {
        match self {
            Self::Verify => matches!(state, "verified" | "cleaned"),
            Self::Rollback => state == "rolled-back",
            Self::Cleanup => state == "cleaned",
        }
    }
}

/// The run named in the path: a canonical UUID, checked before any program runs.
fn run_id(op: &HostCall) -> Result<String> {
    let id = op.param("id");
    if uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id) {
        Ok(id.to_owned())
    } else {
        Err(invalid(
            "run_id_invalid",
            "a migration run is named by its UUID",
        ))
    }
}

fn ctl_argv(args: &[&str]) -> Vec<String> {
    let mut argv = vec![CTL.to_owned(), "inplace".to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    argv.push("--json".to_owned());
    argv
}

/// The job's command: the engine as a transient unit that outlives the agent. Its name does not
/// start with `xpanel-`, so a rollback that stops xPanel's units does not stop it.
fn unit_argv(action: Action, id: &str) -> Vec<String> {
    let mut argv = vec![
        SYSTEMD_RUN.to_owned(),
        "--wait".to_owned(),
        "--collect".to_owned(),
        "--quiet".to_owned(),
        "--service-type=exec".to_owned(),
        format!("--unit=inplace-migration-{}-{id}", action.as_str()),
        "--".to_owned(),
    ];
    argv.extend(ctl_argv(&[action.as_str(), id]));
    argv
}

fn unreadable() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        "the migration engine gave no answer that could be read",
    )
}

/// The `details` of the engine's outcome, or its refusal with the engine's code and message.
fn answer(done: &CommandResult) -> Result<Value> {
    let outcome: Value = serde_json::from_str(done.stdout.trim()).map_err(|_| unreadable())?;
    if done.ok {
        return match outcome.get("details") {
            Some(details @ Value::Object(_)) => Ok(details.clone()),
            _ => Err(unreadable()),
        };
    }
    let message = outcome["message"]
        .as_str()
        .filter(|m| !m.is_empty())
        .ok_or_else(unreadable)?;
    // The exit codes of `xpanel-ctl`: 2 usage, 3 prerequisite, 4 lock busy, 5 previous failure,
    // 6 attention.
    let code = match done.code {
        2 => ErrorCode::Validation,
        4 => ErrorCode::Conflict,
        3 | 5 | 6 => ErrorCode::PreconditionFailed,
        _ => ErrorCode::ServiceUnavailable,
    };
    Err(xpanel_err_detail(
        code,
        message,
        &[
            ("reason", outcome["code"].clone()),
            ("stateChanged", json!(false)),
        ],
    ))
}

async fn engine(args: &[&str], timeout_ms: u64) -> Result<Value> {
    let done = LinuxHostExecutor::with_limits(timeout_ms, ANSWER_LIMIT_BYTES)
        .run_command(&ctl_argv(args))
        .await?;
    answer(&done)
}

async fn list(_op: HostCall) -> Result<Value> {
    let details = engine(&["status"], READ_TIMEOUT_MS).await?;
    if !details["runs"].is_array() {
        return Err(unreadable());
    }
    Ok(details)
}

async fn view(op: HostCall) -> Result<Value> {
    let id = run_id(&op)?;
    read_run(&id).await
}

async fn read_run(id: &str) -> Result<Value> {
    let details = engine(&["status", id], READ_TIMEOUT_MS).await?;
    if !details["run"].is_object() {
        return Err(unreadable());
    }
    Ok(details)
}

async fn act(op: HostCall) -> Result<Value> {
    let id = run_id(&op)?;
    let action = Action::parse(op.param("action")).ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "action_unknown",
            "a run is verified, rolled back or cleaned up",
        )
    })?;
    if action == Action::Cleanup {
        match op.body["dryRun"] {
            Value::Bool(true) => {
                return engine(&["cleanup", &id, "--dry-run"], DRY_RUN_TIMEOUT_MS).await;
            }
            Value::Bool(false) => {}
            _ => {
                return Err(invalid(
                    "dry_run_required",
                    "choose whether the cleanup is a dry run",
                ));
            }
        }
    }
    let run = read_run(&id).await?;
    let gate = match action {
        Action::Rollback => Some(("rollback", "this run can no longer be rolled back")),
        Action::Cleanup => Some(("cleanup", "this run cannot be cleaned up now")),
        Action::Verify => None,
    };
    if let Some((key, message)) = gate
        && run[key]["possible"] != true
    {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            message,
            &[
                ("reason", json!(format!("{key}_not_possible"))),
                ("engineReason", run[key]["reason"].clone()),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    let job = op
        .state
        .jobs
        .submit(plan(action, &id), &op.caller.actor)
        .await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status, "kind": job.kind } }))
}

fn plan(action: Action, id: &str) -> JobPlan {
    let (summary, step) = match action {
        Action::Verify => (
            "Check the in-place migration {run} again",
            "Run the checks of the migration again",
        ),
        Action::Rollback => (
            "Roll back the in-place migration {run}",
            "Put the previous panel back",
        ),
        Action::Cleanup => (
            "Remove the old panel of the in-place migration {run}",
            "Remove the old panel and check the server",
        ),
    };
    let run = id.to_owned();
    JobPlan {
        kind: format!("server.inplace.{}", action.as_str()),
        summary: StoredMessage::new(summary, json!({ "run": id })),
        account_id: None,
        detail: json!({ "run": id, "action": action.as_str() }),
        steps: vec![JobStep::new(
            action.as_str(),
            StoredMessage::new(step, json!({})),
            unit_argv(action, id),
            JOB_TIMEOUT_SECS,
        )],
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let details = read_run(&run).await.map_err(|e| e.message)?;
                let summary = details["run"].clone();
                let state = summary["state"].as_str().unwrap_or_default();
                if action.reached(state) {
                    Ok(summary)
                } else {
                    Err(format!("the run is {state} after the command"))
                }
            })
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const ID: &str = "0f5a8c2e-3b1d-4e7f-9a6b-2c4d8e1f0a37";

    fn call(state: Arc<AgentAppState>, id: &str, action: &str, body: Value) -> HostCall {
        let mut op = HostCall::internal(state);
        op.params = HashMap::from([
            ("id".to_owned(), id.to_owned()),
            ("action".to_owned(), action.to_owned()),
        ]);
        op.body = body;
        op
    }

    fn done(code: i32, stdout: &str) -> CommandResult {
        CommandResult {
            ok: code == 0,
            code,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        }
    }

    #[test]
    fn each_engine_command_is_one_argument_array_with_the_run_as_its_own_argument() {
        assert_eq!(ctl_argv(&["status"]), [CTL, "inplace", "status", "--json"]);
        assert_eq!(
            ctl_argv(&["cleanup", ID, "--dry-run"]),
            [CTL, "inplace", "cleanup", ID, "--dry-run", "--json"]
        );
        let unit = unit_argv(Action::Rollback, ID);
        assert_eq!(unit[0], SYSTEMD_RUN);
        let separator = unit.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            unit[separator + 1..],
            [CTL, "inplace", "rollback", ID, "--json"]
        );
        let name = unit.iter().find_map(|a| a.strip_prefix("--unit=")).unwrap();
        assert_eq!(name, format!("inplace-migration-rollback-{ID}"));
        assert!(!name.starts_with("xpanel"));
        assert!(unit.contains(&"--wait".to_owned()));
        crate::executor::LinuxHostExecutor::validate_argv(&unit).unwrap();
        crate::executor::LinuxHostExecutor::validate_argv(&ctl_argv(&["status"])).unwrap();
    }

    #[test]
    fn a_job_runs_its_command_as_a_unit_and_stands_only_on_the_state_it_was_for() {
        let job = plan(Action::Cleanup, ID);
        assert_eq!(job.kind, "server.inplace.cleanup");
        assert_eq!(job.steps.len(), 1);
        assert_eq!(job.steps[0].argv, unit_argv(Action::Cleanup, ID));
        assert_eq!(job.steps[0].timeout.as_secs(), JOB_TIMEOUT_SECS);
        assert!(job.verify.is_some());
        assert!(Action::Verify.reached("verified") && Action::Verify.reached("cleaned"));
        assert!(!Action::Verify.reached("running"));
        assert!(Action::Rollback.reached("rolled-back"));
        assert!(!Action::Rollback.reached("rollback-failed"));
        assert!(Action::Cleanup.reached("cleaned") && !Action::Cleanup.reached("verified"));
    }

    #[test]
    fn the_engine_answer_is_its_details_and_a_refusal_keeps_its_code_and_message() {
        let runs = r#"{"exitCode":0,"code":"INPLACE_STATUS","outcome":"read","message":"done","details":{"runs":[]}}"#;
        assert_eq!(answer(&done(0, runs)).unwrap(), json!({ "runs": [] }));
        let busy = r#"{"exitCode":4,"code":"INPLACE_LOCK_BUSY","outcome":"blocked","message":"another run holds the lock"}"#;
        let err = answer(&done(4, busy)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(err.message, "another run holds the lock");
        assert_eq!(err.detail["reason"], "INPLACE_LOCK_BUSY");
        assert_eq!(err.detail["stateChanged"], false);
        assert_eq!(
            answer(&done(2, busy)).unwrap_err().code,
            ErrorCode::Validation
        );
        for (code, stdout) in [
            (0, "not json"),
            (0, r#"{"details":null}"#),
            (3, r#"{"message":""}"#),
            (-1, ""),
        ] {
            let err = answer(&done(code, stdout)).unwrap_err();
            assert_eq!(err.code, ErrorCode::ServiceUnavailable, "{stdout}");
        }
    }

    #[tokio::test]
    async fn a_bad_run_or_action_is_refused_before_any_program_runs() {
        let temp = crate::test_dir::TestDir::new("inplace-migration");
        let (state, _db) = crate::routes::tests::test_state(&temp);
        for bad in [
            "",
            "--json",
            "../journal",
            "0F5A8C2E-3B1D-4E7F-9A6B-2C4D8E1F0A37",
            "0f5a8c2e3b1d4e7f9a6b2c4d8e1f0a37",
            "0f5a8c2e-3b1d-4e7f-9a6b-2c4d8e1f0a37 --dry-run",
        ] {
            for action in ["verify", "rollback", "cleanup"] {
                let op = call(state.clone(), bad, action, json!({ "dryRun": false }));
                let err = act(op).await.unwrap_err();
                assert_eq!(err.code, ErrorCode::Validation, "{bad:?} {action}");
            }
            let err = view(call(state.clone(), bad, "", json!({})))
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{bad:?}");
        }
        let err = act(call(state.clone(), ID, "apply", json!({})))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        let err = act(call(state.clone(), ID, "cleanup", json!({})))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        let queued = state.db.list_durable_jobs(None, None, 10).await.unwrap();
        assert!(
            queued.is_empty(),
            "no job may be queued for a refused request"
        );
    }
}
