//! Operating system updates (`/host/updates/*`): the plan the package manager simulates, the
//! package writers and database state that gate a change, and the reviewed refresh and apply
//! jobs, which run through the host job runner with fixed argv.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{family_name, upgrade_argv, valid_package_name};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const APT_GET: &str = "/usr/bin/apt-get";
const APT_MARK: &str = "/usr/bin/apt-mark";
const DNF: &str = "/usr/bin/dnf";
/// Debian and Ubuntu create it when an installed update needs a restart.
const REBOOT_REQUIRED: &str = "/run/reboot-required";
/// A plugin of dnf-plugins-core, which every Enterprise Linux server of xPanel has.
const NEEDS_RESTARTING: [&str; 4] = [DNF, "-q", "needs-restarting", "-r"];
/// Process names of programs that write the package database.
const WRITERS: &[&str] = &[
    "apt",
    "apt-get",
    "aptitude",
    "dpkg",
    "unattended-upgr",
    "dnf",
    "yum",
    "rpm",
];

/// A package writer is running when its process name is one of `WRITERS`, except queries and the
/// unattended-upgrades shutdown helper (same truncated name), which waits idle for weeks.
fn is_writer(comm: &str, cmdline: &str) -> bool {
    let query = cmdline.split('\0').skip(1).any(|arg| match comm {
        "rpm" => arg.starts_with("-q") || arg == "-Va",
        "dpkg" => arg == "--verify",
        // The list of updates another reader waits for: a simulation, which changes nothing.
        "apt-get" => arg == "-s",
        "dnf" => matches!(
            arg,
            "repoquery" | "updateinfo" | "versionlock" | "needs-restarting"
        ),
        _ => false,
    });
    WRITERS.contains(&comm) && !query && !cmdline.contains("unattended-upgrade-shutdown")
}

/// Whether an installed update waits for a restart; `None` when the host cannot tell.
pub async fn reboot_required(executor: &LinuxHostExecutor, family: OsFamily) -> Option<bool> {
    match family {
        OsFamily::Debian => std::fs::exists(REBOOT_REQUIRED).ok(),
        OsFamily::Rhel => {
            let argv = NEEDS_RESTARTING.map(str::to_owned);
            restart_answer(&executor.run_command(&argv).await.ok()?)
        }
    }
}

/// Exit 1 names what a restart would renew. A crash also exits 1, with nothing on stdout.
fn restart_answer(r: &CommandResult) -> Option<bool> {
    (r.ok || (r.code == 1 && !r.stdout.trim().is_empty())).then_some(!r.ok)
}

/// One upgradable package of an `apt-get -s` simulation.
fn parse_simulation(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix("Inst "))
        .filter_map(|rest| {
            let mut words = rest.split_whitespace();
            let name = words.next()?.to_owned();
            let current = words
                .next()
                .and_then(|w| w.strip_prefix('[')?.strip_suffix(']'))
                .map(str::to_owned);
            let candidate = rest
                .split_once('(')
                .and_then(|(_, v)| v.split_whitespace().next())
                .map(str::to_owned);
            let kernel = name.starts_with("linux-image") || name.starts_with("linux-headers");
            let security = rest.contains("-security");
            Some(json!({
                "name": name,
                "current": current,
                "candidate": candidate,
                "origin": if security { "security" } else { "archive" },
                "security": security,
                "kernel": kernel,
                "newInstall": current.is_none(),
            }))
        })
        .collect()
}

fn dnf_argv(args: &[&str]) -> Vec<String> {
    // The saved lists only: the refresh action is what reads the repositories.
    [DNF, "-q", "-C"]
        .iter()
        .chain(args)
        .map(|a| (*a).to_owned())
        .collect()
}

/// The newest `name evr` of every package with an update, or of every installed package.
fn dnf_versions_argv(which: &str) -> Vec<String> {
    let format = "%{name} %{evr}";
    dnf_argv(&["repoquery", which, "--latest-limit=1", "--qf", format])
}

