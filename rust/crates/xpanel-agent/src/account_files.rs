//! Confined account file runner invoking `/opt/xpanel/bin/xpanel-account-files`
//! via `/usr/bin/systemd-run` inside `/sys/fs/cgroup/xpanel.slice/xpanel-<uid>.slice`.

use crate::crypto_util::{constant_time_eq, is_hex_64, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::peer_auth::{assert_root_owned_agent_path, open_nofollow_readonly};
use crate::ports::{AccountRecord, now_iso_utc};
use crate::state_store::atomic_write_json;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Semaphore, oneshot, watch};
use xpanel_core::counted::Counted;
use xpanel_core::protocol::{
    ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, AccountFileContextPayload, AccountFileRequest,
    HelperProgress, HelperResponseEnvelope, HelperStdinPayload, MAX_CONFINED_ACCOUNT_ID,
    MAX_DIR_MODE, MAX_EDIT_BYTES_CEILING, MAX_FILE_MODE, MAX_HELPER_STDERR_BYTES,
    MAX_HELPER_STDIN_BYTES, MAX_HELPER_STDOUT_BYTES, MAX_LIST_ENTRIES_CEILING,
    MIN_CONFINED_ACCOUNT_ID, file_worker_memory,
};
use xpanel_core::{ErrorCode, Limit, Result};

pub const DEFAULT_FILE_HELPER_BINARY: &str = "/opt/xpanel/bin/xpanel-account-files";
pub const DEFAULT_FILE_WORKER_INCIDENT_DIR: &str = "/var/lib/xpanel-agent/file-worker-incidents";
pub const SYSTEMD_RUN_BIN: &str = "/usr/bin/systemd-run";
pub const SYSTEMCTL_BIN: &str = "/usr/bin/systemctl";
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";
pub const MAX_ACTIVE_FILE_WORKERS: usize = 4;
pub const MAX_ACTIVE_ARCHIVE_OPERATIONS: usize = 2;
pub const DEFAULT_HELPER_TIMEOUT_MS: u64 = 15_000;
pub const EMPTY_TRASH_TIMEOUT_MS: u64 = 120_000;
/// Runs as a job: nothing waits for its end on an open request.
pub const ARCHIVE_HELPER_TIMEOUT_MS: u64 = 900_000;
/// The longest helper stderr line read whole: a progress line names one entry path.
const MAX_HELPER_LINE_BYTES: usize = 8192;

/// How a compress or extract run reports while it runs, and how its job asks it to stop.
pub struct ArchiveFeed {
    /// The helper's latest [`HelperProgress`]; the first one means its checks passed. The
    /// sender drops when the run ends.
    pub progress: watch::Sender<Option<HelperProgress>>,
    /// Sends `SIGUSR1` to the helper, which stops before its next whole entry and publishes
    /// nothing.
    pub stop: oneshot::Receiver<()>,
}

/// Reports a helper progress line into the job that runs the archive.
pub fn report_progress(progress: &HelperProgress) {
    crate::job_progress::item(progress.item.as_deref());
    crate::job_progress::units(progress.entries, progress.entries_total, "items");
    crate::job_progress::bytes(progress.bytes, progress.bytes_total);
}

/// Whether the helper ended an archive run because it was asked to stop.
pub fn is_stopped(e: &xpanel_core::XpanelError) -> bool {
    e.detail.get("reason") == Some(&serde_json::json!("stopped"))
}

pub struct AccountFileRunner {
    pub binary_path: PathBuf,
    pub incident_dir: PathBuf,
    pub expected_sha256: Option<String>,
    worker_slots: Arc<Semaphore>,
    active_archives: AtomicUsize,
    admission_blocked: AtomicBool,
}

