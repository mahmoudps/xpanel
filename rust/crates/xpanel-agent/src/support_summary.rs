//! What a support request needs to know about this server: the installed release, the operating
//! system, services, the active configuration, its drift and the jobs that failed last. A part
//! that cannot be read answers null or `unavailable`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::crypto_util::sha256_hex;
use crate::host_databases::redact_log_line;
use crate::host_info::{build_host_info, read_host_services, uptime_seconds};
use crate::ports::{DurableJobRecord, now_iso_millis_utc};
use crate::reconciler::DriftReport;
use crate::routes::AgentAppState;

const FAILED_JOBS: usize = 10;

/// What the downloadable bundle holds. Its id changes with its content, so a download is bound to
/// the manifest the administrator read.
pub fn manifest() -> Value {
    let entries = |rows: &[(&str, &str)]| -> Vec<Value> {
        rows.iter()
            .map(|(id, text)| json!({ "id": id, "text": text }))
            .collect()
    };
    let mut manifest = json!({
        "sections": entries(&[
            ("release", "Installed panel release, operating system and uptime"),
            ("services", "System services and their state"),
            ("resources", "Load, memory and disk use"),
            ("generation", "Active configuration generation"),
            ("drift", "Number of managed files that differ from it, by reason"),
            ("failedJobs", "Last failed jobs with their redacted error"),
        ]),
        "excluded": entries(&[
            ("secrets", "Tokens, private keys, password hashes"),
            ("accounts", "Account, domain, mailbox and database records"),
            ("configuration", "Configuration files and their paths"),
        ]),
    });
    let id = sha256_hex(manifest.to_string().as_bytes());
    manifest["id"] = json!(id[..16]);
    manifest
}

fn drift_summary(drift: &DriftReport) -> Value {
    if drift.generation_id.is_none() {
        return json!({ "state": "none" });
    }
    let mut by_reason = BTreeMap::<&str, usize>::new();
    for item in &drift.items {
        *by_reason.entry(&item.reason).or_default() += 1;
    }
    json!({ "state": "read", "count": drift.items.len(), "byReason": by_reason })
}

fn failed_job(job: &DurableJobRecord) -> Value {
    json!({
        "id": job.id,
        "referenceCode": job.reference_code,
        "kind": job.kind,
        "failedAt": job.updated_at,
        "error": job.error.as_deref().map(redact_log_line),
    })
}

pub async fn summary(state: &AgentAppState) -> Value {
    let exec = &state.executor;
    let (release_file, uptime, services, generation, drift, jobs) = tokio::join!(
        exec.read_file(crate::executor::OS_RELEASE),
        exec.read_file("/proc/uptime"),
        read_host_services(exec),
        state.db.latest_active_generation(),
        state.reconciler.settled_drift(),
        state
            .db
            .list_durable_jobs(None, Some("failed"), FAILED_JOBS),
    );
    let pretty_name = release_file
        .ok()
        .flatten()
        .and_then(|text| xpanel_os::parse_os_release(&text).ok())
        .map(|release| release.pretty_name)
        .filter(|name| !name.is_empty());
    let unread = || json!({ "state": "unavailable" });
    json!({
        "observedAt": now_iso_millis_utc(),
        "release": xpanel_os::panel_release::installed(),
        "os": {
            "id": state.os.id,
            "versionId": state.os.version_id,
            "family": state.os.family,
            "prettyName": pretty_name,
        },
        "uptimeSeconds": uptime.ok().flatten().and_then(|text| uptime_seconds(&text)),
        "services": match services {
            Ok(items) if items.iter().any(|s| s.state != "unchecked") => {
                json!({ "state": "read", "items": items })
            }
            _ => json!({ "state": "unavailable", "items": [] }),
        },
        "generation": match generation {
            Ok(Some(g)) => json!({
                "state": "read", "id": g.id, "status": g.status, "createdAt": g.created_at,
                "activatedAt": g.activated_at, "checksum": g.checksum,
            }),
            Ok(None) => json!({ "state": "none" }),
            Err(_) => unread(),
        },
        "drift": drift.as_ref().map_or_else(|_| unread(), drift_summary),
        "failedJobs": match jobs {
            Ok(jobs) => json!({
                "state": "read", "items": jobs.iter().map(failed_job).collect::<Vec<_>>(),
            }),
            Err(_) => json!({ "state": "unavailable", "items": [] }),
        },
    })
}

/// The summary and the host's load, memory and disks, as the downloadable file.
pub async fn bundle(state: &AgentAppState) -> Value {
    let (mut bundle, info) = tokio::join!(
        summary(state),
        build_host_info(&state.executor, &state.store)
    );
    let info = info.unwrap_or_default();
    bundle["manifest"] = manifest();
    bundle["resources"] = json!({
        "load": info["load"], "memory": info["memory"], "disk": info["disk"],
        "inodes": info["inodes"],
    });
    bundle
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconciler::{DriftItem, DriftMeta};

    #[test]
    fn drift_is_counted_by_reason_without_paths() {
        let item = |reason: &str| DriftItem {
            path: "/etc/nginx/nginx.conf".into(),
            reason: reason.into(),
            expected_sha256: String::new(),
            observed_sha256: None,
            expected_meta: DriftMeta {
                mode: 0o644,
                owner: "root".into(),
                group: "root".into(),
            },
            observed_meta: None,
        };
        let mut drift = DriftReport {
            has_drift: true,
            manifest_missing: false,
            generation_id: Some(7),
            managed_files: 3,
            items: vec![item("missing"), item("content_mismatch"), item("missing")],
            not_applied: None,
        };
        assert_eq!(
            drift_summary(&drift),
            json!({ "state": "read", "count": 3, "byReason": { "missing": 2, "content_mismatch": 1 } })
        );
        drift.generation_id = None;
        assert_eq!(drift_summary(&drift)["state"], "none");
    }
}
