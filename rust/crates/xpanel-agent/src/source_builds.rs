//! Programs a server builds from source, because no package source carries them. A package update
//! can leave one of the EL installer's behind its package, so each is compared with the installed
//! one and built again from the release's own script. PHP 5.4 is built on every system, by a job
//! of the PHP page, and again when a release brings other patches for it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{AuditOutcome, ErrorCode, OsFamily, Result};
use xpanel_db::NewAuditEntry;
use xpanel_os::validate::PHP_FROM_SOURCE_BUILD;
use xpanel_os::web::CONVERTING_FILE;
use xpanel_os::{XpanelOsProfile, profile_for_supported_os};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, argv, run};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const STAMPS: &str = "/var/lib/xpanel/source-builds";
const SCRIPT: &str = "/opt/xpanel/current/scripts/el-source-builds.sh";
const FTS_PLUGIN: &str = "/usr/lib64/dovecot/lib21_fts_xapian_plugin.so";
const WEBALIZER: &str = "/usr/bin/webalizer";
const AWSTATS: &str = "/usr/share/awstats/wwwroot/cgi-bin/awstats.pl";
/// A build needs the network and minutes of one CPU, so a failed one waits before the next try.
const RETRY_AFTER: time::Duration = time::Duration::hours(6);
/// Each module with the package whose version its build is bound to. The other two are bound to
/// no version: that they still run is their check.
const MODULES: [(&str, Option<&str>); 4] = [
    ("mpm-itk", Some("httpd")),
    ("fts-xapian", Some("dovecot")),
    ("webalizer", None),
    ("awstats", None),
];

/// PHP 5.4: its name, its script, and the longest its build may take, for one slow core.
const PHP: &str = "php";
const PHP_SCRIPT: &str = "/opt/xpanel/current/scripts/php-source/build.sh";
const IONCUBE_SCRIPT: &str = "/opt/xpanel/current/scripts/ioncube-loader.sh";
const PHP_UNIT: &str = "xpanel-php-build.service";
pub(crate) const PHP_BUILD_SECS: u64 = 7200;

static BUILDING: Mutex<Option<&'static str>> = Mutex::new(None);

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route("/host/services/source-builds", call::get(view))
}

fn stamp(name: &str) -> Option<String> {
    let text = fs::read_to_string(Path::new(STAMPS).join(name)).ok()?;
    Some(text.trim().to_owned())
}

fn state_of(works: bool, failed: bool, building: bool) -> &'static str {
    match works {
        _ if building => "rebuilding",
        true => "current",
        false if failed => "rebuild_failed",
        false => "stale",
    }
}

async fn runs(state: &AgentAppState, id: &str) -> bool {
    let ask = if id == "webalizer" {
        argv([WEBALIZER, "-V"])
    } else {
        argv(["/usr/bin/perl", "-c", AWSTATS])
    };
    let done = state.executor.run_command(&ask).await;
    // `webalizer -V` exits 1 by design, so its output proves that it loads.
    done.is_ok_and(|done| done.ok || done.stdout.starts_with("Webalizer V"))
}

/// The package file the build of PHP 5.4 leaves for its installation.
pub(crate) fn php_package(profile: &XpanelOsProfile) -> String {
    let format = match profile.family {
        OsFamily::Debian => "deb",
        OsFamily::Rhel => "rpm",
    };
    format!("{STAMPS}/{}.{format}", profile.php_source_package())
}

/// The build in a unit of its own, which ends with the agent: the job it belongs to does too.
pub(crate) fn php_build_argv() -> Vec<String> {
    argv([
        "/usr/bin/systemd-run",
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
        &format!("--unit={PHP_UNIT}"),
        "--property=BindsTo=xpanel-agent.service",
        "--property=Nice=19",
        "--property=IOSchedulingClass=idle",
        "--property=OOMScoreAdjust=1000",
        // A header or library there is not the system's, and nothing keeps it for this package.
        "--property=TemporaryFileSystem=/usr/local",
        &format!("--property=RuntimeMaxSec={PHP_BUILD_SECS}"),
        "--",
        "/usr/bin/bash",
        PHP_SCRIPT,
    ])
}

pub(crate) fn php_stop_argv() -> Vec<String> {
    argv(["/usr/bin/systemctl", "stop", PHP_UNIT])
}

/// Removes the package file of the build that was installed.
pub(crate) fn php_installed(package: &str) {
    let _ = fs::remove_file(package);
    let _ = fs::remove_file(Path::new(STAMPS).join(format!("{PHP}.failed")));
}

