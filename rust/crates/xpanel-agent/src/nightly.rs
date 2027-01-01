//! Work that runs once per UTC day, after the 00:00 rollovers of bandwidth and logs: the background
//! process killer, the saved traceroute access, the rule vendors' updates and the checks of the
//! installed release and of the system's own files. A task that fails never stops the others.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::host_call::{self as call, HostCall};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const INTERVAL_SECS: u64 = 900;
/// After the UTC day's rollovers.
pub(crate) const NIGHTLY_HOUR: u8 = 2;
const LEDGER: &str = "/var/lib/xpanel/svc/nightly.json";
const CHECK_PATH: &str = "/var/lib/xpanel/svc/package-check.json";
const RELEASE_ROOT: &str = "/opt/xpanel/current";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct PackageCheck {
    at: String,
    /// `clean`, `modified`, or `unavailable` when the release carries no readable manifest.
    state: String,
    release: Option<String>,
    checked: usize,
    modified: Vec<String>,
    missing: Vec<String>,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    files: Vec<ManifestFile>,
}

#[derive(Deserialize)]
struct ManifestFile {
    path: String,
    sha256: String,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/services/package-check", call::get(view))
        .route("/host/services/change-log", call::get(change_log))
}

/// The release notes that ship with the product, newest first, with the installed release.
async fn change_log(_: HostCall) -> Result<Value> {
    let entries: Value = serde_json::from_str(include_str!("release_notes.json"))
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    Ok(json!({ "entries": entries }))
}

/// The hour of the nightly work, today or tomorrow.
pub(crate) fn next_night(now: OffsetDateTime) -> String {
    crate::schedulers::iso(night_after(now))
}

/// A random second of the next nightly hour, so that servers do not all ask at once.
pub(crate) fn next_moment(now: OffsetDateTime) -> String {
    let second = uuid::Uuid::new_v4().as_u128() % 3600;
    crate::schedulers::iso(night_after(now) + time::Duration::seconds(second as i64))
}

fn night_after(now: OffsetDateTime) -> OffsetDateTime {
    let tonight = now
        .replace_time(time::Time::MIDNIGHT)
        .saturating_add(time::Duration::hours(i64::from(NIGHTLY_HOUR)));
    if tonight > now {
        tonight
    } else {
        tonight + time::Duration::DAY
    }
}