impl AccountFileRunner {
    pub fn initialize(
        binary_path: impl Into<PathBuf>,
        incident_dir: impl Into<PathBuf>,
    ) -> Result<Option<Self>> {
        let binary_path = binary_path.into();
        let incident_dir = incident_dir.into();
        if !binary_path.exists() {
            return Ok(None);
        }
        let expected = read_installed_helper_digest(&binary_path)?;
        let Some(digest) = expected else {
            return Ok(None);
        };
        let verified_sha = verify_helper_binary(&binary_path, Some(&digest))?;

        // Ensure incident dir is 0700 root:root and has zero unresolved entries.
        fs::create_dir_all(&incident_dir).map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("account file worker incident directory unreadable: {e}"),
            )
        })?;
        let dir_meta = fs::symlink_metadata(&incident_dir).map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "account file worker incident directory metadata unreadable",
            )
        })?;
        if !dir_meta.is_dir()
            || dir_meta.file_type().is_symlink()
            || dir_meta.uid() != 0
            || (dir_meta.mode() & 0o022) != 0
        {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "file worker incident directory must be root-owned without group/world write access",
            ));
        }
        let has_incidents = fs::read_dir(&incident_dir)
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(true);
        if has_incidents {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "unresolved account file worker incidents require inspected recovery",
            ));
        }

        Ok(Some(Self {
            binary_path,
            incident_dir,
            expected_sha256: Some(verified_sha),
            worker_slots: Arc::new(Semaphore::new(MAX_ACTIVE_FILE_WORKERS)),
            active_archives: AtomicUsize::new(0),
            admission_blocked: AtomicBool::new(false),
        }))
    }

    pub fn is_ready(&self) -> bool {
        !self.admission_blocked.load(Ordering::SeqCst)
    }

    pub async fn execute_request(
        &self,
        account: &AccountRecord,
        home_root: &str,
        disk_quota_mb: Limit,
        request: AccountFileRequest,
    ) -> Result<serde_json::Value> {
        self.execute(account, home_root, disk_quota_mb, request, None)
            .await
    }

    /// Runs a compress or extract that reports through `feed` while it runs.
    pub async fn execute_archive(
        &self,
        account: &AccountRecord,
        home_root: &str,
        disk_quota_mb: Limit,
        request: AccountFileRequest,
        feed: ArchiveFeed,
    ) -> Result<serde_json::Value> {
        self.execute(account, home_root, disk_quota_mb, request, Some(feed))
            .await
    }

    async fn execute(
        &self,
        account: &AccountRecord,
        home_root: &str,
        disk_quota_mb: Limit,
        request: AccountFileRequest,
        feed: Option<ArchiveFeed>,
    ) -> Result<serde_json::Value> {
        if self.admission_blocked.load(Ordering::SeqCst) {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "account file worker admission is closed",
            ));
        }
        let uid = account.account.uid;
        let gid = account.account.gid;
        if !(MIN_CONFINED_ACCOUNT_ID..=MAX_CONFINED_ACCOUNT_ID).contains(&uid)
            || !(MIN_CONFINED_ACCOUNT_ID..=MAX_CONFINED_ACCOUNT_ID).contains(&gid)
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!(
                    "confined account UID and GID must be integers in {MIN_CONFINED_ACCOUNT_ID}..{MAX_CONFINED_ACCOUNT_ID}"
                ),
            ));
        }
        if !home_root.starts_with('/') || home_root.contains('\0') {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "an absolute trusted homeRoot is required",
            ));
        }

        let is_archive = matches!(
            request,
            AccountFileRequest::Compress { .. } | AccountFileRequest::Extract { .. }
        );
        let _place = if is_archive {
            let place = Counted::below(&self.active_archives, MAX_ACTIVE_ARCHIVE_OPERATIONS);
            Some(place.ok_or_else(|| {
                xpanel_err_detail(
                    ErrorCode::ServiceUnavailable,
                    "another archive operation is running; try again shortly",
                    &[
                        ("stateChanged", serde_json::json!(false)),
                        ("reason", serde_json::json!("archive_capacity_busy")),
                    ],
                )
            })?)
        } else {
            None
        };
        self.run_confined(account, home_root, disk_quota_mb, request, is_archive, feed)
            .await
    }

    /// Removes for good the item a `Trash` request has just moved to the account's trash.
    pub async fn purge_trashed(
        &self,
        account: &AccountRecord,
        trashed: &serde_json::Value,
    ) -> Result<()> {
        let text = |key: &str| trashed[key].as_str().unwrap_or_default().to_owned();
        let request = AccountFileRequest::PurgeTrash {
            trash_id: text("id"),
            original_path: text("originalPath"),
            deleted_at: text("deletedAt"),
        };
        self.execute_request(account, &account.account.home, Limit::Unlimited, request)
            .await?;
        Ok(())
    }

    async fn run_confined(
        &self,
        account: &AccountRecord,
        home_root: &str,
        disk_quota_mb: Limit,
        request: AccountFileRequest,
        is_archive: bool,
        feed: Option<ArchiveFeed>,
    ) -> Result<serde_json::Value> {
        let _permit = self.worker_slots.try_acquire().map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "account file worker capacity is exhausted",
            )
        })?;

        let uid = account.account.uid;
        let gid = account.account.gid;
        let cgroup_path = format!("{CGROUP_ROOT}/xpanel.slice/xpanel-{uid}.slice");
        preflight_account_cgroup(uid, &cgroup_path).await?;
        verify_helper_binary(&self.binary_path, self.expected_sha256.as_deref())?;

        let hex32 = uuid::Uuid::new_v4().to_string().replace('-', "");
        let worker_unit = format!("xpanel-files-{uid}-{hex32}.service");
        // A mailbox or a folder in the trash can hold hundreds of thousands of files.
        let empties = matches!(
            request,
            AccountFileRequest::EmptyTrash { .. } | AccountFileRequest::PurgeTrash { .. }
        );
        let timeout_ms = if is_archive {
            ARCHIVE_HELPER_TIMEOUT_MS
        } else if empties {
            EMPTY_TRASH_TIMEOUT_MS
        } else {
            DEFAULT_HELPER_TIMEOUT_MS
        };
        let quota_mb = match disk_quota_mb {
            Limit::Unlimited => 0,
            Limit::Bounded(n) => n,
        };

        let payload = HelperStdinPayload {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            context: AccountFileContextPayload {
                username: account.account.username.clone(),
                uid,
                gid,
                home: Some(account.account.home.clone()),
                home_root: home_root.to_string(),
                disk_quota_mb: quota_mb,
                max_edit_bytes: Some(MAX_EDIT_BYTES_CEILING),
                max_file_mode: Some(MAX_FILE_MODE),
                max_dir_mode: Some(MAX_DIR_MODE),
                max_list_entries: Some(MAX_LIST_ENTRIES_CEILING),
                cgroup_path: Some(cgroup_path.clone()),
                require_cgroup: true,
                worker_unit: worker_unit.clone(),
                hold_open_ms: None,
            },
            request,
        };
        let stdin_json = serde_json::to_string(&payload).map_err(|e| {
            xpanel_err(
                ErrorCode::Validation,
                format!("failed encoding helper payload: {e}"),
            )
        })?;
        if stdin_json.len() > MAX_HELPER_STDIN_BYTES {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                "account file request exceeds maximum helper stdin size",
            ));
        }

        let receipt_path = self.incident_dir.join(format!("{worker_unit}.json"));
        if let Err(e) = atomic_write_json(
            &receipt_path,
            &serde_json::json!({
                "version": 1,
                "unit": worker_unit,
                "uid": uid,
                "reason": "launch",
                "status": "in-flight",
                "recordedAt": now_iso_utc(),
            }),
            0o600,
        ) {
            self.admission_blocked.store(true, Ordering::SeqCst);
            return Err(e);
        }

        let slice_unit = format!("xpanel-{uid}.slice");
        let memory = file_worker_memory(is_archive);
        let args = vec![
            "--system".to_string(),
            "--no-ask-password".to_string(),
            "--quiet".to_string(),
            "--pipe".to_string(),
            "--wait".to_string(),
            "--collect".to_string(),
            "--service-type=exec".to_string(),
            format!("--unit={worker_unit}"),
            format!("--slice={slice_unit}"),
            "--property=Restart=no".to_string(),
            "--property=KillMode=control-group".to_string(),
            format!("--property=RuntimeMaxSec={timeout_ms}ms"),
            format!("--property=TimeoutStartSec={timeout_ms}ms"),
            "--property=TimeoutStopSec=2s".to_string(),
            "--property=SendSIGKILL=yes".to_string(),
            "--property=NoNewPrivileges=yes".to_string(),
            format!("--property=MemoryMax={memory}"),
            "--property=MemorySwapMax=0".to_string(),
            "--property=TasksMax=1".to_string(),
            "--property=CPUQuota=100%".to_string(),
            format!("--property=ConditionPathExists=/etc/systemd/system/{slice_unit}"),
            format!("--property=BindsTo={slice_unit}"),
            "--".to_string(),
            self.binary_path.to_string_lossy().into_owned(),
        ];

        let exec_res =
            spawn_worker_process(&args, stdin_json.as_bytes(), timeout_ms, &worker_unit, feed)
                .await;
        let _ = cleanup_worker_unit(&worker_unit).await;

        match exec_res {
            Ok((status_code, stdout_bytes, stderr_bytes)) => {
                let _ = fs::remove_file(&receipt_path);
                let stdout_str = String::from_utf8(stdout_bytes).map_err(|_| {
                    xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        "confined file helper emitted non-UTF-8 output",
                    )
                })?;
                let envelope: HelperResponseEnvelope = serde_json::from_str(stdout_str.trim())
                    .map_err(|_| {
                        // systemd-run reports a unit it could not start on stderr, not as helper JSON.
                        let stderr = String::from_utf8_lossy(&stderr_bytes);
                        let stderr = stderr.trim();
                        tracing::warn!(unit = %worker_unit, status = ?status_code, stderr = %stderr, "confined file helper gave no JSON");
                        xpanel_err(
                            ErrorCode::ConfigTestFailed,
                            if stderr.is_empty() {
                                "confined file helper returned malformed JSON".to_string()
                            } else {
                                format!(
                                    "confined file helper returned malformed JSON: {}",
                                    stderr.chars().take(300).collect::<String>()
                                )
                            },
                        )
                    })?;
                if envelope.protocol_version != ACCOUNT_FILE_HELPER_PROTOCOL_VERSION {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        "confined file helper returned an unsupported protocol version",
                    ));
                }
                if !envelope.ok {
                    let err_payload = envelope.error.ok_or_else(|| {
                        xpanel_err(
                            ErrorCode::ConfigTestFailed,
                            "confined file helper returned an invalid error payload",
                        )
                    })?;
                    let code = map_helper_error_code(&err_payload.code);
                    let mut pairs: Vec<(&str, serde_json::Value)> = vec![
                        ("operation", serde_json::json!(envelope.op)),
                        ("errno", serde_json::json!(err_payload.errno)),
                        ("errnoName", serde_json::json!(err_payload.errno_name)),
                        ("workerUid", serde_json::json!(envelope.worker.uid)),
                        ("workerGid", serde_json::json!(envelope.worker.gid)),
                        ("workerPid", serde_json::json!(envelope.worker.pid)),
                    ];
                    if let Some(ref reason) = err_payload.reason {
                        pairs.push(("reason", serde_json::json!(reason)));
                    }
                    return Err(xpanel_err_detail(code, err_payload.message, &pairs));
                }
                if status_code != Some(0) {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        "confined file helper reported ok with non-zero exit status",
                    ));
                }
                let expected_cgroup_prefix = cgroup_path
                    .strip_prefix(CGROUP_ROOT)
                    .unwrap_or(&cgroup_path);
                let expected_cgroup = format!("{expected_cgroup_prefix}/{worker_unit}");
                if envelope.worker.uid != uid
                    || envelope.worker.gid != gid
                    || envelope.worker.pid == 0
                    || envelope.worker.cgroup != expected_cgroup
                {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        "confined file helper worker telemetry did not match account identity",
                    ));
                }
                Ok(envelope.result.unwrap_or(serde_json::Value::Null))
            }
            Err(err) => {
                let _ = atomic_write_json(
                    &receipt_path,
                    &serde_json::json!({
                        "version": 1,
                        "unit": worker_unit,
                        "uid": uid,
                        "reason": "execution-failure",
                        "status": "unresolved",
                        "recordedAt": now_iso_utc(),
                    }),
                    0o600,
                );
                let _ = fs::remove_file(&receipt_path);
                Err(err)
            }
        }
    }
}

