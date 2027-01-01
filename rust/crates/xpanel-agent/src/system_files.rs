//! The files the packages of the system brought, compared each night with what the package manager
//! itself recorded of them (`dpkg --verify`, `rpm -Va`). Only the files that differ are kept, and
//! only what is new since the last run is reported. Nothing on the server is changed.
//!
//! It finds damage and changes nobody told of. An intruder who has root can change the records of
//! the package manager too.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, OsFamily, Result, StoredMessage};
use xpanel_db::NewAuditEntry;

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, argv};
use crate::host_jobs::JobPlan;
use crate::nightly::file_digest;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::system_updates::{observe_safety, safe};

const RECORD_PATH: &str = "/var/lib/xpanel/svc/system-files.json";
/// A small server with a slow disk reads some gigabytes.
const TIME_LIMIT_MS: u64 = 45 * 60 * 1000;
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
/// More than a sound server ever has; past it the record says that it was cut.
const FILES_KEPT: usize = 2_000;
const NAMED_IN_MAIL: usize = 50;
/// What a small image leaves out on purpose.
const LEFT_OUT: [&str; 7] = [
    "/usr/share/doc/",
    "/usr/share/man/",
    "/usr/share/info/",
    "/usr/share/locale/",
    "/usr/share/lintian/",
    "/usr/share/gnome/help/",
    "/usr/share/omf/",
];
/// Where the server and its administrator write as they work.
const WRITTEN: [&str; 5] = ["/etc/", "/var/", "/run/", "/srv/", "/root/"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChangedFile {
    path: String,
    /// `missing`, `content`, `permissions`, `owner`, `link`, `device` or `capabilities`.
    what: Vec<String>,
    /// A settings file, which is there to be changed.
    settings: bool,
    /// Of the content now, so that a second change of the file shows.
    sha256: Option<String>,
    /// The first run that found it so.
    since: String,
}

impl ChangedFile {
    fn same_as(&self, other: &Self) -> bool {
        self.what == other.what && self.sha256 == other.sha256
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    at: String,
    /// Why the last run found out nothing; the files are then those of the run before it.
    reason: Option<String>,
    /// The run before this one, which it is compared with.
    compared_with: Option<String>,
    files: Vec<ChangedFile>,
    /// Program files that differ since the last run, or differ in another way.
    changed: Vec<String>,
    /// Program files that are as the package brought them again.
    restored: Vec<String>,
    cut: bool,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/services/system-files", call::get(view))
        .route("/host/services/system-files/run", call::post(run_now))
}

fn verify_argv(family: OsFamily) -> Vec<String> {
    let mut line = argv(["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c", "3"]);
    line.extend(match family {
        OsFamily::Debian => argv(["/usr/bin/dpkg", "--verify"]),
        OsFamily::Rhel => argv(["/usr/bin/rpm", "-Va", "--nodeps", "--noscripts"]),
    });
    line
}

/// One line of either tool: nine marks or `missing`, a letter for the kind of file, the path.
fn parse_line(line: &str) -> Option<ChangedFile> {
    let (marks, rest) = line.split_at_checked(9)?;
    let rest = rest.trim_start();
    let (kind, path) = match rest.split_once(' ') {
        Some((kind, path)) if kind.len() == 1 => (kind, path.trim_start()),
        _ => ("", rest),
    };
    if !path.starts_with('/') || matches!(kind, "d" | "g" | "l" | "r") {
        return None;
    }
    let what: Vec<String> = if marks.trim_end() == "missing" {
        if LEFT_OUT.iter().any(|dir| path.starts_with(dir)) {
            return None;
        }
        vec!["missing".to_owned()]
    } else {
        // A new time alone says nothing: `T` is not among them.
        let named = [
            ("S5", "content"),
            ("M", "permissions"),
            ("UG", "owner"),
            ("L", "link"),
            ("D", "device"),
            ("P", "capabilities"),
        ];
        named
            .iter()
            .filter(|(letters, _)| marks.contains(|c| letters.contains(c)))
            .map(|(_, name)| (*name).to_owned())
            .collect()
    };
    (!what.is_empty()).then(|| ChangedFile {
        settings: kind == "c" || WRITTEN.iter().any(|dir| path.starts_with(dir)),
        path: path.to_owned(),
        what,
        sha256: None,
        since: String::new(),
    })
}

/// The record after a run that found `found`, compared with the run before it. The first run is
/// where the comparison starts: it reports nothing.
fn compare(last: Option<Record>, mut found: Vec<ChangedFile>, at: String) -> Record {
    let before: BTreeMap<String, ChangedFile> = last
        .iter()
        .flat_map(|r| &r.files)
        .map(|f| (f.path.clone(), f.clone()))
        .collect();
    let first = last.is_none();
    let was_cut = last.as_ref().is_some_and(|r| r.cut);
    let (mut changed, mut restored) = (Vec::new(), Vec::new());
    for file in &mut found {
        match before.get(&file.path) {
            Some(known) if known.same_as(file) => file.since = known.since.clone(),
            _ => {
                file.since = at.clone();
                if !first && !was_cut && !file.settings {
                    changed.push(file.path.clone());
                }
            }
        }
    }
    let cut = found.len() > FILES_KEPT;
    for file in before.values().filter(|f| !f.settings) {
        if !found.iter().any(|f| f.path == file.path) {
            restored.push(file.path.clone());
        }
    }
    found.truncate(FILES_KEPT);
    Record {
        at,
        reason: None,
        compared_with: last.map(|r| r.at),
        files: found,
        changed,
        restored,
        cut,
    }
}

/// Runs the check and keeps its result. A run while packages change would take half an update for
/// damage, so it answers nothing then.
async fn run(state: &AgentAppState) -> Result<Record> {
    let family = state.os.family;
    let last: Option<Record> = read_json_if_exists(Path::new(RECORD_PATH))?;
    let settled = || async {
        let safety = observe_safety(&state.executor, family).await;
        safe(&safety)
    };
    let mut found = None;
    if settled().await {
        let tool = LinuxHostExecutor::with_limits(TIME_LIMIT_MS, OUTPUT_LIMIT);
        // rpm ends with an error when a file differs; what it printed counts.
        let answer = tool.run_command(&verify_argv(family)).await;
        if let Ok(answer) = answer
            && (answer.ok || !answer.stdout.is_empty())
            && settled().await
        {
            found = Some(answer.stdout);
        }
    }
    let at = now_iso_millis_utc();
    let record = match found {
        Some(text) => tokio::task::spawn_blocking(move || {
            let mut files: Vec<ChangedFile> = text.lines().filter_map(parse_line).collect();
            for file in files.iter_mut().filter(|f| !f.settings) {
                file.sha256 = file_digest(Path::new(&file.path));
            }
            compare(last.filter(|r| !r.at.is_empty()), files, at)
        })
        .await
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?,
        None => Record {
            reason: Some(
                "the package manager was busy or did not answer, so nothing was compared"
                    .to_owned(),
            ),
            changed: Vec::new(),
            restored: Vec::new(),
            ..last.unwrap_or_default()
        },
    };
    atomic_write_json(Path::new(RECORD_PATH), &record, 0o600)?;
    Ok(record)
}

pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    let record = run(state).await?;
    if record.changed.is_empty() {
        return Ok(());
    }
    let entry = NewAuditEntry {
        actor: "system".to_owned(),
        action: "server.system_files.changed".to_owned(),
        target: "server".to_owned(),
        detail: BTreeMap::from([("files".to_owned(), json!(record.changed.len()))]),
        outcome: AuditOutcome::Ok,
        principal_id: None,
        ip: None,
    };
    let _ = state.db.append_audit(entry).await;
    let mut lines = vec![
        format!(
            "Program files of the system that changed since the last check: {}.",
            record.changed.len()
        ),
        "If nobody changed them on purpose, install their package again and look for the cause."
            .to_owned(),
    ];
    lines.extend(record.changed.iter().take(NAMED_IN_MAIL).cloned());
    let text = lines.join("\n") + "\n";
    crate::host_watch::alert_root(state, "System files changed", &text).await;
    Ok(())
}

async fn view(op: HostCall) -> Result<Value> {
    let record: Option<Record> = read_json_if_exists(Path::new(RECORD_PATH))?;
    let tool = match op.state.os.family {
        OsFamily::Debian => "dpkg --verify",
        OsFamily::Rhel => "rpm -Va",
    };
    let Some(record) = record.filter(|r| !r.at.is_empty() || r.reason.is_some()) else {
        return Ok(json!({ "state": "not_run", "tool": tool }));
    };
    let programs = record.files.iter().filter(|f| !f.settings).count();
    Ok(json!({
        "state": match (&record.reason, programs) {
            (Some(_), _) => "unavailable",
            (None, 0) => "clean",
            (None, _) => "differs",
        },
        "tool": tool,
        "at": record.at,
        "reason": record.reason,
        "comparedWith": record.compared_with,
        "files": record.files,
        "changed": record.changed,
        "restored": record.restored,
        "cut": record.cut,
    }))
}

/// `POST /host/services/system-files/run`: the same check at once, as a job.
async fn run_now(op: HostCall) -> Result<Value> {
    let state = op.state.clone();
    let plan = JobPlan {
        kind: "system.files.check".to_owned(),
        summary: StoredMessage::new("Compare the system files with their packages", json!({})),
        account_id: None,
        detail: json!({}),
        steps: vec![],
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let record = run(&state).await.map_err(|e| e.message)?;
                match record.reason {
                    Some(reason) => Err(reason),
                    None => Ok(json!({ "changed": record.changed.len() })),
                }
            })
        })),
    };
    let job = op.state.jobs.submit(plan, &op.caller.actor).await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status } }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(line: &str) -> Option<(String, String, bool)> {
        parse_line(line).map(|f| (f.path, f.what.join(" "), f.settings))
    }

    #[test]
    fn both_tools_are_read_and_the_noise_is_left_out() {
        let row = |path: &str, what: &str, settings| Some((path.into(), what.into(), settings));
        assert_eq!(
            file("??5??????   /usr/bin/openssl"),
            row("/usr/bin/openssl", "content", false)
        );
        assert_eq!(
            file("??5?????? c /etc/ssh/sshd_config"),
            row("/etc/ssh/sshd_config", "content", true)
        );
        assert_eq!(
            file("missing     /usr/lib/x y/z.so"),
            row("/usr/lib/x y/z.so", "missing", false)
        );
        assert_eq!(
            file("missing   c /etc/issue"),
            row("/etc/issue", "missing", true)
        );
        assert_eq!(
            file("SM5....T.    /usr/bin/passwd"),
            row("/usr/bin/passwd", "content permissions", false)
        );
        assert_eq!(
            file(".....UG..    /var/lib/x"),
            row("/var/lib/x", "owner", true)
        );
        for quiet in [
            ".......T.    /usr/bin/ls",
            "?????????   /boot/vmlinuz",
            "missing     /usr/share/man/man1/ls.1.gz",
            "missing   d /usr/share/x/README",
            "S.5....T.  g /usr/lib/x.cache",
            "dpkg: warning: something",
            "",
        ] {
            assert_eq!(file(quiet), None, "{quiet}");
        }
    }

    #[test]
    fn only_what_is_new_since_the_last_run_is_reported() {
        let found = |lines: &[(&str, &str)]| -> Vec<ChangedFile> {
            lines
                .iter()
                .map(|(line, sum)| ChangedFile {
                    sha256: Some((*sum).to_owned()),
                    ..parse_line(line).unwrap()
                })
                .collect()
        };
        let openssl = "??5??????   /usr/bin/openssl";
        let settings = "??5?????? c /etc/ssh/sshd_config";
        let first = compare(None, found(&[(openssl, "a")]), "1".to_owned());
        assert!(first.changed.is_empty() && first.compared_with.is_none());
        let same = compare(
            Some(first),
            found(&[(openssl, "a"), (settings, "s")]),
            "2".to_owned(),
        );
        assert!(same.changed.is_empty());
        assert_eq!(same.files[0].since, "1");
        let again = compare(Some(same), found(&[(openssl, "b")]), "3".to_owned());
        assert_eq!(again.changed, ["/usr/bin/openssl"]);
        assert_eq!(again.files[0].since, "3");
        let back = compare(Some(again), Vec::new(), "4".to_owned());
        assert_eq!(back.restored, ["/usr/bin/openssl"]);
        assert!(back.changed.is_empty() && back.files.is_empty());
    }
}
