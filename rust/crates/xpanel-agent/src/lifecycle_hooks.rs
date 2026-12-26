//! Runs the saved lifecycle hooks of an account or service event. Before every run the program is
//! checked again: a root-owned file of the reviewed folder that nobody else can change, with the
//! digest the owner registered. It runs as `nobody` without new privileges, gets the event as JSON
//! on its standard input, and is stopped with everything it started at its time limit.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use xpanel_core::{AuditOutcome, ErrorCode, Result};
use xpanel_db::NewAuditEntry;
use xpanel_state::lifecycle_hooks::{
    HOOKS_DIRECTORY, HookEntry, hook_file_name, is_hook_point, read_hook_registry,
};

use crate::crypto_util::sha256_hex;
use crate::error::{json_no_store, xpanel_err};
use crate::host_call::{self as call, HostCall, invalid};
use crate::peer_auth::VerifiedRequestPeer;
use crate::ports::now_iso_millis_utc;
use crate::routes::{
    AgentAppState, RouteError, acquire_inflight, parse_json_value, verify_service,
    with_route_timeout,
};
use crate::state_store::{atomic_write_json, read_json_if_exists};

const RUNS_PATH: &str = "/var/lib/xpanel/svc/hook-runs.json";
const RUNS_KEPT: usize = 10;
const PROGRAM_MAX_BYTES: u64 = 1024 * 1024;
const OUTPUT_MAX_BYTES: usize = 4096;
/// One event's hooks together never run longer than this; a later hook is refused instead.
const EVENT_BUDGET: Duration = Duration::from_secs(240);
const ROUTE_TIMEOUT_MS: u64 = 280_000;
const NOBODY: &str = "65534";

/// One event at a time keeps the load of a small server bounded.
static TURN: Semaphore = Semaphore::const_new(1);
/// The event that runs and those that wait for it; a further one is refused, not piled up.
static QUEUE: Semaphore = Semaphore::const_new(16);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookEvent {
    pub point: String,
    pub stage: String,
    pub actor: String,
    /// `{username, domain}` of an account event.
    #[serde(default)]
    pub account: Option<Value>,
    /// The service id of a service event.
    #[serde(default)]
    pub service: Option<String>,
    /// The account's enhancements; null when the saved ones cannot be verified.
    #[serde(default)]
    pub enhancements: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookRun {
    pub id: String,
    pub at: String,
    /// `ok`, `failed`, `timeout` or `refused`.
    pub outcome: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub reason: Option<String>,
    pub output: String,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/lifecycle-hooks", call::get(observe))
        .route("/host/lifecycle-hooks/inspect", call::post(inspect))
        .route("/host/lifecycle-hooks/run", post(run_handler))
}

/// The digest of one program, or why it may not run. `owner` is root on a host.
fn inspect_program(
    directory: &Path,
    executable: &str,
    owner: u32,
) -> std::result::Result<String, &'static str> {
    let name = hook_file_name(executable).ok_or("hook_path_not_reviewed")?;
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(name))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("hook_executable_missing");
        }
        Err(_) => return Err("hook_executable_untrusted"),
    };
    let info = file.metadata().map_err(|_| "hook_executable_untrusted")?;
    if !info.is_file()
        || info.uid() != owner
        || info.mode() & 0o022 != 0
        || info.len() > PROGRAM_MAX_BYTES
    {
        return Err("hook_executable_untrusted");
    }
    if info.mode() & 0o005 != 0o005 || info.mode() & 0o6000 != 0 {
        return Err("hook_executable_mode");
    }
    let mut bytes = Vec::new();
    file.take(PROGRAM_MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "hook_executable_untrusted")?;
    Ok(sha256_hex(&bytes))
}

/// The host's own check: the folder and all above it belong to root and nobody else writes there.
fn inspect_on_host(executable: &str) -> std::result::Result<String, &'static str> {
    let directory = Path::new(HOOKS_DIRECTORY);
    let trusted = directory.ancestors().all(|at| {
        fs::symlink_metadata(at).is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
    });
    if !trusted {
        return Err("hook_directory_untrusted");
    }
    inspect_program(directory, executable, 0)
}

