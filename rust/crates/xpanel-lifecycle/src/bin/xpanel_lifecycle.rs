//! Socket-activated lifecycle coordinator daemon (`xpanel-lifecycle`).
//!
//! Adopts `LISTEN_FDS=2` (`fd 3 = upgrade.sock`, `fd 4 = operator.sock`) when
//! `LISTEN_PID == getpid()`, enforces `SO_PEERCRED` (`uid == 0, gid == 0`), speaks
//! the `xpanel-upgrade-ipc-v1\0` Ed25519-signed JSON-line protocol matching
//! `xpanel-agent/src/lifecycle_client.rs`, and exits cleanly (`0`) after `15s`
//! idle grace (`0 MB` idle RSS).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigHandler, Signal, signal};
use pkcs8::DecodePrivateKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use xpanel_db::Db;
use xpanel_db::repos::jobs::{JobStatus, get_job};
use xpanel_lifecycle::error::{LifecycleError, Result};
use xpanel_lifecycle::transition::{
    self, ArtifactInput, LifecyclePaths, ensure_dir_mode, now_iso_utc, recover, rollback,
    sha256_bytes, status, upgrade,
};
use xpanel_lifecycle::trust;

pub const UPGRADE_IPC_PREFIX: &[u8] = b"xpanel-upgrade-ipc-v1\0";
pub const MAX_IPC_LINE_BYTES: usize = 4096;
pub const DEFAULT_IDLE_GRACE_MS: u64 = 15_000;
pub const SOCKET_IO_TIMEOUT_MS: u64 = 10_000;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub paths: LifecyclePaths,
    pub socket_dir: PathBuf,
    pub idle_grace: Duration,
    pub expected_uid: u32,
    pub enforce_root_key_trust: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        let idle_ms = std::env::var("XPANEL_LIFECYCLE_IDLE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_IDLE_GRACE_MS);
        let socket_dir = std::env::var("XPANEL_LIFECYCLE_SOCKET_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(transition::DEFAULT_LIFECYCLE_RUNTIME_DIR));
        Self {
            paths: LifecyclePaths::default(),
            socket_dir,
            idle_grace: Duration::from_millis(idle_ms),
            expected_uid: 0,
            enforce_root_key_trust: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeBinding {
    job_id: String,
    request_fingerprint: String,
    reference_code: String,
    worker_id: String,
    fencing_token: String,
}

struct DaemonState {
    config: DaemonConfig,
    worker_id: String,
    operation_in_flight: AtomicBool,
    active_connections: AtomicUsize,
    used_jobs: Mutex<HashSet<String>>,
    active_upgrade_id: Mutex<Option<String>>,
    last_activity: Mutex<Instant>,
}

impl DaemonState {
    fn touch(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    fn idle_elapsed(&self) -> Duration {
        self.last_activity
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO)
    }
}

struct ConnectionGuard {
    state: Arc<DaemonState>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.state.active_connections.fetch_sub(1, Ordering::SeqCst);
        self.state.touch();
    }
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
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

fn sign_ipc_payload(unsigned: &serde_json::Value, signing_key: &SigningKey) -> String {
    let mut clean = unsigned.clone();
    if let Some(obj) = clean.as_object_mut() {
        obj.remove("signature");
    }
    let canonical = canonical_json(&clean);
    let mut msg = Vec::with_capacity(UPGRADE_IPC_PREFIX.len() + canonical.len());
    msg.extend_from_slice(UPGRADE_IPC_PREFIX);
    msg.extend_from_slice(canonical.as_bytes());
    let sig = signing_key.sign(&msg);
    B64.encode(sig.to_bytes())
}

fn load_signing_key(config: &DaemonConfig) -> Result<SigningKey> {
    let key_path = config.paths.launcher_key_path();
    let pem = if config.enforce_root_key_trust {
        trust::verify_trusted_file(&key_path, 4096, Some(0o600), None)?;
        fs::read_to_string(&key_path)
            .map_err(|e| LifecycleError::io(format!("read {}", key_path.display()), e))?
    } else {
        fs::read_to_string(&key_path)
            .map_err(|e| LifecycleError::io(format!("read {}", key_path.display()), e))?
    };
    SigningKey::from_pkcs8_pem(&pem).map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_SIGNING_KEY_INVALID",
            format!("invalid Ed25519 launcher key: {e}"),
        )
    })
}

