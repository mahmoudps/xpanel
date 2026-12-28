//! A running PHP keeps the program and the extensions it opened, so a package that replaces them
//! reaches no page until its pool starts again. Whoever changed the packages (the panel's update,
//! the unattended one of the system, an administrator in a shell), this looks for the PHP processes
//! whose files are gone from the disk and has their pools read the new ones.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::json;
use xpanel_core::{Result, StoredMessage};
use xpanel_os::{XpanelOsProfile, profile_for_supported_os};

use crate::account_units::{PHP_POOL, account_unit};
use crate::db_adapter::run_blocking;
use crate::host_jobs::{JobPlan, JobStep};
use crate::host_packages::{fpm_test_step, reload_pools_step};
use crate::routes::AgentAppState;
use crate::system_updates::{observe_safety, package_state};

pub const INTERVAL_SECS: u64 = 60;
const JOB_KIND: &str = "php.refresh";
/// Each package change writes one of these last.
const PACKAGE_DATABASES: [&str; 3] = [
    "/var/lib/dpkg/status",
    "/var/lib/rpm/rpmdb.sqlite",
    "/var/lib/rpm/Packages",
];
/// How the kernel names a file that another one replaced.
const REPLACED: &str = " (deleted)";
/// A reload ends the pages that run, which have `FPM_PAGE_GRACE_SECS` for it.
const RELOADED_WITHIN: Duration = Duration::from_secs(60);

const ENGINE_UNIT: &str = "lshttpd.service";
/// OpenLiteSpeed starts its PHP apart from itself, so a reload leaves it running. When this file is
/// newer than an account's PHP, the engine starts another one for the next page of the account.
const ENGINE_RENEWS_PHP: &str = "/usr/local/lsws/admin/tmp/.lsphp_restart.txt";

/// The package database when every pool was last looked at.
static LOOKED_AT: Mutex<Option<String>> = Mutex::new(None);

/// The PHP version of each program, for every version this system can have.
type Programs = BTreeMap<String, String>;

fn programs(profile: &XpanelOsProfile) -> Result<Programs> {
    let mut all = Programs::new();
    for v in profile.php_versions() {
        all.insert(profile.php_fpm_binary(v)?, (*v).to_owned());
        all.insert(profile.lsphp_binary(v)?, (*v).to_owned());
    }
    Ok(all)
}

/// The PHP that runs replaced files, by version.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outdated {
    /// The units of the pools of the accounts and of phpMyAdmin.
    pools: BTreeMap<String, BTreeSet<String>>,
    /// The versions OpenLiteSpeed runs.
    engine: BTreeSet<String>,
}

/// Whether a process runs a program or a library that a package replaced: `exe` and `maps` are what
/// `/proc/<pid>` says of it.
fn runs_replaced_files(exe: &str, maps: &str) -> bool {
    exe.ends_with(REPLACED)
        || maps.lines().any(|line| {
            let mut fields = line.split_ascii_whitespace().skip(1);
            line.ends_with(REPLACED)
                && fields.next().is_some_and(|rights| rights.contains('x'))
                && fields
                    .nth(3)
                    .is_some_and(|file| file.starts_with("/usr/") || file.starts_with("/opt/"))
        })
}

/// The unit of a process, from its `/proc/<pid>/cgroup`.
fn unit_of(cgroup: &str) -> Option<&str> {
    let group = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    group.rsplit('/').next().filter(|u| u.ends_with(".service"))
}

fn outdated(proc_root: &Path, programs: &Programs) -> Outdated {
    let mut found = Outdated::default();
    for entry in std::fs::read_dir(proc_root).into_iter().flatten().flatten() {
        let dir = entry.path();
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let Ok(exe) = std::fs::read_link(dir.join("exe")) else {
            continue;
        };
        let exe = exe.to_string_lossy();
        let Some(version) = programs.get(exe.strip_suffix(REPLACED).unwrap_or(&exe)) else {
            continue;
        };
        let cgroup = read("cgroup");
        let Some(unit) = unit_of(&cgroup) else {
            continue;
        };
        let pool = unit == crate::phpmyadmin::UNIT
            || account_unit(unit).is_some_and(|u| u.family == PHP_POOL);
        let known = if pool {
            found
                .pools
                .get(version)
                .is_some_and(|units| units.contains(unit))
        } else {
            unit != ENGINE_UNIT || found.engine.contains(version)
        };
        if known || !runs_replaced_files(&exe, &read("maps")) {
            continue;
        }
        if pool {
            let units = found.pools.entry(version.clone()).or_default();
            units.insert(unit.to_owned());
        } else {
            found.engine.insert(version.clone());
        }
    }
    found
}