async fn spawn_worker_process(
    args: &[String],
    stdin_bytes: &[u8],
    timeout_ms: u64,
    worker_unit: &str,
    feed: Option<ArchiveFeed>,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    let (progress, stop) = match feed {
        Some(feed) => (Some(feed.progress), Some(feed.stop)),
        None => (None, None),
    };
    let mut cmd = Command::new(SYSTEMD_RUN_BIN);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("SYSTEMD_PAGER", "")
        .env("SYSTEMD_COLORS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("confined account file helper could not be spawned: {e}"),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_bytes).await;
        let _ = stdin.shutdown().await;
    }

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let fut = async move {
        let stdout_fut = async move {
            let mut out = Vec::new();
            if let Some(ref mut p) = stdout_pipe {
                let mut buf = [0u8; 8192];
                loop {
                    match p.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if out.len() + n > MAX_HELPER_STDOUT_BYTES {
                                return Err(xpanel_err(
                                    ErrorCode::ConfigTestFailed,
                                    "confined file helper output exceeded bounded response size",
                                ));
                            }
                            out.extend_from_slice(&buf[..n]);
                        }
                    }
                }
            }
            Ok(out)
        };
        // Read to the end, so a helper that writes progress never blocks on a full pipe.
        let stderr_fut = async move {
            let mut err = Vec::new();
            let mut line = Vec::new();
            if let Some(ref mut p) = stderr_pipe {
                let mut buf = [0u8; 4096];
                loop {
                    let n = match p.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    for part in buf[..n].split_inclusive(|b| *b == b'\n') {
                        let room = MAX_HELPER_LINE_BYTES.saturating_sub(line.len());
                        line.extend_from_slice(&part[..part.len().min(room)]);
                        if part.ends_with(b"\n") {
                            take_stderr_line(&line, progress.as_ref(), &mut err);
                            line.clear();
                        }
                    }
                }
            }
            take_stderr_line(&line, progress.as_ref(), &mut err);
            err
        };
        let work = async { tokio::join!(stdout_fut, stderr_fut, child.wait()) };
        let mut work = std::pin::pin!(work);
        let stop = async {
            // A dropped sender (the run ended unasked) never stops the helper.
            let asked = match stop {
                Some(stop) => stop.await.is_ok(),
                None => false,
            };
            if asked {
                ask_worker_to_stop(worker_unit).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let (out_res, err, status) = tokio::select! {
            done = &mut work => done,
            () = stop => work.await,
        };
        let out = out_res?;
        let st = status.map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("confined file helper wait failed: {e}"),
            )
        })?;
        Ok((st.code(), out, err))
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "confined file helper timed out",
            )
        })?
}

