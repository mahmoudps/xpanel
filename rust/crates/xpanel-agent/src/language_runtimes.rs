//! Node.js and Python versions for the applications of every account, beside the server's own.
//! They lie in `/opt/xpanel-runtimes`, root's and read-only to the accounts. An application names a
//! line (`24`, `3.13`), and the line links to the version in use, so one update reaches every
//! application of it. `scripts/language-runtime.sh` fetches and verifies each version.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, StoredMessage};
use xpanel_os::validate::upstream_support;

use crate::account_runtime::{RuntimeKind, RuntimeRegistry, WRITES, app_unit, read_registry};
use crate::account_workers::worker_unit;
use crate::error::xpanel_err_detail;
use crate::host_call::{self as call, HostCall, argv, invalid, refused, run};
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::now_iso_utc;
use crate::routes::AgentAppState;

const ROOT: &str = "/opt/xpanel-runtimes";
const SCRIPT: &str = "/opt/xpanel/current/scripts/language-runtime.sh";
const NODE_INDEX: &str = "https://nodejs.org/dist/index.json";
const NODE_INDEX_MAX: usize = 4 * 1024 * 1024;
const JOB_KIND: &str = "runtime.language.";

/// A line with the last day of its active and of its security support.
/// Node.js: `schedule.json` of nodejs/Release, 2026-12-31.
const NODE_LINES: [(&str, &str, &str); 5] = [
    ("26", "2027-10-20", "2029-04-30"),
    ("24", "2026-10-20", "2028-04-30"),
    ("22", "2025-10-21", "2027-04-30"),
    ("20", "2024-10-22", "2026-04-30"),
    ("18", "2023-10-18", "2025-04-30"),
];
/// Python: endoflife.date, 2026-12-31, and the version of each line in the uv release that the
/// script pins.
const PYTHON_LINES: [(&str, &str, &str, &str); 7] = [
    ("3.15", "2028-10-09", "2031-10-31", "3.15.3"),
    ("3.14", "2027-10-01", "2030-10-31", "3.14.11"),
    ("3.13", "2026-10-01", "2029-10-31", "3.13.18"),
    ("3.12", "2025-04-02", "2028-10-31", "3.12.16"),
    ("3.11", "2024-04-01", "2027-10-31", "3.11.18"),
    ("3.10", "2023-04-05", "2026-10-01", "3.10.22"),
    ("3.9", "2022-05-17", "2025-10-31", "3.9.25"),
];

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/language-runtimes", call::get(view))
        .route(
            "/host/language-runtimes/{language}/{line}",
            call::post(install).merge(call::delete(remove)),
        )
}

/// The languages this module serves, with their name.
const LANGUAGES: [(RuntimeKind, &str); 2] = [
    (RuntimeKind::Node, "Node.js"),
    (RuntimeKind::Python, "Python"),
];

/// Every line of a language, newest first; none for a language without versions here.
fn lines(kind: RuntimeKind) -> Vec<(&'static str, &'static str, &'static str)> {
    match kind {
        RuntimeKind::Node => NODE_LINES.to_vec(),
        RuntimeKind::Python => PYTHON_LINES.map(|(l, a, s, _)| (l, a, s)).to_vec(),
        _ => Vec::new(),
    }
}

pub(crate) fn is_line(kind: RuntimeKind, line: &str) -> bool {
    lines(kind).iter().any(|(l, ..)| *l == line)
}

fn lifecycle(kind: RuntimeKind, line: &str) -> Option<Value> {
    let (_, active, security) = lines(kind).into_iter().find(|(l, ..)| *l == line)?;
    Some(upstream_support(active, security, &now_iso_utc()[..10]))
}

/// The folder of a line's programs.
pub(crate) fn bin_dir(kind: RuntimeKind, line: &str) -> String {
    format!("{ROOT}/{}/{line}/bin", kind.as_str())
}

/// The `PATH` of a program that runs with the chosen folders before the server's own.
pub(crate) fn path_with(folders: &[String]) -> String {
    let mut path = folders.join(":");
    for folder in ["/usr/local/bin", "/usr/bin", "/bin"] {
        if !path.is_empty() {
            path.push(':');
        }
        path.push_str(folder);
    }
    path
}