fn read_proc_start_ticks() -> String {
    let Ok(stat) = fs::read_to_string("/proc/self/stat") else {
        return "1".to_string();
    };
    let Some(rparen) = stat.rfind(')') else {
        return "1".to_string();
    };
    stat[rparen + 2..]
        .split_whitespace()
        .nth(19)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("1")
        .to_string()
}

fn read_boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| Uuid::nil().to_string())
}

fn read_coordinator_receipt_sha(paths: &LifecyclePaths) -> String {
    let p = paths.coordinator_path();
    fs::read(&p)
        .map(|b| sha256_bytes(&b))
        .unwrap_or_else(|_| "0".repeat(64))
}

fn build_identity_json(state: &DaemonState) -> serde_json::Value {
    serde_json::json!({
        "workerId": state.worker_id,
        "pid": std::process::id() as u64,
        "start": read_proc_start_ticks(),
        "bootId": read_boot_id(),
        "receiptSha256": read_coordinator_receipt_sha(&state.config.paths),
    })
}

fn build_qualification_json(state: &DaemonState) -> serde_json::Value {
    let observed_at = now_iso_utc();
    let digest_input = format!(
        "{}:{}:{}",
        state.worker_id,
        read_coordinator_receipt_sha(&state.config.paths),
        observed_at
    );
    let mut hasher = Sha256::new();
    hasher.update(digest_input.as_bytes());
    let digest = hex::encode(hasher.finalize());
    serde_json::json!({
        "digest": digest,
        "observedAt": observed_at,
    })
}

/// Only root speaks to the coordinator. Its group says nothing more: the agent that asks for an
/// upgrade runs as root with the group `xpanel-agent`.
fn verify_peer_credentials(stream: &UnixStream, config: &DaemonConfig) -> Result<()> {
    let cred = xpanel_peer_identity::get_socket_peer_cred(stream.as_raw_fd()).map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_PEER_CRED_FAILED",
            format!("SO_PEERCRED failed: {e}"),
        )
    })?;
    if cred.uid != config.expected_uid || cred.pid <= 0 {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_PEER_REJECTED",
            format!(
                "unauthorized peer credentials (uid={}, gid={}, pid={})",
                cred.uid, cred.gid, cred.pid
            ),
        ));
    }
    Ok(())
}

fn read_bounded_json_line(stream: &UnixStream) -> Result<serde_json::Value> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(SOCKET_IO_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(SOCKET_IO_TIMEOUT_MS)));

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| LifecycleError::io("read IPC request line", e))?;
    if n == 0 || line.len() > MAX_IPC_LINE_BYTES || line.contains('\r') {
        return Err(LifecycleError::usage(
            "UPGRADE_IPC_FRAME_INVALID",
            "IPC frame empty, oversized, or malformed",
        ));
    }
    serde_json::from_str(line.trim_end())
        .map_err(|e| LifecycleError::json("parse IPC JSON request", e))
}

fn write_json_line(stream: &mut UnixStream, value: &serde_json::Value) -> Result<()> {
    let mut line = serde_json::to_string(value)
        .map_err(|e| LifecycleError::json("serialize IPC JSON response", e))?;
    line.push('\n');
    if line.len() > MAX_IPC_LINE_BYTES {
        return Err(LifecycleError::prerequisite(
            "UPGRADE_IPC_RESPONSE_TOO_LARGE",
            "IPC response exceeds 4096 bytes",
        ));
    }
    stream
        .write_all(line.as_bytes())
        .map_err(|e| LifecycleError::io("write IPC response", e))?;
    stream
        .flush()
        .map_err(|e| LifecycleError::io("flush IPC response", e))?;
    Ok(())
}