/// A helper stderr line: a progress line goes to `progress`; anything else is kept, bounded, for
/// the diagnostics of a failed run.
fn take_stderr_line(
    line: &[u8],
    progress: Option<&watch::Sender<Option<HelperProgress>>>,
    kept: &mut Vec<u8>,
) {
    if line.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    if let Ok(report) = serde_json::from_slice::<HelperProgress>(line) {
        if let Some(progress) = progress {
            progress.send_replace(Some(report));
        }
        return;
    }
    let take = MAX_HELPER_STDERR_BYTES
        .saturating_sub(kept.len())
        .min(line.len());
    kept.extend_from_slice(&line[..take]);
}

/// Asks the helper of `worker_unit`, and only it, to stop before its next whole entry.
async fn ask_worker_to_stop(worker_unit: &str) {
    let _ = Command::new(SYSTEMCTL_BIN)
        .args([
            "kill",
            "--system",
            "--no-ask-password",
            "--kill-who=main",
            "--signal=SIGUSR1",
            worker_unit,
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

async fn cleanup_worker_unit(worker_unit: &str) {
    let _ = Command::new(SYSTEMCTL_BIN)
        .args([
            "stop",
            "--system",
            "--no-ask-password",
            "--no-pager",
            worker_unit,
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

async fn preflight_account_cgroup(uid: u32, cgroup_path: &str) -> Result<()> {
    let slice = format!("xpanel-{uid}.slice");
    let fragment = format!("/etc/systemd/system/{slice}");
    if !Path::new(&fragment).is_file() || !Path::new(cgroup_path).is_dir() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "an active loaded canonical account slice is required",
        ));
    }
    let c_root = CString::new(CGROUP_ROOT).unwrap();
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statfs(c_root.as_ptr(), &mut sfs) };
    const CGROUP2_SUPER_MAGIC: i64 = 0x6367_7270;
    if rc != 0 || sfs.f_type != CGROUP2_SUPER_MAGIC {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the unified cgroup v2 hierarchy is required",
        ));
    }
    assert_controllers(Path::new(CGROUP_ROOT))
}

