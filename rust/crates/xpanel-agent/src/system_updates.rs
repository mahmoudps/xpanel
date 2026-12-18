//! Operating system updates (`/host/updates/*`): the plan the package manager simulates, the
//! package writers and database state that gate a change, and the reviewed refresh and apply
//! jobs, which run through the host job runner with fixed argv.

use std::path::Path;
use std::sync::Arc;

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

/// A package writer is running when its process name is one of `WRITERS`, except the
/// unattended-upgrades shutdown helper (same truncated name), which waits idle for weeks.
fn is_writer(comm: &str, cmdline: &str) -> bool {
    WRITERS.contains(&comm) && !cmdline.contains("unattended-upgrade-shutdown")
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
pub async fn read_plan(executor: &LinuxHostExecutor, exclude_kernel: bool) -> Value {
    let observed_at = now_iso_millis_utc();
    let reboot_required = Path::new("/var/run/reboot-required").exists();
    let unavailable = |reason: &str| {
        json!({
            "state": "unavailable", "source": null, "observedAt": observed_at, "revision": null,
            "packages": [], "holds": null, "excludeKernel": exclude_kernel,
            "rebootRequired": reboot_required,
            "counts": { "total": 0, "security": 0, "kernel": 0, "held": 0 },
            "reason": reason,
        })
    };
    if !Path::new(APT_GET).exists() {
        return unavailable("apt-get is not installed on this host");
    }
    let argv: Vec<String> = [APT_GET, "-s", "-o", "Debug::NoLocking=true", "upgrade"]
        .map(str::to_owned)
        .to_vec();
    let packages = match executor.run_command(&argv).await {
        Ok(r) if r.ok => parse_simulation(&r.stdout, exclude_kernel),
        _ => return unavailable("the package manager could not simulate the upgrade"),
    };
    let count = |key: &str| packages.iter().filter(|p| p[key] == true).count();
    let revision = sha256_hex(format!("updates-plan:{}", json!(packages)).as_bytes());
    json!({
        "state": "read", "source": "apt", "observedAt": observed_at, "revision": revision,
        "excludeKernel": exclude_kernel, "rebootRequired": reboot_required, "holds": [],
        "counts": { "total": packages.len(), "security": count("security"), "kernel": count("kernel"), "held": 0 },
        "packages": packages,
    })
}

/// `GET /host/updates/plan[?excludeKernel=true]`.
pub async fn plan_view(state: &AgentAppState, exclude_kernel: bool) -> Value {
    let plan = read_plan(&state.executor, exclude_kernel).await;
    let safety = observe_safety(&state.executor, state.os.family).await;
    let jobs = safe(&safety);
    let apply = jobs && plan["state"] == "read" && plan["counts"]["total"] != 0;
    json!({ "plan": plan, "safety": safety, "actions": { "refresh": jobs, "apply": apply } })
}

/// The package list refresh of each family.
pub fn refresh_argv(family: OsFamily) -> Vec<String> {
    match family {
        OsFamily::Debian => vec![APT_GET.into(), "update".into(), "-q".into()],
        OsFamily::Rhel => vec!["/usr/bin/dnf".into(), "-q".into(), "makecache".into()],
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
    let plan = read_plan(&state.executor, exclude_kernel).await;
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
                let after = read_plan(&executor, exclude_kernel).await;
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
    }
}
