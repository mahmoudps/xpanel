//! Security updates by themselves (`/host/security-tools/security-updates`): once a day the
//! package lists are read again and the updates the maker of the system marks as security fixes are
//! installed, by the same jobs as the updates page and under the same refusals. The server is never
//! restarted: a run says when a restart is needed.
//!
//! The choice is one of the nights of the repair center, which shows the same switch. A server without
//! a saved one installs nothing; the installer saves that of a new server.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{AuditOutcome, OsFamily, Result};
use xpanel_db::NewAuditEntry;

use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, argv, invalid, revision};
use crate::ports::DurableJobRecord;
use crate::repair_areas;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::system_updates;

pub const INTERVAL_SECS: u64 = 900;
const RECORD_PATH: &str = "/var/lib/xpanel/svc/security-updates.json";
const ACTOR: &str = "system:security-updates";
/// How long after its hour a run may still start, while other package work holds it up.
const WINDOW: time::Duration = time::Duration::hours(6);
const RUNS_KEPT: usize = 30;
/// What a kernel and its first boot image take on `/boot`, with room to spare. Debian and Ubuntu
/// keep the old ones there, and a full `/boot` leaves the package database half written.
const KERNEL_ROOM: u64 = 300 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    enabled: bool,
    /// UTC.
    hour: u8,
}

impl Policy {
    fn read(state: &AgentAppState) -> Result<Self> {
        let (enabled, hour) = repair_areas::daily_updates(state)?;
        Ok(Self { enabled, hour })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Package {
    name: String,
    from: Option<String>,
    to: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Installed,
    Nothing,
    Failed,
    /// Other package work held the run up until its time was over.
    Missed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    at: String,
    outcome: Outcome,
    packages: Vec<Package>,
    /// `None` when the system could not tell.
    restart_required: Option<bool>,
    reason: Option<String>,
    /// The kernel waits: `/boot` has no room for one more.
    #[serde(default)]
    kernel_left_out: bool,
}

/// The job of the run that is going on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Open {
    job: String,
    /// Empty while the package lists are read again.
    packages: Vec<Package>,
    kernel_left_out: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    /// The scheduled time that had its run.
    served: Option<String>,
    /// A scheduled time that has not had it yet, and what holds it up.
    waiting: Option<(String, String)>,
    open: Option<Open>,
    runs: Vec<Run>,
}

impl Record {
    fn read() -> Result<Self> {
        Ok(read_json_if_exists(Path::new(RECORD_PATH))?.unwrap_or_default())
    }

    fn write(&self) -> Result<()> {
        atomic_write_json(Path::new(RECORD_PATH), self, 0o600)
    }
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route(
        "/host/security-tools/security-updates",
        call::get(view).merge(call::put(update)),
    )
}

/// The last scheduled time that has come.
fn last_firing(hour: u8, now: OffsetDateTime) -> OffsetDateTime {
    let today = now.replace_time(time::Time::MIDNIGHT) + time::Duration::hours(hour.into());
    if today <= now {
        today
    } else {
        today - time::Duration::DAY
    }
}

/// The scheduled time that may still have its run now.
fn due(hour: u8, served: Option<&str>, now: OffsetDateTime) -> Option<String> {
    let firing = last_firing(hour, now);
    let text = iso(firing);
    (now - firing < WINDOW && served != Some(&text)).then_some(text)
}

fn next_run(policy: Policy, served: Option<&str>, now: OffsetDateTime) -> Option<String> {
    policy.enabled.then(|| {
        due(policy.hour, served, now)
            .unwrap_or_else(|| iso(last_firing(policy.hour, now) + time::Duration::DAY))
    })
}

/// The system's own program that installs security updates, while it is on.
async fn system_tool(executor: &LinuxHostExecutor, family: OsFamily) -> Option<&'static str> {
    match family {
        OsFamily::Debian => {
            if !Path::new("/usr/bin/unattended-upgrade").exists() {
                return None;
            }
            let ask = argv([
                "/usr/bin/apt-config",
                "dump",
                "APT::Periodic::Unattended-Upgrade",
            ]);
            let answer = executor.run_command(&ask).await.ok()?;
            turned_on(&answer.stdout).then_some("unattended-upgrades")
        }
        OsFamily::Rhel => {
            // Before EL 10 a timer of its own installs; after it, one setting of the only timer.
            let timer = |name: &str| {
                Path::new("/etc/systemd/system/timers.target.wants")
                    .join(name)
                    .symlink_metadata()
                    .is_ok()
            };
            let installs = || {
                std::fs::read_to_string("/etc/dnf/automatic.conf").is_ok_and(|text| {
                    text.lines().any(|line| {
                        line.split_once('=').is_some_and(|(key, value)| {
                            key.trim() == "apply_updates"
                                && matches!(value.trim(), "yes" | "true" | "1")
                        })
                    })
                })
            };
            (timer("dnf-automatic-install.timer") || timer("dnf-automatic.timer") && installs())
                .then_some("dnf-automatic")
        }
    }
}