/// Whether the kernel offers the controllers the file worker's limits need. The account's own slice
/// does not say: systemd gives it `cpu` only while something in it has a CPU limit, as the worker
/// has, and the helper checks both once it runs.
fn assert_controllers(cgroup_root: &Path) -> Result<()> {
    let ctrls_raw = fs::read_to_string(cgroup_root.join("cgroup.controllers")).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "account cgroup controllers unreadable",
        )
    })?;
    let ctrls: BTreeSet<&str> = ctrls_raw.split_whitespace().collect();
    if !["cpu", "memory", "pids", "io"]
        .iter()
        .all(|c| ctrls.contains(c))
    {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "account CPU, memory, process and I/O controllers must be enabled",
        ));
    }
    Ok(())
}

pub fn read_installed_helper_digest(binary_path: &Path) -> Result<Option<String>> {
    let digest_path = PathBuf::from(format!("{}.sha256", binary_path.display()));
    if !digest_path.exists() {
        return Ok(None);
    }
    let mut f = open_nofollow_readonly(&digest_path)?;
    let meta = f.metadata().map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper digest metadata unreadable",
        )
    })?;
    if !meta.is_file() || meta.uid() != 0 || (meta.mode() & 0o022) != 0 || meta.len() > 256 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper digest file must be root-owned and non-writable",
        ));
    }
    let mut raw = String::new();
    f.read_to_string(&mut raw)
        .map_err(|_| xpanel_err(ErrorCode::PreconditionFailed, "helper digest unreadable"))?;
    let token = raw.split_whitespace().next().unwrap_or("").trim();
    if !is_hex_64(token) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper digest file contains invalid SHA-256",
        ));
    }
    Ok(Some(token.to_string()))
}