/// One row per package name from the newest versions dnf offers, the installed versions and the
/// security advisories (`<id> <severity> <name>-<version>-<release>.<arch>`).
fn parse_dnf(upgrades: &str, installed: &str, advisories: &str) -> Vec<Value> {
    let versions = |text: &str| -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|l| l.trim().split_once(' '))
            .map(|(name, evr)| (name.to_owned(), evr.to_owned()))
            .collect()
    };
    let security: BTreeSet<&str> = advisories
        .lines()
        .filter_map(|l| l.split_whitespace().nth(2)?.rsplitn(3, '-').nth(2))
        .collect();
    let installed = versions(installed);
    versions(upgrades)
        .into_iter()
        .map(|(name, candidate)| {
            let kernel = name == "kernel" || name.starts_with("kernel-");
            let security = security.contains(name.as_str());
            json!({
                "current": installed.get(&name),
                "newInstall": !installed.contains_key(&name),
                "name": name,
                "candidate": candidate,
                "origin": if security { "security" } else { "archive" },
                "security": security,
                "kernel": kernel,
            })
        })
        .collect()
}

/// The updates dnf offers. A locked package is left out of every answer of dnf while its plugin
/// runs, so with locks the plugin is off for these reads.
async fn read_dnf(executor: &LinuxHostExecutor, locks: bool) -> Option<Vec<Value>> {
    let mut read = Vec::new();
    for mut argv in [
        dnf_versions_argv("--upgrades"),
        dnf_versions_argv("--installed"),
        dnf_argv(&["updateinfo", "list", "--security", "--updates"]),
    ] {
        if locks {
            argv.insert(1, "--disableplugin=versionlock".to_owned());
        }
        let r = executor.run_command(&argv).await.ok().filter(|r| r.ok)?;
        read.push(r.stdout);
    }
    Some(parse_dnf(&read[0], &read[1], &read[2]))
}

/// The package a versionlock entry names: `<name>-<epoch>:<version>-<release>.<arch>` as
/// `versionlock add` writes it, or a pattern typed by hand, which stays as it is.
fn locked_name(entry: &str) -> &str {
    let mut parts = entry.rsplitn(3, '-').skip(1);
    match (parts.next(), parts.next()) {
        (Some(version), Some(name)) if version.starts_with(|c: char| c.is_ascii_digit()) => name,
        _ => entry,
    }
}

/// The holds the package manager answered; `None` when it did not answer.
fn parse_holds(family: OsFamily, answer: &CommandResult) -> Option<Vec<String>> {
    // Without the versionlock plugin dnf has no such command, and nothing can be locked.
    if family == OsFamily::Rhel && answer.stderr.contains("No such command: versionlock") {
        return Some(Vec::new());
    }
    answer.ok.then(|| {
        answer
            .stdout
            .lines()
            .map(str::trim)
            // `!` bars one version from being installed; it holds no package.
            .filter(|l| !l.is_empty() && !l.starts_with(['!', '#']))
            .map(|l| match family {
                OsFamily::Debian => l,
                OsFamily::Rhel => locked_name(l),
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect()
    })
}

/// The packages the administrator holds at their version: `apt-mark hold` on Debian and Ubuntu,
/// the versionlock list on Enterprise Linux. `None` when they could not be read.
async fn read_holds(executor: &LinuxHostExecutor, family: OsFamily) -> Option<Vec<String>> {
    let argv = match family {
        OsFamily::Debian => [APT_MARK, "showhold"].map(str::to_owned).to_vec(),
        OsFamily::Rhel => dnf_argv(&["versionlock", "list"]),
    };
    parse_holds(family, &executor.run_command(&argv).await.ok()?)
}

/// Whether one of `holds` names `name`: itself, or a pattern that ends in `*`.
fn is_held(holds: &[String], name: &str) -> bool {
    holds.iter().any(|hold| {
        hold == name
            || hold
                .strip_suffix('*')
                .is_some_and(|start| format!("{name}-").starts_with(start))
    })
}

/// The updates the package manager knows of, held packages among them, and the holds.
#[derive(Clone)]
pub struct Updates {
    /// Each with `held`: `null` while the holds are not known.
    pub packages: Vec<Value>,
    pub holds: Option<Vec<String>>,
}

impl Updates {
    fn new(mut packages: Vec<Value>, holds: Option<Vec<String>>) -> Self {
        for row in &mut packages {
            let name = row["name"].as_str().unwrap_or_default();
            row["held"] = json!(holds.as_deref().map(|h| is_held(h, name)));
        }
        Self { packages, holds }
    }
}

/// The files whose change can change the update list: the installed packages, the package lists
/// and the sources. A directory counts with every entry directly in it.
fn package_paths(family: OsFamily) -> &'static [&'static str] {
    match family {
        OsFamily::Debian => &[
            "/var/lib/dpkg/status",
            "/var/lib/apt/lists",
            "/etc/apt/sources.list",
            "/etc/apt/sources.list.d",
            "/etc/apt/preferences.d",
        ],
        OsFamily::Rhel => &[
            "/var/lib/rpm",
            "/var/cache/dnf",
            "/etc/yum.repos.d",
            "/etc/dnf",
            // the versionlock list, which is changed in place
            "/etc/dnf/plugins",
        ],
    }
}

/// The modification times of [`package_paths`]: equal while no package, list or source changed.
pub(crate) fn package_state(paths: &[&str]) -> String {
    let stamp = |p: &Path| {
        p.metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos())
    };
    let mut out = String::new();
    for path in paths {
        let path = Path::new(path);
        out.push_str(&format!("{}={};", path.display(), stamp(path)));
        if let Ok(dir) = std::fs::read_dir(path) {
            let mut entries: Vec<_> = dir.flatten().map(|e| e.path()).collect();
            entries.sort();
            for e in entries {
                out.push_str(&format!("{}={};", e.display(), stamp(&e)));
            }
        }
    }
    sha256_hex(out.as_bytes())
}