fn read_manifest(root: &Path) -> Option<Manifest> {
    let raw = fs::read(root.join("release-manifest.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// `GET /host/services/package-check`: the last check of the installed release; `state` is
/// `not_run` before the first one. The result of an earlier release says nothing about this one.
pub(crate) async fn view(_: HostCall) -> Result<Value> {
    let last: Option<PackageCheck> = read_json_if_exists(Path::new(CHECK_PATH))?;
    let installed = read_manifest(Path::new(RELEASE_ROOT)).map(|m| m.version);
    Ok(last
        .filter(|check| check.release == installed)
        .map_or_else(|| json!({ "state": "not_run" }), |check| json!(check)))
}

/// Compares the installed tree with the digests of its own manifest, one file at a time.
fn check_release(root: &Path) -> PackageCheck {
    let mut check = PackageCheck {
        at: now_iso_millis_utc(),
        state: "unavailable".to_owned(),
        release: None,
        checked: 0,
        modified: Vec::new(),
        missing: Vec::new(),
    };
    let Some(manifest) = read_manifest(root) else {
        return check;
    };
    check.release = Some(manifest.version);
    for file in manifest.files {
        check.checked += 1;
        match file_digest(&root.join(&file.path)) {
            None => check.missing.push(file.path),
            Some(seen) if seen != file.sha256 => check.modified.push(file.path),
            _ => {}
        }
    }
    let clean = check.modified.is_empty() && check.missing.is_empty();
    check.state = if clean { "clean" } else { "modified" }.to_owned();
    check
}

pub(crate) fn file_digest(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let (mut hash, mut chunk) = (Sha256::new(), vec![0u8; 64 * 1024]);
    loop {
        match file.read(&mut chunk).ok()? {
            0 => return Some(hex::encode(hash.finalize())),
            n => hash.update(&chunk[..n]),
        }
    }
}

async fn package_check() -> Result<()> {
    let check = tokio::task::spawn_blocking(|| check_release(Path::new(RELEASE_ROOT)))
        .await
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    atomic_write_json(Path::new(CHECK_PATH), &check, 0o600)
}

pub(crate) async fn tick(state: &Arc<AgentAppState>) -> Result<String> {
    let now = OffsetDateTime::now_utc();
    let (day, ledger) = (now.date().to_string(), Path::new(LEDGER));
    let last: Option<Value> = read_json_if_exists(ledger).ok().flatten();
    let night = now.hour() >= NIGHTLY_HOUR && last.is_none_or(|l| l["day"] != json!(day));
    // A package update can break what was built for the package before it, so this does not wait.
    let rebuilt = crate::source_builds::rebuild_stale(state, night).await;
    if !night {
        rebuilt?;
        return Ok("waiting for the next night".to_owned());
    }
    // Written first, so a task that ends the agent never repeats all night.
    atomic_write_json(ledger, &json!({ "day": day }), 0o600)?;
    let mut failed = Vec::new();
    let mut note = |task: &str, result: Result<()>| {
        if let Err(e) = result {
            failed.push(format!("{task}: {}", e.message));
        }
    };
    note("source builds", rebuilt);
    note(
        "process killer",
        crate::process_killer::nightly(state).await,
    );
    note(
        "traceroute access",
        crate::host_access::reapply_traceroute(state),
    );
    note("database use", crate::db_use::nightly(state).await);
    note("rule vendors", crate::waf_vendors::nightly(state).await);
    note("site cleaner", crate::site_cleaner::nightly(state).await);
    note("package check", package_check().await);
    note("repair center", crate::repair_areas::nightly(state).await);
    note("reputation", crate::reputation::nightly(state).await);
    note("mail policies", crate::mail_domains::nightly(state).await);
    note("mail reports", crate::mail_reports::nightly(state).await);
    // The longest one goes last.
    note("system files", crate::system_files::nightly(state).await);
    if failed.is_empty() {
        Ok("the nightly work is done".to_owned())
    } else {
        Err(xpanel_err(ErrorCode::ServiceUnavailable, failed.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto_util::sha256_hex;

    #[test]
    fn the_next_night_is_never_in_the_past() {
        let at = |text| {
            let format = &time::format_description::well_known::Rfc3339;
            next_night(OffsetDateTime::parse(text, format).unwrap())
        };
        assert_eq!(at("2026-12-30T01:59:00Z"), "2026-12-30T02:00:00Z");
        assert_eq!(at("2026-12-30T02:00:00Z"), "2026-12-31T02:00:00Z");
    }

    #[test]
    fn the_release_check_names_every_changed_and_missing_file() {
        let dir = crate::test_dir::TestDir::new("package-check");
        assert_eq!(check_release(&dir).state, "unavailable");
        fs::write(dir.join("same"), "a").unwrap();
        fs::write(dir.join("edited"), "b").unwrap();
        let digest = sha256_hex(b"a");
        let gone: Vec<String> = (0..60).map(|i| format!("gone-{i}")).collect();
        let files: Vec<Value> = ["same", "edited"]
            .into_iter()
            .chain(gone.iter().map(String::as_str))
            .map(|path| json!({ "path": path, "sha256": digest, "mode": 420 }))
            .collect();
        let manifest = json!({ "version": "1.2.3", "files": files });
        fs::write(dir.join("release-manifest.json"), manifest.to_string()).unwrap();
        let check = check_release(&dir);
        assert_eq!((check.state.as_str(), check.checked), ("modified", 62));
        assert_eq!(
            (check.modified, check.missing),
            (vec!["edited".to_owned()], gone)
        );
    }
}