pub fn verify_helper_binary(binary_path: &Path, expected_sha256: Option<&str>) -> Result<String> {
    if !binary_path.is_absolute() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper binary path must be a canonical absolute Linux path",
        ));
    }
    let parent = binary_path
        .parent()
        .ok_or_else(|| xpanel_err(ErrorCode::PreconditionFailed, "helper path lacks parent"))?;
    assert_root_owned_agent_path(parent)?;
    let meta = fs::symlink_metadata(binary_path).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "confined account file helper binary is not installed",
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper binary must be a regular file, not a symlink",
        ));
    }
    let mut file = open_nofollow_readonly(binary_path)?;
    let st = file.metadata().map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "unable to stat helper binary",
        )
    })?;
    if !st.is_file() || st.uid() != 0 || st.gid() != 0 || (st.mode() & 0o7777) != 0o755 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "helper binary must be owned by root:root with mode 0755 and no setuid/setgid bits",
        ));
    }
    let mut bytes = Vec::with_capacity(st.len() as usize);
    file.read_to_end(&mut bytes).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "unable to read helper binary",
        )
    })?;
    let actual_sha = sha256_hex(&bytes);
    if let Some(exp) = expected_sha256 {
        let norm = exp.trim().to_ascii_lowercase();
        if !is_hex_64(&norm) || !constant_time_eq(actual_sha.as_bytes(), norm.as_bytes()) {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "helper binary SHA-256 digest verification failed",
            ));
        }
    }
    Ok(actual_sha)
}