/// The last update list read, with the package state it was read under. A listing takes seconds
/// (`apt-get -s upgrade`, three `dnf` queries) and the page reads it on every visit and refresh.
static LISTED: Mutex<Option<(String, Updates)>> = Mutex::new(None);

/// The apt command of the update list. Without the option apt keeps back what needs a package the
/// server does not have yet, and every kernel update does.
pub const APT_UPGRADE: &str = "upgrade --with-new-pkgs";

/// What `apt_command` (`APT_UPGRADE`, `dist-upgrade`) or dnf would update now. An answer without the
/// holds is not kept, so the next read asks for them again.
pub async fn list_updates(
    executor: &LinuxHostExecutor,
    family: OsFamily,
    apt_command: &str,
) -> Option<Updates> {
    let key = format!("{apt_command}:{}", package_state(package_paths(family)));
    if let Some((k, updates)) = LISTED.lock().ok()?.as_ref()
        && *k == key
    {
        return Some(updates.clone());
    }
    let holds = read_holds(executor, family).await;
    let held = holds.as_deref().unwrap_or_default();
    let packages = match family {
        OsFamily::Debian => read_apt(executor, apt_command, held).await,
        OsFamily::Rhel => read_dnf(executor, !held.is_empty()).await,
    }?;
    let updates = Updates::new(packages, holds);
    if updates.holds.is_some()
        && let Ok(mut listed) = LISTED.lock()
    {
        *listed = Some((key, updates.clone()));
    }
    Some(updates)
}

/// What apt would upgrade, then the held packages that have an update: apt keeps those back, and
/// only a simulation that names them shows their new version.
async fn read_apt(
    executor: &LinuxHostExecutor,
    command: &str,
    held: &[String],
) -> Option<Vec<Value>> {
    let simulate = |args: Vec<String>| async move {
        let start = [APT_GET, "-s", "-o", "Debug::NoLocking=true"].map(str::to_owned);
        let argv = [start.to_vec(), args].concat();
        let r = executor.run_command(&argv).await.ok().filter(|r| r.ok)?;
        Some(parse_simulation(&r.stdout))
    };
    let words = command.split(' ').map(str::to_owned).collect();
    let mut packages = simulate(words).await?;
    if !held.is_empty() {
        let options = [
            "--allow-change-held-packages",
            "--only-upgrade",
            "install",
            "--",
        ];
        let named = [options.map(str::to_owned).to_vec(), held.to_vec()].concat();
        let kept_back = simulate(named).await?;
        packages.extend(
            kept_back
                .into_iter()
                .filter(|r| r["name"].as_str().is_some_and(|n| is_held(held, n))),
        );
    }
    Some(packages)
}

