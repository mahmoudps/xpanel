//! The MariaDB package upgrade: back up every database, upgrade the MariaDB packages, restart
//! the service, upgrade the system tables, then verify the new version runs. It runs as a host
//! job; a failed step restarts the service so the server keeps running, and the job fails with
//! the step's reason.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{installed_packages, upgrade_argv};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

pub const BACKUP_DIR: &str = "/var/backups/xpanel/mariadb-upgrade";
const ADMIN_DEFAULTS: &str = "/etc/xpanel/mariadb-admin.cnf";
const WARNINGS: [&str; 2] = ["service-restart", "no-downgrade"];
const UNITS: [&str; 2] = ["mariadb.service", "mysql.service"];

/// Distribution and MariaDB-repository package families (a Debian `:arch` is dropped first).
fn is_mariadb_package(name: &str) -> bool {
    let base = name.split(':').next().unwrap_or(name);
    ["mariadb", "galera", "libmariadb", "mysql-common"]
        .iter()
        .any(|p| {
            base.strip_prefix(p).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with(|c: char| c == '-' || c.is_ascii_digit())
            })
        })
}

/// Upstream x.y.z of a package version ("1:10.11.6-0+deb12u1") or of VERSION().
fn upstream(value: &str) -> Option<String> {
    let v = value.split_once(':').map_or(value, |(epoch, rest)| {
        if epoch.bytes().all(|b| b.is_ascii_digit()) {
            rest
        } else {
            value
        }
    });
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    let core = v[..end].trim_end_matches('.');
    (core.split('.').count() == 3 && core.split('.').all(|p| !p.is_empty()))
        .then(|| core.to_owned())
}