fn execute_upgrade_binding(paths: &LifecyclePaths, binding: &UpgradeBinding) {
    let id = &binding.job_id;
    match run_upgrade_job(paths, id) {
        Ok(message) => save_job(paths, id, JobStatus::Succeeded, Some(&message), None),
        Err(err) => {
            eprintln!("xpanel-lifecycle: the upgrade job {id} failed: {err}");
            let text = err.to_string();
            // The code is for the log; the job shows the reason in the reader's language.
            let reason = text.strip_prefix(&format!("{}: ", err.code()));
            save_job(
                paths,
                id,
                JobStatus::Failed,
                None,
                Some(reason.unwrap_or(&text)),
            );
        }
    }
}

/// Saves the state of an open upgrade job. It writes the row itself: the job repository refuses a
/// schema newer than its own, which is what a finished upgrade leaves to this older coordinator.
fn save_job(
    paths: &LifecyclePaths,
    id: &str,
    status: JobStatus,
    summary: Option<&str>,
    error: Option<&str>,
) {
    let ended = status != JobStatus::Running;
    // Opened each time: a failed migration can replace control.db during recovery.
    let saved = Db::open_pre_migration(&paths.control_db).and_then(|db| {
        db.transaction(|tx| {
            tx.execute(
                "UPDATE jobs SET status = ?1, summary = COALESCE(?2, summary), error = ?3,
                        progress = CASE WHEN ?1 = 'succeeded' THEN 100 ELSE progress END,
                        started_at = COALESCE(started_at, ?4), updated_at = ?4,
                        finished_at = CASE WHEN ?5 THEN ?4 END
                 WHERE id = ?6 AND status IN ('queued', 'running')",
                rusqlite::params![status.as_str(), summary, error, now_iso_utc(), ended, id],
            )
            .map_err(|e| {
                xpanel_core::XpanelError::new(
                    xpanel_core::ErrorCode::PreconditionFailed,
                    e.to_string(),
                )
            })
        })
    });
    match saved {
        Ok(1) => {}
        Ok(_) => eprintln!("xpanel-lifecycle: the upgrade job {id} is not open any more"),
        Err(err) => eprintln!("xpanel-lifecycle: the upgrade job {id} was not saved: {err}"),
    }
}

/// Runs the upgrade a job asks for and answers its message.
fn run_upgrade_job(paths: &LifecyclePaths, job_id: &str) -> Result<String> {
    let db = Db::open_pre_migration(&paths.control_db)?;
    let job = get_job(&db, job_id)?.ok_or_else(|| {
        LifecycleError::prerequisite("UPGRADE_JOB_MISSING", "upgrade job not found in DB")
    })?;
    let target_version = job
        .detail
        .get("targetVersion")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let artifact = job.detail.get("artifact").and_then(|a| {
        Some(ArtifactInput {
            path: PathBuf::from(a.get("path")?.as_str()?),
            expected_archive_sha256: a.get("expectedArchiveSha256")?.as_str()?.to_string(),
            signing_key_path: PathBuf::from(a.get("signingKeyPath")?.as_str()?),
            key_id: a.get("keyId")?.as_str()?.to_string(),
        })
    });
    // The job shows as running from here, so a reader never takes the upgrade for unstarted.
    drop(db);
    save_job(paths, job_id, JobStatus::Running, None, None);
    let outcome = upgrade(
        paths,
        artifact.as_ref(),
        target_version.as_deref(),
        Some(job_id),
        true,
    )?;
    Ok(outcome.message)
}

