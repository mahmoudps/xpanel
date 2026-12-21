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
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{family_name, upgrade_argv, valid_package_name};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const APT_GET: &str = "/usr/bin/apt-get";
const DNF: &str = "/usr/bin/dnf";
/// Debian and Ubuntu create it when an installed update needs a restart.
const REBOOT_REQUIRED: &str = "/run/reboot-required";
/// dnf-utils; exit 1 names what a restart would renew.
const NEEDS_RESTARTING: &str = "/usr/bin/needs-restarting";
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
        "rpm" => arg.starts_with("-q"),
        "dnf" => matches!(arg, "repoquery" | "updateinfo"),
        _ => false,
    });
    WRITERS.contains(&comm) && !query && !cmdline.contains("unattended-upgrade-shutdown")
}

/// Whether an installed update waits for a restart; `None` when the host cannot tell.
pub async fn reboot_required(executor: &LinuxHostExecutor, family: OsFamily) -> Option<bool> {
    match family {
        OsFamily::Debian => std::fs::exists(REBOOT_REQUIRED).ok(),
        OsFamily::Rhel if !Path::new(NEEDS_RESTARTING).exists() => None,
        OsFamily::Rhel => {
            let argv = [NEEDS_RESTARTING, "-r"].map(str::to_owned);
            let r = executor.run_command(&argv).await.ok()?;
            // A crash also exits 1, with nothing on stdout.
            (r.ok || (r.code == 1 && !r.stdout.trim().is_empty())).then_some(!r.ok)
        }
    }
}

/// One upgradable package of an `apt-get -s upgrade` simulation.
fn parse_simulation(stdout: &str, exclude_kernel: bool) -> Vec<Value> {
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
            (!(exclude_kernel && kernel)).then(|| {
                json!({
                    "name": name,
                    "current": current,
                    "candidate": candidate,
                    "origin": if security { "security" } else { "archive" },
                    "security": security,
                    "kernel": kernel,
                    "held": false,
                    "newInstall": current.is_none(),
                })
            })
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
fn parse_dnf(
    upgrades: &str,
    installed: &str,
    advisories: &str,
    exclude_kernel: bool,
) -> Vec<Value> {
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
        .filter_map(|(name, candidate)| {
            let kernel = name == "kernel" || name.starts_with("kernel-");
            let security = security.contains(name.as_str());
            (!(exclude_kernel && kernel)).then(|| {
                json!({
                    "current": installed.get(&name),
                    "newInstall": !installed.contains_key(&name),
                    "name": name,
                    "candidate": candidate,
                    "origin": if security { "security" } else { "archive" },
                    "security": security,
                    "kernel": kernel,
                    "held": false,
                })
            })
        })
        .collect()
}

async fn read_dnf(executor: &LinuxHostExecutor, exclude_kernel: bool) -> Option<Vec<Value>> {
    let mut read = Vec::new();
    for argv in [
        dnf_versions_argv("--upgrades"),
        dnf_versions_argv("--installed"),
        dnf_argv(&["updateinfo", "list", "--security", "--updates"]),
    ] {
        let r = executor.run_command(&argv).await.ok().filter(|r| r.ok)?;
        read.push(r.stdout);
    }
    Some(parse_dnf(&read[0], &read[1], &read[2], exclude_kernel))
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
        ],
    }
}

