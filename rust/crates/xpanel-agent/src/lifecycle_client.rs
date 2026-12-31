use std::collections::BTreeMap;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::host_jobs::job_summary;
use ed25519_dalek::pkcs8::DecodePublicKey;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;
use uuid::Uuid;
use xpanel_core::{AuditOutcome, ErrorCode, Result, StoredMessage, msgid};
use xpanel_db::NewAuditEntry;
use xpanel_lifecycle::transition::{LifecyclePaths, TransitionJournal, newest_journals};
use xpanel_state::update_policy::version;

use crate::crypto_util::{base64_decode, constant_time_eq, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::peer_auth::assert_root_owned_agent_file;
use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_millis_utc, now_iso_utc};
use crate::state_store::{atomic_write_json, read_json_if_exists};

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
pub const UPGRADE_JOB: &str = "panel.upgrade";
/// How many changes of the release the history names.
const HISTORY_LIMIT: usize = 25;

/// A change of the release: an upgrade, or a way back to an older release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeRecord {
    pub id: String,
    pub from_version: String,
    pub to_version: String,
    /// The state of a job; a change that failed left the release it began with.
    pub status: String,
    pub error: Option<String>,
    /// Who asked for it in the panel; none for a change from the command line.
    pub actor: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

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
    pub db: Arc<dyn AgentDbPort>,
    pub executor: Arc<LinuxHostExecutor>,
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
    pub fn new(
        upgrade_sock: PathBuf,
        operator_sock: PathBuf,
        launcher_pub_path: PathBuf,
        releases_dir: PathBuf,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
    ) -> Self {
        let current_version = xpanel_os::panel_release::version();
        Self {
            upgrade_sock,
            operator_sock,
            launcher_pub_path,
            releases_dir,
            db,
            executor,
            current_version,
            runtime_dir: PathBuf::from("/run/xpanel"),
        }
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
        // A change of the accounts' settings leaves an opened page right: the release decides.
        let revision = &self.current_version;
        let schema_version = self
            .db
            .current_schema_version()
            .await
            .unwrap_or(xpanel_db::OPERATIONAL_SCHEMA_VERSION);
        let free_path = Path::new("/var/lib/xpanel");
        let free_bytes =
            read_fs_free_bytes(free_path).or_else(|| read_fs_free_bytes(Path::new("/")));
        let active_transfers = self.active_transfers().await?.len();
        let lock = read_lock_state();
        let maintenance =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_MAINTENANCE_PATH))
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({ "active": false }));
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        let last_upgrade = self.upgrade_history().await?.into_iter().next();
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
            "trust": trust,
            "channel": crate::release_channel::view(
                &crate::site_software::CatalogPaths::default(),
                &self.current_version,
                &staged,
            ),
            "staged": staged,
            "updater": read_json_if_exists::<serde_json::Value>(Path::new(crate::updater::UPDATER_LEDGER))
                .ok()
                .flatten(),
            "availability": availability,
        }))
    }

    pub async fn upgrade_status(&self) -> Result<serde_json::Value> {
        let observed_at = now_iso_millis_utc();
        let revision = &self.current_version;
        let lock = read_lock_state();
        let maintenance =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_MAINTENANCE_PATH))
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({ "active": false }));
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        let history = self.upgrade_history().await?;
        let progress =
            read_json_if_exists::<serde_json::Value>(Path::new(DEFAULT_LIFECYCLE_PROGRESS_PATH))
                .ok()
                .flatten();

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
            "latest": history.first(),
            "history": history,
            "progress": operator_live.as_ref().and_then(|v| v.get("progress")).cloned().or(progress),
            "logs": logs,
        }))
    }

    async fn upgrade_history(&self) -> Result<Vec<UpgradeRecord>> {
        let jobs = self
            .db
            .list_durable_jobs(Some(UPGRADE_JOB), None, HISTORY_LIMIT)
            .await?;
        let journals = newest_journals(&LifecyclePaths::default(), HISTORY_LIMIT);
        Ok(upgrade_history(journals, jobs))
    }

    pub async fn preflight(
        &self,
        target_version: &str,
        expected_revision: Option<&str>,
    ) -> Result<serde_json::Value> {
        let target_version = target_version.trim();
        validate_semver(target_version)?;

        let observed_at = now_iso_millis_utc();
        let revision = &self.current_version;
        let mut reasons: Vec<serde_json::Value> = Vec::new();
        let mut checks: Vec<serde_json::Value> = Vec::new();

        // 1. Expected revision match
        let rev_ok = match expected_revision {
            Some(exp) if !exp.trim().is_empty() => exp.trim() == revision.as_str(),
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
                "message": msgid("the panel changed since this page was opened; reload it and check again"),
            }));
        }

        let newer = version(target_version) > version(&self.current_version);
        checks.push(serde_json::json!({
            "id": "newer_release",
            "ok": newer,
            "current": self.current_version,
        }));
        if !newer {
            reasons.push(serde_json::json!({
                "code": "PRECONDITION_FAILED",
                "message": "An update leads only to a newer release; this command goes back to an older one: xpanel-ctl rollback-release",
            }));
        }

        let staged = self.staged_releases().iter().any(|v| v == target_version);
        checks.push(serde_json::json!({ "id": "release_staged", "ok": staged }));
        if newer && !staged {
            reasons.push(serde_json::json!({
                "code": "PRECONDITION_FAILED",
                "message": msgid("this release is not on the server; fetch it first with xwhmapi update fetch, or extract its signed archive there: xpanel-ctl release extract --archive <archive> --manifest <manifest> --sha256 <digest> --hmac-key-file /etc/xpanel/release-hmac.key --keys-file /etc/xpanel/release-keys.json --dest /opt/xpanel/releases/<version>"),
            }));
        }

        // 2. Lock / retirement / maintenance
        let lock = read_lock_state();
        let retirement_pending = Path::new(DEFAULT_LIFECYCLE_RETIREMENT_PATH).exists();
        // A job list that cannot be read may hide a running one.
        let in_flight = self.db.host_operation_in_flight().await.unwrap_or(true);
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
                "message": msgid("another upgrade or package task is running; check again when it has ended"),
            }));
        }

        // 3. Free disk space
        let free_bytes = read_fs_free_bytes(Path::new("/var/lib/xpanel"))
            .or_else(|| read_fs_free_bytes(Path::new("/")))
            .unwrap_or(0);
        // The update keeps a copy of the control database until the next one.
        let required_bytes = ["", "-wal"]
            .iter()
            .filter_map(|end| {
                std::fs::metadata(format!("{}{end}", crate::DEFAULT_CONTROL_DB_PATH)).ok()
            })
            .fold(MIN_UPGRADE_FREE_BYTES, |sum, meta| sum + meta.len());
        let disk_ok = free_bytes >= required_bytes;
        checks.push(serde_json::json!({
            "id": "disk_space",
            "ok": disk_ok,
            "freeBytes": free_bytes,
            "requiredBytes": required_bytes,
        }));
        if !disk_ok {
            reasons.push(serde_json::json!({
                "code": "PRECONDITION_FAILED",
                "message": msgid("there is not enough free disk space for the upgrade"),
            }));
        }

        // 4. Backups, restores and other jobs a restart cuts
        let active_transfers = self.active_transfers().await?;
        checks.push(serde_json::json!({
            "id": "active_transfers",
            "ok": active_transfers.is_empty(),
            "activeTransfers": active_transfers.len(),
        }));
        if let Some(job) = active_transfers.first() {
            reasons.push(serde_json::json!({
                "code": "CONFLICT",
                "message": format!("wait for this job to end, or stop it, before you upgrade: {job}"),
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
                "message": msgid("the key that checks a release is missing on this server"),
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
                        "message": msgid("the service that installs a release already works on another upgrade"),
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
        actor: &str,
    ) -> Result<serde_json::Value> {
        let target_version = target_version.trim();
        validate_semver(target_version)?;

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
            kind: UPGRADE_JOB.to_string(),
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
        let sig_bytes: [u8; 64] = sig_bytes.try_into().map_err(|_| {
            xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker signature length must be 64 bytes",
            )
        })?;
        assert_root_owned_agent_file(&self.launcher_pub_path)?;

        let mut unsigned = raw_payload.clone();
        if let Some(obj) = unsigned.as_object_mut() {
            obj.remove("signature");
        }
        let canonical = canonical_json(&unsigned);
        let mut signed_msg = Vec::with_capacity(UPGRADE_IPC_PREFIX.len() + canonical.len());
        signed_msg.extend_from_slice(UPGRADE_IPC_PREFIX);
        signed_msg.extend_from_slice(canonical.as_bytes());

        verify_worker_signature(&self.launcher_pub_path, &signed_msg, &sig_bytes)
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

    /// What the running jobs that an upgrade would cut are called.
    async fn active_transfers(&self) -> Result<Vec<String>> {
        Ok(crate::job_progress::running(self.db.as_ref())
            .await?
            .into_iter()
            .filter(|job| xpanel_db::repos::jobs::is_cut_by_a_restart(&job.kind))
            .map(|job| job.summary.unwrap_or(job.kind))
            .collect())
    }

    /// The publisher key an upgrade is checked against, and where it lies.
    fn inspect_trust_material(&self) -> serde_json::Value {
        let pub_present = assert_root_owned_agent_file(&self.launcher_pub_path).is_ok();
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

/// The changes of the release, newest first. Each one that began has a journal, wherever it was
/// asked for. One the panel asked for has a job under the same id too: it names who asked, and it
/// alone tells of a change that was refused before it began.
fn upgrade_history(
    journals: Vec<TransitionJournal>,
    jobs: Vec<DurableJobRecord>,
) -> Vec<UpgradeRecord> {
    let mut changes: BTreeMap<String, UpgradeRecord> = jobs
        .into_iter()
        .map(|job| {
            let version = |key: &str| job.detail[key].as_str().unwrap_or_default().to_owned();
            let open = matches!(job.status.as_str(), "queued" | "running");
            let record = UpgradeRecord {
                id: job.id.clone(),
                from_version: version("fromVersion"),
                to_version: version("targetVersion"),
                status: job.status,
                error: job.error,
                actor: Some(job.actor),
                created_at: job.created_at,
                finished_at: (!open).then_some(job.updated_at),
            };
            (job.id, record)
        })
        .collect();
    for journal in journals {
        let job = changes.remove(&journal.operation_id);
        let ended = journal.phase == "published";
        let undone = journal.selected.as_deref() == Some("previous");
        let (actor, reason) = job.map_or((None, None), |job| (job.actor, job.error));
        let record = UpgradeRecord {
            id: journal.operation_id.clone(),
            from_version: journal.previous_version,
            to_version: journal.target_version,
            status: match (ended, undone) {
                (false, _) => "running",
                (true, true) => "failed",
                (true, false) => "succeeded",
            }
            .to_owned(),
            // The journals of older releases do not hold the reason.
            error: journal.error.or(reason).filter(|_| ended && undone),
            actor,
            created_at: journal.created_at,
            finished_at: ended.then_some(journal.updated_at),
        };
        changes.insert(journal.operation_id, record);
    }
    let mut history: Vec<_> = changes.into_values().collect();
    history.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    history.truncate(HISTORY_LIMIT);
    history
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

fn verify_worker_signature(pub_path: &Path, message: &[u8], signature: &[u8; 64]) -> Result<()> {
    let key = fs::read_to_string(pub_path)
        .ok()
        .and_then(|pem| VerifyingKey::from_public_key_pem(&pem).ok())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "The lifecycle worker's public key {} could not be read",
                    pub_path.display()
                ),
            )
        })?;
    key.verify_strict(message, &Signature::from_bytes(signature))
        .map_err(|_| {
            xpanel_err(
                ErrorCode::Forbidden,
                "Lifecycle worker Ed25519 signature verification failed",
            )
        })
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
    use super::*;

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

    #[test]
    fn the_history_names_each_change_of_the_release_with_its_result_and_reason() {
        let job = |id: &str, status: &str, error: Option<&str>, at: &str| -> DurableJobRecord {
            serde_json::from_value(serde_json::json!({
                "id": id, "kind": UPGRADE_JOB, "status": status, "actor": "root", "error": error,
                "detail": { "fromVersion": "0.1.9", "targetVersion": "0.1.10" },
                "createdAt": at, "updatedAt": at,
            }))
            .unwrap()
        };
        let journal = |id: &str, phase: &str, selected: &str, error: Option<&str>, at: &str| {
            serde_json::from_value::<TransitionJournal>(serde_json::json!({
                "schemaVersion": 2, "kind": "xpanel-installation-transition", "operationId": id,
                "phase": phase, "selected": selected, "previousVersion": "0.1.9",
                "previousTarget": "", "targetVersion": "0.1.10", "targetRoot": "",
                "targetArchiveSha256": "", "targetManifestSha256": "", "dbBackupPath": "",
                "dbBackupSha256": "", "error": error, "createdAt": at, "updatedAt": at,
            }))
            .unwrap()
        };
        let journals = vec![
            journal("open", "publishing", "target", None, "7"),
            // The job's end was not saved yet, or was saved as cut: the journal knows better.
            journal("done", "published", "target", None, "6"),
            journal("shell", "published", "previous", Some("no answer"), "4"),
            // An older release undid this one and kept the reason in the job alone.
            journal("undone", "published", "previous", None, "3"),
        ];
        let jobs = vec![
            job("open", "running", None, "7"),
            job("done", "failed", Some("cut"), "6"),
            job("refused", "failed", Some("nginx refused"), "5"),
            job("undone", "failed", Some("no start"), "3"),
        ];
        let history = upgrade_history(journals, jobs);
        assert!(
            history
                .iter()
                .all(|c| (c.from_version.as_str(), c.to_version.as_str()) == ("0.1.9", "0.1.10"))
        );
        let told: Vec<_> = history
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.status.as_str(),
                    c.error.as_deref(),
                    c.actor.as_deref(),
                    c.finished_at.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                ("open", "running", None, Some("root"), None),
                ("done", "succeeded", None, Some("root"), Some("6")),
                (
                    "refused",
                    "failed",
                    Some("nginx refused"),
                    Some("root"),
                    Some("5")
                ),
                ("shell", "failed", Some("no answer"), None, Some("4")),
                (
                    "undone",
                    "failed",
                    Some("no start"),
                    Some("root"),
                    Some("3")
                ),
            ]
        );
    }

    #[tokio::test]
    async fn an_upgrade_waits_for_a_running_backup_and_names_it() {
        use crate::job_progress::{JobSpec, TrackedJobs};
        let root = crate::test_dir::TestDir::new("xpanel-upgrade-check");
        let db: Arc<dyn AgentDbPort> = Arc::new(crate::db_adapter::SqliteAgentDb::from_db(
            xpanel_db::Db::open_test().unwrap(),
            None,
        ));
        let client = LifecycleClient::new(
            root.join("upgrade.sock"),
            root.join("operator.sock"),
            root.join("pub"),
            root.join("releases"),
            db.clone(),
            Arc::new(LinuxHostExecutor::default()),
        );
        let transfers = async || {
            let view = client.preflight("9.9.9", None).await.unwrap();
            let check = view["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == "active_transfers")
                .unwrap()
                .clone();
            (check, view["start"]["reasons"].to_string())
        };
        assert_eq!(transfers().await.0["ok"], true);
        let absent = "this release is not on the server";
        assert!(transfers().await.1.contains(absent));
        let release = root.join("releases/9.9.9");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join("release-manifest.json"), "{}").unwrap();
        assert!(!transfers().await.1.contains(absent));
        // The release decides whether an opened page is old, not a change of an account.
        let shown = client.observe_upgrade().await.unwrap()["revision"].clone();
        for (page, fits) in [(shown.as_str().unwrap(), true), ("0.0.1", false)] {
            let view = client.preflight("9.9.9", Some(page)).await.unwrap();
            let of = |c: &&serde_json::Value| c["id"] == "expected_revision";
            let check = view["checks"].as_array().unwrap().iter().find(of);
            assert_eq!(check.unwrap()["ok"], fits, "{page}");
        }
        for kind in ["system.packages.release", "backup.run"] {
            let spec = JobSpec {
                kind,
                account_id: None,
                actor: "root".to_owned(),
                summary: "Back up 360 accounts".to_owned(),
                steps: &["archive"],
                cancellable: true,
            };
            TrackedJobs::new(db.clone())
                .start(spec, std::future::pending())
                .await
                .unwrap();
            let (check, reasons) = transfers().await;
            let cut = kind == "backup.run";
            assert_eq!(
                (&check["ok"], &check["activeTransfers"]),
                (&(!cut).into(), &u8::from(cut).into())
            );
            assert_eq!(reasons.contains("Back up 360 accounts"), cut, "{reasons}");
        }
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