fn handle_upgrade_connection(mut stream: UnixStream, state: Arc<DaemonState>) {
    let _guard = ConnectionGuard {
        state: Arc::clone(&state),
    };
    if verify_peer_credentials(&stream, &state.config).is_err() {
        return;
    }
    let req = match read_bounded_json_line(&stream) {
        Ok(v) => v,
        Err(_) => return,
    };
    let nonce = req
        .get("nonce")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let kind = req.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if nonce.is_empty() || Uuid::parse_str(&nonce).is_err() {
        let _ = write_json_line(
            &mut stream,
            &serde_json::json!({
                "kind": "error",
                "nonce": nonce,
                "error": { "code": "UPGRADE_IPC_INVALID", "message": "invalid nonce" },
            }),
        );
        return;
    }

    let signing_key = match load_signing_key(&state.config) {
        Ok(k) => k,
        Err(err) => {
            let _ = write_json_line(
                &mut stream,
                &serde_json::json!({
                    "kind": "error",
                    "nonce": nonce,
                    "error": { "code": err.code(), "message": err.to_string() },
                }),
            );
            return;
        }
    };

    let identity = build_identity_json(&state);
    let qualification = build_qualification_json(&state);

    match kind {
        "hello" => {
            let mut resp = serde_json::json!({
                "kind": "ready",
                "nonce": nonce,
                "identity": identity,
                "binding": serde_json::Value::Null,
                "qualification": qualification,
            });
            let sig = sign_ipc_payload(&resp, &signing_key);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("signature".to_string(), serde_json::Value::String(sig));
            }
            let _ = write_json_line(&mut stream, &resp);
        }
        "dispatch" => {
            let binding_val = req
                .get("binding")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let parsed: std::result::Result<UpgradeBinding, _> =
                serde_json::from_value(binding_val.clone());
            let Ok(binding) = parsed else {
                let _ = write_json_line(
                    &mut stream,
                    &serde_json::json!({
                        "kind": "error",
                        "nonce": nonce,
                        "error": { "code": "UPGRADE_IPC_INVALID", "message": "invalid upgrade binding" },
                    }),
                );
                return;
            };
            if binding.worker_id != state.worker_id
                || state
                    .operation_in_flight
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
            {
                let _ = write_json_line(
                    &mut stream,
                    &serde_json::json!({
                        "kind": "error",
                        "nonce": nonce,
                        "error": { "code": "UPGRADE_BUSY", "message": "lifecycle coordinator busy or workerId mismatch" },
                    }),
                );
                return;
            }
            {
                let mut used = state.used_jobs.lock().unwrap_or_else(|e| e.into_inner());
                if used.contains(&binding.job_id) || used.len() >= 256 {
                    state.operation_in_flight.store(false, Ordering::SeqCst);
                    let _ = write_json_line(
                        &mut stream,
                        &serde_json::json!({
                            "kind": "error",
                            "nonce": nonce,
                            "error": { "code": "UPGRADE_JOB_REPLAYED", "message": "job already consumed" },
                        }),
                    );
                    return;
                }
                used.insert(binding.job_id.clone());
            }
            if let Ok(mut active) = state.active_upgrade_id.lock() {
                *active = Some(binding.job_id.clone());
            }

            let mut resp = serde_json::json!({
                "kind": "accepted",
                "nonce": nonce,
                "identity": identity,
                "binding": binding_val,
                "qualification": qualification,
            });
            let sig = sign_ipc_payload(&resp, &signing_key);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("signature".to_string(), serde_json::Value::String(sig));
            }
            if write_json_line(&mut stream, &resp).is_ok() {
                let st = Arc::clone(&state);
                thread::spawn(move || {
                    execute_upgrade_binding(&st.config.paths, &binding);
                    if let Ok(mut active) = st.active_upgrade_id.lock() {
                        *active = None;
                    }
                    st.operation_in_flight.store(false, Ordering::SeqCst);
                    st.touch();
                });
            } else {
                if let Ok(mut active) = state.active_upgrade_id.lock() {
                    *active = None;
                }
                state.operation_in_flight.store(false, Ordering::SeqCst);
            }
        }
        _ => {
            let _ = write_json_line(
                &mut stream,
                &serde_json::json!({
                    "kind": "error",
                    "nonce": nonce,
                    "error": { "code": "UPGRADE_IPC_INVALID", "message": "unsupported request kind" },
                }),
            );
        }
    }
}