/// The package writers running now and whether the package database is consistent.
pub async fn observe_safety(executor: &LinuxHostExecutor, family: OsFamily) -> Value {
    let mut writers = Vec::new();
    if let Ok(dir) = std::fs::read_dir("/proc") {
        for entry in dir.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
            let comm = comm.trim();
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            if is_writer(comm, &String::from_utf8_lossy(&cmdline)) {
                writers.push(json!({ "command": comm, "pid": pid }));
            }
        }
    }
    let argv: Vec<String> = match family {
        OsFamily::Debian => vec!["/usr/bin/dpkg".into(), "--audit".into()],
        OsFamily::Rhel => vec!["/usr/bin/rpm".into(), "-q".into(), "rpm".into()],
    };
    // dpkg --audit lists half-installed or unconfigured packages; rpm -q rpm fails on a
    // damaged database
    let database = match (family, executor.run_command(&argv).await) {
        (OsFamily::Debian, Ok(r)) if !r.stdout.trim().is_empty() => "interrupted",
        (OsFamily::Debian, Ok(r)) if r.ok => "clean",
        (OsFamily::Rhel, Ok(r)) if r.ok => "clean",
        (OsFamily::Rhel, Ok(_)) => "damaged",
        _ => "not-read",
    };
    json!({
        "state": if database == "not-read" { "unavailable" } else { "read" },
        "writers": writers,
        "database": database,
    })
}

pub fn safe(safety: &Value) -> bool {
    safety["state"] == "read"
        && safety["database"] == "clean"
        && safety["writers"].as_array().is_some_and(Vec::is_empty)
}