async fn look(programs: Programs) -> Result<Outdated> {
    run_blocking(move || Ok(outdated(Path::new("/proc"), &programs))).await
}

fn pools_plan(
    profile: &XpanelOsProfile,
    version: &str,
    units: &BTreeSet<String>,
) -> Result<JobPlan> {
    let watched = Programs::from([(profile.php_fpm_binary(version)?, version.to_owned())]);
    let (v, pools) = (version.to_owned(), units.len());
    Ok(JobPlan {
        kind: JOB_KIND.to_owned(),
        summary: StoredMessage::new(
            "Run the pools of PHP {version} from its updated files",
            json!({ "version": version }),
        ),
        account_id: None,
        detail: json!({ "version": version, "units": units }),
        steps: vec![
            fpm_test_step("test-config", profile, version)?,
            reload_pools_step(version, units.iter().cloned()),
        ],
        // A pool that is not reloaded goes on as it is.
        on_failure: Vec::new(),
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let until = tokio::time::Instant::now() + RELOADED_WITHIN;
                loop {
                    let left = look(watched.clone()).await.map_err(|e| e.message)?;
                    let Some(units) = left.pools.get(&v) else {
                        return Ok(json!({ "version": v, "pools": pools }));
                    };
                    if tokio::time::Instant::now() >= until {
                        let names: Vec<&str> = units.iter().map(String::as_str).collect();
                        return Err(format!(
                            "{} still run the earlier files of PHP {v}",
                            names.join(", ")
                        ));
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            })
        })),
    })
}

fn engine_plan(profile: &XpanelOsProfile, versions: &BTreeSet<String>) -> Result<JobPlan> {
    let step = |id: &str, title: StoredMessage, argv: &[&str]| {
        JobStep::new(
            id,
            title,
            argv.iter().map(|a| (*a).to_owned()).collect(),
            60,
        )
    };
    let mut steps = Vec::new();
    for version in versions {
        steps.push(step(
            &format!("test-lsphp-{version}"),
            StoredMessage::new(
                "Check that OpenLiteSpeed's PHP {version} starts",
                json!({ "version": version }),
            ),
            &[&profile.lsphp_binary(version)?, "-v"],
        ));
    }
    // The folder is the engine's user's, so that user writes there.
    steps.push(step(
        "renew-lsphp",
        StoredMessage::new("Ask OpenLiteSpeed for new PHP processes", json!({})),
        &[
            "/usr/sbin/runuser",
            "-u",
            "lsadm",
            "--",
            "/bin/sh",
            "-c",
            "rm -f \"$0\" && touch \"$0\"",
            ENGINE_RENEWS_PHP,
        ],
    ));
    steps.push(step(
        "reload-engine",
        StoredMessage::new("Reload OpenLiteSpeed", json!({})),
        &["/usr/bin/systemctl", "reload", "--", ENGINE_UNIT],
    ));
    Ok(JobPlan {
        kind: JOB_KIND.to_owned(),
        summary: StoredMessage::new("Run OpenLiteSpeed's PHP from its updated files", json!({})),
        account_id: None,
        detail: json!({ "versions": versions, "units": [ENGINE_UNIT] }),
        steps,
        on_failure: Vec::new(),
        verify: None,
    })
}