fn handle_operator_connection(mut stream: UnixStream, state: Arc<DaemonState>) {
    let _guard = ConnectionGuard {
        state: Arc::clone(&state),
    };
    if verify_peer_credentials(&stream, &state.config).is_err() {
        return;
    }
    let req = match read_bounded_json_line(&stream) {
        Ok(v) => v,
        Err(_) => return,
    };
    let nonce = req
        .get("nonce")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let kind = req
        .get("kind")
        .or_else(|| req.get("phase"))
        .and_then(|v| v.as_str())
        .unwrap_or("status");

    match kind {
        "status" | "observe" => {
            let locked = state.operation_in_flight.load(Ordering::SeqCst)
                || state.config.paths.barrier_path().exists();
            let active_id = state.active_upgrade_id.lock().ok().and_then(|g| g.clone());
            let host_status = status(&state.config.paths)
                .map(|o| o.details)
                .unwrap_or(serde_json::Value::Null);
            let resp = serde_json::json!({
                "ok": true,
                "nonce": nonce,
                "lock": {
                    "locked": locked,
                    "upgradeId": active_id,
                    "workerId": state.worker_id,
                },
                "progress": host_status,
                "active": state.operation_in_flight.load(Ordering::SeqCst),
            });
            let _ = write_json_line(&mut stream, &resp);
        }
        "apply" => {
            let op = req
                .get("operation")
                .or_else(|| req.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if state
                .operation_in_flight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                let _ = write_json_line(
                    &mut stream,
                    &serde_json::json!({
                        "ok": false,
                        "nonce": nonce,
                        "exitCode": 4,
                        "code": "LIFECYCLE_LOCK_BUSY",
                    }),
                );
                return;
            }
            let outcome = match op {
                "recover" => recover(&state.config.paths, true),
                "rollback" => {
                    let target = req
                        .get("targetVersion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    rollback(&state.config.paths, target, true)
                }
                "upgrade" => {
                    let target = req.get("targetVersion").and_then(|v| v.as_str());
                    let op_id = req.get("operationId").and_then(|v| v.as_str());
                    upgrade(&state.config.paths, None, target, op_id, true)
                }
                _ => Err(LifecycleError::usage(
                    "OPERATOR_COMMAND_INVALID",
                    format!("unsupported operator apply command '{op}'"),
                )),
            };
            state.operation_in_flight.store(false, Ordering::SeqCst);
            state.touch();

            let resp = match outcome {
                Ok(out) => serde_json::json!({
                    "ok": true,
                    "nonce": nonce,
                    "exitCode": out.exit_code,
                    "code": out.code,
                    "outcome": out.outcome,
                    "details": out.details,
                }),
                Err(err) => serde_json::json!({
                    "ok": false,
                    "nonce": nonce,
                    "exitCode": err.exit_code(),
                    "code": err.code(),
                    "message": err.to_string(),
                }),
            };
            let _ = write_json_line(&mut stream, &resp);
        }
        _ => {
            let _ = write_json_line(
                &mut stream,
                &serde_json::json!({
                    "ok": false,
                    "nonce": nonce,
                    "exitCode": 2,
                    "code": "OPERATOR_REQUEST_INVALID",
                }),
            );
        }
    }
}

fn prepare_raw_listener(fd: RawFd) -> Result<UnixListener> {
    if fd < 3 {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_FD_INVALID",
            format!("systemd LISTEN_FDS descriptor {fd} must be >= 3"),
        ));
    }
    let listener = unsafe { UnixListener::from_raw_fd(fd) };
    fcntl(listener.as_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).map_err(|e| {
        LifecycleError::prerequisite("LIFECYCLE_FD_CLOEXEC_FAILED", format!("fcntl fd {fd}: {e}"))
    })?;
    listener
        .set_nonblocking(true)
        .map_err(|e| LifecycleError::io(format!("set_nonblocking fd {fd}"), e))?;
    Ok(listener)
}

