//! Background process killer (cPanel): stops programs from a fixed list of abuse tools that run as
//! a hosting account, every night and on demand. System users are never candidates, and a kill is
//! reported as done only when a second read no longer shows the process.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, AuditOutcome, Result};
use xpanel_db::NewAuditEntry;

use crate::host_call::{self as call, HostCall, invalid, revision, save, saved};
use crate::host_monitoring::{PsRow, classify_protection, ps_rows, same_process};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const POLICY_FILE: &str = "security-tools/process-killer.json";
const REPORTS_PATH: &str = "/var/lib/xpanel/svc/process-killer.json";
const REPORTS_KEPT: usize = 30;
const REPORTS_SHOWN: usize = 10;
const TRUSTED_MAX: usize = 5000;
/// cPanel's checklist. `ps` reports the name, so each is matched exactly.
const FORBIDDEN: [&str; 9] = [
    "BitchX",
    "bnc",
    "eggdrop",
    "generic-sniffers",
    "guardservices",
    "ircd",
    "psyBNC",
    "ptlink",
    "services",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KillerPolicy {
    enabled: bool,
    names: BTreeSet<String>,
    trusted_users: BTreeSet<String>,
}

impl Default for KillerPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            names: FORBIDDEN.map(str::to_owned).into(),
            trusted_users: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Killed {
    pid: u32,
    user: String,
    comm: String,
    /// `confirmed` once the process is gone, else `attempted`.
    outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KillerRun {
    at: String,
    trigger: String,
    /// `completed`, or `unavailable` when the process list could not be read.
    state: String,
    killed: Vec<Killed>,
    trusted_skipped: usize,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/security-tools/process-killer",
            call::get(view).merge(call::put(update)),
        )
        .route(
            "/host/security-tools/process-killer/run",
            call::post(run_now),
        )
}

fn reports() -> Result<Vec<KillerRun>> {
    Ok(read_json_if_exists(Path::new(REPORTS_PATH))?.unwrap_or_default())
}

async fn view(op: HostCall) -> Result<Value> {
    let policy: KillerPolicy = saved(&op.state, POLICY_FILE)?.unwrap_or_default();
    let accounts = op.state.store.live().list_account_records()?;
    let runs: Vec<KillerRun> = reports()?.into_iter().take(REPORTS_SHOWN).collect();
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "checklist": FORBIDDEN,
        "accounts": accounts.iter().map(|a| &a.account.username).collect::<Vec<_>>(),
        "runs": runs,
    }))
}

async fn update(op: HostCall) -> Result<Value> {
    let previous: KillerPolicy = saved(&op.state, POLICY_FILE)?.unwrap_or_default();
    let next: KillerPolicy = op.policy(&previous)?;
    if next.names.iter().any(|n| !FORBIDDEN.contains(&n.as_str())) {
        return Err(invalid(
            "process_name",
            "the processes to stop come from the checklist",
        ));
    }
    if next.trusted_users.len() > TRUSTED_MAX
        || next
            .trusted_users
            .iter()
            .any(|u| xpanel_core::validation::validate_username(u).is_err())
    {
        return Err(invalid(
            "trusted_users",
            "trusted users are account usernames",
        ));
    }
    save(&op.state, POLICY_FILE, &next)?;
    view(op).await
}

/// The processes to stop, and how many of a trusted user were left running.
fn forbidden_processes<'a>(
    rows: &'a [PsRow],
    policy: &KillerPolicy,
    accounts: &BTreeMap<u32, String>,
) -> (Vec<&'a PsRow>, usize) {
    let (trusted, targets): (Vec<&PsRow>, Vec<&PsRow>) = rows
        .iter()
        .filter(|row| {
            // The kernel keeps 15 bytes of a process name.
            policy
                .names
                .iter()
                .any(|n| n[..n.len().min(15)] == *row.comm)
                && accounts.contains_key(&row.uid)
                && classify_protection(row.pid, row.ppid, row.uid, &row.comm).is_none()
        })
        .partition(|row| policy.trusted_users.contains(&accounts[&row.uid]));
    (targets, trusted.len())
}

