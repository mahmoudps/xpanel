use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::host_jobs::job_summary;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;
use uuid::Uuid;
use xpanel_core::{AuditOutcome, ErrorCode, Result, StoredMessage};
use xpanel_db::NewAuditEntry;
use xpanel_state::update_policy::version;

use crate::backups::BackupRunController;
use crate::crypto_util::{base64_decode, constant_time_eq, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::peer_auth::assert_root_owned_agent_path;
use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_millis_utc, now_iso_utc};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use crate::{DEFAULT_LIFECYCLE_OPERATOR_SOCK, DEFAULT_LIFECYCLE_UPGRADE_SOCK};

pub const DEFAULT_LIFECYCLE_PUB_PATH: &str = "/etc/xpanel/lifecycle-launcher.pub";
/// Where `xpanel-lifecycle` takes an upgrade target from, and the only place it looks.
pub const DEFAULT_RELEASES_DIR: &str = "/opt/xpanel/releases";
pub const DEFAULT_LIFECYCLE_FENCE_PATH: &str = "/run/xpanel-lifecycle/fence";
pub const DEFAULT_LIFECYCLE_LOCK_PATH: &str = "/run/xpanel-lifecycle/upgrade.lock";
pub const DEFAULT_LIFECYCLE_MAINTENANCE_PATH: &str = "/run/xpanel-lifecycle/maintenance.json";
pub const DEFAULT_LIFECYCLE_RETIREMENT_PATH: &str = "/run/xpanel-lifecycle/retirement.json";
pub const DEFAULT_LIFECYCLE_PROGRESS_PATH: &str = "/run/xpanel-lifecycle/progress.json";
pub const UPGRADE_IPC_PREFIX: &[u8] = b"xpanel-upgrade-ipc-v1\0";
pub const MAX_IPC_LINE_BYTES: usize = 4096;
pub const IPC_TIMEOUT_MS: u64 = 10_000;
pub const MIN_UPGRADE_FREE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherIdentity {
    pub worker_id: String,
    pub pid: u64,
    pub start: String,
    pub boot_id: String,
    pub receipt_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualificationSummary {
    pub digest: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeBinding {
    pub job_id: String,
    pub request_fingerprint: String,
    pub reference_code: String,
    pub worker_id: String,
    pub fencing_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeIpcResponse {
    pub kind: String,
    pub nonce: String,
    #[serde(default)]
    pub identity: Option<LauncherIdentity>,
    #[serde(default)]
    pub binding: Option<UpgradeBinding>,
    #[serde(default)]
    pub qualification: Option<QualificationSummary>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub error: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleLockState {
    pub locked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquired_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
}

#[derive(Clone)]
pub struct LifecycleClient {
    pub upgrade_sock: PathBuf,
    pub operator_sock: PathBuf,
    pub launcher_pub_path: PathBuf,
    pub releases_dir: PathBuf,
    pub state_store: Arc<FileDesiredStateStore>,
    pub db: Arc<dyn AgentDbPort>,
    pub executor: Arc<LinuxHostExecutor>,
    pub backups: Arc<BackupRunController>,
    pub current_version: String,
    pub runtime_dir: PathBuf,
}

impl std::fmt::Debug for LifecycleClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LifecycleClient")
            .field("upgrade_sock", &self.upgrade_sock)
            .field("operator_sock", &self.operator_sock)
            .field("current_version", &self.current_version)
            .finish()
    }
}

impl LifecycleClient {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        upgrade_sock: PathBuf,
        operator_sock: PathBuf,
        launcher_pub_path: PathBuf,
        releases_dir: PathBuf,
        state_store: Arc<FileDesiredStateStore>,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
        backups: Arc<BackupRunController>,
    ) -> Self {
        let current_version = read_current_panel_version().unwrap_or_else(|| "0.1.71".to_string());
        Self {
            upgrade_sock,
            operator_sock,
            launcher_pub_path,
            releases_dir,
            state_store,
            db,
            executor,
            backups,
            current_version,
            runtime_dir: PathBuf::from("/run/xpanel"),
        }
    }

    pub fn from_env(
        state_store: Arc<FileDesiredStateStore>,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
        backups: Arc<BackupRunController>,
    ) -> Self {
        let upgrade_sock = std::env::var("XPANEL_LIFECYCLE_UPGRADE_SOCK")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_LIFECYCLE_UPGRADE_SOCK));
        let operator_sock = std::env::var("XPANEL_LIFECYCLE_OPERATOR_SOCK")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_LIFECYCLE_OPERATOR_SOCK));
        let launcher_pub_path = std::env::var("XPANEL_LIFECYCLE_PUB_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_LIFECYCLE_PUB_PATH));
        let releases_dir = std::env::var("XPANEL_RELEASES_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_RELEASES_DIR));
        Self::new(
            upgrade_sock,
            operator_sock,
            launcher_pub_path,
            releases_dir,
            state_store,
            db,
            executor,
            backups,
        )
    }

    /// True only when an active lifecycle cutover fence marker exists.
    pub fn is_fenced(&self) -> bool {
        if Path::new(DEFAULT_LIFECYCLE_FENCE_PATH).exists() {
            return true;
        }
        if let Some(lock) =
            read_json_if_exists::<LifecycleLockState>(Path::new(DEFAULT_LIFECYCLE_LOCK_PATH))
                .ok()
                .flatten()
            && lock.locked
            && let Some(maint) = read_json_if_exists::<serde_json::Value>(Path::new(
                DEFAULT_LIFECYCLE_MAINTENANCE_PATH,
            ))
            .ok()
            .flatten()
            && maint.get("fenced").and_then(|v| v.as_bool()) == Some(true)
        {
            return true;
        }
        false
    }

    pub async fn observe_upgrade(&self) -> Result<serde_json::Value> {
        let observed_at = now_iso_millis_utc();
        let revision = self.current_revision_tag()?;
        let schema_version = self
            .db
            .current_schema_version()
            .await
            .unwrap_or(xpanel_db::OPERATIONAL_SCHEMA_VERSION);
        let free_path = Path::new("/var/lib/xpanel");
        let free_bytes =
            read_fs_free_bytes(free_path).or_else(|| read_fs_free_bytes(Path::new("/")));
        let active_transfers = self.count_active_transfers().await;
        let lock = read_lock_state();
        let maintenance =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_MAINTENANCE_PATH))
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({ "active": false }));
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        let upgrades = self.db.list_upgrades(20).await?;
        let last_upgrade = upgrades.first().cloned();
        let rewind = upgrades.iter().find(|u| u.status == "completed").map(|u| {
            serde_json::json!({
                "available": true,
                "upgradeId": u.id,
                "fromVersion": u.from_version,
                "toVersion": u.to_version,
                "finishedAt": u.finished_at,
            })
        });
        let trust = self.inspect_trust_material();
        let staged = self.staged_releases();
        let availability = self.probe_availability().await;
        let os = read_os_summary();

        Ok(serde_json::json!({
            "observedAt": observed_at,
            "revision": revision,
            "current": {
                "version": self.current_version,
                "revision": revision,
            },
            "schemaVersion": schema_version,
            "os": os,
            "freeBytes": free_bytes,
            "freeBytesPath": free_path.to_string_lossy(),
            "activeTransfers": active_transfers,
            "lock": lock,
            "retirementPending": retirement_pending,
            "maintenance": maintenance,
            "lastUpgrade": last_upgrade,
            "rewind": rewind.unwrap_or_else(|| serde_json::json!({ "available": false })),
            "trust": trust,
            "staged": staged,
            "updater": read_json_if_exists::<serde_json::Value>(Path::new(crate::updater::UPDATER_LEDGER))
                .ok()
                .flatten(),
            "availability": availability,
        }))
    }

    pub async fn upgrade_status(&self) -> Result<serde_json::Value> {
        let observed_at = now_iso_millis_utc();
        let revision = self.current_revision_tag()?;
        let lock = read_lock_state();
        let maintenance =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_MAINTENANCE_PATH))
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({ "active": false }));
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        let history = self.db.list_upgrades(25).await?;
        let latest = history.first().cloned();
        let progress =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_PROGRESS_PATH))
                .ok()
                .flatten();
        let rewind = history.iter().find(|u| u.status == "completed").map(|u| {
            serde_json::json!({
                "available": true,
                "upgradeId": u.id,
                "fromVersion": u.from_version,
                "toVersion": u.to_version,
                "finishedAt": u.finished_at,
            })
        });

        let operator_live = self.probe_operator_socket().await.ok();
        let logs = self.read_lifecycle_logs().await;

        Ok(serde_json::json!({
            "observedAt": observed_at,
            "revision": revision,
            "lock": operator_live
                .as_ref()
                .and_then(|v| v.get("lock"))
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(&lock).unwrap_or_default()),
            "retirementPending": retirement_pending,
            "maintenance": maintenance,
            "current": {
                "version": self.current_version,
                "revision": revision,
            },
            "rewind": rewind.unwrap_or_else(|| serde_json::json!({ "available": false })),
            "latest": latest,
            "history": history,
            "progress": operator_live.as_ref().and_then(|v| v.get("progress")).cloned().or(progress),
            "logs": logs,
        }))
    }

    pub async fn preflight(
        &self,
        target_version: &str,
        expected_revision: Option<&str>,
    ) -> Result<serde_json::Value> {
        let target_version = target_version.trim();
        validate_semver(target_version)?;

        let observed_at = now_iso_millis_utc();
        let revision = self.current_revision_tag()?;
        let mut reasons: Vec<serde_json::Value> = Vec::new();
        let mut checks: Vec<serde_json::Value> = Vec::new();

        // 1. Expected revision match
        let rev_ok = match expected_revision {
            Some(exp) if !exp.trim().is_empty() => exp.trim() == revision,
            _ => true,
        };
        checks.push(serde_json::json!({
            "id": "expected_revision",
            "ok": rev_ok,
            "current": revision,
            "expected": expected_revision,
        }));
        if !rev_ok {
            reasons.push(serde_json::json!({
                "code": "CONFLICT",
                "message": "Panel revision changed since preflight was requested",
            }));
        }

        // 2. Lock / retirement / maintenance
        let lock = read_lock_state();
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        let in_flight = self.db.host_operation_in_flight().await.unwrap_or(false);
        let lock_ok = !lock.locked && !retirement_pending && !in_flight;
        checks.push(serde_json::json!({
            "id": "lifecycle_lock",
            "ok": lock_ok,
            "locked": lock.locked,
            "retirementPending": retirement_pending,
            "hostOperationInFlight": in_flight,
        }));
        if !lock_ok {
            reasons.push(serde_json::json!({
                "code": "CONFLICT",
                "message": "Another lifecycle operation or worker retirement is in progress",
            }));
        }

        // 3. Free disk space
        let free_bytes = read_fs_free_bytes(Path::new("/var/lib/xpanel"))
            .or_else(|| read_fs_free_bytes(Path::new("/")))
            .unwrap_or(0);
        let disk_ok = free_bytes >= MIN_UPGRADE_FREE_BYTES;
        checks.push(serde_json::json!({
            "id": "disk_space",
            "ok": disk_ok,
            "freeBytes": free_bytes,
            "requiredBytes": MIN_UPGRADE_FREE_BYTES,
        }));
        if !disk_ok {
            reasons.push(serde_json::json!({
                "code": "PRECONDITION_FAILED",
                "message": "Insufficient free disk space for staged upgrade",
            }));
        }

        // 4. Active backup/restore transfers
        let active_transfers = self.count_active_transfers().await;
        let transfers_ok = active_transfers == 0;
        checks.push(serde_json::json!({
            "id": "active_transfers",
            "ok": transfers_ok,
            "activeTransfers": active_transfers,
        }));
        if !transfers_ok {
            reasons.push(serde_json::json!({
                "code": "CONFLICT",
                "message": "Active backup or restore transfers must finish before upgrading",
            }));
        }

        // 5. Trusted launcher key
        let trust = self.inspect_trust_material();
        let trust_ok = trust
            .get("publicKeyPresent")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        checks.push(serde_json::json!({
            "id": "launcher_trust",
            "ok": trust_ok,
            "publicKeyPath": self.launcher_pub_path.to_string_lossy(),
        }));
        if !trust_ok {
            reasons.push(serde_json::json!({
                "code": "PRECONDITION_FAILED",
                "message": "Lifecycle launcher verification key is not provisioned",
            }));
        }

        // 6. Socket-activated hello handshake
        let hello_res = self.send_hello().await;
        let mut qualification_json = serde_json::Value::Null;
        let ipc_ok = match hello_res {
            Ok(ref resp) => {
                if resp.binding.is_some() {
                    reasons.push(serde_json::json!({
                        "code": "CONFLICT",
                        "message": "Lifecycle worker already holds an active upgrade binding",
                    }));
                    false
                } else {
                    qualification_json = serde_json::to_value(&resp.qualification)
                        .unwrap_or(serde_json::Value::Null);
                    true
                }
            }
            Err(ref err) => {
                reasons.push(serde_json::json!({
                    "code": format!("{:?}", err.code),
                    "message": err.message,
                }));
                false
            }
        };
        checks.push(serde_json::json!({
            "id": "lifecycle_ipc",
            "ok": ipc_ok,
            "socket": self.upgrade_sock.to_string_lossy(),
        }));

        let enabled = reasons.is_empty();
        Ok(serde_json::json!({
            "ok": enabled,
            "observedAt": observed_at,
            "targetVersion": target_version,
            "expectedRevision": expected_revision,
            "currentRevision": revision,
            "checks": checks,
            "qualification": qualification_json,
            "start": {
                "enabled": enabled,
                "reasons": reasons,
            },
        }))
    }

    pub async fn start_upgrade(
        &self,
        target_version: &str,
        expected_revision: Option<&str>,
        confirm: &str,
        actor: &str,
    ) -> Result<serde_json::Value> {
        let target_version = target_version.trim();
        validate_semver(target_version)?;

        let expected_confirm = format!("upgrade {target_version}");
        if confirm.trim() != expected_confirm {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("Confirmation phrase must exactly match '{expected_confirm}'"),
            ));
        }

        let preflight = self.preflight(target_version, expected_revision).await?;
        let enabled = preflight
            .get("start")
            .and_then(|s| s.get("enabled"))
            .and_then(|e| e.as_bool())
            .unwrap_or(false);
        if !enabled {
            let reason_msg = preflight
                .get("start")
                .and_then(|s| s.get("reasons"))
                .and_then(|r| r.as_array())
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Upgrade preflight checks failed")
                .to_string();
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                reason_msg,
                &[("preflight", preflight)],
            ));
        }

        let hello = self.send_hello().await?;
        let identity = hello.identity.ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "Lifecycle worker ready response missing launcher identity",
            )
        })?;

        let upgrade_id = Uuid::new_v4().to_string();
        let job_id = Uuid::new_v4().to_string();
        let handoff_id = Uuid::new_v4().to_string();
        let fencing_token_num: u64 =
            u64::from_be_bytes(Uuid::new_v4().as_bytes()[..8].try_into().unwrap_or([0; 8])).max(1);
        let fencing_token = fencing_token_num.to_string();
        let reference_code = format!("UPG-{}", handoff_id[..8].to_ascii_uppercase());
        let request_fingerprint = sha256_hex(
            format!(
                "{}:{}:{}:{}",
                self.current_version,
                target_version,
                expected_revision.unwrap_or(""),
                job_id
            )
            .as_bytes(),
        );
        let now = now_iso_utc();

        let (summary, detail) = job_summary(
            &StoredMessage::new(
                "Upgrade xPanel from {from} to {to}",
                serde_json::json!({ "from": self.current_version, "to": target_version }),
            ),
            serde_json::json!({
                "upgradeId": upgrade_id,
                "handoffId": handoff_id,
                "targetVersion": target_version,
                "fromVersion": self.current_version,
                "preflight": preflight,
            }),
        );
        let job_record = DurableJobRecord {
            id: job_id.clone(),
            kind: "panel.upgrade".to_string(),
            reference_code: Some(reference_code.clone()),
            status: "queued".to_string(),
            actor: actor.to_string(),
            account_id: None,
            attempt: 1,
            max_attempts: 1,
            idempotency_key: Some(request_fingerprint.clone()),
            request_fingerprint: Some(request_fingerprint.clone()),
            summary,
            detail,
            checkpoint: None,
            fencing_token: Some(fencing_token_num),
            lease_owner: Some(identity.worker_id.clone()),
            lease_expires_at: None,
            needs_attention: false,
            cancel_requested: false,
            error: None,
            failure_class: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let (persisted_job, _) = self.db.enqueue_durable_job(job_record).await?;

        let binding = UpgradeBinding {
            job_id: job_id.clone(),
            request_fingerprint,
            reference_code: reference_code.clone(),
            worker_id: identity.worker_id,
            fencing_token: fencing_token.clone(),
        };

        if let Err(err) = self.send_dispatch(&binding).await {
            let mut failed_job = persisted_job;
            failed_job.status = "failed".to_string();
            failed_job.error = Some(err.message.clone());
            failed_job.failure_class = Some("dispatch".to_string());
            failed_job.updated_at = now_iso_utc();
            let _ = self.db.update_durable_job(failed_job).await;
            let mut audit_detail = BTreeMap::new();
            audit_detail.insert("upgradeId".to_string(), serde_json::json!(upgrade_id));
            audit_detail.insert("jobId".to_string(), serde_json::json!(job_id));
            audit_detail.insert("error".to_string(), serde_json::json!(err.message));
            let _ = self
                .db
                .append_audit(NewAuditEntry {
                    actor: actor.to_string(),
                    action: "panel.upgrade.dispatch".to_string(),
                    target: target_version.to_string(),
                    detail: audit_detail,
                    outcome: AuditOutcome::Denied,
                    principal_id: None,
                    ip: None,
                })
                .await;
            return Err(err);
        }

        let mut audit_detail = BTreeMap::new();
        audit_detail.insert("upgradeId".to_string(), serde_json::json!(upgrade_id));
        audit_detail.insert("handoffId".to_string(), serde_json::json!(handoff_id));
        audit_detail.insert("jobId".to_string(), serde_json::json!(job_id));
        audit_detail.insert(
            "referenceCode".to_string(),
            serde_json::json!(reference_code),
        );
        audit_detail.insert(
            "fromVersion".to_string(),
            serde_json::json!(self.current_version),
        );
        audit_detail.insert("toVersion".to_string(), serde_json::json!(target_version));
        let _ = self
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "panel.upgrade.dispatch".to_string(),
                target: target_version.to_string(),
                detail: audit_detail,
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await;

        let _ = atomic_write_json(
            &self.runtime_dir.join("last-upgrade-handoff.json"),
            &serde_json::json!({
                "handoffId": handoff_id,
                "upgradeId": upgrade_id,
                "jobId": job_id,
                "targetVersion": target_version,
                "fromVersion": self.current_version,
                "referenceCode": reference_code,
                "dispatchedAt": now_iso_utc(),
            }),
            0o600,
        );

        Ok(serde_json::json!({
            "accepted": true,
            "handoffId": handoff_id,
            "upgradeId": upgrade_id,
            "jobId": job_id,
            "targetVersion": target_version,
            "fromVersion": self.current_version,
            "referenceCode": reference_code,
            "fencingToken": fencing_token,
            "job": persisted_job,
        }))
    }

    pub async fn send_hello(&self) -> Result<UpgradeIpcResponse> {
        let nonce = Uuid::new_v4().to_string();
        let req = serde_json::json!({
            "kind": "hello",
            "nonce": nonce,
        });
        let resp = self.exchange_upgrade_ipc(&req, &nonce).await?;
        if resp.kind != "ready" {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Unexpected lifecycle hello response kind '{}'", resp.kind),
            ));
        }
        Ok(resp)
    }

    pub async fn send_dispatch(&self, binding: &UpgradeBinding) -> Result<UpgradeIpcResponse> {
        let nonce = Uuid::new_v4().to_string();
        let req = serde_json::json!({
            "kind": "dispatch",
            "nonce": nonce,
            "binding": binding,
        });
        let resp = self.exchange_upgrade_ipc(&req, &nonce).await?;
        if resp.kind != "accepted" {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                format!("Lifecycle worker rejected dispatch ({})", resp.kind),
            ));
        }
        Ok(resp)
    }

    async fn exchange_upgrade_ipc(
        &self,
        request: &serde_json::Value,
        expected_nonce: &str,
    ) -> Result<UpgradeIpcResponse> {
        verify_lifecycle_socket_dir(&self.upgrade_sock)?;
        let stream = timeout(
            Duration::from_millis(IPC_TIMEOUT_MS),
            UnixStream::connect(&self.upgrade_sock),
        )
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!(
                    "Timed out connecting to lifecycle socket {}",
                    self.upgrade_sock.display()
                ),
            )
        })?
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!(
                    "Lifecycle upgrade socket {} unavailable: {e}",
                    self.upgrade_sock.display()
                ),
            )
        })?;

        verify_root_socket_peer(&stream)?;

        let mut payload_line = serde_json::to_string(request).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed to serialize lifecycle IPC message: {e}"),
            )
        })?;
        payload_line.push('\n');
        if payload_line.len() > MAX_IPC_LINE_BYTES {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "Lifecycle IPC message exceeds 4096-byte frame limit",
            ));
        }

        let (reader_half, mut writer_half) = stream.into_split();
        timeout(
            Duration::from_millis(IPC_TIMEOUT_MS),
            writer_half.write_all(payload_line.as_bytes()),
        )
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "Lifecycle IPC write timed out",
            )
        })?
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("Lifecycle IPC write failed: {e}"),
            )
        })?;

        let line = read_bounded_ipc_line(
            reader_half,
            IPC_TIMEOUT_MS,
            "Lifecycle IPC read timed out",
            "Lifecycle IPC read failed",
        )
        .await?;

        let raw_val: serde_json::Value = serde_json::from_str(line.trim_end()).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Malformed lifecycle IPC JSON: {e}"),
            )
        })?;
        let resp: UpgradeIpcResponse = serde_json::from_value(raw_val.clone()).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Unexpected lifecycle IPC response shape: {e}"),
            )
        })?;

        if !constant_time_eq(resp.nonce.as_bytes(), expected_nonce.as_bytes()) {
            return Err(xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker response nonce mismatch",
            ));
        }
        if resp.kind == "error" {
            let msg = resp
                .error
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Lifecycle worker returned error");
            return Err(xpanel_err(ErrorCode::Conflict, msg));
        }

        self.verify_ipc_signature(&raw_val, resp.signature.as_deref())?;
        Ok(resp)
    }

    fn verify_ipc_signature(
        &self,
        raw_payload: &serde_json::Value,
        sig_b64: Option<&str>,
    ) -> Result<()> {
        let sig_b64 = sig_b64.ok_or_else(|| {
            xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker response missing Ed25519 signature",
            )
        })?;
        let sig_bytes = base64_decode(sig_b64).ok_or_else(|| {
            xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker response signature is invalid base64",
            )
        })?;
        if sig_bytes.len() != 64 {
            return Err(xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker signature length must be 64 bytes",
            ));
        }
        assert_root_owned_agent_path(&self.launcher_pub_path)?;

        let mut unsigned = raw_payload.clone();
        if let Some(obj) = unsigned.as_object_mut() {
            obj.remove("signature");
        }
        let canonical = canonical_json(&unsigned);
        let mut signed_msg = Vec::with_capacity(UPGRADE_IPC_PREFIX.len() + canonical.len());
        signed_msg.extend_from_slice(UPGRADE_IPC_PREFIX);
        signed_msg.extend_from_slice(canonical.as_bytes());

        verify_ed25519_openssl(&self.launcher_pub_path, &signed_msg, &sig_bytes)
    }

    async fn probe_operator_socket(&self) -> Result<serde_json::Value> {
        verify_lifecycle_socket_dir(&self.operator_sock)?;
        let stream = timeout(
            Duration::from_millis(2_500),
            UnixStream::connect(&self.operator_sock),
        )
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "Operator socket connect timed out",
            )
        })?
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("Operator socket unavailable: {e}"),
            )
        })?;

        verify_root_socket_peer(&stream)?;
        let nonce = Uuid::new_v4().to_string();
        let req = format!("{{\"kind\":\"status\",\"nonce\":\"{nonce}\"}}\n");
        let (reader_half, mut writer_half) = stream.into_split();
        timeout(
            Duration::from_millis(2_500),
            writer_half.write_all(req.as_bytes()),
        )
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "Operator socket write timed out",
            )
        })?
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("Operator socket write failed: {e}"),
            )
        })?;
        let line = read_bounded_ipc_line(
            reader_half,
            2_500,
            "Operator socket read timed out",
            "Operator socket read failed",
        )
        .await
        .map_err(|e| {
            if e.code == ErrorCode::PreconditionFailed {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "Invalid or empty operator status response",
                )
            } else {
                e
            }
        })?;
        serde_json::from_str(line.trim_end()).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Malformed operator JSON: {e}"),
            )
        })
    }

    async fn probe_availability(&self) -> serde_json::Value {
        if !self.launcher_pub_path.exists() {
            return serde_json::json!({
                "available": false,
                "reason": format!("Missing launcher verification key {}", self.launcher_pub_path.display()),
            });
        }
        match self.send_hello().await {
            Ok(resp) => serde_json::json!({
                "available": true,
                "workerId": resp.identity.map(|i| i.worker_id),
                "busy": resp.binding.is_some(),
            }),
            Err(err) => serde_json::json!({
                "available": false,
                "reason": err.message,
            }),
        }
    }

    async fn count_active_transfers(&self) -> usize {
        self.backups
            .view()
            .await
            .ok()
            .and_then(|v| {
                v.get("activeRuns")
                    .and_then(|a| a.as_array())
                    .map(|a| a.len())
            })
            .unwrap_or(0)
    }

    fn current_revision_tag(&self) -> Result<String> {
        let rev = self.state_store.get_revision()?;
        Ok(format!("{}:{rev}", self.current_version))
    }

    fn inspect_trust_material(&self) -> serde_json::Value {
        let pub_present = assert_root_owned_agent_path(&self.launcher_pub_path).is_ok();
        let pub_sha = fs::read(&self.launcher_pub_path)
            .ok()
            .map(|b| sha256_hex(&b));
        serde_json::json!({
            "publicKeyPresent": pub_present,
            "publicKeyPath": self.launcher_pub_path.to_string_lossy(),
            "publicKeySha256": pub_sha,
            "releasesDir": self.releases_dir.to_string_lossy(),
        })
    }

    /// Releases extracted on this host that are newer than the running one, newest first. The
    /// lifecycle worker verifies the signed inventory before it changes anything.
    pub(crate) fn staged_releases(&self) -> Vec<String> {
        staged_releases(&self.releases_dir, &self.current_version)
    }

    async fn read_lifecycle_logs(&self) -> serde_json::Value {
        let argv = vec![
            "/usr/bin/journalctl".to_string(),
            "-u".to_string(),
            "xpanel-lifecycle.service".to_string(),
            "-n".to_string(),
            "80".to_string(),
            "--no-pager".to_string(),
            "--output=short-iso".to_string(),
        ];
        match self.executor.run_command(&argv).await {
            Ok(out) if out.ok => {
                let lines: Vec<&str> = out.stdout.lines().collect();
                serde_json::json!({
                    "available": true,
                    "lines": lines,
                })
            }
            _ => serde_json::json!({
                "available": false,
                "lines": [],
            }),
        }
    }
}