fn installed_in(root: &Path, kind: RuntimeKind, line: &str) -> Option<String> {
    let link = root.join(kind.as_str()).join(line);
    let target = std::fs::read_link(&link).ok()?;
    let name = target.to_str()?;
    let version = name
        .strip_prefix("cpython-")
        .and_then(|n| n.split_once("-linux").map(|(v, _)| v))
        .unwrap_or(name);
    link.join("bin").is_dir().then(|| version.to_owned())
}

/// The version a line has here, when it is installed.
pub(crate) fn installed(kind: RuntimeKind, line: &str) -> Option<String> {
    installed_in(Path::new(ROOT), kind, line)
}

/// The interpreter of a Python line: the one installed here, else the server's package.
pub(crate) fn python_binary(line: &str) -> String {
    if installed(RuntimeKind::Python, line).is_some() {
        format!("{}/python{line}", bin_dir(RuntimeKind::Python, line))
    } else {
        format!("/usr/bin/python{line}")
    }
}

fn all_installed() -> impl Iterator<Item = (RuntimeKind, &'static str, String)> {
    LANGUAGES
        .into_iter()
        .flat_map(|(kind, _)| lines(kind).into_iter().map(move |(line, ..)| (kind, line)))
        .filter_map(|(kind, line)| Some((kind, line, installed(kind, line)?)))
}

pub(crate) fn installed_lines() -> BTreeSet<(RuntimeKind, String)> {
    all_installed()
        .map(|(kind, line, _)| (kind, line.to_owned()))
        .collect()
}

/// Every installed line as the accounts may choose it.
pub(crate) fn choices() -> Vec<Value> {
    all_installed()
        .map(|(kind, line, version)| {
            json!({ "language": kind, "line": line, "version": version, "lifecycle": lifecycle(kind, line) })
        })
        .collect()
}

/// The newest version of each Node.js line in the project's own list, newest first there.
fn newest_of(index: &str) -> Option<BTreeMap<String, String>> {
    let releases: Vec<Value> = serde_json::from_str(index).ok()?;
    let versions: Vec<&str> = releases
        .iter()
        .filter_map(|r| r["version"].as_str()?.strip_prefix('v'))
        .collect();
    let newest: BTreeMap<String, String> = NODE_LINES
        .iter()
        .filter_map(|(line, ..)| {
            let prefix = format!("{line}.");
            let found = versions
                .iter()
                .find(|v| v.starts_with(&prefix) && is_version(v))?;
            Some(((*line).to_owned(), (*found).to_owned()))
        })
        .collect();
    (!newest.is_empty()).then_some(newest)
}

fn is_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

type Newest = Option<BTreeMap<String, String>>;
static NEWEST: tokio::sync::Mutex<Option<(Instant, Newest)>> = tokio::sync::Mutex::const_new(None);

/// The list is read again after six hours, and five minutes after it could not be read.
async fn newest_node() -> Newest {
    let mut kept = NEWEST.lock().await;
    if let Some((read, newest)) = kept.as_ref() {
        let minutes = if newest.is_some() { 360 } else { 5 };
        if read.elapsed() < Duration::from_secs(minutes * 60) {
            return newest.clone();
        }
    }
    let ask = argv([
        "/usr/bin/curl",
        "-q",
        "--fail",
        "--silent",
        "--proto",
        "=https",
        "--max-time",
        "10",
        "--",
        NODE_INDEX,
    ]);
    let host = crate::executor::LinuxHostExecutor::with_limits(12_000, NODE_INDEX_MAX);
    let newest = match host.run_command(&ask).await {
        Ok(done) if done.ok => newest_of(&done.stdout),
        _ => None,
    };
    *kept = Some((Instant::now(), newest.clone()));
    newest
}

fn newest(kind: RuntimeKind, line: &str, node: &Newest) -> Option<String> {
    match kind {
        RuntimeKind::Node => node.as_ref()?.get(line).cloned(),
        _ => PYTHON_LINES
            .iter()
            .find(|(l, ..)| *l == line)
            .map(|(.., version)| (*version).to_owned()),
    }
}