/// The package of ionCube's Loader for one PHP version, which [`ioncube_argv`] leaves for its installation.
pub(crate) fn ioncube_package(version: &str) -> String {
    format!("{STAMPS}/php{version}-ioncube-loader.deb")
}

pub(crate) fn ioncube_argv(version: &str) -> Vec<String> {
    argv([
        "/usr/bin/bash",
        IONCUBE_SCRIPT,
        version,
        &ioncube_package(version),
    ])
}

/// Removes the package file of the Loader that was installed, where there was one.
pub(crate) fn ioncube_installed(version: &str) {
    let _ = fs::remove_file(ioncube_package(version));
}

/// The row of PHP 5.4 on a host that has it: its package names the build it is of.
fn php_row(state: &AgentAppState) -> Result<Option<Value>> {
    let profile = profile_for_supported_os(&state.os)?;
    let of = format!("/usr/share/doc/{}/build", profile.php_source_package());
    let Ok(built) = fs::read_to_string(of).map(|b| b.trim().to_owned()) else {
        return Ok(None);
    };
    let works = built == PHP_FROM_SOURCE_BUILD;
    let failed_at = stamp(&format!("{PHP}.failed")).filter(|_| !works);
    let building = *BUILDING.lock().unwrap_or_else(|p| p.into_inner());
    Ok(Some(json!({
        "id": PHP,
        "package": profile.php_source_package(),
        "state": state_of(works, failed_at.is_some(), building == Some(PHP)),
        "builtAgainst": PHP_FROM_SOURCE_BUILD,
        "installed": built,
        "failedAt": failed_at,
    })))
}

/// Queues the build of the installed release's PHP 5.4. The failure is noted first and removed
/// by the job's last step, so an update that ends in any other way waits before the next try.
async fn update_php(state: &Arc<AgentAppState>) -> Result<()> {
    let plan = crate::host_packages::php_source_update(state)?;
    crate::state_store::atomic_write_bytes(
        &Path::new(STAMPS).join(format!("{PHP}.failed")),
        now_iso_millis_utc().as_bytes(),
        0o644,
    )?;
    let building = |now| *BUILDING.lock().unwrap_or_else(|p| p.into_inner()) = now;
    building(Some(PHP));
    let ended = Box::pin(async move { building(None) });
    let queued = state.jobs.submit_then(plan, "system", Some(ended)).await;
    if queued.is_err() {
        building(None);
    }
    queued.map(|_| ())
}

/// One row per module this host built; a Debian-family host built none. Without `unbound`, only
/// the modules a package update can break at once are read.
async fn observe(state: &AgentAppState, unbound: bool) -> Result<Vec<Value>> {
    let built: Vec<_> = MODULES
        .iter()
        .filter(|(_, package)| unbound || package.is_some())
        .filter_map(|(id, package)| Some((*id, *package, stamp(id)?)))
        .collect();
    if built.is_empty() {
        return Ok(Vec::new());
    }
    let ask = [
        "/usr/bin/rpm",
        "-qa",
        "--qf",
        "%{NAME} %{VERSION}\n",
        "httpd",
        "dovecot",
    ];
    let failed = "the installed package versions could not be read";
    let listed = run(state, argv(ask), failed).await?;
    let installed: BTreeMap<&str, &str> =
        listed.lines().filter_map(|l| l.split_once(' ')).collect();
    // httpd is on every EL host: without it the package database was not readable.
    if !installed.contains_key("httpd") {
        return Err(xpanel_err(ErrorCode::ServiceUnavailable, failed));
    }
    let mut rows = Vec::new();
    for (id, package, built_against) in built {
        let version = package.and_then(|p| installed.get(p).copied());
        let works = match (package, version) {
            (None, _) => runs(state, id).await,
            (Some(_), Some(version)) => version == built_against,
            // The package is gone, so nothing loads the module.
            (Some(_), None) => continue,
        };
        let failed_at = stamp(&format!("{id}.failed")).filter(|_| !works);
        let building = *BUILDING.lock().unwrap_or_else(|p| p.into_inner());
        rows.push(json!({
            "id": id,
            "package": package,
            "state": state_of(works, failed_at.is_some(), building == Some(id)),
            "builtAgainst": (!built_against.is_empty()).then_some(built_against),
            "installed": version,
            "failedAt": failed_at,
        }));
    }
    Ok(rows)
}

async fn view(op: HostCall) -> Result<Value> {
    let mut modules = observe(&op.state, true).await?;
    modules.extend(php_row(&op.state)?);
    Ok(json!({
        "modules": modules,
        "observedAt": now_iso_millis_utc(),
    }))
}