fn staged_releases(releases_dir: &Path, current: &str) -> Vec<String> {
    let Some(current) = version(current) else {
        return Vec::new();
    };
    let mut staged: Vec<_> = fs::read_dir(releases_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("release-manifest.json").is_file())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            Some((version(&name).filter(|v| *v > current)?, name))
        })
        .collect();
    staged.sort_by(|a, b| b.cmp(a));
    staged.into_iter().map(|(_, name)| name).collect()
}

fn verify_lifecycle_socket_dir(sock_path: &Path) -> Result<()> {
    let parent = sock_path.parent().ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "Lifecycle socket path has no parent directory",
        )
    })?;
    let meta = fs::symlink_metadata(parent).map_err(|e| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!(
                "Lifecycle socket directory {} unavailable: {e}",
                parent.display()
            ),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "Lifecycle socket directory {} must be a real directory",
                parent.display()
            ),
        ));
    }
    if meta.uid() != 0 {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "Lifecycle socket directory {} must be owned by root",
                parent.display()
            ),
        ));
    }
    let mode = meta.permissions().mode() & 0o777;
    if (mode & 0o077) != 0 {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "Lifecycle socket directory {} must deny group/world access (got {mode:o})",
                parent.display()
            ),
        ));
    }
    if let Ok(sock_meta) = fs::symlink_metadata(sock_path)
        && (sock_meta.uid() != 0 || sock_meta.gid() != 0)
    {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "Lifecycle socket {} must be owned by root:root",
                sock_path.display()
            ),
        ));
    }
    Ok(())
}

