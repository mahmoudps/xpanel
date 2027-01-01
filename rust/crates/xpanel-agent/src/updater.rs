//! The panel updater. It lists the releases staged under `/opt/xpanel/releases` that are newer
//! than the running version, serves the nightly check of the release index and, when the
//! administrator chose automatic updates, fetches the newest release the saved policy admits and
//! starts it at the saved updater time.
//!
//! It starts the same upgrade as the Upgrade page: `LifecycleClient::start_upgrade` runs every
//! preflight, and `xpanel-lifecycle` verifies the signed release, takes the database backup and
//! restores it when a check fails.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{Result, msgid};
use xpanel_lifecycle::release_index::IndexedRelease;
use xpanel_state::backup_cron::BackupCron;
use xpanel_state::update_policy::{
    DEFAULT_SCHEDULE, Mode, PREFERENCES_FILE, SCHEDULE_FILE, START_WINDOW, UpdatePreferences, due,
    select, version,
};

use crate::lifecycle_client::UPGRADE_JOB;
use crate::ports::DurableJobRecord;
use crate::release_channel;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::signed_files::CatalogPaths;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const UPDATER_LEDGER: &str = "/var/lib/xpanel/updater.json";
pub const UPDATER_INTERVAL_SECS: u64 = 300;
const ACTOR: &str = "system:updater";
/// Longer than an update needs before it takes the lock it runs under.
const CUT_AFTER: time::Duration = time::Duration::minutes(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    NothingDue,
    Refused,
    Started,
    Updated,
    Failed,
}

/// What the last scheduled run did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub at: String,
    pub outcome: Outcome,
    pub version: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdaterLedger {
    pub checked_at: Option<String>,
    pub current: Option<String>,
    pub available: Vec<String>,
    /// The newer releases the signed index names, newest first.
    pub published: Vec<String>,
    /// Those of them that fix a security problem.
    pub security: BTreeSet<String>,
    /// Version to the first check that saw it staged or published.
    pub first_seen: BTreeMap<String, String>,
    /// The running version and the newer ones that already ran or were started here. After a
    /// rollback or a failed upgrade only the operator starts that release again.
    pub tried: BTreeSet<String>,
    /// The last time the saved schedule was served, with or without an update.
    pub last_run_at: Option<String>,
    pub last_result: Option<RunResult>,
    /// Why the administrator was not told about the last result.
    pub mail_error: Option<String>,
    /// The last refusal the administrator was told about.
    pub refused_at: Option<String>,
    /// The last automatic upgrade whose result was reported.
    pub reported_job: Option<String>,
}

fn observe(
    saved: UpdaterLedger,
    current: &str,
    available: Vec<String>,
    offered: &[IndexedRelease],
    upgrades: &[DurableJobRecord],
    at: &str,
) -> UpdaterLedger {
    let published: Vec<String> = offered.iter().map(|r| r.version().to_owned()).collect();
    let fixes = offered.iter().filter(|r| r.security);
    let security = fixes.map(|r| r.version().to_owned()).collect();
    let first_seen = available
        .iter()
        .chain(&published)
        .map(|v| {
            let seen = saved.first_seen.get(v).cloned();
            (v.clone(), seen.unwrap_or_else(|| at.to_owned()))
        })
        .collect();
    let mut tried = saved.tried;
    tried.extend(upgrades.iter().map(|j| target_version(j).to_owned()));
    tried.retain(|v| version(v) > version(current));
    tried.insert(current.to_owned());
    UpdaterLedger {
        checked_at: Some(at.to_owned()),
        current: Some(current.to_owned()),
        available,
        published,
        security,
        first_seen,
        tried,
        ..saved
    }
}

fn target_version(job: &DurableJobRecord) -> &str {
    job.detail["targetVersion"].as_str().unwrap_or_default()
}

/// The result of a finished automatic upgrade; `None` while it is not recorded.
fn finished(job: &DurableJobRecord, at: &str) -> Option<RunResult> {
    let (outcome, reason) = match job.status.as_str() {
        "queued" | "running" => return None,
        "succeeded" => (Outcome::Updated, None),
        _ => (Outcome::Failed, job.error.clone()),
    };
    Some(RunResult {
        at: at.to_owned(),
        outcome,
        version: Some(target_version(job).to_owned()),
        reason,
    })
}