fn bind_fresh_socket(path: &Path) -> Result<UnixListener> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() || meta.file_type().is_symlink() {
            return Err(LifecycleError::prerequisite(
                "LIFECYCLE_SOCKET_UNSAFE",
                format!("{} exists and is not a socket", path.display()),
            ));
        }
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(LifecycleError::lock_busy(
                    "LIFECYCLE_ALREADY_RUNNING",
                    format!("socket {} already active", path.display()),
                ));
            }
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                fs::remove_file(path).map_err(|rm_err| {
                    LifecycleError::io(format!("unlink {}", path.display()), rm_err)
                })?;
            }
            Err(e) => return Err(LifecycleError::io(format!("probe {}", path.display()), e)),
        }
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| LifecycleError::io(format!("bind {}", path.display()), e))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| LifecycleError::io(format!("chmod {}", path.display()), e))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| LifecycleError::io(format!("set_nonblocking {}", path.display()), e))?;
    Ok(listener)
}

struct Listeners {
    upgrade: UnixListener,
    operator: UnixListener,
    cleanup_paths: Vec<PathBuf>,
}

impl Drop for Listeners {
    fn drop(&mut self) {
        for p in &self.cleanup_paths {
            let _ = fs::remove_file(p);
        }
    }
}

fn acquire_listeners(config: &DaemonConfig) -> Result<Listeners> {
    let my_pid = std::process::id().to_string();
    if std::env::var("LISTEN_PID").ok().as_deref() == Some(my_pid.as_str()) {
        let fds = std::env::var("LISTEN_FDS").unwrap_or_default();
        if fds != "2" {
            return Err(LifecycleError::prerequisite(
                "LIFECYCLE_LISTEN_FDS_INVALID",
                format!("expected LISTEN_FDS=2, got '{fds}'"),
            ));
        }
        return Ok(Listeners {
            upgrade: prepare_raw_listener(3)?,
            operator: prepare_raw_listener(4)?,
            cleanup_paths: Vec::new(),
        });
    }

    ensure_dir_mode(&config.socket_dir, 0o700)?;
    let upgrade_path = config.socket_dir.join("upgrade.sock");
    let operator_path = config.socket_dir.join("operator.sock");
    let upgrade = bind_fresh_socket(&upgrade_path)?;
    let operator = match bind_fresh_socket(&operator_path) {
        Ok(op) => op,
        Err(err) => {
            let _ = fs::remove_file(&upgrade_path);
            return Err(err);
        }
    };
    Ok(Listeners {
        upgrade,
        operator,
        cleanup_paths: vec![upgrade_path, operator_path],
    })
}

pub fn run_daemon(config: DaemonConfig) -> Result<()> {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        let _ = signal(Signal::SIGTERM, SigHandler::Handler(handle_shutdown_signal));
        let _ = signal(Signal::SIGINT, SigHandler::Handler(handle_shutdown_signal));
    }

    let listeners = acquire_listeners(&config)?;
    let state = Arc::new(DaemonState {
        config,
        worker_id: format!("upgrade-coordinator-{}", Uuid::new_v4()),
        operation_in_flight: AtomicBool::new(false),
        active_connections: AtomicUsize::new(0),
        used_jobs: Mutex::new(HashSet::new()),
        active_upgrade_id: Mutex::new(None),
        last_activity: Mutex::new(Instant::now()),
    });

    while !SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
        let mut pfds = [
            PollFd::new(listeners.upgrade.as_fd(), PollFlags::POLLIN),
            PollFd::new(listeners.operator.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut pfds, PollTimeout::from(200u16)) {
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => continue,
            Err(e) => {
                return Err(LifecycleError::prerequisite(
                    "LIFECYCLE_POLL_FAILED",
                    format!("poll failed: {e}"),
                ));
            }
        }

        if pfds[0]
            .revents()
            .is_some_and(|r| r.contains(PollFlags::POLLIN))
        {
            while let Ok((stream, _)) = listeners.upgrade.accept() {
                state.touch();
                state.active_connections.fetch_add(1, Ordering::SeqCst);
                let st = Arc::clone(&state);
                thread::spawn(move || handle_upgrade_connection(stream, st));
            }
        }

        if pfds[1]
            .revents()
            .is_some_and(|r| r.contains(PollFlags::POLLIN))
        {
            while let Ok((stream, _)) = listeners.operator.accept() {
                state.touch();
                state.active_connections.fetch_add(1, Ordering::SeqCst);
                let st = Arc::clone(&state);
                thread::spawn(move || handle_operator_connection(stream, st));
            }
        }

        if state.active_connections.load(Ordering::SeqCst) == 0
            && !state.operation_in_flight.load(Ordering::SeqCst)
            && state.idle_elapsed() >= state.config.idle_grace
        {
            break;
        }
    }

    // Wait briefly for any finishing threads on shutdown
    let drain_deadline = Instant::now() + Duration::from_secs(5);
    while (state.active_connections.load(Ordering::SeqCst) > 0
        || state.operation_in_flight.load(Ordering::SeqCst))
        && Instant::now() < drain_deadline
    {
        thread::sleep(Duration::from_millis(25));
    }

    Ok(())
}