fn verify_root_socket_peer(stream: &UnixStream) -> Result<()> {
    let cred = xpanel_peer_identity::get_socket_peer_cred(stream.as_raw_fd()).map_err(|e| {
        xpanel_err(
            ErrorCode::Forbidden,
            format!("Failed to inspect lifecycle socket peer credentials: {e}"),
        )
    })?;
    if cred.uid != 0 || cred.gid != 0 || cred.pid == 0 {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "Lifecycle socket peer credentials rejected (uid={}, gid={}, pid={})",
                cred.uid, cred.gid, cred.pid
            ),
        ));
    }
    Ok(())
}

fn verify_ed25519_openssl(pub_path: &Path, message: &[u8], signature: &[u8]) -> Result<()> {
    let dir = PathBuf::from(format!("/run/xpanel/verify-{}", Uuid::new_v4()));
    let scratch_dir = if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        dir
    } else {
        let fallback = std::env::temp_dir().join(format!("xpanel-verify-{}", Uuid::new_v4()));
        fs::create_dir_all(&fallback).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed to create signature verification scratch dir: {e}"),
            )
        })?;
        let _ = fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700));
        fallback
    };

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(scratch_dir.clone());

    let msg_path = scratch_dir.join("msg.bin");
    let sig_path = scratch_dir.join("sig.bin");
    write_private_file(&msg_path, message)?;
    write_private_file(&sig_path, signature)?;

    let out = std::process::Command::new("/usr/bin/openssl")
        .env_clear()
        .arg("pkeyutl")
        .arg("-verify")
        .arg("-pubin")
        .arg("-inkey")
        .arg(pub_path)
        .arg("-rawin")
        .arg("-in")
        .arg(&msg_path)
        .arg("-sigfile")
        .arg(&sig_path)
        .output()
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed to execute /usr/bin/openssl for signature verification: {e}"),
            )
        })?;

    if !out.status.success() {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "Lifecycle worker Ed25519 signature verification failed",
        ));
    }
    Ok(())
}

fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed creating {}: {e}", path.display()),
            )
        })?;
    file.write_all(data).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed writing {}: {e}", path.display()),
        )
    })?;
    Ok(())
}

/// Deterministic canonical JSON serialization matching `canonicalJson()`.
pub fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => {
            serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
        }
        serde_json::Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&String, &serde_json::Value> = map.iter().collect();
            let mut parts = Vec::with_capacity(sorted.len());
            for (k, v) in sorted {
                let k_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
                parts.push(format!("{k_json}:{}", canonical_json(v)));
            }
            format!("{{{}}}", parts.join(","))
        }
    }
}

pub fn validate_semver(version: &str) -> Result<()> {
    if version.is_empty() || version.len() > 64 {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Target version must be a valid semantic version string",
        ));
    }
    let core = version.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts.next();
    let minor = parts.next();
    let patch = parts.next();
    if parts.next().is_some()
        || [major, minor, patch]
            .into_iter()
            .any(|p| p.is_none_or(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit())))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("Invalid semantic version '{version}'"),
        ));
    }
    for rest in version[core.len()..].bytes() {
        if !(rest.is_ascii_alphanumeric() || matches!(rest, b'-' | b'+' | b'.')) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("Invalid characters in semantic version '{version}'"),
            ));
        }
    }
    Ok(())
}