fn argv(hook: &HookEntry) -> Vec<String> {
    [
        "/usr/bin/setpriv",
        "--reuid",
        NOBODY,
        "--regid",
        NOBODY,
        "--clear-groups",
        "--no-new-privs",
        "--",
        hook.executable.as_str(),
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(hook.args.iter().cloned())
    .collect()
}

/// Reads a pipe to its end and keeps the first bytes, so a chatty program never blocks.
async fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
    let (mut kept, mut chunk) = (Vec::new(), [0u8; 4096]);
    if let Some(mut pipe) = pipe {
        while let Ok(n) = pipe.read(&mut chunk).await
            && n > 0
        {
            let room = OUTPUT_MAX_BYTES.saturating_sub(kept.len()).min(n);
            kept.extend_from_slice(&chunk[..room]);
        }
    }
    kept
}

/// `(exit code, timed out, output)`; the whole process group dies at the limit.
async fn run_bounded(
    argv: &[String],
    stdin: &str,
    limit: Duration,
) -> std::io::Result<(Option<i32>, bool, String)> {
    let mut child = tokio::process::Command::from(crate::executor::host_program(&argv[0]))
        .args(&argv[1..])
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C.UTF-8")
        .env("HOME", "/")
        .env("XPANEL_HOOK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child.id();
    let (pipe, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let feed = async {
        if let Some(mut pipe) = pipe {
            // A hook may end without reading its event.
            let _ = pipe.write_all(stdin.as_bytes()).await;
        }
    };
    let work = async {
        let ((), mut out, err, status) = tokio::join!(feed, drain(out), drain(err), child.wait());
        out.extend(err);
        out.truncate(OUTPUT_MAX_BYTES);
        (status, String::from_utf8_lossy(&out).into_owned())
    };
    match tokio::time::timeout(limit, work).await {
        Ok((status, output)) => Ok((status?.code(), false, output)),
        Err(_) => {
            if let Some(id) = group.and_then(|id| i32::try_from(id).ok()) {
                // SAFETY: plain signal to the group this call created.
                unsafe { libc::kill(-id, libc::SIGKILL) };
            }
            let _ = child.wait().await;
            Ok((None, true, String::new()))
        }
    }
}

fn refused(hook: &HookEntry, reason: &str) -> HookRun {
    HookRun {
        id: hook.id.clone(),
        at: now_iso_millis_utc(),
        outcome: "refused".to_owned(),
        exit_code: None,
        duration_ms: 0,
        reason: Some(reason.to_owned()),
        output: String::new(),
    }
}

async fn run_one(hook: &HookEntry, stdin: &str, left: Duration) -> HookRun {
    let executable = hook.executable.clone();
    let seen = tokio::task::spawn_blocking(move || inspect_on_host(&executable))
        .await
        .unwrap_or(Err("hook_executable_untrusted"));
    match seen {
        Err(reason) => return refused(hook, reason),
        Ok(digest) if digest != hook.sha256 => return refused(hook, "hook_executable_changed"),
        Ok(_) => {}
    }
    if left.is_zero() {
        return refused(hook, "hook_time_budget");
    }
    let (at, started) = (now_iso_millis_utc(), Instant::now());
    let limit = Duration::from_secs(u64::from(hook.timeout_seconds)).min(left);
    match run_bounded(&argv(hook), stdin, limit).await {
        Err(_) => refused(hook, "hook_spawn_failed"),
        Ok((code, timed_out, output)) => HookRun {
            id: hook.id.clone(),
            at,
            outcome: match (timed_out, code) {
                (true, _) => "timeout",
                (false, Some(0)) => "ok",
                _ => "failed",
            }
            .to_owned(),
            exit_code: code,
            duration_ms: started.elapsed().as_millis() as u64,
            reason: None,
            output,
        },
    }
}

type SavedRuns = BTreeMap<String, Vec<HookRun>>;

/// Keeps the last runs of each registered hook, the newest first.
fn record(path: &Path, registered: &[HookEntry], runs: &[HookRun]) -> Result<()> {
    let mut saved: SavedRuns = read_json_if_exists(path).ok().flatten().unwrap_or_default();
    for run in runs {
        let rows = saved.entry(run.id.clone()).or_default();
        rows.insert(0, run.clone());
        rows.truncate(RUNS_KEPT);
    }
    saved.retain(|id, _| registered.iter().any(|hook| hook.id == *id));
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    }
    atomic_write_json(path, &saved, 0o600)
}

/// Runs the enabled hooks of one event in their order. A blocking hook that does not succeed ends
/// the run, and its id is the one that stopped the change.
pub(crate) async fn run_event(
    state: &AgentAppState,
    event: &HookEvent,
) -> Result<(Vec<HookRun>, Option<String>)> {
    if !is_hook_point(&event.point, &event.stage) {
        return Err(invalid(
            "hook_point_unknown",
            "a supported hook event and stage are required",
        ));
    }
    let registry = read_hook_registry(state.store.root_dir())?;
    let due: Vec<&HookEntry> = registry.due(&event.point, &event.stage).collect();
    let (mut runs, mut blocked) = (Vec::new(), None);
    if due.is_empty() {
        return Ok((runs, blocked));
    }
    let stdin = format!(
        "{}\n",
        json!({
            "event": event.point,
            "stage": event.stage,
            "actor": event.actor,
            "occurredAt": now_iso_millis_utc(),
            "account": event.account,
            "service": event.service,
            "enhancements": event.enhancements,
        })
    );
    let place = QUEUE.try_acquire().ok();
    let turn = match place {
        Some(_) => TURN.acquire().await.ok(),
        None => None,
    };
    let started = Instant::now();
    for hook in due {
        let run = if turn.is_some() {
            run_one(hook, &stdin, EVENT_BUDGET.saturating_sub(started.elapsed())).await
        } else {
            refused(hook, "hook_queue_full")
        };
        audit(state, event, hook, &run).await;
        let stops = hook.blocking && run.outcome != "ok";
        runs.push(run);
        if stops {
            blocked = Some(hook.id.clone());
            break;
        }
    }
    if let Err(e) = record(Path::new(RUNS_PATH), &registry.hooks, &runs) {
        tracing::warn!(error = %e.message, "the hook runs were not recorded");
    }
    Ok((runs, blocked))
}

async fn audit(state: &AgentAppState, event: &HookEvent, hook: &HookEntry, run: &HookRun) {
    let detail = BTreeMap::from(
        [
            ("point", json!(event.point)),
            ("stage", json!(event.stage)),
            ("executable", json!(hook.executable)),
            (
                "subject",
                event
                    .account
                    .as_ref()
                    .map_or(json!(event.service), |a| a["username"].clone()),
            ),
            ("result", json!(run.outcome)),
            ("exitCode", json!(run.exit_code)),
            ("durationMs", json!(run.duration_ms)),
            ("reason", json!(run.reason)),
        ]
        .map(|(key, value)| (key.to_owned(), value)),
    );
    let _ = state
        .db
        .append_audit(NewAuditEntry {
            actor: event.actor.clone(),
            action: "server.hook.ran".to_owned(),
            target: format!("hook:{}", hook.id),
            detail,
            outcome: if run.outcome == "ok" {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: None,
            ip: None,
        })
        .await;
}

/// A service event of the host itself; nobody waits for its hooks.
pub(crate) fn service_event(state: &Arc<AgentAppState>, point: &str, service: &str, actor: &str) {
    let (state, event) = (
        state.clone(),
        service_hook_event(point, "post", service, actor),
    );
    tokio::spawn(async move {
        if let Err(e) = run_event(&state, &event).await {
            tracing::warn!(error = %e.message, "the service hooks did not run");
        }
    });
}

/// Runs the hooks that may stop a service restart.
pub(crate) async fn before_service_restart(
    state: &AgentAppState,
    service: &str,
    actor: &str,
) -> Result<()> {
    let event = service_hook_event("service.restart", "pre", service, actor);
    match run_event(state, &event).await? {
        (_, None) => Ok(()),
        (_, Some(_)) => Err(call::refused(
            ErrorCode::PreconditionFailed,
            "hook_blocked",
            "a lifecycle hook stopped this change",
        )),
    }
}

fn service_hook_event(point: &str, stage: &str, service: &str, actor: &str) -> HookEvent {
    HookEvent {
        point: point.to_owned(),
        stage: stage.to_owned(),
        actor: actor.to_owned(),
        account: None,
        service: Some(service.to_owned()),
        enhancements: Value::Null,
    }
}

/// `GET /host/lifecycle-hooks`: whether each registered program still is the reviewed one, with
/// its last runs.
async fn observe(op: HostCall) -> Result<Value> {
    let registry = read_hook_registry(op.state.store.root_dir())?;
    let saved: SavedRuns = read_json_if_exists(Path::new(RUNS_PATH))
        .ok()
        .flatten()
        .unwrap_or_default();
    let hooks: Vec<Value> = registry
        .hooks
        .iter()
        .map(|hook| {
            json!({
                "id": hook.id,
                "state": match inspect_on_host(&hook.executable) {
                    Ok(digest) if digest == hook.sha256 => "reviewed",
                    Ok(_) => "hook_executable_changed",
                    Err(reason) => reason,
                },
                "runs": saved.get(&hook.id).cloned().unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({ "directory": HOOKS_DIRECTORY, "hooks": hooks, "observedAt": now_iso_millis_utc() }))
}

/// Reviews one program before it is registered. A refusal is an answer, not an error.
async fn inspect(op: HostCall) -> Result<Value> {
    let executable = op.body["executable"].as_str().unwrap_or("");
    Ok(match inspect_on_host(executable) {
        Ok(sha256) => json!({ "state": "reviewed", "sha256": sha256 }),
        Err(reason) => json!({ "state": "refused", "reason": reason }),
    })
}

/// The panel API runs the hooks of an account change it made, for a root or reseller caller it has
/// already authorized: the service identity is enough here.
async fn run_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> std::result::Result<Response, RouteError> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let event: HookEvent =
        serde_json::from_value(parse_json_value(&body, &uri)?).map_err(|_| {
            RouteError::from_err(
                invalid("hook_event_invalid", "the hook event is invalid"),
                &uri,
            )
        })?;
    with_route_timeout(ROUTE_TIMEOUT_MS, uri.path().to_owned(), async move {
        let (runs, blocked) = run_event(&state, &event)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(
            StatusCode::OK,
            &json!({ "runs": runs, "blocked": blocked }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn sh(script: &str) -> Vec<String> {
        ["/bin/sh", "-c", script].map(str::to_owned).to_vec()
    }

    #[test]
    fn only_a_reviewed_program_of_the_folder_runs() {
        let dir = crate::test_dir::TestDir::new("hooks");
        let owner = dir.metadata().unwrap().uid();
        let path = format!("{HOOKS_DIRECTORY}/billing.sh");
        let file = dir.join("billing.sh");
        let mode = |bits| fs::set_permissions(&file, fs::Permissions::from_mode(bits)).unwrap();
        assert_eq!(
            inspect_program(&dir, &path, owner),
            Err("hook_executable_missing")
        );
        fs::write(&file, "#!/bin/sh\n").unwrap();
        mode(0o755);
        assert_eq!(
            inspect_program(&dir, &path, owner),
            Ok(sha256_hex(b"#!/bin/sh\n"))
        );
        assert_eq!(
            inspect_program(&dir, &path, owner + 1),
            Err("hook_executable_untrusted")
        );
        mode(0o775);
        assert_eq!(
            inspect_program(&dir, &path, owner),
            Err("hook_executable_untrusted")
        );
        mode(0o750);
        assert_eq!(
            inspect_program(&dir, &path, owner),
            Err("hook_executable_mode")
        );
        assert_eq!(
            inspect_program(&dir, "/bin/sh", owner),
            Err("hook_path_not_reviewed")
        );
        std::os::unix::fs::symlink("/bin/sh", dir.join("link")).unwrap();
        assert_eq!(
            inspect_program(&dir, &format!("{HOOKS_DIRECTORY}/link"), owner),
            Err("hook_executable_untrusted")
        );
    }

    #[tokio::test]
    async fn a_hook_reads_its_event_and_its_output_is_bounded() {
        let wait = Duration::from_secs(20);
        let (code, timed_out, output) =
            run_bounded(&sh("cat; echo bad >&2; exit 3"), "event", wait)
                .await
                .unwrap();
        assert_eq!((code, timed_out), (Some(3), false));
        assert!(output.contains("event") && output.contains("bad"));
        let (code, _, output) = run_bounded(&sh("head -c 300000 /dev/zero"), "", wait)
            .await
            .unwrap();
        assert_eq!((code, output.len()), (Some(0), OUTPUT_MAX_BYTES));
    }

    #[tokio::test]
    async fn a_hook_past_its_limit_dies_with_its_children() {
        let dir = crate::test_dir::TestDir::new("hook-limit");
        let child = dir.join("child");
        let script = format!("sleep 60 & echo $! > {}; wait", child.display());
        let started = Instant::now();
        let (code, timed_out, _) = run_bounded(&sh(&script), "", Duration::from_millis(300))
            .await
            .unwrap();
        assert_eq!((code, timed_out), (None, true));
        assert!(started.elapsed() < Duration::from_secs(20));
        // Gone, or dead and not yet collected by whoever adopted it.
        let child = std::fs::read_to_string(child).unwrap();
        let state = format!("/proc/{}/stat", child.trim());
        let runs = || std::fs::read_to_string(&state).is_ok_and(|s| !s.contains(") Z "));
        while runs() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "a child outlived the hook"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