/// `APT::Periodic::Unattended-Upgrade "1";`: every how many days it runs, and 0 is never.
fn turned_on(dump: &str) -> bool {
    dump.split('"')
        .nth(1)
        .is_some_and(|days| !matches!(days, "" | "0"))
}

async fn view(op: HostCall) -> Result<Value> {
    let policy = Policy::read(&op.state)?;
    let record = Record::read()?;
    let now = OffsetDateTime::now_utc();
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "nextRunAt": next_run(policy, record.served.as_deref(), now),
        "running": record.open.is_some(),
        "waitingFor": record.waiting.as_ref().map(|(_, reason)| reason),
        "systemTool": system_tool(&op.state.executor, op.state.os.family).await,
        "runs": record.runs,
    }))
}

async fn update(op: HostCall) -> Result<Value> {
    let previous = Policy::read(&op.state)?;
    let next: Policy = op.policy(&previous)?;
    if next.hour > 23 {
        return Err(invalid(
            "hour_invalid",
            "the hour is a number from 0 to 23, in UTC",
        ));
    }
    repair_areas::save_daily_updates(&op.state, next.enabled, next.hour)?;
    view(op).await
}

/// The security updates of a plan, with what they replace. A held package is not among them.
fn security_packages(family: OsFamily, plan: &Value) -> Vec<Package> {
    let names = system_updates::apply_names(family, plan, "security", None).unwrap_or_default();
    let rows = plan["packages"].as_array().into_iter().flatten();
    rows.filter(|row| names.iter().any(|n| row["name"] == n.as_str()))
        .map(|row| {
            let text = |key: &str| row[key].as_str().map(str::to_owned);
            Package {
                name: text("name").unwrap_or_default(),
                from: text("current"),
                to: text("candidate"),
            }
        })
        .collect()
}

fn job_failure(job: Option<&DurableJobRecord>) -> Option<String> {
    match job {
        Some(job) if job.status == "succeeded" => None,
        Some(job) => Some(
            job.error
                .clone()
                .unwrap_or_else(|| "the job ended without a result".to_owned()),
        ),
        None => Some("the job is no longer in the records".to_owned()),
    }
}

pub(crate) async fn tick(st: &AgentAppState, now: OffsetDateTime) -> Result<String> {
    let policy = Policy::read(st)?;
    let mut record = Record::read()?;
    if let Some(open) = record.open.take() {
        let job = st.db.get_durable_job(&open.job).await?;
        if job
            .as_ref()
            .is_some_and(|j| matches!(j.status.as_str(), "queued" | "running"))
        {
            return Ok("a run is going on".to_owned());
        }
        let failure = job_failure(job.as_ref());
        return if open.packages.is_empty() {
            install(st, record, failure, now).await
        } else {
            let run = Run {
                at: iso(now),
                outcome: match failure {
                    None => Outcome::Installed,
                    Some(_) => Outcome::Failed,
                },
                packages: open.packages,
                restart_required: system_updates::reboot_required(&st.executor, st.os.family).await,
                reason: failure,
                kernel_left_out: open.kernel_left_out,
            };
            finish(st, record, run).await
        };
    }
    if let Some((firing, reason)) = record.waiting.take_if(|(firing, _)| {
        OffsetDateTime::parse(firing, &Rfc3339).is_ok_and(|at| now - at >= WINDOW)
    }) {
        record.served = Some(firing);
        return finish(st, record, ended(now, Outcome::Missed, Some(reason))).await;
    }
    if !policy.enabled {
        if record.waiting.take().is_some() {
            record.write()?;
        }
        return Ok("off".to_owned());
    }
    let Some(firing) = due(policy.hour, record.served.as_deref(), now) else {
        return Ok("waiting for its hour".to_owned());
    };
    let started = if crate::job_progress::running(st.db.as_ref())
        .await?
        .is_empty()
    {
        system_updates::refresh(st, &json!({}), ACTOR)
            .await
            .map_err(|e| e.message)
    } else {
        Err("another job of the panel is running".to_owned())
    };
    let outcome = match started {
        Ok(job) => {
            record.served = Some(firing);
            record.waiting = None;
            record.open = Some(Open {
                job: job["job"]["id"].as_str().unwrap_or_default().to_owned(),
                packages: Vec::new(),
                kernel_left_out: false,
            });
            "the package lists are read again".to_owned()
        }
        Err(reason) => {
            let outcome = format!("waiting: {reason}");
            record.waiting = Some((firing, reason));
            outcome
        }
    };
    record.write()?;
    Ok(outcome)
}