fn is_due(row: &Value, now: OffsetDateTime) -> bool {
    match row["state"].as_str() {
        Some("stale") => true,
        Some("rebuild_failed") => xpanel_state::saved_time(row["failedAt"].as_str(), now)
            .is_none_or(|at| now - at >= RETRY_AFTER),
        _ => false,
    }
}

/// Builds what a package update or a conversion in place left behind, the latter once it ended.
pub(crate) async fn rebuild_stale(state: &Arc<AgentAppState>, unbound: bool) -> Result<()> {
    if Path::new(CONVERTING_FILE).exists() {
        return Ok(());
    }
    let mut result = Ok(());
    if php_row(state)?.is_some_and(|row| is_due(&row, OffsetDateTime::now_utc())) {
        result = update_php(state).await;
    }
    for row in observe(state, unbound).await? {
        let module = MODULES.iter().find(|(id, _)| row["id"] == *id);
        if let Some((id, _)) = module.filter(|_| is_due(&row, OffsetDateTime::now_utc())) {
            // One module that cannot be built does not keep the next one broken.
            result = rebuild(state, id, &row).await.and(result);
        }
    }
    result
}

/// The compiler gets its own small unit: inside the agent's it could end the agent.
fn build_argv(id: &str) -> Vec<String> {
    argv([
        "/usr/bin/systemd-run",
        "--quiet",
        "--wait",
        "--collect",
        "--unit=xpanel-source-build",
        "--property=Nice=19",
        "--property=IOSchedulingClass=idle",
        "--property=CPUQuota=50%",
        "--property=MemoryMax=512M",
        "--property=OOMScoreAdjust=1000",
        "--property=RuntimeMaxSec=1800",
        "--",
        "/usr/bin/bash",
        SCRIPT,
        id,
    ])
}

async fn rebuild(state: &Arc<AgentAppState>, id: &'static str, row: &Value) -> Result<()> {
    let building = |now| *BUILDING.lock().unwrap_or_else(|p| p.into_inner()) = now;
    let op = HostCall::internal(state.clone());
    let failed = Path::new(STAMPS).join(format!("{id}.failed"));
    building(Some(id));
    // Dovecot refuses every login that names a plugin of another version, so mail comes back
    // without its search index before the build starts.
    let search = id == "fts-xapian";
    let ready = if search && fs::remove_file(FTS_PLUGIN).is_ok() {
        op.apply().await
    } else {
        Ok(())
    };
    let built = LinuxHostExecutor::with_limits(1_860_000, 8192)
        .run_command(&build_argv(id))
        .await
        .is_ok_and(|done| done.ok);
    building(None);
    let detail = ["builtAgainst", "installed"].map(|key| (key.to_owned(), row[key].clone()));
    let _ = state
        .db
        .append_audit(NewAuditEntry {
            actor: "system".to_owned(),
            action: "server.source_build.rebuild".to_owned(),
            target: format!("source_build:{id}"),
            detail: BTreeMap::from(detail),
            outcome: if built {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: None,
            ip: None,
        })
        .await;
    ready?;
    if !built {
        crate::state_store::atomic_write_bytes(&failed, now_iso_millis_utc().as_bytes(), 0o644)?;
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("{id} could not be built again"),
        ));
    }
    let _ = fs::remove_file(&failed);
    if search { op.apply().await } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_that_no_longer_fits_is_built_and_a_failed_build_waits() {
        assert_eq!(state_of(true, false, false), "current");
        assert_eq!(state_of(false, false, false), "stale");
        assert_eq!(state_of(false, true, false), "rebuild_failed");
        assert_eq!(state_of(false, true, true), "rebuilding");
        let now = time::macros::datetime!(2026-01-02 9:00 UTC);
        let due = |state: &str, at: &str| is_due(&json!({ "state": state, "failedAt": at }), now);
        assert!(due("stale", ""));
        assert!(!due("current", "") && !due("rebuilding", ""));
        assert!(!due("rebuild_failed", "2026-01-02T04:00:00.000Z"));
        assert!(due("rebuild_failed", "2026-01-02T02:59:00.000Z"));
    }

    #[test]
    fn php_5_4_is_built_out_of_the_way_of_what_the_server_does() {
        let line = php_build_argv().join(" ");
        assert!(line.contains(" --property=Nice=19 ") && line.contains(" --pipe "));
        assert!(
            line.ends_with(" -- /usr/bin/bash /opt/xpanel/current/scripts/php-source/build.sh")
        );
    }
}