async fn run(state: &AgentAppState, trigger: &str) -> Result<KillerRun> {
    let policy: KillerPolicy = saved(state, POLICY_FILE)?.unwrap_or_default();
    let accounts: BTreeMap<u32, String> = state
        .store
        .list_account_records()?
        .into_iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .map(|a| (a.account.uid, a.account.username))
        .collect();
    let mut report = KillerRun {
        at: now_iso_millis_utc(),
        trigger: trigger.to_owned(),
        state: "unavailable".to_owned(),
        killed: Vec::new(),
        trusted_skipped: 0,
    };
    if let Some(before) = ps_rows(state).await? {
        let (targets, skipped) = forbidden_processes(&before, &policy, &accounts);
        for row in &targets {
            // SAFETY: kill(2) takes plain integers and has no memory effects.
            unsafe { libc::kill(row.pid as libc::pid_t, libc::SIGKILL) };
        }
        let after = if targets.is_empty() {
            None
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            ps_rows(state).await?
        };
        report.state = "completed".to_owned();
        report.trusted_skipped = skipped;
        report.killed = targets
            .iter()
            .map(|row| {
                let gone = after.as_ref().is_some_and(|rows| {
                    !rows.iter().any(|now| {
                        now.pid == row.pid && same_process(now, row.uid, &row.comm, &row.started_at)
                    })
                });
                Killed {
                    pid: row.pid,
                    user: row.user.clone(),
                    comm: row.comm.clone(),
                    outcome: if gone { "confirmed" } else { "attempted" }.to_owned(),
                }
            })
            .collect();
    }
    let mut kept = reports().unwrap_or_default();
    kept.insert(0, report.clone());
    kept.truncate(REPORTS_KEPT);
    atomic_write_json(Path::new(REPORTS_PATH), &kept, 0o600)?;
    Ok(report)
}

async fn run_now(op: HostCall) -> Result<Value> {
    Ok(json!(run(&op.state, "manual").await?))
}

fn report_text(report: &KillerRun) -> String {
    let mut text = if report.state == "completed" {
        format!(
            "Processes stopped: {}. Processes of trusted users left running: {}.\n",
            report.killed.len(),
            report.trusted_skipped
        )
    } else {
        "The process list could not be read, so nothing was stopped.\n".to_owned()
    };
    for item in &report.killed {
        text.push_str(&format!(
            "{} {} pid {}: {}\n",
            item.user, item.comm, item.pid, item.outcome
        ));
    }
    text
}

/// The nightly run, when it is switched on. Root gets a mail only when something was found.
pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    let policy: KillerPolicy = saved(state, POLICY_FILE)?.unwrap_or_default();
    if !policy.enabled {
        return Ok(());
    }
    let report = run(state, "nightly").await?;
    if report.state == "completed" && report.killed.is_empty() {
        return Ok(());
    }
    let completed = report.state == "completed";
    let _ = state
        .db
        .append_audit(NewAuditEntry {
            actor: "system".to_owned(),
            action: "server.services.process_killer_run".to_owned(),
            target: "server:process-killer".to_owned(),
            detail: BTreeMap::from([
                ("killed".to_owned(), json!(report.killed.len())),
                ("trustedSkipped".to_owned(), json!(report.trusted_skipped)),
            ]),
            outcome: if completed {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: None,
            ip: None,
        })
        .await;
    let subject = "Background process killer report";
    crate::host_watch::alert_root(state, subject, &report_text(&report)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_monitoring::account_process;

    #[test]
    fn only_listed_processes_of_untrusted_accounts_are_stopped() {
        let rows = [
            account_process(10, "alice", 1001, "ircd"),
            account_process(11, "bob", 1002, "ircd"),
            account_process(12, "alice", 1001, "php-fpm"),
            account_process(13, "mysql", 112, "services"),
        ];
        let accounts = BTreeMap::from([(1001, "alice".to_owned()), (1002, "bob".to_owned())]);
        let policy = KillerPolicy {
            trusted_users: ["bob".to_owned()].into(),
            ..Default::default()
        };
        let (targets, trusted) = forbidden_processes(&rows, &policy, &accounts);
        assert_eq!(targets.iter().map(|r| r.pid).collect::<Vec<_>>(), [10]);
        assert_eq!(trusted, 1);
    }
}