/// The modification times of [`package_paths`]: equal while no package, list or source changed.
fn package_state(paths: &[&str]) -> String {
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
static LISTED: Mutex<Option<(String, Vec<Value>)>> = Mutex::new(None);

async fn list_updates(
    executor: &LinuxHostExecutor,
    family: OsFamily,
    exclude_kernel: bool,
) -> Option<Vec<Value>> {
    let key = format!("{exclude_kernel}:{}", package_state(package_paths(family)));
    if let Some((k, packages)) = LISTED.lock().ok()?.as_ref()
        && *k == key
    {
        return Some(packages.clone());
    }
    let packages = match family {
        OsFamily::Debian => read_apt(executor, exclude_kernel).await,
        OsFamily::Rhel => read_dnf(executor, exclude_kernel).await,
    }?;
    if let Ok(mut listed) = LISTED.lock() {
        *listed = Some((key, packages.clone()));
    }
    Some(packages)
}

async fn read_apt(executor: &LinuxHostExecutor, exclude_kernel: bool) -> Option<Vec<Value>> {
    let argv = [APT_GET, "-s", "-o", "Debug::NoLocking=true", "upgrade"].map(str::to_owned);
    let r = executor.run_command(&argv).await.ok().filter(|r| r.ok)?;
    Some(parse_simulation(&r.stdout, exclude_kernel))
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

fn safe(safety: &Value) -> bool {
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

/// The update plan: upgradable packages, their revision and the reboot flag.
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
    let Some(packages) = list_updates(executor, family, exclude_kernel).await else {
        return json!({
            "state": "unavailable", "source": null, "observedAt": observed_at, "revision": null,
            "packages": [], "holds": null, "excludeKernel": exclude_kernel,
            "rebootRequired": reboot_required,
            "counts": { "total": 0, "security": 0, "kernel": 0, "held": 0 },
            "reason": "the package manager could not list the updates; refresh the package lists",
        });
    };
    let count = |key: &str| packages.iter().filter(|p| p[key] == true).count();
    let source = match family {
        OsFamily::Debian => "apt",
        OsFamily::Rhel => "dnf",
    };
    let revision = sha256_hex(format!("updates-plan:{}", json!(packages)).as_bytes());
    json!({
        "state": "read", "source": source, "observedAt": observed_at, "revision": revision,
        "excludeKernel": exclude_kernel, "rebootRequired": reboot_required, "holds": [],
        "counts": { "total": packages.len(), "security": count("security"), "kernel": count("kernel"), "held": 0 },
        "packages": packages,
    })
}

/// `GET /host/updates/plan[?excludeKernel=true]`.
pub async fn plan_view(state: &AgentAppState, exclude_kernel: bool) -> Value {
    let plan = read_plan(&state.executor, state.os.family, exclude_kernel).await;
    let safety = observe_safety(&state.executor, state.os.family).await;
    let jobs = safe(&safety);
    let apply = jobs && plan["state"] == "read" && plan["counts"]["total"] != 0;
    json!({ "plan": plan, "safety": safety, "actions": { "refresh": jobs, "apply": apply } })
}

/// The package list refresh of each family.
pub fn refresh_argv(family: OsFamily) -> Vec<String> {
    match family {
        OsFamily::Debian => vec![APT_GET.into(), "update".into(), "-q".into()],
        OsFamily::Rhel => vec![DNF.into(), "-q".into(), "makecache".into()],
    }
}

/// The names an apply upgrades: every planned package, the security ones, or a reviewed
/// selection of planned packages.
pub fn apply_names(
    family: OsFamily,
    plan: &Value,
    mode: &str,
    selected: Option<&Value>,
) -> Result<Vec<String>> {
    let rows = plan["packages"].as_array().cloned().unwrap_or_default();
    let planned = |row: &Value| row["name"].as_str().map(str::to_owned);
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
Conf tzdata (2024b-1 Debian:12.7/stable-security [all])\n";

    #[test]
    fn the_simulation_lists_versions_security_and_kernel_packages() {
        let rows = parse_simulation(SIM, false);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["current"], "2024a-1");
        assert_eq!(rows[0]["candidate"], "2024b-1");
        assert_eq!(rows[0]["security"], true);
        assert_eq!(rows[1]["kernel"], true);
        let names: Vec<_> = parse_simulation(SIM, true)
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["tzdata", "curl"]);
    }

    #[test]
    fn dnf_rows_carry_both_versions_security_and_kernel_packages() {
        let upgrades = "glibc 2.34-300.el9\nglibc 2.34-300.el9\nkernel-core 5.14.0-741.el9\nNetworkManager 1:1.54.4-3.el9\n";
        let installed = "NetworkManager 1:1.54.3-5.el9_8\nglibc 2.34-200.el9\n";
        let advisories = "RLSA-2026:1 Important/Sec. glibc-2.34-250.el9.x86_64\nRLSA-2026:2 Moderate/Sec. kernel-core-5.14.0-741.el9.x86_64\n";
        let rows = parse_dnf(upgrades, installed, advisories, false);
        let of = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap();
        assert_eq!(rows.len(), 3, "one row for both architectures of a package");
        assert_eq!(of("NetworkManager")["current"], "1:1.54.3-5.el9_8");
        assert_eq!(of("NetworkManager")["candidate"], "1:1.54.4-3.el9");
        assert_eq!(of("NetworkManager")["security"], false);
        assert_eq!(of("glibc")["security"], true);
        assert_eq!(of("kernel-core")["kernel"], true);
        assert_eq!(of("kernel-core")["newInstall"], true);
        assert_eq!(parse_dnf(upgrades, installed, advisories, true).len(), 2);
        for argv in [dnf_versions_argv("--upgrades"), dnf_argv(&["updateinfo"])] {
            LinuxHostExecutor::validate_argv(&argv).unwrap();
        }
    }

    #[test]
    fn apply_upgrades_only_planned_names_with_a_fixed_argv() {
        let plan = json!({ "packages": parse_simulation(SIM, false) });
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
        assert!(is_writer("rpm", "rpm\0-Uvh\0a.rpm\0"));
    }
}