fn read_lock_state() -> LifecycleLockState {
    read_json_if_exists::<LifecycleLockState>(Path::new(DEFAULT_LIFECYCLE_LOCK_PATH))
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn read_current_panel_version() -> Option<String> {
    for candidate in [
        "/opt/xpanel/package.json",
        "/opt/xpanel/VERSION",
        "/etc/xpanel/version",
    ] {
        if let Ok(text) = fs::read_to_string(candidate) {
            let trimmed = text.trim();
            if candidate.ends_with(".json") {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
                    && let Some(ver) = val.get("version").and_then(|v| v.as_str())
                {
                    return Some(ver.to_string());
                }
            } else if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_os_summary() -> serde_json::Value {
    let mut info = BTreeMap::new();
    if let Ok(content) = fs::read_to_string("/etc/os-release") {
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                info.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
            }
        }
    }
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string());
    serde_json::json!({
        "id": info.get("ID"),
        "versionId": info.get("VERSION_ID"),
        "prettyName": info.get("PRETTY_NAME"),
        "arch": std::env::consts::ARCH,
        "kernel": kernel,
    })
}

fn read_fs_free_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    let c_path = CString::new(path.as_os_str().to_string_lossy().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some((stat.f_bavail as u64).saturating_mul(frsize))
}

async fn read_bounded_ipc_line<R: AsyncRead + Unpin>(
    reader_half: R,
    timeout_ms: u64,
    timeout_msg: &str,
    read_err_prefix: &str,
) -> Result<String> {
    let mut reader = BufReader::new(reader_half.take((MAX_IPC_LINE_BYTES + 1) as u64));
    let mut line = String::new();
    let n = timeout(
        Duration::from_millis(timeout_ms),
        reader.read_line(&mut line),
    )
    .await
    .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, timeout_msg))?
    .map_err(|e| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("{read_err_prefix}: {e}"),
        )
    })?;
    if n == 0 || line.len() > MAX_IPC_LINE_BYTES || !line.ends_with('\n') {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "Invalid or empty response from lifecycle worker",
        ));
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::{MAX_IPC_LINE_BYTES, read_bounded_ipc_line, staged_releases};

    #[test]
    fn staged_releases_are_the_newer_extracted_ones_newest_first() {
        let dir = crate::test_dir::TestDir::new("xpanel-releases");
        for name in ["0.1.9", "0.1.10", "0.2.0", "0.1.8", "0.3.0-rc1", "notes"] {
            let root = dir.join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("release-manifest.json"), "{}").unwrap();
        }
        // An extraction that has not finished writes its manifest last.
        std::fs::create_dir(dir.join("0.4.0")).unwrap();
        assert_eq!(staged_releases(&dir, "0.1.9"), ["0.2.0", "0.1.10"]);
        assert!(staged_releases(&dir, "unknown").is_empty());
    }

    #[tokio::test]
    async fn read_bounded_ipc_line_rejects_oversized_frame() {
        let oversized = vec![b'x'; MAX_IPC_LINE_BYTES + 1024];
        let err = read_bounded_ipc_line(std::io::Cursor::new(oversized), 500, "timeout", "read")
            .await
            .unwrap_err();
        assert_eq!(err.code, xpanel_core::ErrorCode::PreconditionFailed);

        let valid = b"{\"kind\":\"ok\"}\n".to_vec();
        let ok = read_bounded_ipc_line(std::io::Cursor::new(valid), 500, "timeout", "read")
            .await
            .unwrap();
        assert_eq!(ok, "{\"kind\":\"ok\"}\n");
    }
}