fn refuse_unsafe(safety: &Value) -> xpanel_core::XpanelError {
    let (message, reason) = if safety["writers"].as_array().is_some_and(|w| !w.is_empty()) {
        (
            "another package manager is running; try again after it finishes",
            "competing-package-writer",
        )
    } else if safety["database"] == "interrupted" || safety["database"] == "damaged" {
        (
            "the package database needs repair before updates",
            "package-database-not-clean",
        )
    } else {
        (
            "the package database could not be checked",
            "package-safety-unverified",
        )
    };
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// The update plan: upgradable packages, the held ones, their revision and the reboot flag.
pub async fn read_plan(
    executor: &LinuxHostExecutor,
    family: OsFamily,
    exclude_kernel: bool,
) -> Value {
    let observed_at = now_iso_millis_utc();
    let reboot_required = match reboot_required(executor, family).await {
        Some(required) => json!(required),
        None => json!("not-read"),
    };
    let Some(updates) = list_updates(executor, family, APT_UPGRADE).await else {
        return json!({
            "state": "unavailable", "source": null, "observedAt": observed_at, "revision": null,
            "packages": [], "holds": null, "excludeKernel": exclude_kernel,
            "rebootRequired": reboot_required,
            "counts": { "total": 0, "security": 0, "kernel": 0, "held": null },
            "reason": "the package manager could not list the updates; refresh the package lists",
        });
    };
    let Updates {
        mut packages,
        holds,
    } = updates;
    packages.retain(|p| !(exclude_kernel && p["kernel"] == true));
    let count = |key: &str| packages.iter().filter(|p| p[key] == true).count();
    let source = match family {
        OsFamily::Debian => "apt",
        OsFamily::Rhel => "dnf",
    };
    let revision = sha256_hex(format!("updates-plan:{}", json!(packages)).as_bytes());
    json!({
        "state": "read", "source": source, "observedAt": observed_at, "revision": revision,
        "excludeKernel": exclude_kernel, "rebootRequired": reboot_required,
        "counts": { "total": packages.len(), "security": count("security"), "kernel": count("kernel"), "held": holds.as_ref().map(Vec::len) },
        "holds": holds,
        "packages": packages,
    })
}

/// `GET /host/updates/plan[?excludeKernel=true]`.
pub async fn plan_view(state: &AgentAppState, exclude_kernel: bool) -> Value {
    let plan = read_plan(&state.executor, state.os.family, exclude_kernel).await;
    // After the plan: apt runs dpkg while it lists, which would count as another package job.
    let safety = observe_safety(&state.executor, state.os.family).await;
    let jobs = safe(&safety);
    let apply = jobs && upgradable(&plan).next().is_some();
    json!({ "plan": plan, "safety": safety, "actions": { "refresh": jobs, "apply": apply } })
}

/// The package list refresh of each family.
pub fn refresh_argv(family: OsFamily) -> Vec<String> {
    match family {
        OsFamily::Debian => vec![APT_GET.into(), "update".into(), "-q".into()],
        OsFamily::Rhel => vec![DNF.into(), "-q".into(), "makecache".into()],
    }
}

/// The planned packages an apply may change. The package manager fails a whole run that names a
/// held package, so a hold is lifted on the host first; a package that is not installed comes with
/// the one that needs it.
fn upgradable(plan: &Value) -> impl Iterator<Item = &Value> {
    plan["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["held"] != true && row["newInstall"] != true)
}

/// The names an apply upgrades: every planned package that is not held, the security ones of
/// them, or a reviewed selection of them.
pub fn apply_names(
    family: OsFamily,
    plan: &Value,
    mode: &str,
    selected: Option<&Value>,
) -> Result<Vec<String>> {
    let rows: Vec<&Value> = upgradable(plan).collect();
    let planned = |row: &&Value| row["name"].as_str().map(str::to_owned);
    let names: Vec<String> = match (mode, selected) {
        ("all", None) => rows.iter().filter_map(planned).collect(),
        ("security", None) => rows
            .iter()
            .filter(|r| r["security"] == true)
            .filter_map(planned)
            .collect(),
        ("selected", Some(Value::Array(list))) if !list.is_empty() && list.len() <= 5000 => {
            let mut out = Vec::new();
            for v in list {
                let name = v
                    .as_str()
                    .filter(|n| valid_package_name(family, n))
                    .filter(|n| rows.iter().any(|r| r["name"] == *n))
                    .ok_or_else(|| {
                        xpanel_err(
                            ErrorCode::Validation,
                            "every selected package must be one of the planned updates",
                        )
                    })?;
                if !out.iter().any(|o| o == name) {
                    out.push(name.to_owned());
                }
            }
            out
        }
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "a saved plan revision and a reviewed package selection are required",
            ));
        }
    };
    if names.is_empty() {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the plan has no package to update in this mode",
            &[("stateChanged", json!(false))],
        ));
    }
    Ok(names)
}

fn only_keys(body: &Value, allowed: &[&str]) -> Result<()> {
    if body
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "unsupported system update request",
        ));
    }
    Ok(())
}

async fn submit(state: &AgentAppState, plan: JobPlan, actor: &str) -> Result<Value> {
    let safety = observe_safety(&state.executor, state.os.family).await;
    if !safe(&safety) {
        return Err(refuse_unsafe(&safety));
    }
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status } }))
}

/// `POST /host/updates/refresh`: re-reads the package lists.
pub async fn refresh(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    only_keys(body, &[])?;
    let family = state.os.family;
    let plan = JobPlan {
        kind: "system.updates.refresh".into(),
        summary: StoredMessage::new("Refresh the package lists", json!({})),
        account_id: None,
        detail: json!({ "family": family_name(family) }),
        steps: vec![
            JobStep::new(
                "refresh-lists",
                StoredMessage::new("Refresh the package lists", json!({})),
                refresh_argv(family),
                600,
            )
            .with_env(PACKAGE_ENV),
        ],
        on_failure: vec![],
        verify: None,
    };
    submit(state, plan, actor).await
}