/// One application, worker or Python environment that runs on a line.
struct Use {
    account: String,
    name: String,
    /// What starts again to take a new version; an environment has no program of its own.
    unit: Option<String>,
}

fn uses_in(user: &str, reg: &RuntimeRegistry, kind: RuntimeKind, line: &str) -> Vec<Use> {
    let on = |chosen: &Option<String>| chosen.as_deref() == Some(line);
    let used = |name: &str, unit: Option<String>| Use {
        account: user.to_owned(),
        name: name.to_owned(),
        unit,
    };
    let environments: Vec<&str> = reg
        .python_envs
        .iter()
        .filter(|e| kind == RuntimeKind::Python && e.version == line)
        .map(|e| e.name.as_str())
        .collect();
    let apps = reg.apps.iter().filter(|a| {
        a.runtime == kind && on(&a.version)
            || a.python_env
                .as_deref()
                .is_some_and(|e| environments.contains(&e))
    });
    let workers = reg.workers.iter().filter(|w| match kind {
        RuntimeKind::Node => on(&w.node_version),
        _ => on(&w.python_version),
    });
    apps.map(|a| used(&a.name, a.enabled.then(|| app_unit(user, &a.name))))
        .chain(workers.map(|w| used(&w.name, w.enabled.then(|| worker_unit(user, &w.name)))))
        .chain(environments.iter().map(|e| used(e, None)))
        .collect()
}

fn uses(state: &AgentAppState, kind: RuntimeKind, line: &str) -> Result<Vec<Use>> {
    let mut found = Vec::new();
    for acc in &state.store.read_snapshot()?.accounts {
        let user = &acc.account.username;
        let reg = read_registry(state.store.root_dir(), user)?;
        found.extend(uses_in(user, &reg, kind, line));
    }
    Ok(found)
}

async fn view(op: HostCall) -> Result<Value> {
    let node = newest_node().await;
    let jobs = op
        .state
        .db
        .list_durable_jobs(Some(JOB_KIND), None, 100)
        .await?;
    let mut rows = Vec::new();
    for (kind, name) in LANGUAGES {
        for (line, ..) in lines(kind) {
            let job = jobs
                .iter()
                .find(|j| j.detail["language"] == json!(kind) && j.detail["line"] == line);
            rows.push(json!({
                "language": kind,
                "line": line,
                "name": format!("{name} {line}"),
                "lifecycle": lifecycle(kind, line),
                "installed": installed(kind, line),
                "newest": newest(kind, line, &node),
                "path": bin_dir(kind, line),
                "usedBy": uses(&op.state, kind, line)?
                    .iter()
                    .map(|u| json!({ "account": u.account, "name": u.name }))
                    .collect::<Vec<_>>(),
                "job": job.map(|j| json!({ "id": j.id, "status": j.status, "error": j.error })),
            }));
        }
    }
    Ok(json!({ "versions": rows, "nodeListRead": node.is_some() }))
}

/// The language and the line a request names.
fn target(op: &HostCall) -> Result<(RuntimeKind, &'static str, String)> {
    let line = op.param("line");
    LANGUAGES
        .into_iter()
        .find(|(kind, _)| kind.as_str() == op.param("language") && is_line(*kind, line))
        .map(|(kind, name)| (kind, name, line.to_owned()))
        .ok_or_else(|| {
            invalid(
                "version_unknown",
                "xPanel does not know this Node.js or Python version",
            )
        })
}

fn script(words: &[&str]) -> Vec<String> {
    ["/usr/bin/bash", SCRIPT]
        .iter()
        .chain(words)
        .map(|w| (*w).to_owned())
        .collect()
}