pub async fn tick(state: &AgentAppState) -> Result<String> {
    if !nix::unistd::geteuid().is_root() {
        return Ok("agent is not root".to_owned());
    }
    let packages = package_state(&PACKAGE_DATABASES);
    let looked_at = || LOOKED_AT.lock().unwrap_or_else(PoisonError::into_inner);
    if looked_at().as_ref() == Some(&packages) {
        return Ok("no package changed".to_owned());
    }
    let safety = observe_safety(&state.executor, state.os.family).await;
    if safety["writers"].as_array().is_some_and(|w| !w.is_empty()) {
        return Ok("a package manager is at work".to_owned());
    }
    let profile = profile_for_supported_os(&state.os)?;
    let found = look(programs(&profile)?).await?;
    let mut plans = Vec::new();
    for (version, units) in &found.pools {
        plans.push(pools_plan(&profile, version, units)?);
    }
    if !found.engine.is_empty() {
        plans.push(engine_plan(&profile, &found.engine)?);
    }
    let queued = plans.len();
    for plan in plans {
        state.jobs.submit(plan, "system:php-refresh").await?;
    }
    *looked_at() = Some(packages);
    Ok(format!("queued {queued} jobs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
55d0a1000000-55d0a1200000 r-xp 00000000 fd:01 1311 /usr/sbin/php-fpm8.3
7f1200000000-7f1208000000 rwxs 00000000 00:01 2050 /dev/zero (deleted)
7f1210000000-7f1210010000 r--p 00000000 fd:01 1312 /usr/lib/php/20230831/old.so (deleted)
7f1220000000-7f1220010000 r-xp 00000000 fd:01 1313 /usr/lib/php/20230831/mysqli.so
";

    fn noble() -> XpanelOsProfile {
        profile_for_supported_os(&xpanel_os::SupportedOs {
            id: xpanel_os::SupportedOsId::Ubuntu,
            family: xpanel_core::OsFamily::Debian,
            version_id: "24.04".to_owned(),
            major: 24,
            codename: String::new(),
        })
        .unwrap()
    }

    #[test]
    fn only_a_replaced_program_or_library_counts() {
        let exe = "/usr/sbin/php-fpm8.3";
        assert!(!runs_replaced_files(exe, MAPS));
        assert!(runs_replaced_files(&format!("{exe}{REPLACED}"), ""));
        let updated = MAPS.replace("mysqli.so", "mysqli.so (deleted)");
        assert!(runs_replaced_files(exe, &updated));
    }

    #[test]
    fn the_pools_of_the_panel_that_run_replaced_files_are_found_by_version() {
        let proc_root = crate::test_dir::TestDir::new("xpanel-php-refresh");
        let process = |pid: &str, exe: &str, cgroup: &str| {
            let dir = proc_root.join(pid);
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(exe, dir.join("exe")).unwrap();
            std::fs::write(dir.join("cgroup"), format!("0::{cgroup}\n")).unwrap();
            std::fs::write(dir.join("maps"), MAPS).unwrap();
        };
        let pool = |user: &str, version: &str| {
            format!("/xpanel.slice/xpanel-1001.slice/xpanel-php-fpm-{user}-{version}.service")
        };
        let gone = |version: &str| format!("/usr/sbin/php-fpm{version}{REPLACED}");
        process("10", &gone("8.3"), &pool("alice", "8.3"));
        process("11", &gone("8.3"), &pool("alice", "8.3"));
        process("12", "/usr/sbin/php-fpm8.3", &pool("bob", "8.3"));
        process("13", &gone("7.4"), &pool("bob", "7.4"));
        let tool = format!("/system.slice/{}", crate::phpmyadmin::UNIT);
        process("14", &gone("8.3"), &tool);
        // The system's own pool, and one in a container of an account.
        process("15", &gone("8.3"), "/system.slice/php8.3-fpm.service");
        process(
            "16",
            &gone("8.3"),
            "/xpanel.slice/xpanel-1001.slice/xpanel-ctr-alice-web.service/container",
        );
        let engine = format!("/system.slice/{ENGINE_UNIT}");
        process(
            "17",
            &format!("/usr/local/lsws/lsphp83/bin/lsphp{REPLACED}"),
            &engine,
        );
        process("18", "/usr/local/lsws/lsphp74/bin/lsphp", &engine);
        std::fs::create_dir_all(proc_root.join("self")).unwrap();

        let found = outdated(&proc_root, &programs(&noble()).unwrap());
        let of = |version: &str| -> Vec<&str> {
            found.pools[version].iter().map(String::as_str).collect()
        };
        assert_eq!(found.pools.len(), 2);
        assert_eq!(found.engine, BTreeSet::from(["8.3".to_owned()]));
        assert_eq!(of("7.4"), ["xpanel-php-fpm-bob-7.4.service"]);
        assert_eq!(
            of("8.3"),
            [
                "xpanel-php-fpm-alice-8.3.service",
                "xpanel-phpmyadmin-fpm.service"
            ]
        );
    }

    #[test]
    fn the_new_files_are_tested_before_only_the_outdated_pools_reload() {
        let units = BTreeSet::from(["xpanel-php-fpm-alice-8.3.service".to_owned()]);
        let plan = pools_plan(&noble(), "8.3", &units).unwrap();
        let ids: Vec<&str> = plan.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["test-config", "reload-pools"]);
        assert_eq!(
            plan.steps[1].argv,
            [
                "/usr/bin/systemctl",
                "try-reload-or-restart",
                "--",
                "xpanel-php-fpm-alice-8.3.service"
            ]
        );
    }

    #[test]
    fn the_engine_gets_new_php_only_when_that_php_starts() {
        let versions = BTreeSet::from(["7.4".to_owned(), "8.3".to_owned()]);
        let plan = engine_plan(&noble(), &versions).unwrap();
        let ids: Vec<&str> = plan.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "test-lsphp-7.4",
                "test-lsphp-8.3",
                "renew-lsphp",
                "reload-engine"
            ]
        );
    }
}