fn ended(now: OffsetDateTime, outcome: Outcome, reason: Option<String>) -> Run {
    Run {
        at: iso(now),
        outcome,
        packages: Vec::new(),
        restart_required: None,
        reason,
        kernel_left_out: false,
    }
}

/// Starts the update of what the lists offer. One repository that does not answer does not hold
/// back the updates of the others, so a failed read counts only when it offers nothing.
async fn install(
    st: &AgentAppState,
    mut record: Record,
    unread: Option<String>,
    now: OffsetDateTime,
) -> Result<String> {
    let family = st.os.family;
    let room = nix::sys::statvfs::statvfs("/boot")
        .is_ok_and(|fs| fs.blocks_available() * fs.fragment_size() >= KERNEL_ROOM);
    let all = system_updates::read_plan(&st.executor, family, false).await;
    // dnf keeps three kernels and removes the oldest by itself.
    let kernel_left_out = family == OsFamily::Debian
        && !room
        && all["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["kernel"] == true && p["security"] == true && p["held"] != true);
    let plan = if kernel_left_out {
        system_updates::read_plan(&st.executor, family, true).await
    } else {
        all
    };
    let packages = security_packages(family, &plan);
    if packages.is_empty() {
        let reason = match plan["state"].as_str() {
            Some("read") => unread,
            _ => plan["reason"].as_str().map(str::to_owned).or(unread),
        };
        let outcome = match &reason {
            None => Outcome::Nothing,
            Some(_) => Outcome::Failed,
        };
        let mut run = ended(now, outcome, reason);
        run.kernel_left_out = kernel_left_out;
        return finish(st, record, run).await;
    }
    let body = json!({
        "expectedRevision": plan["revision"], "mode": "security", "excludeKernel": kernel_left_out,
    });
    match system_updates::apply(st, &body, ACTOR).await {
        Ok(job) => {
            let count = packages.len();
            record.open = Some(Open {
                job: job["job"]["id"].as_str().unwrap_or_default().to_owned(),
                packages,
                kernel_left_out,
            });
            record.write()?;
            Ok(format!("{count} security updates are being installed"))
        }
        Err(e) => finish(st, record, ended(now, Outcome::Failed, Some(e.message))).await,
    }
}

/// The subject and text of the mail about a run; one with nothing to install sends none.
fn mail(run: &Run) -> Option<(&'static str, String)> {
    let (subject, first) = match run.outcome {
        Outcome::Nothing if run.kernel_left_out => (
            "The kernel could not be updated",
            "No other security update was waiting.".to_owned(),
        ),
        Outcome::Nothing => return None,
        Outcome::Installed => (
            "Security updates were installed",
            format!("Security updates installed: {}.", run.packages.len()),
        ),
        Outcome::Failed => (
            "Security updates failed",
            "The security updates of the system could not be installed.".to_owned(),
        ),
        Outcome::Missed => (
            "Security updates did not run",
            "The security updates of the system did not run at their time.".to_owned(),
        ),
    };
    let mut lines = vec![first];
    if let Some(reason) = &run.reason {
        lines.push(reason.clone());
    }
    if run.kernel_left_out {
        lines.push(
            "The kernel was left out: /boot has less than 300 MB free. Remove old kernels first."
                .to_owned(),
        );
    }
    if run.restart_required == Some(true) {
        lines.push(
            "Restart the server when it suits you: some updates start to work only then."
                .to_owned(),
        );
    }
    lines.extend(run.packages.iter().map(|p| {
        let version = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".to_owned());
        format!("{}: {} > {}", p.name, version(&p.from), version(&p.to))
    }));
    Some((subject, lines.join("\n") + "\n"))
}

async fn finish(st: &AgentAppState, mut record: Record, run: Run) -> Result<String> {
    record.runs.insert(0, run.clone());
    record.runs.truncate(RUNS_KEPT);
    record.write()?;
    let done = matches!(run.outcome, Outcome::Installed | Outcome::Nothing);
    if run.outcome != Outcome::Nothing {
        let entry = NewAuditEntry {
            actor: ACTOR.to_owned(),
            action: "server.security_updates.run".to_owned(),
            target: "server".to_owned(),
            detail: BTreeMap::from([
                ("outcome".to_owned(), json!(run.outcome)),
                ("packages".to_owned(), json!(run.packages.len())),
                ("restartRequired".to_owned(), json!(run.restart_required)),
            ]),
            outcome: if done {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: None,
            ip: None,
        };
        let _ = st.db.append_audit(entry).await;
    }
    if let Some((subject, text)) = mail(&run) {
        crate::host_watch::alert_root(st, subject, &text).await;
    }
    Ok(match run.outcome {
        Outcome::Installed => format!("{} security updates installed", run.packages.len()),
        Outcome::Nothing => "no security update was waiting".to_owned(),
        Outcome::Failed | Outcome::Missed => run.reason.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_server_without_a_saved_choice_installs_nothing() {
        let policy = Policy {
            enabled: false,
            hour: 4,
        };
        assert_eq!(
            next_run(policy, None, datetime!(2027-01-05 04:10 UTC)),
            None
        );
    }

    #[test]
    fn a_run_starts_once_and_waits_for_other_work_for_six_hours() {
        let at = "2027-01-05T04:00:00Z";
        let due = |served, now| due(4, served, now);
        assert_eq!(due(None, datetime!(2027-01-05 03:59 UTC)), None);
        assert_eq!(
            due(None, datetime!(2027-01-05 04:00 UTC)).as_deref(),
            Some(at)
        );
        assert_eq!(
            due(None, datetime!(2027-01-05 09:59 UTC)).as_deref(),
            Some(at)
        );
        assert_eq!(due(None, datetime!(2027-01-05 10:00 UTC)), None);
        assert_eq!(due(Some(at), datetime!(2027-01-05 04:15 UTC)), None);
        // Its window goes over midnight.
        let late = super::due(22, None, datetime!(2027-01-06 01:00 UTC));
        assert_eq!(late.as_deref(), Some("2027-01-05T22:00:00Z"));
        let on = Policy {
            enabled: true,
            hour: 4,
        };
        assert_eq!(
            next_run(on, Some(at), datetime!(2027-01-05 05:00 UTC)).as_deref(),
            Some("2027-01-06T04:00:00Z")
        );
    }

    #[test]
    fn only_security_fixes_of_packages_that_are_not_held_are_installed() {
        let row = |name: &str, security: bool, held: bool, new: bool| {
            json!({ "name": name, "current": if new { Value::Null } else { json!("1") },
                    "candidate": "2", "security": security, "held": held, "newInstall": new })
        };
        let plan = json!({ "packages": [
            row("openssl", true, false, false), row("curl", false, false, false),
            row("mariadb-server", true, true, false), row("linux-image-7.0.0-56", true, false, true),
        ] });
        let found = security_packages(OsFamily::Debian, &plan);
        assert_eq!(
            found,
            [Package {
                name: "openssl".to_owned(),
                from: Some("1".to_owned()),
                to: Some("2".to_owned())
            }]
        );
        assert!(security_packages(OsFamily::Rhel, &json!({ "packages": [] })).is_empty());
    }

    #[test]
    fn the_mail_names_each_package_and_the_restart() {
        let run = Run {
            at: String::new(),
            outcome: Outcome::Installed,
            packages: vec![Package {
                name: "openssl".to_owned(),
                from: Some("3.5.1".to_owned()),
                to: Some("3.5.2".to_owned()),
            }],
            restart_required: Some(true),
            reason: None,
            kernel_left_out: false,
        };
        let (_, text) = mail(&run).unwrap();
        assert!(text.contains("openssl: 3.5.1 > 3.5.2"), "{text}");
        assert!(text.contains("Restart the server"), "{text}");
        let quiet = ended(datetime!(2027-01-05 04:00 UTC), Outcome::Nothing, None);
        assert_eq!(mail(&quiet), None);
    }

    #[test]
    fn the_own_tool_of_the_system_is_on_when_it_has_an_interval() {
        assert!(turned_on("APT::Periodic::Unattended-Upgrade \"1\";\n"));
        assert!(!turned_on("APT::Periodic::Unattended-Upgrade \"0\";\n"));
        assert!(!turned_on(""));
    }
}