fn parse_cli_config() -> Result<DaemonConfig> {
    let mut cfg = DaemonConfig::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--socket-dir" => {
                i += 1;
                let dir = args.get(i).ok_or_else(|| {
                    LifecycleError::usage("ARG_MISSING", "--socket-dir requires a path")
                })?;
                cfg.socket_dir = PathBuf::from(dir);
            }
            arg if arg.starts_with("--socket-dir=") => {
                cfg.socket_dir = PathBuf::from(&arg["--socket-dir=".len()..]);
            }
            "--idle-grace-ms" => {
                i += 1;
                let ms: u64 = args.get(i).and_then(|v| v.parse().ok()).ok_or_else(|| {
                    LifecycleError::usage("ARG_INVALID", "--idle-grace-ms requires integer")
                })?;
                cfg.idle_grace = Duration::from_millis(ms);
            }
            "--help" | "-h" => {
                println!("Usage: xpanel-lifecycle [--socket-dir DIR] [--idle-grace-ms MS]");
                std::process::exit(0);
            }
            other => {
                return Err(LifecycleError::usage(
                    "UNKNOWN_ARGUMENT",
                    format!("unexpected argument '{other}'"),
                ));
            }
        }
        i += 1;
    }
    Ok(cfg)
}

fn main() {
    let cfg = match parse_cli_config() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("xpanel-lifecycle: {err}");
            std::process::exit(err.exit_code());
        }
    };
    if let Err(err) = run_daemon(cfg) {
        eprintln!("xpanel-lifecycle: {err}");
        std::process::exit(err.exit_code());
    }
}