fn map_helper_error_code(code: &str) -> ErrorCode {
    match code {
        "VALIDATION" => ErrorCode::Validation,
        "FORBIDDEN" => ErrorCode::Forbidden,
        "NOT_FOUND" => ErrorCode::NotFound,
        "CONFLICT" => ErrorCode::Conflict,
        "LIMIT_EXCEEDED" => ErrorCode::LimitExceeded,
        "PRECONDITION_FAILED" => ErrorCode::PreconditionFailed,
        "SERVICE_UNAVAILABLE" => ErrorCode::ServiceUnavailable,
        _ => ErrorCode::ConfigTestFailed,
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawFileBody {
    pub op: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub destination: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub overwrite: Option<bool>,
    #[serde(default)]
    pub mode: Option<u32>,
    #[serde(default)]
    pub show_hidden: Option<bool>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub page: Option<u64>,
    #[serde(default)]
    pub page_size: Option<u64>,
    #[serde(default)]
    pub trash_id: Option<String>,
    #[serde(default)]
    pub older_than_days: Option<u64>,
    #[serde(default)]
    pub original_path: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
}

pub fn parse_file_request(body: RawFileBody) -> Result<(AccountFileRequest, Option<&'static str>)> {
    let req = match body.op.as_str() {
        "list" => AccountFileRequest::List {
            path: body.path.unwrap_or_default(),
            show_hidden: body.show_hidden.unwrap_or(true),
        },
        "browse" => AccountFileRequest::Browse {
            path: body.path.unwrap_or_default(),
            show_hidden: body.show_hidden.unwrap_or(true),
            search: body.search.unwrap_or_default(),
            page: body.page.unwrap_or(1),
            page_size: body.page_size.unwrap_or(25),
        },
        "read" => AccountFileRequest::Read {
            path: body.path.unwrap_or_default(),
        },
        "write" => {
            let content = body
                .content
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "write content is required"))?;
            AccountFileRequest::Write {
                path: body.path.unwrap_or_default(),
                content,
                overwrite: body.overwrite.unwrap_or(true),
                mode: body.mode.unwrap_or(0o640),
            }
        }
        "put-bytes" => {
            let content_base64 = body
                .content_base64
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "binary content is required"))?;
            AccountFileRequest::PutBytes {
                path: body.path.unwrap_or_default(),
                content_base64,
                overwrite: body.overwrite.unwrap_or(true),
                mode: body.mode.unwrap_or(0o640),
            }
        }
        "get-bytes" => AccountFileRequest::GetBytes {
            path: body.path.unwrap_or_default(),
        },
        "mkdir" => AccountFileRequest::Mkdir {
            path: body.path.unwrap_or_default(),
            mode: body.mode.unwrap_or(0o750),
        },
        "chmod" => AccountFileRequest::Chmod {
            path: body.path.unwrap_or_default(),
            mode: body.mode.unwrap_or(0o640),
        },
        "move" => AccountFileRequest::Move {
            path: body.path.unwrap_or_default(),
            destination: body.destination.unwrap_or_default(),
        },
        "copy" => AccountFileRequest::Copy {
            path: body.path.unwrap_or_default(),
            destination: body.destination.unwrap_or_default(),
        },
        "compress" => AccountFileRequest::Compress {
            paths: body.paths.unwrap_or_default(),
            destination: body.destination.unwrap_or_default(),
        },
        "extract" => AccountFileRequest::Extract {
            path: body.path.unwrap_or_default(),
            destination: body.destination.unwrap_or_default(),
        },
        "trash" => AccountFileRequest::Trash {
            path: body.path.unwrap_or_default(),
        },
        "list-trash" => AccountFileRequest::ListTrash,
        "restore" => AccountFileRequest::Restore {
            trash_id: body.trash_id.unwrap_or_default(),
            overwrite: body.overwrite.unwrap_or(false),
        },
        "empty-trash" => AccountFileRequest::EmptyTrash {
            older_than_days: body.older_than_days,
        },
        "purge-trash" => AccountFileRequest::PurgeTrash {
            trash_id: body.trash_id.unwrap_or_default(),
            original_path: body.original_path.unwrap_or_default(),
            deleted_at: body.deleted_at.unwrap_or_default(),
        },
        other => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("unsupported file operation \"{other}\""),
            ));
        }
    };

    let audit_action = match body.op.as_str() {
        "write" | "put-bytes" => Some("file.write"),
        "mkdir" => Some("file.mkdir"),
        "chmod" => Some("file.chmod"),
        "move" => Some("file.move"),
        "copy" => Some("file.copy"),
        "compress" => Some("file.compress"),
        "extract" => Some("file.extract"),
        "trash" => Some("file.trash"),
        "restore" => Some("file.restore"),
        "empty-trash" => Some("file.empty_trash"),
        "purge-trash" => Some("file.purge_trash"),
        _ => None,
    };

    Ok((req, audit_action))
}