/// Pending MariaDB upgrades as (name, candidate version).
fn parse_pending(family: OsFamily, stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        match family {
            OsFamily::Debian => {
                // Inst mariadb-server [1:10.11.6-0] (1:10.11.8-0 Ubuntu:24.04/noble-updates [amd64])
                if let Some(rest) = line.strip_prefix("Inst ") {
                    let mut words = rest.split_whitespace();
                    let name = words.next().unwrap_or("");
                    let upgrading = words.next().is_some_and(|w| w.starts_with('['));
                    let to = rest
                        .split_once('(')
                        .and_then(|(_, v)| v.split_whitespace().next());
                    if upgrading
                        && is_mariadb_package(name)
                        && let Some(to) = to
                    {
                        out.push((name.to_owned(), to.to_owned()));
                    }
                }
            }
            OsFamily::Rhel => {
                // mariadb-server.x86_64    3:10.5.27-1.el9    appstream
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() == 3
                    && let Some((name, _arch)) = cols[0].rsplit_once('.')
                    && is_mariadb_package(name)
                {
                    out.push((name.to_owned(), cols[1].to_owned()));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

async fn pending(state: &AgentAppState) -> std::result::Result<Vec<(String, String)>, String> {
    let family = state.os.family;
    let argv: Vec<String> = match family {
        OsFamily::Debian => [
            "/usr/bin/apt-get",
            "-s",
            "-q",
            "-o",
            "Debug::NoLocking=1",
            "dist-upgrade",
        ],
        OsFamily::Rhel => [
            "/usr/bin/dnf",
            "-q",
            "--cacheonly",
            "check-update",
            "--",
            "mariadb*",
        ],
    }
    .map(str::to_owned)
    .to_vec();
    let res = state
        .executor
        .run_command(&argv)
        .await
        .map_err(|e| e.message)?;
    // dnf check-update exits 100 when updates exist.
    if !(res.ok || (family == OsFamily::Rhel && res.code == 100)) {
        return Err("the package manager could not list pending upgrades".to_owned());
    }
    Ok(parse_pending(family, &res.stdout))
}

async fn running_version(state: &AgentAppState) -> Option<String> {
    state
        .executor
        .run_mariadb("SELECT VERSION()")
        .await
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

struct Observed {
    view: Value,
    unit: Option<String>,
    packages: Vec<(String, String)>,
}

async fn observe(state: &AgentAppState) -> Result<Observed> {
    let family = state.os.family;
    let mut view = json!({
        "state": "unavailable", "reason": Value::Null, "observedAt": now_iso_millis_utc(),
        "revision": Value::Null, "family": if family == OsFamily::Debian { "debian" } else { "rhel" },
        "installed": Value::Null, "running": Value::Null, "unit": Value::Null, "packages": [],
        "blocked": [], "backupDirectory": BACKUP_DIR, "canApply": false,
    });
    let installed: BTreeMap<String, String> =
        match installed_packages(&state.executor, family).await {
            Ok(i) => i,
            Err(_) => {
                view["reason"] = json!("package-manager-unavailable");
                return Ok(Observed {
                    view,
                    unit: None,
                    packages: vec![],
                });
            }
        };
    let Some((name, version)) = ["mariadb-server", "MariaDB-server"]
        .iter()
        .find_map(|n| installed.get(*n).map(|v| ((*n).to_owned(), v.clone())))
    else {
        view["reason"] = json!("not-installed");
        return Ok(Observed {
            view,
            unit: None,
            packages: vec![],
        });
    };
    let unit = crate::host_databases::systemd_unit_state(state, &UNITS).await;
    let running = running_version(state).await;
    view["installed"] = json!({ "name": name, "version": version });
    view["running"] = json!(running);
    view["unit"] = json!(
        unit.as_ref()
            .map(|(u, a, _)| json!({ "unit": u, "active": a }))
    );
    let packages = match pending(state).await {
        Ok(p) => p,
        Err(_) => {
            view["reason"] = json!("package-manager-unavailable");
            return Ok(Observed {
                view,
                unit: None,
                packages: vec![],
            });
        }
    };
    let rows: Vec<Value> = packages
        .iter()
        .map(|(n, c)| json!({ "name": n, "current": installed.get(n), "candidate": c, "security": false, "kernel": false, "held": false, "newInstall": false }))
        .collect();
    let revision = sha256_hex(
        format!(
            "db-upgrade:{}",
            json!([&version, &running, &unit, &packages])
        )
        .as_bytes(),
    );
    let credentials = Path::new(ADMIN_DEFAULTS).exists();
    let active = unit.as_ref().is_some_and(|(_, a, _)| a == "active");
    view["state"] = json!("read");
    view["reason"] = if credentials {
        Value::Null
    } else {
        json!("admin-credentials-unsupported")
    };
    view["revision"] = json!(revision);
    view["packages"] = json!(rows);
    view["canApply"] = json!(credentials && active && running.is_some() && !packages.is_empty());
    Ok(Observed {
        view,
        unit: unit.map(|(u, _, _)| u),
        packages,
    })
}

/// `GET /host/databases/upgrade`.
pub async fn read(state: &AgentAppState) -> Result<Value> {
    Ok(observe(state).await?.view)
}

/// The reviewed job: fixed argv only; the backup file name carries the submission time.
pub fn plan(
    family: OsFamily,
    unit: &str,
    packages: &[(String, String)],
    from: &str,
    stamp: &str,
) -> JobPlan {
    let names: Vec<String> = packages.iter().map(|(n, _)| n.clone()).collect();
    let target = packages
        .iter()
        .find(|(n, _)| n.split(':').next() == Some("mariadb-server"))
        .or(packages.first())
        .map(|(_, c)| c.clone())
        .unwrap_or_default();
    let backup = format!("{BACKUP_DIR}/pre-upgrade-{stamp}.sql");
    let restart = JobStep::new(
        "restart",
        StoredMessage::new("Restart MariaDB", json!({})),
        vec![
            "/usr/bin/systemctl".into(),
            "try-restart".into(),
            "--".into(),
            unit.to_owned(),
        ],
        300,
    );
    let steps = vec![
        JobStep::new(
            "prepare-backup",
            StoredMessage::new("Prepare the protected backup directory", json!({})),
            [
                "/usr/bin/install",
                "-d",
                "-m",
                "0700",
                "-o",
                "root",
                "-g",
                "root",
                "--",
                BACKUP_DIR,
            ]
            .map(str::to_owned)
            .to_vec(),
            30,
        ),
        JobStep::new(
            "backup",
            StoredMessage::new("Back up all databases", json!({})),
            vec![
                "/usr/bin/mariadb-dump".into(),
                format!("--defaults-extra-file={ADMIN_DEFAULTS}"),
                "--all-databases".into(),
                "--single-transaction".into(),
                "--routines".into(),
                "--events".into(),
                "--triggers".into(),
                format!("--result-file={backup}"),
            ],
            3600,
        ),
        JobStep::new(
            "upgrade-packages",
            StoredMessage::new("Upgrade MariaDB packages", json!({})),
            upgrade_argv(family, &names),
            1800,
        )
        .with_env(PACKAGE_ENV),
        restart.clone(),
        JobStep::new(
            "upgrade-tables",
            StoredMessage::new("Upgrade MariaDB system tables", json!({})),
            vec![
                "/usr/bin/mariadb-upgrade".into(),
                format!("--defaults-extra-file={ADMIN_DEFAULTS}"),
            ],
            1800,
        ),
    ];
    // A failed step must not leave the server stopped.
    let recover = JobStep {
        id: "recover-service".to_owned(),
        title: StoredMessage::new("Start MariaDB again", json!({})),
        ..restart
    };
    let recover = JobStep {
        argv: vec![
            "/usr/bin/systemctl".into(),
            "start".into(),
            "--".into(),
            unit.to_owned(),
        ],
        ..recover
    };
    JobPlan {
        kind: "database.mariadb.upgrade".to_owned(),
        summary: StoredMessage::new(
            "Upgrade MariaDB from {from} to {to}",
            json!({ "from": from, "to": target }),
        ),
        account_id: None,
        detail: json!({ "from": from, "to": target, "packages": names, "backup": backup, "unit": unit }),
        steps,
        on_failure: vec![recover],
        verify: None,
    }
}

/// `POST /host/databases/upgrade/apply` with `{expectedRevision, acknowledgedWarnings}`.
pub async fn apply(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the reviewed upgrade revision is required",
            )
        })?;
    let acknowledged: Vec<&str> = body
        .get("acknowledgedWarnings")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !WARNINGS.iter().all(|w| acknowledged.contains(w)) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "every upgrade warning must be acknowledged",
            &[
                ("reason", json!("warnings_not_acknowledged")),
                ("warnings", json!(WARNINGS)),
            ],
        ));
    }
    let observed = observe(state).await?;
    let revision = observed.view["revision"].as_str().unwrap_or("");
    if revision != expected {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the MariaDB upgrade plan changed since it was reviewed",
            &[("currentRevision", observed.view["revision"].clone())],
        ));
    }
    let (true, Some(unit)) = (observed.view["canApply"] == true, observed.unit.as_deref()) else {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "no reviewed MariaDB upgrade can be applied",
            &[("reason", observed.view["reason"].clone())],
        ));
    };
    let from = observed.view["installed"]["version"]
        .as_str()
        .unwrap_or("unknown")
        .to_owned();
    let stamp = time::OffsetDateTime::now_utc().unix_timestamp().to_string();
    let mut job_plan = plan(state.os.family, unit, &observed.packages, &from, &stamp);
    let expected_version = job_plan.detail["to"].as_str().and_then(upstream);
    let executor = state.executor.clone();
    job_plan.verify = Some(Box::new(move || {
        Box::pin(async move {
            let running = executor
                .run_mariadb("SELECT VERSION()")
                .await
                .map(|s| s.trim().to_owned())
                .map_err(|e| format!("MariaDB does not answer after the upgrade: {}", e.message))?;
            if upstream(&running) == expected_version {
                Ok(json!({ "running": running, "expected": expected_version }))
            } else {
                Err(format!(
                    "MariaDB runs {running}, expected {}",
                    expected_version.unwrap_or_default()
                ))
            }
        })
    }));
    let job = state.jobs.submit(job_plan, actor).await?;
    Ok(json!({ "job": job }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_upgrades_keep_only_mariadb_packages() {
        let apt = "Inst mariadb-server [1:10.11.6-0] (1:10.11.8-0 Ubuntu:24.04/noble-updates [amd64])\n\
                   Inst libmariadb3 [1:10.11.6-0] (1:10.11.8-0 Ubuntu [amd64])\n\
                   Inst mariadb-plugin-x (1:10.11.8-0 Ubuntu [amd64])\n\
                   Inst libc6 [2.39-0] (2.39-1 Ubuntu [amd64])\n";
        let p = parse_pending(OsFamily::Debian, apt);
        assert_eq!(
            p,
            vec![
                ("libmariadb3".to_owned(), "1:10.11.8-0".to_owned()),
                ("mariadb-server".to_owned(), "1:10.11.8-0".to_owned()),
            ]
        );
        let dnf =
            "\nmariadb-server.x86_64   3:10.5.27-1.el9   appstream\nkernel.x86_64 5.14 baseos\n";
        assert_eq!(
            parse_pending(OsFamily::Rhel, dnf),
            vec![("mariadb-server".to_owned(), "3:10.5.27-1.el9".to_owned())]
        );
        assert!(!is_mariadb_package("mariadbx"));
    }

    #[test]
    fn upstream_versions_compare_package_and_server_forms() {
        assert_eq!(upstream("1:10.11.8-0+deb12u1").as_deref(), Some("10.11.8"));
        assert_eq!(
            upstream("10.11.8-MariaDB-0ubuntu0.24.04.1").as_deref(),
            Some("10.11.8")
        );
        assert_eq!(upstream("garbage"), None);
    }

    #[test]
    fn the_plan_backs_up_upgrades_restarts_and_recovers_the_service() {
        let p = plan(
            OsFamily::Debian,
            "mariadb.service",
            &[("mariadb-server".to_owned(), "1:10.11.8-0".to_owned())],
            "1:10.11.6-0",
            "1700000000",
        );
        let ids: Vec<&str> = p.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "prepare-backup",
                "backup",
                "upgrade-packages",
                "restart",
                "upgrade-tables"
            ]
        );
        assert_eq!(
            p.steps[1].argv.last().unwrap(),
            "--result-file=/var/backups/xpanel/mariadb-upgrade/pre-upgrade-1700000000.sql"
        );
        assert!(
            p.steps[2]
                .argv
                .ends_with(&["--".to_owned(), "mariadb-server".to_owned()])
        );
        assert_eq!(p.steps[2].env, PACKAGE_ENV);
        assert_eq!(
            p.steps[3].argv,
            ["/usr/bin/systemctl", "try-restart", "--", "mariadb.service"]
        );
        assert_eq!(
            p.on_failure[0].argv,
            ["/usr/bin/systemctl", "start", "--", "mariadb.service"]
        );
        assert!(
            p.steps
                .iter()
                .all(|s| !s.argv.iter().any(|a| a.contains("password")))
        );
    }
}