fn install_plan(
    kind: RuntimeKind,
    name: &str,
    line: &str,
    version: &str,
    units: &[String],
) -> JobPlan {
    let words = json!({ "name": name, "version": version });
    let mut steps = vec![JobStep::new(
        "install",
        StoredMessage::new(
            "Download, verify and install {name} {version}",
            words.clone(),
        ),
        script(&[kind.as_str(), line, version]),
        900,
    )];
    if !units.is_empty() {
        let mut restart = argv(["/usr/bin/systemctl", "try-restart", "--"]);
        restart.extend(units.iter().cloned());
        steps.push(JobStep::new(
            "restart",
            StoredMessage::new(
                "Restart the applications that run on {name} {line}",
                json!({ "name": name, "line": line }),
            ),
            restart,
            600,
        ));
    }
    steps.push(JobStep::new(
        "clean",
        StoredMessage::new(
            "Remove the version of {name} {line} that is no longer used",
            json!({ "name": name, "line": line }),
        ),
        script(&["clean", kind.as_str(), line]),
        120,
    ));
    JobPlan {
        kind: format!("{JOB_KIND}install"),
        summary: StoredMessage::new("Install {name} {version}", words),
        account_id: None,
        detail: json!({ "language": kind, "line": line, "version": version }),
        steps,
        on_failure: vec![],
        verify: None,
    }
}

/// Installs a line, or brings it to its newest version.
async fn install(op: HostCall) -> Result<Value> {
    let (kind, name, line) = target(&op)?;
    let version = newest(kind, &line, &newest_node().await).ok_or_else(|| {
        refused(
            ErrorCode::ServiceUnavailable,
            "version_list_unread",
            "the list of Node.js versions could not be read from nodejs.org; try again in a few minutes",
        )
    })?;
    if installed(kind, &line).as_ref() == Some(&version) {
        return Err(refused(
            ErrorCode::Conflict,
            "version_current",
            "this version is already the newest one of its line",
        ));
    }
    let units: Vec<String> = uses(&op.state, kind, &line)?
        .into_iter()
        .filter_map(|u| u.unit)
        .collect();
    let plan = install_plan(kind, name, &line, &version, &units);
    let job = op.state.jobs.submit(plan, &op.caller.actor).await?;
    Ok(json!({ "job": job }))
}