/// `POST /host/updates/apply`: upgrades the reviewed packages of the plan the caller read; the
/// job verifies afterwards that none of them is still upgradable.
pub async fn apply(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    only_keys(
        body,
        &["expectedRevision", "mode", "packages", "excludeKernel"],
    )?;
    let expected = body["expectedRevision"]
        .as_str()
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a saved plan revision is required"))?;
    let exclude_kernel = match &body["excludeKernel"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "excludeKernel must be true or false",
            ));
        }
    };
    let family = state.os.family;
    let plan = read_plan(&state.executor, state.os.family, exclude_kernel).await;
    if plan["state"] != "read" {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the update plan could not be re-read",
            &[
                ("reason", plan["reason"].clone()),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    if plan["revision"] != expected {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the update plan changed; read it again before applying",
            &[("stateChanged", json!(false))],
        ));
    }
    let mode = body["mode"].as_str().unwrap_or_default();
    let names = apply_names(family, &plan, mode, body.get("packages"))?;
    let executor: Arc<LinuxHostExecutor> = state.executor.clone();
    let check = names.clone();
    let job = JobPlan {
        kind: "system.updates.apply".into(),
        summary: StoredMessage::new(
            "{count, plural, one {Update # package} other {Update # packages}}",
            json!({ "count": names.len() }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(family), "mode": mode, "packages": names, "excludeKernel": exclude_kernel }),
        steps: vec![
            JobStep::new(
                "upgrade-packages",
                StoredMessage::new("Upgrade the reviewed packages", json!({})),
                upgrade_argv(family, &names),
                1800,
            )
            .with_env(PACKAGE_ENV),
        ],
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let after = read_plan(&executor, family, exclude_kernel).await;
                let left: Vec<String> = after["packages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["name"].as_str())
                    .filter(|n| check.iter().any(|c| c == n))
                    .map(str::to_owned)
                    .collect();
                if left.is_empty() {
                    Ok(json!({ "updated": check, "rebootRequired": after["rebootRequired"] }))
                } else {
                    Err(format!("still upgradable: {}", left.join(" ")))
                }
            })
        })),
    };
    submit(state, job, actor).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_state_moves_with_a_file_in_a_watched_folder() {
        let lists = std::env::temp_dir().join(format!("xpanel-lists-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&lists).unwrap();
        let file = lists.join("repo_Packages");
        std::fs::write(&file, "a").unwrap();
        let at = |secs| UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let touch = |secs| {
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(at(secs))
                .unwrap();
            std::fs::File::open(&lists)
                .unwrap()
                .set_modified(at(1))
                .unwrap();
        };
        let watched = [lists.to_str().unwrap()];
        touch(100);
        let before = package_state(&watched);
        assert_eq!(package_state(&watched), before);
        touch(200);
        assert_ne!(
            package_state(&watched),
            before,
            "a refreshed list is read again"
        );
        std::fs::remove_dir_all(&lists).unwrap();
    }

    const SIM: &str = "Reading package lists...\n\
Inst tzdata [2024a-1] (2024b-1 Debian:12.7/stable-security [all])\n\
Inst linux-image-amd64 [6.1.0-1] (6.1.0-2 Debian:12.7/stable [amd64])\n\
Inst curl [7.88.1-10] (7.88.1-10+deb12u8 Debian:12.7/stable [amd64])\n\
Inst linux-image-6.1.0-2-amd64 (6.1.0-2 Debian:12.7/stable [amd64])\n\
Conf tzdata (2024b-1 Debian:12.7/stable-security [all])\n";

    #[test]
    fn the_simulation_lists_versions_security_and_kernel_packages() {
        let rows = parse_simulation(SIM);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3]["newInstall"], true);
        assert_eq!(rows[0]["current"], "2024a-1");
        assert_eq!(rows[0]["candidate"], "2024b-1");
        assert_eq!(rows[0]["security"], true);
        assert_eq!(rows[1]["kernel"], true);
    }

    #[test]
    fn dnf_rows_carry_both_versions_security_and_kernel_packages() {
        let upgrades = "glibc 2.34-300.el9\nglibc 2.34-300.el9\nkernel-core 5.14.0-741.el9\nNetworkManager 1:1.54.4-3.el9\n";
        let installed = "NetworkManager 1:1.54.3-5.el9_8\nglibc 2.34-200.el9\n";
        let advisories = "RLSA-2026:1 Important/Sec. glibc-2.34-250.el9.x86_64\nRLSA-2026:2 Moderate/Sec. kernel-core-5.14.0-741.el9.x86_64\n";
        let rows = parse_dnf(upgrades, installed, advisories);
        let of = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap();
        assert_eq!(rows.len(), 3, "one row for both architectures of a package");
        assert_eq!(of("NetworkManager")["current"], "1:1.54.3-5.el9_8");
        assert_eq!(of("NetworkManager")["candidate"], "1:1.54.4-3.el9");
        assert_eq!(of("NetworkManager")["security"], false);
        assert_eq!(of("glibc")["security"], true);
        assert_eq!(of("kernel-core")["kernel"], true);
        assert_eq!(of("kernel-core")["newInstall"], true);
        for argv in [dnf_versions_argv("--upgrades"), dnf_argv(&["updateinfo"])] {
            LinuxHostExecutor::validate_argv(&argv).unwrap();
        }
    }

    #[test]
    fn apply_upgrades_only_planned_names_with_a_fixed_argv() {
        let plan = json!({ "packages": parse_simulation(SIM) });
        let security = apply_names(OsFamily::Debian, &plan, "security", None).unwrap();
        assert_eq!(security, ["tzdata"]);
        assert_eq!(
            upgrade_argv(OsFamily::Debian, &security),
            [
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--only-upgrade",
                "--no-remove",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "--",
                "tzdata"
            ]
        );
        let all = apply_names(OsFamily::Debian, &plan, "all", None).unwrap();
        assert_eq!(all, ["tzdata", "linux-image-amd64", "curl"]);
        let picked = apply_names(OsFamily::Debian, &plan, "selected", Some(&json!(["curl"])));
        assert_eq!(picked.unwrap(), ["curl"]);
        for (mode, sel) in [
            ("selected", Some(json!(["openssl"]))),
            ("selected", Some(json!(["-oDebug=1"]))),
            ("selected", Some(json!([]))),
            ("all", Some(json!(["curl"]))),
            ("everything", None),
        ] {
            let err = apply_names(OsFamily::Debian, &plan, mode, sel.as_ref()).unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{mode} {sel:?}");
        }
        let empty = json!({ "packages": [] });
        let err = apply_names(OsFamily::Debian, &empty, "all", None).unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
    }

    fn answer(ok: bool, stdout: &str, stderr: &str) -> CommandResult {
        CommandResult {
            ok,
            code: i32::from(!ok),
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn holds_are_the_names_the_package_manager_answers_and_unknown_when_it_does_not() {
        let apt = |r: CommandResult| parse_holds(OsFamily::Debian, &r);
        assert_eq!(
            apt(answer(true, "mariadb-server\ncurl\n", "")).unwrap(),
            ["curl", "mariadb-server"]
        );
        assert_eq!(apt(answer(true, "", "")), Some(vec![]));
        assert_eq!(
            apt(answer(false, "", "E: could not open the status file")),
            None
        );

        let dnf = |r: CommandResult| parse_holds(OsFamily::Rhel, &r);
        let list = "# reviewed\nmariadb-server-3:10.5.27-1.el9.*\nkernel*\n!bash-0:5.1.8-9.el9.*\n";
        let locked = dnf(answer(true, list, "")).unwrap();
        assert_eq!(locked, ["kernel*", "mariadb-server"]);
        for (name, held) in [
            ("mariadb-server", true),
            ("mariadb-server-utils", false),
            ("mariadb", false),
            ("kernel-core", true),
            ("bash", false),
        ] {
            assert_eq!(is_held(&locked, name), held, "{name}");
        }
        // No plugin: nothing can be locked. A plugin that fails: nobody knows.
        let missing = "No such command: versionlock. Please use /usr/bin/dnf --help";
        assert_eq!(dnf(answer(false, "", missing)), Some(vec![]));
        assert_eq!(dnf(answer(false, "", "Error: Locklist not set")), None);
    }

    #[test]
    fn a_held_package_is_marked_and_never_upgraded_and_an_unread_hold_is_not_a_no() {
        let marks = |holds: Option<&[&str]>| {
            let holds = holds.map(|h| h.iter().map(|n| (*n).to_owned()).collect());
            Updates::new(parse_simulation(SIM), holds).packages
        };
        let held = |rows: &[Value]| rows.iter().map(|r| r["held"].clone()).collect::<Vec<_>>();
        assert_eq!(held(&marks(Some(&[]))), [false, false, false, false]);
        assert_eq!(held(&marks(None)), vec![Value::Null; 4]);

        let rows = marks(Some(&["tzdata"]));
        assert_eq!(held(&rows), [true, false, false, false]);
        let plan = json!({ "packages": rows });
        let names = |mode, picked: Option<Value>| {
            apply_names(OsFamily::Debian, &plan, mode, picked.as_ref())
        };
        assert_eq!(names("all", None).unwrap(), ["linux-image-amd64", "curl"]);
        assert_eq!(
            names("security", None).unwrap_err().code,
            ErrorCode::PreconditionFailed
        );
        assert_eq!(
            names("selected", Some(json!(["tzdata"]))).unwrap_err().code,
            ErrorCode::Validation
        );
    }

    #[test]
    fn refresh_runs_the_family_package_manager() {
        assert_eq!(
            refresh_argv(OsFamily::Debian),
            ["/usr/bin/apt-get", "update", "-q"]
        );
        assert_eq!(
            refresh_argv(OsFamily::Rhel),
            ["/usr/bin/dnf", "-q", "makecache"]
        );
    }

    #[test]
    fn unsafe_hosts_are_refused_with_their_reason() {
        let busy = json!({ "state": "read", "writers": [{ "command": "dpkg", "pid": 7 }], "database": "clean" });
        assert!(!safe(&busy));
        assert_eq!(
            refuse_unsafe(&busy).detail["reason"],
            "competing-package-writer"
        );
        let broken = json!({ "state": "read", "writers": [], "database": "interrupted" });
        assert_eq!(
            refuse_unsafe(&broken).detail["reason"],
            "package-database-not-clean"
        );
        assert!(safe(
            &json!({ "state": "read", "writers": [], "database": "clean" })
        ));
    }

    #[test]
    fn a_pending_restart_is_asked_of_a_package_the_installer_brings() {
        assert_eq!(
            NEEDS_RESTARTING.join(" "),
            "/usr/bin/dnf -q needs-restarting -r"
        );
        let mut pending = answer(false, "Core libraries have been updated:\n  * kernel\n", "");
        pending.code = 1;
        assert_eq!(restart_answer(&pending), Some(true));
        assert_eq!(
            restart_answer(&answer(true, "Reboot should not be necessary.\n", "")),
            Some(false)
        );
        let mut crash = answer(false, "", "Traceback (most recent call last):\n");
        crash.code = 1;
        assert_eq!(restart_answer(&crash), None);
    }

    #[test]
    fn the_idle_unattended_upgrades_shutdown_helper_is_not_a_writer() {
        let helper = "/usr/bin/python3\0/usr/share/unattended-upgrades/unattended-upgrade-shutdown\0--wait-for-signal\0";
        assert!(!is_writer("unattended-upgr", helper));
        assert!(is_writer(
            "unattended-upgr",
            "/usr/bin/python3\0/usr/bin/unattended-upgrade\0"
        ));
        assert!(is_writer("dpkg", "/usr/bin/dpkg\0--configure\0-a\0"));
        assert!(!is_writer("packagekitd", "/usr/libexec/packagekitd\0"));
        assert!(!is_writer(
            "dnf",
            "/usr/bin/python3\0/usr/bin/dnf\0-q\0-C\0repoquery\0"
        ));
        assert!(is_writer(
            "dnf",
            "/usr/bin/python3\0/usr/bin/dnf\0upgrade\0"
        ));
        assert!(!is_writer("rpm", "rpm\0-qa\0"));
        assert!(!is_writer("rpm", "/usr/bin/rpm\0-Va\0--nodeps\0"));
        assert!(!is_writer("dpkg", "/usr/bin/dpkg\0--verify\0"));
        assert!(!is_writer("apt-get", "/usr/bin/apt-get\0-s\0upgrade\0"));
        assert!(is_writer("apt-get", "/usr/bin/apt-get\0-y\0upgrade\0"));
        let restart = format!("/usr/bin/python3\0{}\0", NEEDS_RESTARTING.join("\0"));
        assert!(!is_writer("dnf", &restart), "{restart}");
        assert!(is_writer("rpm", "rpm\0-Uvh\0a.rpm\0"));
    }
}