/// Ends the updates that nothing runs any more, as after a power cut, and returns them. `upgrades`
/// is newest first: the last one that did not fail brought the release that runs now. One that may
/// still end by itself is left, and those before it with it.
fn end_cut(
    upgrades: &mut [DurableJobRecord],
    current: &str,
    now: OffsetDateTime,
) -> Vec<DurableJobRecord> {
    let mut brought = Some(current);
    let mut ended = Vec::new();
    for job in upgrades {
        if matches!(job.status.as_str(), "queued" | "running") {
            let since = OffsetDateTime::parse(&job.updated_at, &Rfc3339);
            if !since.is_ok_and(|t| now - t >= CUT_AFTER) {
                break;
            }
            if brought == Some(target_version(job)) {
                job.status = "succeeded".to_owned();
            } else {
                job.status = "failed".to_owned();
                job.error = Some(crate::host_jobs::INTERRUPTED.to_owned());
                job.failure_class = Some("unknown_outcome".to_owned());
            }
            job.updated_at = iso(now);
            ended.push(job.clone());
        }
        if job.status == "succeeded" {
            brought = None;
        }
    }
    ended
}

/// The administrator's mail about a result: its subject and text.
fn message(result: &RunResult, current: &str) -> (String, String) {
    let version = result.version.as_deref().unwrap_or_default();
    let reason = result.reason.as_deref().unwrap_or("no reason was recorded");
    let running = format!("The running version is {current}.");
    match result.outcome {
        Outcome::Updated => (format!("xPanel was updated to {version}"), running),
        Outcome::Refused => (
            format!("The automatic update to {version} could not start"),
            format!(
                "{reason}\n{running}\nIt is tried again until one hour after the scheduled time, then at the next one."
            ),
        ),
        _ => (
            format!("The automatic update to {version} did not finish"),
            format!(
                "{reason}\n{running}\nIt is not tried again automatically. Review it on the Upgrade page and start it there."
            ),
        ),
    }
}

async fn tell(st: &AgentAppState, ledger: &mut UpdaterLedger, result: &RunResult) {
    let (subject, text) = message(result, &st.lifecycle.current_version);
    let (subject, text) = crate::alerts::in_panel_language(
        &st.store.root_dir().join(xpanel_state::paths::SERVER_DIR),
        &subject,
        &text,
    );
    ledger.mail_error = crate::alerts::admin_mail(st, &subject, &text)
        .await
        .err()
        .map(|e| e.message);
}

/// Serves one firing of the schedule. A refusal leaves it open, so the next ticks try again until
/// the start window closes.
async fn scheduled_run(
    st: &AgentAppState,
    ledger: &mut UpdaterLedger,
    prefs: &UpdatePreferences,
    now: OffsetDateTime,
) -> Result<RunResult> {
    let at = iso(now);
    let target = select(
        &st.lifecycle.current_version,
        &ledger.available,
        &ledger.security,
        prefs,
        &ledger.first_seen,
        &ledger.tried,
        now,
    )
    .map(str::to_owned);
    let result = |outcome, reason| RunResult {
        at: at.clone(),
        outcome,
        version: target.clone(),
        reason,
    };
    let Some(version) = &target else {
        ledger.last_run_at = Some(at.clone());
        return Ok(result(Outcome::NothingDue, None));
    };
    let refusal = if !crate::job_progress::running(st.db.as_ref())
        .await?
        .is_empty()
    {
        msgid("Another job is running on this server.").to_owned()
    } else {
        let started = st.lifecycle.start_upgrade(version, None, ACTOR).await;
        match started {
            Err(e) if e.detail.contains_key("preflight") => e.message,
            // Past the preflight the upgrade job holds the outcome; a later tick reports it.
            other => {
                ledger.last_run_at = Some(at.clone());
                return Ok(match other {
                    Ok(_) => result(Outcome::Started, None),
                    Err(e) => result(Outcome::Failed, Some(e.message)),
                });
            }
        }
    };
    let refused = result(Outcome::Refused, Some(refusal));
    let told = ledger
        .refused_at
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .is_some_and(|t| now - t <= START_WINDOW);
    if !told {
        ledger.refused_at = Some(at.clone());
        tell(st, ledger, &refused).await;
    }
    Ok(refused)
}

