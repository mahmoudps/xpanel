//! Programs the EL installer builds from source, because the distribution does not carry them. A
//! package update can leave one behind its package, so each is compared with the installed one
//! and built again from the release's own script.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{AuditOutcome, ErrorCode, Result};
use xpanel_db::NewAuditEntry;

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
    Ok(json!({
        "modules": observe(&op.state, true).await?,
        "observedAt": now_iso_millis_utc(),
    }))
}

fn is_due(row: &Value, now: OffsetDateTime) -> bool {
    match row["state"].as_str() {
        Some("stale") => true,
        Some("rebuild_failed") => {
            let at = row["failedAt"].as_str().unwrap_or("");
            OffsetDateTime::parse(at, &Rfc3339).map_or(true, |at| now - at >= RETRY_AFTER)
        }
        _ => false,
    }
}

/// Builds what a package update left behind.
pub(crate) async fn rebuild_stale(state: &Arc<AgentAppState>, unbound: bool) -> Result<()> {
    if !Path::new(STAMPS).is_dir() {
        return Ok(());
    }
    let mut result = Ok(());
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
        let now = OffsetDateTime::parse("2026-01-02T09:00:00Z", &Rfc3339).unwrap();
        let due = |state: &str, at: &str| is_due(&json!({ "state": state, "failedAt": at }), now);
        assert!(due("stale", ""));
        assert!(!due("current", "") && !due("rebuilding", ""));
        assert!(!due("rebuild_failed", "2026-01-02T04:00:00.000Z"));
        assert!(due("rebuild_failed", "2026-01-02T02:59:00.000Z"));
    }
}