#[cfg(test)]
#[path = "../test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier};
    use nix::unistd::geteuid;
    use pkcs8::DecodePublicKey;
    use xpanel_db::repos::jobs::{EnqueueDurableJobInput, enqueue_durable_job};
    use xpanel_db::repos::official_references::initialize_operational_metadata_tx;

    #[test]
    fn upgrade_ipc_hello_and_operator_status_and_idle_exit() {
        let root = test_dir::TestDir::new("xpanel-lc");

        let paths = LifecyclePaths {
            opt_root: root.join("opt/xpanel"),
            lifecycle_root: root.join("var/lib/xpanel-lifecycle"),
            control_db: root.join("var/lib/xpanel/control.db"),
            etc_dir: root.join("etc/xpanel"),
            execute_host_commands: false,
            ..LifecyclePaths::default()
        };
        fs::create_dir_all(&paths.lifecycle_root).unwrap();
        let (_priv_k, pub_k) = transition::ensure_launcher_keypair(&paths).unwrap();

        let socket_dir = root.join("run/xpanel-lifecycle");
        let cfg = DaemonConfig {
            paths,
            socket_dir: socket_dir.clone(),
            idle_grace: Duration::from_millis(250),
            expected_uid: geteuid().as_raw(),
            enforce_root_key_trust: false,
        };

        let server_thread = thread::spawn(move || run_daemon(cfg));

        let upgrade_sock = socket_dir.join("upgrade.sock");
        let operator_sock = socket_dir.join("operator.sock");
        for _ in 0..40 {
            if upgrade_sock.exists() && operator_sock.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        // 1. Test hello handshake & Ed25519 signature verification
        let nonce = Uuid::new_v4().to_string();
        let mut ustream = UnixStream::connect(&upgrade_sock).unwrap();
        ustream
            .write_all(format!("{{\"kind\":\"hello\",\"nonce\":\"{nonce}\"}}\n").as_bytes())
            .unwrap();
        ustream.flush().unwrap();
        let mut resp_line = String::new();
        BufReader::new(ustream).read_line(&mut resp_line).unwrap();
        let resp: serde_json::Value = serde_json::from_str(resp_line.trim()).unwrap();
        assert_eq!(resp["kind"], "ready");
        assert_eq!(resp["nonce"], nonce);

        let sig_b64 = resp["signature"].as_str().unwrap();
        let sig_bytes = B64.decode(sig_b64).unwrap();
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let mut unsigned = resp.clone();
        unsigned.as_object_mut().unwrap().remove("signature");
        let canonical = canonical_json(&unsigned);
        let mut msg = Vec::from(UPGRADE_IPC_PREFIX);
        msg.extend_from_slice(canonical.as_bytes());
        let pub_pem = fs::read_to_string(&pub_k).unwrap();
        let vk = ed25519_dalek::VerifyingKey::from_public_key_pem(&pub_pem).unwrap();
        vk.verify(&msg, &sig).unwrap();

        // 2. Test operator status
        let op_nonce = Uuid::new_v4().to_string();
        let mut ostream = UnixStream::connect(&operator_sock).unwrap();
        ostream
            .write_all(format!("{{\"kind\":\"status\",\"nonce\":\"{op_nonce}\"}}\n").as_bytes())
            .unwrap();
        ostream.flush().unwrap();
        let mut op_line = String::new();
        BufReader::new(ostream).read_line(&mut op_line).unwrap();
        let op_resp: serde_json::Value = serde_json::from_str(op_line.trim()).unwrap();
        assert_eq!(op_resp["ok"], true);
        assert_eq!(op_resp["nonce"], op_nonce);

        // 3. Verify idle grace exits cleanly with Ok(())
        server_thread.join().unwrap().unwrap();
    }

    /// A refused upgrade ends its job with the reason; it used to stay `running` for ever.
    #[test]
    fn an_upgrade_that_is_refused_ends_its_job_as_failed_with_the_reason() {
        let root = test_dir::TestDir::new("xpanel-lc-job");
        let paths = LifecyclePaths {
            opt_root: root.join("opt/xpanel"),
            lifecycle_root: root.join("var/lib/xpanel-lifecycle"),
            control_db: root.join("var/lib/xpanel/control.db"),
            etc_dir: root.join("etc/xpanel"),
            execute_host_commands: false,
            ..LifecyclePaths::default()
        };
        fs::create_dir_all(paths.control_db.parent().unwrap()).unwrap();
        let db = Db::open_pre_migration(&paths.control_db).unwrap();
        db.migrate().unwrap();
        db.transaction(|tx| initialize_operational_metadata_tx(tx).map(|_| ()))
            .unwrap();
        let job = enqueue_durable_job(
            &db,
            &EnqueueDurableJobInput {
                kind: "panel.upgrade".into(),
                actor: "root".into(),
                detail: BTreeMap::from([("targetVersion".into(), "9.9.9".into())]),
                ..Default::default()
            },
        )
        .unwrap()
        .job;
        drop(db);

        execute_upgrade_binding(
            &paths,
            &UpgradeBinding {
                job_id: job.id.clone(),
                request_fingerprint: String::new(),
                reference_code: String::new(),
                worker_id: String::new(),
                fencing_token: String::new(),
            },
        );

        let db = Db::open_pre_migration(&paths.control_db).unwrap();
        let job = get_job(&db, &job.id).unwrap().unwrap();
        assert_eq!(job.status, JobStatus::Failed);
        assert!(
            job.error
                .is_some_and(|e| !e.is_empty() && !e.starts_with("LIFECYCLE_"))
        );
        assert!(job.finished_at.is_some());
    }
}