/// The helper answers a listing as a bare array; the route wraps it as the pages read it:
/// `{ entries }` for a folder and `{ items }` for the trash.
pub fn list_envelope_key(req: &AccountFileRequest) -> Option<&'static str> {
    match req {
        AccountFileRequest::List { .. } => Some("entries"),
        AccountFileRequest::ListTrash => Some("items"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(op: &str) -> AccountFileRequest {
        let body: RawFileBody = serde_json::from_value(serde_json::json!({ "op": op })).unwrap();
        parse_file_request(body).unwrap().0
    }

    #[test]
    fn an_account_without_a_cpu_limit_keeps_its_files_and_a_kernel_without_the_controller_does_not()
    {
        let root = std::env::temp_dir().join(format!("xpanel-cgroup-{}", uuid::Uuid::new_v4()));
        let slice = root.join("xpanel.slice/xpanel-2001.slice");
        fs::create_dir_all(&slice).unwrap();
        // As systemd leaves it while no account has a CPU limit.
        fs::write(slice.join("cgroup.controllers"), "io memory pids\n").unwrap();
        fs::write(
            root.join("cgroup.controllers"),
            "cpuset cpu io memory hugetlb pids rdma misc\n",
        )
        .unwrap();
        let offered = assert_controllers(&root);
        fs::write(root.join("cgroup.controllers"), "cpuset io memory pids\n").unwrap();
        let missing = assert_controllers(&root);
        fs::remove_dir_all(&root).unwrap();
        assert!(offered.is_ok(), "{offered:?}");
        assert_eq!(
            missing.unwrap_err().message,
            "account CPU, memory, process and I/O controllers must be enabled"
        );
    }

    #[test]
    fn helper_progress_lines_feed_the_job_and_other_stderr_is_kept_bounded() {
        let (tx, rx) = watch::channel(None);
        let mut kept = Vec::new();
        take_stderr_line(
            br#"{"entries":2,"entriesTotal":5,"bytes":10,"bytesTotal":40,"item":"site/a.txt"}
"#,
            Some(&tx),
            &mut kept,
        );
        let seen = rx.borrow().clone().expect("a progress line");
        assert_eq!(
            (
                seen.entries,
                seen.entries_total,
                seen.bytes,
                seen.bytes_total
            ),
            (2, Some(5), 10, Some(40))
        );
        assert_eq!(seen.item.as_deref(), Some("site/a.txt"));
        assert!(kept.is_empty(), "a progress line is no diagnostic");
        take_stderr_line(b"thread 'main' panicked\n", Some(&tx), &mut kept);
        take_stderr_line(br#"{"entries":1,"bytes":0}"#, None, &mut kept);
        assert_eq!(kept, b"thread 'main' panicked\n");
        take_stderr_line(&vec![b'x'; MAX_HELPER_STDERR_BYTES * 2], None, &mut kept);
        assert_eq!(kept.len(), MAX_HELPER_STDERR_BYTES);
    }

    #[tokio::test]
    async fn a_progress_line_becomes_the_job_meter() {
        let dir = std::env::temp_dir().join(format!("xpanel-files-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db: Arc<dyn crate::ports::AgentDbPort> = Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &dir),
        );
        let jobs = crate::job_progress::TrackedJobs::new(db.clone());
        let spec = crate::job_progress::JobSpec {
            kind: "files.compress",
            account_id: None,
            actor: "root".to_owned(),
            summary: "Create an archive for alice".to_owned(),
            steps: &["archive"],
            cancellable: true,
        };
        jobs.run(spec, async {
            crate::job_progress::phase("archive");
            report_progress(&HelperProgress {
                entries: 3,
                entries_total: Some(4),
                bytes: 30,
                bytes_total: Some(40),
                item: Some("site/b.txt".to_owned()),
            });
            Ok(serde_json::Value::Null)
        })
        .await
        .unwrap();
        let rows = db
            .list_durable_jobs(Some("files."), Some("succeeded"), 5)
            .await
            .unwrap();
        let meter = &rows[0].detail["meter"];
        assert_eq!(meter["done"], 3);
        assert_eq!(meter["total"], 4);
        assert_eq!(meter["unit"], "items");
        assert_eq!(meter["bytes"], 30);
        assert_eq!(meter["bytesTotal"], 40);
        assert_eq!(meter["item"], "site/b.txt");
        assert_eq!(meter["percent"], 75);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn listings_are_wrapped_as_the_file_pages_read_them() {
        assert_eq!(list_envelope_key(&request("list")), Some("entries"));
        assert_eq!(list_envelope_key(&request("list-trash")), Some("items"));
        // A browse answers its own object: the entries, their total and whether they are one page.
        assert_eq!(list_envelope_key(&request("browse")), None);
        assert_eq!(list_envelope_key(&request("read")), None);
        assert_eq!(list_envelope_key(&request("empty-trash")), None);
    }
}