async fn remove(op: HostCall) -> Result<Value> {
    let (kind, _, line) = target(&op)?;
    // No application can choose the line between the look and the removal.
    let _guard = WRITES.lock().await;
    let used = uses(&op.state, kind, &line)?;
    if !used.is_empty() {
        let names: Vec<String> = used
            .iter()
            .map(|u| format!("{}/{}", u.account, u.name))
            .collect();
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "applications still run on this version; give them another one first",
            &[
                ("reason", json!("version_in_use")),
                ("usedBy", json!(names)),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    let failed = "this version could not be removed";
    run(&op.state, script(&["remove", kind.as_str(), &line]), failed).await?;
    Ok(json!({ "removed": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_out_of_support_is_named_so_and_still_offered() {
        let state = |kind, line: &str, today: &str| {
            let (_, active, security) = lines(kind).into_iter().find(|l| l.0 == line).unwrap();
            upstream_support(active, security, today)["state"].clone()
        };
        assert_eq!(state(RuntimeKind::Node, "20", "2026-12-31"), "end-of-life");
        assert_eq!(
            state(RuntimeKind::Node, "24", "2026-12-31"),
            "security-only"
        );
        assert_eq!(state(RuntimeKind::Node, "26", "2026-12-31"), "active");
        assert_eq!(
            state(RuntimeKind::Python, "3.10", "2026-12-31"),
            "end-of-life"
        );
        assert_eq!(state(RuntimeKind::Python, "3.15", "2026-12-31"), "active");
        assert!(!is_line(RuntimeKind::Node, "25") && !is_line(RuntimeKind::Ruby, "3.4"));
    }

    #[test]
    fn the_newest_version_of_a_line_comes_from_the_list_of_the_project() {
        let index = r#"[{"version":"v27.0.0-alpha.0.6.0"},{"version":"v26.15.1"},{"version":"v24.24.0"},
            {"version":"v24.23.0"},{"version":"v2.40.0"},{"version":"v22.24.0; rm"}]"#;
        let newest = newest_of(index).unwrap();
        assert_eq!(newest["26"], "26.15.1");
        assert_eq!(newest["24"], "24.24.0");
        assert!(!newest.contains_key("22"), "{newest:?}");
        assert_eq!(newest_of("[]"), None);
        assert_eq!(newest_of("<html>"), None);
        for (line, .., version) in PYTHON_LINES {
            assert!(is_version(version) && version.starts_with(&format!("{line}.")));
        }
    }

    #[test]
    fn the_link_of_a_line_tells_its_version() {
        let dir = crate::test_dir::TestDir::new("xpanel-runtimes");
        let link = |language: &str, line: &str, folder: &str, made: bool| {
            let tree = dir.join(language);
            std::fs::create_dir_all(&tree).unwrap();
            if made {
                std::fs::create_dir_all(tree.join(folder).join("bin")).unwrap();
            }
            std::os::unix::fs::symlink(folder, tree.join(line)).unwrap();
        };
        link("node", "24", "24.24.0", true);
        link("node", "22", "22.24.0", false);
        link("python", "3.13", "cpython-3.13.18-linux-x86_64-gnu", true);
        let of = |kind, line| installed_in(&dir, kind, line);
        assert_eq!(of(RuntimeKind::Node, "24").as_deref(), Some("24.24.0"));
        assert_eq!(of(RuntimeKind::Node, "22"), None, "the folder is gone");
        assert_eq!(of(RuntimeKind::Node, "26"), None);
        assert_eq!(of(RuntimeKind::Python, "3.13").as_deref(), Some("3.13.18"));
    }

    #[test]
    fn an_update_restarts_what_runs_on_the_line_and_a_removal_sees_every_use() {
        let reg: RuntimeRegistry = serde_json::from_value(json!({
            "apps": [
                { "name": "shop", "runtime": "node", "root": "apps/shop", "startup": "server.js", "domainId": null,
                  "path": "/", "env": {}, "enabled": true, "updatedAt": "", "version": "24" },
                { "name": "old", "runtime": "node", "root": "apps/old", "startup": "server.js", "domainId": null,
                  "path": "/old", "env": {}, "enabled": true, "updatedAt": "" },
                { "name": "api", "runtime": "python", "root": "apps/api", "startup": "wsgi.py", "domainId": null,
                  "path": "/api", "env": {}, "enabled": true, "updatedAt": "", "pythonEnv": "main" }
            ],
            "workers": [{ "name": "queue", "root": "apps/shop", "command": "node queue.js", "nodeVersion": "24",
                "restart": "always", "env": {}, "enabled": false, "updatedAt": "" }],
            "pythonEnvs": [{ "name": "main", "version": "3.13", "updatedAt": "" }]
        }))
        .unwrap();
        let of = |kind, line| -> Vec<(String, Option<String>)> {
            uses_in("alice", &reg, kind, line)
                .into_iter()
                .map(|u| (u.name, u.unit))
                .collect()
        };
        assert_eq!(
            of(RuntimeKind::Node, "24"),
            [
                (
                    "shop".to_owned(),
                    Some("xpanel-app-alice-shop.service".to_owned())
                ),
                ("queue".to_owned(), None)
            ]
        );
        assert_eq!(
            of(RuntimeKind::Python, "3.13"),
            [
                (
                    "api".to_owned(),
                    Some("xpanel-app-alice-api.service".to_owned())
                ),
                ("main".to_owned(), None)
            ]
        );
        assert!(of(RuntimeKind::Node, "22").is_empty());
        let plan = install_plan(
            RuntimeKind::Node,
            "Node.js",
            "24",
            "24.24.0",
            &["xpanel-app-alice-shop.service".to_owned()],
        );
        let steps: Vec<&str> = plan.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(steps, ["install", "restart", "clean"]);
        assert_eq!(
            plan.steps[0].argv[1..],
            [SCRIPT, "node", "24", "24.24.0"].map(str::to_owned)
        );
        assert_eq!(plan.steps[1].argv[1], "try-restart");
        assert_eq!(
            install_plan(RuntimeKind::Python, "Python", "3.13", "3.13.18", &[])
                .steps
                .len(),
            2
        );
    }

    #[test]
    fn the_chosen_programs_come_first() {
        assert_eq!(
            path_with(&[bin_dir(RuntimeKind::Node, "24")]),
            "/opt/xpanel-runtimes/node/24/bin:/usr/local/bin:/usr/bin:/bin"
        );
        assert_eq!(path_with(&[]), "/usr/local/bin:/usr/bin:/bin");
    }
}