/// Fetches the newest published release the policy admits, unless it is here. The fetch is a job of
/// its own; the scheduled run starts the release once it is staged.
async fn fetch_admitted(
    st: &AgentAppState,
    ledger: &UpdaterLedger,
    prefs: &UpdatePreferences,
    now: OffsetDateTime,
) -> Result<()> {
    let admitted = select(
        &st.lifecycle.current_version,
        &ledger.published,
        &ledger.security,
        prefs,
        &ledger.first_seen,
        &ledger.tried,
        now,
    );
    match admitted {
        Some(version) if !ledger.available.iter().any(|v| v == version) => {
            release_channel::fetch(st, version, ACTOR).await?;
        }
        _ => {}
    }
    Ok(())
}

pub async fn tick(st: &AgentAppState, now: OffsetDateTime) -> Result<String> {
    let checked = release_channel::nightly(st, ACTOR, now).await;
    if let Err(e) = crate::app_index::tick(st, now).await {
        tracing::warn!(error = %e.message, "the application index was not read");
    }
    let path = Path::new(UPDATER_LEDGER);
    let saved: UpdaterLedger = read_json_if_exists(path)?.unwrap_or_default();
    let current = st.lifecycle.current_version.clone();
    let mut upgrades = st
        .db
        .list_durable_jobs(Some(UPGRADE_JOB), None, 100)
        .await?;
    // No update runs beside this pass: it holds the writer admission that an update takes alone.
    for ended in end_cut(&mut upgrades, &current, now) {
        st.db.update_durable_job(ended).await?;
    }
    let mut ledger = observe(
        saved,
        &current,
        st.lifecycle.staged_releases(),
        &release_channel::offered(&CatalogPaths::default(), &current),
        &upgrades,
        &iso(now),
    );

    let mut open = false;
    if let Some(job) = upgrades.iter().find(|j| j.actor == ACTOR)
        && ledger.reported_job.as_ref() != Some(&job.id)
    {
        match finished(job, &iso(now)) {
            Some(result) => {
                tell(st, &mut ledger, &result).await;
                ledger.last_result = Some(result);
                ledger.reported_job = Some(job.id.clone());
            }
            None => open = true,
        }
    }

    let server = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let prefs = UpdatePreferences::from_saved(
        read_json_if_exists::<serde_json::Value>(&server.join(PREFERENCES_FILE))?.as_ref(),
    );
    let saved_schedule =
        read_json_if_exists::<serde_json::Value>(&server.join(SCHEDULE_FILE))?.unwrap_or_default();
    let schedule = BackupCron::parse(
        saved_schedule["updater"]
            .as_str()
            .unwrap_or(DEFAULT_SCHEDULE),
    );
    if !open
        && prefs.updates != Mode::Manual
        && schedule.is_some_and(|s| due(&s, ledger.last_run_at.as_deref(), now))
    {
        ledger.last_result = Some(scheduled_run(st, &mut ledger, &prefs, now).await?);
    }

    let manual = prefs.updates == Mode::Manual;
    let outcome = match (&ledger.mail_error, ledger.available.first()) {
        (Some(e), _) => format!("the administrator was not told about the last update: {e}"),
        (None, Some(v)) if manual => format!("{v} is staged; start it from the Upgrade page"),
        (None, Some(v)) => format!("{v} is staged for the automatic update"),
        (None, None) => match ledger.published.first() {
            Some(v) => format!("{v} is published; fetch it from the Upgrade page"),
            None => "up to date".to_owned(),
        },
    };
    atomic_write_json(path, &ledger, 0o600)?;
    // Once a night, so a release that cannot be fetched is not asked for all day.
    if checked? && !manual {
        fetch_admitted(st, &ledger, &prefs, now).await?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(status: &str, target: &str, error: Option<&str>) -> DurableJobRecord {
        serde_json::from_value(json!({
            "id": "j1", "kind": UPGRADE_JOB, "status": status, "actor": ACTOR, "error": error,
            "detail": { "targetVersion": target }, "createdAt": "", "updatedAt": "",
        }))
        .unwrap()
    }

    #[test]
    fn an_update_that_was_cut_ends_by_the_release_that_runs() {
        // Newest first, each as (status, target); all of them were last seen `minutes` ago.
        let end = |minutes: i64, updates: &[(&str, &str)]| {
            let mut list: Vec<_> = updates
                .iter()
                .map(|(status, target)| DurableJobRecord {
                    updated_at: "2026-12-26T03:00:00.000Z".to_owned(),
                    ..job(status, target, None)
                })
                .collect();
            let now = time::macros::datetime!(2026-12-26 03:00 UTC);
            let ended = end_cut(&mut list, "0.2.0", now + time::Duration::minutes(minutes));
            let states: Vec<_> = list.into_iter().map(|j| j.status).collect();
            (states.join(" "), ended.len())
        };
        let left = |states: &str| (states.to_owned(), 0);
        assert_eq!(end(9, &[("running", "0.2.0")]), left("running"));
        assert_eq!(end(60, &[("failed", "0.2.0")]), left("failed"));
        for open in ["queued", "running"] {
            assert_eq!(end(11, &[(open, "0.2.0")]), ("succeeded".to_owned(), 1));
            assert_eq!(end(11, &[(open, "0.3.0")]), ("failed".to_owned(), 1));
            // The same release was tried again: only the last update brought it.
            for last in [open, "succeeded"] {
                let (states, _) = end(11, &[(last, "0.2.0"), (open, "0.2.0")]);
                assert_eq!(states, "succeeded failed");
            }
            // A later update that failed left the release of the one before it.
            let (states, _) = end(11, &[("failed", "0.3.0"), (open, "0.2.0")]);
            assert_eq!(states, "failed succeeded");
        }
    }

    #[test]
    fn a_release_that_ran_or_was_started_stays_with_the_operator() {
        let at = "2026-12-20T03:30:00Z";
        let available = || vec!["0.3.0".to_owned(), "0.2.0".to_owned()];
        // 0.2.0 was running; the operator went back to 0.1.0, and 0.3.0 was started and failed.
        let on_two = observe(
            UpdaterLedger::default(),
            "0.2.0",
            vec!["0.3.0".into()],
            &[],
            &[],
            at,
        );
        let back = observe(
            on_two,
            "0.1.0",
            available(),
            &[],
            &[job("failed", "0.3.0", None)],
            "2026-12-21T03:30:00Z",
        );
        // The job list forgets old jobs, and a failed release may leave the disk; the ledger does
        // not forget them, or a published release would be fetched and tried again every night.
        for left in [available(), Vec::new()] {
            let later = observe(
                back.clone(),
                "0.1.0",
                left,
                &[],
                &[],
                "2026-12-22T03:30:00Z",
            );
            assert_eq!(
                later.tried,
                ["0.1.0", "0.2.0", "0.3.0"].map(String::from).into()
            );
        }
        assert_eq!(back.first_seen["0.3.0"], at);
        let after = observe(back, "0.3.0", Vec::new(), &[], &[], "2026-12-23T03:30:00Z");
        assert_eq!(after.tried, ["0.3.0".to_owned()].into());
    }

    #[test]
    fn the_result_mail_names_the_outcome_and_waits_for_it() {
        let at = "2026-12-20T03:35:00Z";
        assert_eq!(finished(&job("running", "0.2.0", None), at), None);
        let done = finished(&job("succeeded", "0.2.0", None), at).unwrap();
        assert_eq!(message(&done, "0.2.0").0, "xPanel was updated to 0.2.0");
        let failed = finished(&job("failed", "0.2.0", Some("health check failed")), at).unwrap();
        let (subject, text) = message(&failed, "0.1.0");
        assert!(subject.contains("did not finish"));
        assert!(text.starts_with("health check failed\nThe running version is 0.1.0."));
    }
}
