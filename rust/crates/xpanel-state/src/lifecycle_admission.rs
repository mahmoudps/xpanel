//! Kernel writer-barrier, shared-flock writer admission, and participant
//! handshake matching `scripts/lifecycle-admission.mjs` (`lifecycle-admission-v1`).

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::unistd::geteuid;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

pub const LIFECYCLE_ROOT: &str = "/var/lib/xpanel-lifecycle";
pub const LIFECYCLE_BARRIER: &str = "/var/lib/xpanel-lifecycle/writer-barrier.json";
pub const LIFECYCLE_LOCK: &str = "/var/lib/xpanel-lifecycle/writer.lock";
pub const WRITER_LOCK_WAIT_SECS: u64 = 15;
pub const PARTICIPANT_HANDSHAKE_MS: u64 = 20_000;

const MAX_BARRIER_BYTES: u64 = 16_384;
const MAX_REQUEST_BYTES: usize = 4_096;
const MAX_PARTICIPANT_WORKERS: usize = 16;
const BARRIER_KINDS: &[&str] = &["upgrade", "rollback", "recover", "uninstall", "adopt"];
const BARRIER_PHASES: &[&str] = &["pending", "retirement_pending", "attention"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleBarrier {
    pub schema_version: u32,
    pub operation_id: String,
    pub reference: Option<String>,
    pub kind: String,
    pub phase: String,
    pub request_fingerprint: String,
    pub sequence: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecyclePublicStatus {
    pub active: bool,
    pub reference: Option<String>,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LifecycleAdmissionError {
    #[error("lifecycle writes fenced")]
    Fenced,
    #[error("lifecycle writer lock busy")]
    Busy,
    #[error("lifecycle admission failed: {0}")]
    Failed(String),
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_lower_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (idx, &ch) in b.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !matches!(ch, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    Uuid::parse_str(s).is_ok()
}

fn is_valid_job_reference(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("XP-JOB-") else {
        return false;
    };
    let tail = if let Some((year, seq)) = rest.split_once('-') {
        if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        seq
    } else {
        rest
    };
    (6..=16).contains(&tail.len()) && tail.bytes().all(|b| b.is_ascii_digit())
}

/// Validates a parsed JSON barrier strictly matching `parseLifecycleBarrier`
/// in `scripts/lifecycle-admission.mjs`.
pub fn parse_lifecycle_barrier(
    value: &serde_json::Value,
) -> Result<LifecycleBarrier, LifecycleAdmissionError> {
    let invalid = || LifecycleAdmissionError::Failed("LIFECYCLE_BARRIER_INVALID".to_owned());
    let obj = value.as_object().ok_or_else(invalid)?;
    const REQUIRED_FIELDS: &[&str] = &[
        "schemaVersion",
        "operationId",
        "reference",
        "kind",
        "phase",
        "requestFingerprint",
        "sequence",
        "createdAt",
    ];
    if obj.len() != REQUIRED_FIELDS.len() || REQUIRED_FIELDS.iter().any(|k| !obj.contains_key(*k)) {
        return Err(invalid());
    }

    let schema_version = obj["schemaVersion"].as_u64().ok_or_else(invalid)?;
    if schema_version != 1 {
        return Err(invalid());
    }

    let operation_id = obj["operationId"].as_str().ok_or_else(invalid)?;
    if !is_lower_uuid(operation_id) {
        return Err(invalid());
    }

    let reference = match &obj["reference"] {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) if is_valid_job_reference(s) => Some(s.clone()),
        _ => return Err(invalid()),
    };

    let kind = obj["kind"].as_str().ok_or_else(invalid)?;
    if !BARRIER_KINDS.contains(&kind) {
        return Err(invalid());
    }

    let phase = obj["phase"].as_str().ok_or_else(invalid)?;
    if !BARRIER_PHASES.contains(&phase) {
        return Err(invalid());
    }

    let request_fingerprint = obj["requestFingerprint"].as_str().ok_or_else(invalid)?;
    if !is_lower_hex_64(request_fingerprint) {
        return Err(invalid());
    }

    let sequence = obj["sequence"].as_u64().ok_or_else(invalid)?;
    if !(1..=9_007_199_254_740_991).contains(&sequence) {
        return Err(invalid());
    }

    let created_at = obj["createdAt"].as_str().ok_or_else(invalid)?;
    if OffsetDateTime::parse(created_at, &Rfc3339).is_err() {
        return Err(invalid());
    }

    Ok(LifecycleBarrier {
        schema_version: 1,
        operation_id: operation_id.to_owned(),
        reference,
        kind: kind.to_owned(),
        phase: phase.to_owned(),
        request_fingerprint: request_fingerprint.to_owned(),
        sequence,
        created_at: created_at.to_owned(),
    })
}

#[derive(Debug)]
struct AdmissionState {
    active_writers: usize,
}

#[derive(Debug)]
struct AdmissionInner {
    root_dir: PathBuf,
    barrier_path: PathBuf,
    lock_path: PathBuf,
    runtime_base_dir: PathBuf,
    enforce_root_ownership: bool,
    enforce_systemd_proc: bool,
    state: Mutex<AdmissionState>,
    drained: Condvar,
}

/// Shared admission controller coordinating `writer-barrier.json`, `writer.lock`
/// shared `flock`, active in-process writer tracking, and participant handshakes.
#[derive(Debug, Clone)]
pub struct LifecycleAdmissionController {
    inner: Arc<AdmissionInner>,
}

impl Default for LifecycleAdmissionController {
    fn default() -> Self {
        Self::new()
    }
}

/// Active writer admission guard holding a shared `flock` on `writer.lock` and
/// accounting for this writer in `active_writers`.
#[derive(Debug)]
pub struct WriterAdmissionGuard {
    flock: Option<Flock<File>>,
    inner: Arc<AdmissionInner>,
}

impl WriterAdmissionGuard {
    pub fn active_writers(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_writers
    }
}

impl Drop for WriterAdmissionGuard {
    fn drop(&mut self) {
        // Release the shared flock first so a woken participant drain never
        // observes active_writers == 0 while the kernel flock fd is still held.
        drop(self.flock.take());
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active_writers = state.active_writers.saturating_sub(1);
        if state.active_writers == 0 {
            self.inner.drained.notify_all();
        }
    }
}

#[derive(Debug)]
struct ParentPin {
    dir_path: PathBuf,
    dir_fd: File,
    dev: u64,
    ino: u64,
    uid: u32,
    mode: u32,
}

impl ParentPin {
    fn verify(&self) -> Result<(), LifecycleAdmissionError> {
        let fd_meta = self.dir_fd.metadata().map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_DIRECTORY_CHANGED: {e}"))
        })?;
        let named_meta = fs::symlink_metadata(&self.dir_path).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_DIRECTORY_CHANGED: {e}"))
        })?;
        if !fd_meta.is_dir()
            || !named_meta.is_dir()
            || named_meta.file_type().is_symlink()
            || fd_meta.dev() != self.dev
            || fd_meta.ino() != self.ino
            || named_meta.dev() != self.dev
            || named_meta.ino() != self.ino
            || named_meta.uid() != self.uid
            || (named_meta.mode() & 0o7777) != self.mode
        {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_DIRECTORY_CHANGED".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Handle for a running lifecycle writer participant Unix socket server.
#[derive(Debug)]
pub struct ParticipantHandle {
    socket_path: PathBuf,
    parent_pin: Option<ParentPin>,
    sock_dev: u64,
    sock_ino: u64,
    sock_uid: u32,
    /// The thread ends when this closes.
    running: Option<UnixStream>,
    thread: Option<JoinHandle<()>>,
    closed: bool,
}

impl ParticipantHandle {
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn shutdown_and_unlink(&mut self) -> Result<(), LifecycleAdmissionError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.running = None;
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }

        let Some(pin) = self.parent_pin.take() else {
            return Ok(());
        };
        pin.verify()?;
        let current = fs::symlink_metadata(&self.socket_path).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SOCKET_CHANGED: {e}"))
        })?;
        if !current.file_type().is_socket()
            || current.file_type().is_symlink()
            || current.dev() != self.sock_dev
            || current.ino() != self.sock_ino
            || current.uid() != self.sock_uid
        {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_SOCKET_CHANGED".to_owned(),
            ));
        }
        fs::remove_file(&self.socket_path).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SOCKET_CHANGED: {e}"))
        })?;
        pin.verify()?;
        Ok(())
    }

    pub fn close(mut self) -> Result<(), LifecycleAdmissionError> {
        self.shutdown_and_unlink()
    }
}

impl Drop for ParticipantHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_and_unlink();
    }
}

/// Sleeps until a peer connects to `listener`; `false` once the other end of `ended` closed.
fn peer_waits(listener: &UnixListener, ended: &UnixStream) -> bool {
    loop {
        let mut fds =
            [listener.as_fd(), ended.as_fd()].map(|fd| PollFd::new(fd, PollFlags::POLLIN));
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => return fds[1].any() == Some(false),
            Err(Errno::EINTR) => {}
            Err(_) => return false,
        }
    }
}

struct AncestorPin {
    path: PathBuf,
    handle: File,
    dev: u64,
    ino: u64,
}

fn verify_ancestor_pins(
    pins: &[AncestorPin],
    enforce_root_ownership: bool,
) -> Result<(), LifecycleAdmissionError> {
    let expected_uid = if enforce_root_ownership {
        0
    } else {
        geteuid().as_raw()
    };
    for pin in pins {
        let fd_meta = pin
            .handle
            .metadata()
            .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_PARENT_DRIFT: {e}")))?;
        let named_meta = fs::symlink_metadata(&pin.path)
            .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_PARENT_DRIFT: {e}")))?;
        if !fd_meta.is_dir()
            || !named_meta.is_dir()
            || named_meta.file_type().is_symlink()
            || fd_meta.uid() != expected_uid
            || (fd_meta.mode() & 0o022) != 0
            || fd_meta.dev() != pin.dev
            || fd_meta.ino() != pin.ino
            || named_meta.dev() != pin.dev
            || named_meta.ino() != pin.ino
        {
            return Err(LifecycleAdmissionError::Failed(
                "TRUSTED_PARENT_DRIFT".to_owned(),
            ));
        }
    }
    Ok(())
}

fn open_trusted_directory_ancestry(
    dir: &Path,
    enforce_root_ownership: bool,
) -> Result<Vec<AncestorPin>, LifecycleAdmissionError> {
    if !dir.is_absolute() {
        return Err(LifecycleAdmissionError::Failed(
            "TRUSTED_PATH_REQUIRED".to_owned(),
        ));
    }
    let paths: Vec<PathBuf> = if enforce_root_ownership {
        let mut list = Vec::new();
        let mut cursor = dir.to_path_buf();
        loop {
            list.push(cursor.clone());
            if cursor == Path::new("/") {
                break;
            }
            match cursor.parent() {
                Some(p) => cursor = p.to_path_buf(),
                None => break,
            }
        }
        list.reverse();
        list
    } else {
        vec![dir.to_path_buf()]
    };

    let mut pins = Vec::with_capacity(paths.len());
    for current in paths {
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&current)
            .map_err(|e| {
                LifecycleAdmissionError::Failed(format!(
                    "LIFECYCLE_DIRECTORY_UNAVAILABLE ({}): {e}",
                    current.display()
                ))
            })?;
        let meta = handle
            .metadata()
            .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_PARENT_DRIFT: {e}")))?;
        pins.push(AncestorPin {
            path: current,
            handle,
            dev: meta.dev(),
            ino: meta.ino(),
        });
        verify_ancestor_pins(&pins, enforce_root_ownership)?;
    }
    Ok(pins)
}

fn open_and_check_regular_file(
    path: &Path,
    max_bytes: u64,
    enforce_root_ownership: bool,
    exact_mode: Option<u32>,
) -> Result<Option<(File, fs::Metadata)>, LifecycleAdmissionError> {
    let expected_uid = if enforce_root_ownership {
        0
    } else {
        geteuid().as_raw()
    };
    let named = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(LifecycleAdmissionError::Failed(format!(
                "TRUSTED_FILE_UNAVAILABLE ({}): {e}",
                path.display()
            )));
        }
    };
    if named.file_type().is_symlink() || !named.is_file() {
        return Err(LifecycleAdmissionError::Failed(
            "TRUSTED_FILE_REQUIRED".to_owned(),
        ));
    }

    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(LifecycleAdmissionError::Failed(format!(
                "TRUSTED_FILE_OPEN_FAILED ({}): {e}",
                path.display()
            )));
        }
    };

    let meta = file
        .metadata()
        .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_FILE_STAT_FAILED: {e}")))?;
    let ownership_ok = if enforce_root_ownership {
        meta.uid() == 0 && meta.gid() == 0
    } else {
        meta.uid() == expected_uid
    };
    let mode_ok = match exact_mode {
        Some(mode) => (meta.mode() & 0o7777) == mode,
        None => (meta.mode() & 0o6022) == 0,
    };
    if !meta.is_file()
        || !ownership_ok
        || meta.nlink() != 1
        || !mode_ok
        || meta.len() > max_bytes
        || named.dev() != meta.dev()
        || named.ino() != meta.ino()
    {
        return Err(LifecycleAdmissionError::Failed(
            "TRUSTED_FILE_REQUIRED".to_owned(),
        ));
    }

    Ok(Some((file, meta)))
}

fn read_proc_start_ticks() -> Result<String, LifecycleAdmissionError> {
    let stat = fs::read_to_string("/proc/self/stat").map_err(|e| {
        LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_PROC_STAT_FAILED: {e}"))
    })?;
    let rparen = stat.rfind(')').ok_or_else(|| {
        LifecycleAdmissionError::Failed("LIFECYCLE_PARTICIPANT_PROC_STAT_INVALID".to_owned())
    })?;
    let after = stat.get(rparen + 2..).unwrap_or("").trim();
    let start = after.split_whitespace().nth(19).ok_or_else(|| {
        LifecycleAdmissionError::Failed("LIFECYCLE_PARTICIPANT_PROC_STAT_INVALID".to_owned())
    })?;
    if start.is_empty() || !start.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LifecycleAdmissionError::Failed(
            "LIFECYCLE_PARTICIPANT_PROC_STAT_INVALID".to_owned(),
        ));
    }
    Ok(start.to_owned())
}

fn verify_proc_cgroup(role: &str) -> Result<(), LifecycleAdmissionError> {
    let cgroup = fs::read_to_string("/proc/self/cgroup").map_err(|e| {
        LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SERVICE_REQUIRED: {e}"))
    })?;
    let expected = format!("0::/system.slice/xpanel-{role}.service");
    if cgroup.trim() != expected {
        return Err(LifecycleAdmissionError::Failed(
            "LIFECYCLE_PARTICIPANT_SERVICE_REQUIRED".to_owned(),
        ));
    }
    Ok(())
}

fn remove_stale_participant_socket(
    path: &Path,
    parent_pin: &ParentPin,
) -> Result<(), LifecycleAdmissionError> {
    let found = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(LifecycleAdmissionError::Failed(format!(
                "LIFECYCLE_PARTICIPANT_SOCKET_EXISTS: {e}"
            )));
        }
    };
    let euid = geteuid().as_raw();
    if !found.file_type().is_socket() || found.file_type().is_symlink() || found.uid() != euid {
        return Err(LifecycleAdmissionError::Failed(
            "LIFECYCLE_PARTICIPANT_SOCKET_EXISTS".to_owned(),
        ));
    }

    match UnixStream::connect(path) {
        Ok(_) => {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_SOCKET_EXISTS".to_owned(),
            ));
        }
        Err(err)
            if err.kind() == ErrorKind::ConnectionRefused
                || err.raw_os_error() == Some(libc::ECONNREFUSED) => {}
        Err(_) => {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_SOCKET_EXISTS".to_owned(),
            ));
        }
    }

    parent_pin.verify()?;
    let again = fs::symlink_metadata(path).map_err(|e| {
        LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SOCKET_EXISTS: {e}"))
    })?;
    if again.dev() != found.dev() || again.ino() != found.ino() {
        return Err(LifecycleAdmissionError::Failed(
            "LIFECYCLE_PARTICIPANT_SOCKET_EXISTS".to_owned(),
        ));
    }
    fs::remove_file(path).map_err(|e| {
        LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SOCKET_EXISTS: {e}"))
    })?;
    Ok(())
}

fn handle_participant_connection(
    mut stream: UnixStream,
    controller: &LifecycleAdmissionController,
    role: &str,
    start: &str,
    on_fence: Option<&Arc<dyn Fn() -> xpanel_core::Result<()> + Send + Sync>>,
    parent_pin: &ParentPin,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2_000)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(PARTICIPANT_HANDSHAKE_MS)));

    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_REQUEST_BYTES {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') {
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let raw_line = match std::str::from_utf8(&buf) {
        Ok(s) => s.trim(),
        Err(_) => return,
    };
    let req: serde_json::Value = match serde_json::from_str(raw_line) {
        Ok(v) => v,
        Err(_) => return,
    };
    let Some(obj) = req.as_object() else {
        return;
    };
    let Some(nonce) = obj.get("nonce").and_then(|v| v.as_str()) else {
        return;
    };
    let Some(operation_id) = obj.get("operationId").and_then(|v| v.as_str()) else {
        return;
    };
    if !is_lower_hex_64(nonce) || !is_lower_uuid(operation_id) {
        return;
    }

    let refusal = |code: &str| -> Vec<u8> {
        let mut s = serde_json::json!({
            "nonce": nonce,
            "refused": code,
        })
        .to_string();
        s.push('\n');
        s.into_bytes()
    };

    let response_bytes = match controller.read_barrier() {
        Ok(Some(barrier)) => {
            if let Some(cb) = on_fence
                && cb().is_err()
            {
                refusal("LIFECYCLE_WRITER_FENCE_FAILED")
            } else {
                let deadline = Instant::now() + Duration::from_millis(PARTICIPANT_HANDSHAKE_MS);
                let mut state = controller
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let mut timed_out = false;
                while state.active_writers > 0 {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        timed_out = true;
                        break;
                    };
                    if rem.is_zero() {
                        timed_out = true;
                        break;
                    }
                    let (next_guard, wait_res) = controller
                        .inner
                        .drained
                        .wait_timeout(state, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    state = next_guard;
                    if state.active_writers > 0 && wait_res.timed_out() {
                        timed_out = true;
                        break;
                    }
                }
                drop(state);

                if timed_out {
                    refusal("LIFECYCLE_WRITER_DRAIN_TIMEOUT")
                } else if parent_pin.verify().is_err() {
                    refusal("LIFECYCLE_PARTICIPANT_FAILED")
                } else {
                    let mut line = serde_json::json!({
                        "nonce": nonce,
                        "operationId": barrier.operation_id,
                        "role": role,
                        "pid": std::process::id(),
                        "start": start,
                        "activeWriters": 0,
                        "fenced": true,
                    })
                    .to_string();
                    line.push('\n');
                    line.into_bytes()
                }
            }
        }
        Ok(None) => {
            let active = controller
                .inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active_writers;
            if parent_pin.verify().is_err() {
                refusal("LIFECYCLE_PARTICIPANT_FAILED")
            } else {
                let mut line = serde_json::json!({
                    "nonce": nonce,
                    "operationId": serde_json::Value::Null,
                    "role": role,
                    "pid": std::process::id(),
                    "start": start,
                    "activeWriters": active,
                    "fenced": false,
                })
                .to_string();
                line.push('\n');
                line.into_bytes()
            }
        }
        Err(_) => refusal("LIFECYCLE_PARTICIPANT_FAILED"),
    };

    let _ = stream.write_all(&response_bytes);
    let _ = stream.flush();
}

impl LifecycleAdmissionController {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(AdmissionInner {
                root_dir: PathBuf::from(LIFECYCLE_ROOT),
                barrier_path: PathBuf::from(LIFECYCLE_BARRIER),
                lock_path: PathBuf::from(LIFECYCLE_LOCK),
                runtime_base_dir: PathBuf::from("/run/xpanel"),
                enforce_root_ownership: true,
                enforce_systemd_proc: true,
                state: Mutex::new(AdmissionState { active_writers: 0 }),
                drained: Condvar::new(),
            }),
        }
    }

    pub fn new_with_paths(
        root_dir: impl Into<PathBuf>,
        barrier_path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Self {
        let root_dir = root_dir.into();
        let runtime_base_dir = root_dir.clone();
        Self {
            inner: Arc::new(AdmissionInner {
                root_dir,
                barrier_path: barrier_path.into(),
                lock_path: lock_path.into(),
                runtime_base_dir,
                enforce_root_ownership: false,
                enforce_systemd_proc: false,
                state: Mutex::new(AdmissionState { active_writers: 0 }),
                drained: Condvar::new(),
            }),
        }
    }

    pub fn new_for_participant_test(
        root_dir: impl Into<PathBuf>,
        barrier_path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
        runtime_base_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(AdmissionInner {
                root_dir: root_dir.into(),
                barrier_path: barrier_path.into(),
                lock_path: lock_path.into(),
                runtime_base_dir: runtime_base_dir.into(),
                enforce_root_ownership: false,
                enforce_systemd_proc: false,
                state: Mutex::new(AdmissionState { active_writers: 0 }),
                drained: Condvar::new(),
            }),
        }
    }

    pub fn is_managed(&self) -> bool {
        let Ok(root_meta) = fs::symlink_metadata(&self.inner.root_dir) else {
            return false;
        };
        if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
            return false;
        }
        if self.inner.enforce_root_ownership
            && (root_meta.uid() != 0 || (root_meta.mode() & 0o022) != 0)
        {
            return false;
        }
        matches!(
            open_and_check_regular_file(
                &self.inner.lock_path,
                0,
                self.inner.enforce_root_ownership,
                Some(0o644),
            ),
            Ok(Some(_))
        )
    }

    pub fn read_barrier(&self) -> Result<Option<LifecycleBarrier>, LifecycleAdmissionError> {
        match fs::symlink_metadata(&self.inner.root_dir) {
            Ok(m) => {
                if !m.is_dir() || m.file_type().is_symlink() {
                    return Err(LifecycleAdmissionError::Failed(
                        "LIFECYCLE_BARRIER_UNAVAILABLE".to_owned(),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(LifecycleAdmissionError::Failed(format!(
                    "LIFECYCLE_BARRIER_UNAVAILABLE: {e}"
                )));
            }
        }

        let pins = open_trusted_directory_ancestry(
            &self.inner.root_dir,
            self.inner.enforce_root_ownership,
        )?;

        let Some((mut file, meta_before)) = open_and_check_regular_file(
            &self.inner.barrier_path,
            MAX_BARRIER_BYTES,
            self.inner.enforce_root_ownership,
            Some(0o644),
        )?
        else {
            verify_ancestor_pins(&pins, self.inner.enforce_root_ownership)?;
            return Ok(None);
        };

        let mut raw = Vec::with_capacity(meta_before.len() as usize);
        file.read_to_end(&mut raw).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_BARRIER_UNAVAILABLE: {e}"))
        })?;
        if raw.len() as u64 > MAX_BARRIER_BYTES {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_BARRIER_INVALID".to_owned(),
            ));
        }

        verify_ancestor_pins(&pins, self.inner.enforce_root_ownership)?;
        let expected_uid = if self.inner.enforce_root_ownership {
            0
        } else {
            geteuid().as_raw()
        };
        let ownership_ok = |m: &fs::Metadata| {
            if self.inner.enforce_root_ownership {
                m.uid() == 0 && m.gid() == 0
            } else {
                m.uid() == expected_uid
            }
        };
        let meta_after = file
            .metadata()
            .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_FILE_CHANGED: {e}")))?;
        let named_after = fs::symlink_metadata(&self.inner.barrier_path)
            .map_err(|e| LifecycleAdmissionError::Failed(format!("TRUSTED_FILE_CHANGED: {e}")))?;
        if meta_after.dev() != meta_before.dev()
            || meta_after.ino() != meta_before.ino()
            || meta_after.len() != meta_before.len()
            || !ownership_ok(&meta_after)
            || (meta_after.mode() & 0o7777) != 0o644
            || meta_after.nlink() != 1
            || named_after.file_type().is_symlink()
            || !named_after.is_file()
            || named_after.dev() != meta_before.dev()
            || named_after.ino() != meta_before.ino()
            || !ownership_ok(&named_after)
            || (named_after.mode() & 0o7777) != 0o644
            || named_after.nlink() != 1
        {
            return Err(LifecycleAdmissionError::Failed(
                "TRUSTED_FILE_CHANGED".to_owned(),
            ));
        }

        let parsed: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|_| LifecycleAdmissionError::Failed("LIFECYCLE_BARRIER_INVALID".to_owned()))?;
        let barrier = parse_lifecycle_barrier(&parsed)?;
        Ok(Some(barrier))
    }

    pub fn public_status(&self) -> LifecyclePublicStatus {
        match self.read_barrier() {
            Ok(Some(barrier)) => LifecyclePublicStatus {
                active: true,
                reference: barrier.reference,
                phase: barrier.phase,
                kind: Some(barrier.kind),
            },
            Ok(None) => LifecyclePublicStatus {
                active: false,
                reference: None,
                phase: "normal".to_owned(),
                kind: None,
            },
            Err(_) => LifecyclePublicStatus {
                active: true,
                reference: None,
                phase: "attention".to_owned(),
                kind: None,
            },
        }
    }

    pub fn assert_writes_allowed(&self) -> Result<(), LifecycleAdmissionError> {
        if self.read_barrier()?.is_some() {
            return Err(LifecycleAdmissionError::Fenced);
        }
        Ok(())
    }

    pub fn try_enter_writer(
        &self,
    ) -> Result<Option<WriterAdmissionGuard>, LifecycleAdmissionError> {
        if self.read_barrier()?.is_some() {
            return Err(LifecycleAdmissionError::Fenced);
        }
        match fs::symlink_metadata(&self.inner.root_dir) {
            Ok(m) => {
                if !m.is_dir() || m.file_type().is_symlink() {
                    return Err(LifecycleAdmissionError::Failed(
                        "TRUSTED_DIRECTORY_REQUIRED".to_owned(),
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(LifecycleAdmissionError::Failed(format!(
                    "TRUSTED_DIRECTORY_UNAVAILABLE: {e}"
                )));
            }
        }

        let pins = open_trusted_directory_ancestry(
            &self.inner.root_dir,
            self.inner.enforce_root_ownership,
        )?;
        let Some((mut lock_file, lock_meta)) = open_and_check_regular_file(
            &self.inner.lock_path,
            0,
            self.inner.enforce_root_ownership,
            Some(0o644),
        )?
        else {
            return Ok(None);
        };
        verify_ancestor_pins(&pins, self.inner.enforce_root_ownership)?;

        let deadline = Instant::now() + Duration::from_secs(WRITER_LOCK_WAIT_SECS);
        let flock = loop {
            match Flock::lock(lock_file, FlockArg::LockSharedNonblock) {
                Ok(locked) => break locked,
                Err((returned_file, errno))
                    if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN =>
                {
                    if Instant::now() >= deadline {
                        return Err(LifecycleAdmissionError::Busy);
                    }
                    lock_file = returned_file;
                    thread::sleep(Duration::from_millis(50));
                }
                Err((_, errno)) => {
                    return Err(LifecycleAdmissionError::Failed(format!(
                        "LIFECYCLE_LOCK_FAILED: {errno}"
                    )));
                }
            }
        };

        if let Err(err) = verify_ancestor_pins(&pins, self.inner.enforce_root_ownership) {
            drop(flock);
            return Err(err);
        }
        let expected_uid = if self.inner.enforce_root_ownership {
            0
        } else {
            geteuid().as_raw()
        };
        let ownership_ok = |m: &fs::Metadata| {
            if self.inner.enforce_root_ownership {
                m.uid() == 0 && m.gid() == 0
            } else {
                m.uid() == expected_uid
            }
        };
        let fd_after = match flock.metadata() {
            Ok(m) => m,
            Err(e) => {
                drop(flock);
                return Err(LifecycleAdmissionError::Failed(format!(
                    "LIFECYCLE_LOCK_CHANGED: {e}"
                )));
            }
        };
        let named_after = match fs::symlink_metadata(&self.inner.lock_path) {
            Ok(m) => m,
            Err(e) => {
                drop(flock);
                return Err(LifecycleAdmissionError::Failed(format!(
                    "LIFECYCLE_LOCK_CHANGED: {e}"
                )));
            }
        };
        if !fd_after.is_file()
            || fd_after.dev() != lock_meta.dev()
            || fd_after.ino() != lock_meta.ino()
            || !ownership_ok(&fd_after)
            || (fd_after.mode() & 0o7777) != 0o644
            || fd_after.nlink() != 1
            || fd_after.len() != 0
            || named_after.file_type().is_symlink()
            || !named_after.is_file()
            || named_after.dev() != lock_meta.dev()
            || named_after.ino() != lock_meta.ino()
            || !ownership_ok(&named_after)
            || (named_after.mode() & 0o7777) != 0o644
            || named_after.nlink() != 1
            || named_after.len() != 0
        {
            drop(flock);
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_LOCK_CHANGED".to_owned(),
            ));
        }

        match self.read_barrier() {
            Ok(Some(_)) => {
                drop(flock);
                return Err(LifecycleAdmissionError::Fenced);
            }
            Ok(None) => {}
            Err(err) => {
                drop(flock);
                return Err(err);
            }
        }
        drop(pins);

        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.active_writers += 1;
        }

        Ok(Some(WriterAdmissionGuard {
            flock: Some(flock),
            inner: Arc::clone(&self.inner),
        }))
    }

    pub fn active_writers(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_writers
    }

    pub fn start_participant(
        &self,
        role: &str,
        on_fence: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<ParticipantHandle, LifecycleAdmissionError> {
        let checked = on_fence.map(
            |cb| -> Arc<dyn Fn() -> xpanel_core::Result<()> + Send + Sync> {
                Arc::new(move || {
                    cb();
                    Ok(())
                })
            },
        );
        self.start_participant_checked(role, checked)
    }

    pub fn start_participant_checked(
        &self,
        role: &str,
        on_fence: Option<Arc<dyn Fn() -> xpanel_core::Result<()> + Send + Sync>>,
    ) -> Result<ParticipantHandle, LifecycleAdmissionError> {
        if role != "api" && role != "agent" {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_PLATFORM_REQUIRED".to_owned(),
            ));
        }
        if self.inner.enforce_systemd_proc {
            verify_proc_cgroup(role)?;
        }
        let start = read_proc_start_ticks()?;

        if self.inner.enforce_root_ownership {
            for ancestor in [Path::new("/run"), self.inner.runtime_base_dir.as_path()] {
                let info = fs::symlink_metadata(ancestor).map_err(|e| {
                    LifecycleAdmissionError::Failed(format!(
                        "LIFECYCLE_PARTICIPANT_DIRECTORY_UNSAFE: {e}"
                    ))
                })?;
                if !info.is_dir()
                    || info.file_type().is_symlink()
                    || info.uid() != 0
                    || (info.mode() & 0o022) != 0
                {
                    return Err(LifecycleAdmissionError::Failed(
                        "LIFECYCLE_PARTICIPANT_DIRECTORY_UNSAFE".to_owned(),
                    ));
                }
            }
        }

        let directory = self
            .inner
            .runtime_base_dir
            .join(format!("lifecycle-{role}"));
        let sock_path = directory.join("participant.sock");
        let euid = geteuid().as_raw();
        let parent_meta = fs::symlink_metadata(&directory).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_DIRECTORY_UNSAFE: {e}"))
        })?;
        if !parent_meta.is_dir()
            || parent_meta.file_type().is_symlink()
            || parent_meta.uid() != euid
            || (parent_meta.mode() & 0o7777) != 0o700
        {
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_DIRECTORY_UNSAFE".to_owned(),
            ));
        }

        let parent_fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&directory)
            .map_err(|e| {
                LifecycleAdmissionError::Failed(format!(
                    "LIFECYCLE_PARTICIPANT_DIRECTORY_UNSAFE: {e}"
                ))
            })?;
        let parent_pin = ParentPin {
            dir_path: directory.clone(),
            dir_fd: parent_fd,
            dev: parent_meta.dev(),
            ino: parent_meta.ino(),
            uid: parent_meta.uid(),
            mode: parent_meta.mode() & 0o7777,
        };
        parent_pin.verify()?;

        remove_stale_participant_socket(&sock_path, &parent_pin)?;

        let listener = UnixListener::bind(&sock_path).map_err(|e| {
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_BIND_FAILED: {e}"))
        })?;
        if let Err(err) = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&sock_path);
            return Err(LifecycleAdmissionError::Failed(format!(
                "LIFECYCLE_PARTICIPANT_CHMOD_FAILED: {err}"
            )));
        }
        if let Err(err) = parent_pin.verify() {
            let _ = fs::remove_file(&sock_path);
            return Err(err);
        }
        let sock_meta = fs::symlink_metadata(&sock_path).map_err(|e| {
            let _ = fs::remove_file(&sock_path);
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_SOCKET_INVALID: {e}"))
        })?;
        if !sock_meta.file_type().is_socket() || sock_meta.uid() != euid {
            let _ = fs::remove_file(&sock_path);
            return Err(LifecycleAdmissionError::Failed(
                "LIFECYCLE_PARTICIPANT_SOCKET_INVALID".to_owned(),
            ));
        }

        listener.set_nonblocking(true).map_err(|e| {
            let _ = fs::remove_file(&sock_path);
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_BIND_FAILED: {e}"))
        })?;

        let thread_pin_fd = parent_pin.dir_fd.try_clone().map_err(|e| {
            let _ = fs::remove_file(&sock_path);
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_FD_CLONE_FAILED: {e}"))
        })?;
        let thread_pin = Arc::new(ParentPin {
            dir_path: directory,
            dir_fd: thread_pin_fd,
            dev: parent_pin.dev,
            ino: parent_pin.ino,
            uid: parent_pin.uid,
            mode: parent_pin.mode,
        });

        let (running, ended) = UnixStream::pair().map_err(|e| {
            let _ = fs::remove_file(&sock_path);
            LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_BIND_FAILED: {e}"))
        })?;
        let controller = self.clone();
        let role_owned = role.to_owned();

        let handle = thread::Builder::new()
            .name(format!("xpanel-lifecycle-{role_owned}"))
            .spawn(move || {
                let mut worker_handles: Vec<JoinHandle<()>> = Vec::new();
                // Asleep until somebody connects or the participant closes.
                while peer_waits(&listener, &ended) {
                    let mut i = 0;
                    while i < worker_handles.len() {
                        if worker_handles[i].is_finished() {
                            let finished = worker_handles.swap_remove(i);
                            let _ = finished.join();
                        } else {
                            i += 1;
                        }
                    }

                    match listener.accept() {
                        Ok((stream, _)) => {
                            if worker_handles.len() >= MAX_PARTICIPANT_WORKERS {
                                drop(stream);
                                continue;
                            }
                            let worker_controller = controller.clone();
                            let worker_role = role_owned.clone();
                            let worker_start = start.clone();
                            let worker_fence = on_fence.clone();
                            let worker_pin = Arc::clone(&thread_pin);
                            if let Ok(wh) = thread::Builder::new()
                                .name(format!("xpanel-lifecycle-{role_owned}-conn"))
                                .spawn(move || {
                                    handle_participant_connection(
                                        stream,
                                        &worker_controller,
                                        &worker_role,
                                        &worker_start,
                                        worker_fence.as_ref(),
                                        &worker_pin,
                                    );
                                })
                            {
                                worker_handles.push(wh);
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => break,
                    }
                }
                for wh in worker_handles {
                    let _ = wh.join();
                }
            })
            .map_err(|e| {
                let _ = fs::remove_file(&sock_path);
                LifecycleAdmissionError::Failed(format!("LIFECYCLE_PARTICIPANT_THREAD_FAILED: {e}"))
            })?;

        Ok(ParticipantHandle {
            socket_path: sock_path,
            parent_pin: Some(parent_pin),
            sock_dev: sock_meta.dev(),
            sock_ino: sock_meta.ino(),
            sock_uid: sock_meta.uid(),
            running: Some(running),
            thread: Some(handle),
            closed: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempLifecycleDir {
        path: PathBuf,
    }

    impl TempLifecycleDir {
        fn new() -> Self {
            loop {
                let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
                let path = PathBuf::from(format!("/tmp/xps-{}-{seq}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                        return Self { path };
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("failed to create test dir {}: {e}", path.display()),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn join(&self, rel: &str) -> PathBuf {
            self.path.join(rel)
        }
    }

    impl Drop for TempLifecycleDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn valid_barrier_json(op_id: &str) -> serde_json::Value {
        serde_json::json!({
            "schemaVersion": 1,
            "operationId": op_id,
            "reference": "XP-JOB-2026-000001",
            "kind": "upgrade",
            "phase": "pending",
            "requestFingerprint": "a".repeat(64),
            "sequence": 1,
            "createdAt": "2026-12-15T00:00:00.000Z"
        })
    }

    #[test]
    fn parse_lifecycle_barrier_validates_strictly() {
        let valid = valid_barrier_json("11111111-2222-3333-4444-555555555555");
        let parsed = parse_lifecycle_barrier(&valid).expect("valid barrier");
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.kind, "upgrade");
        assert_eq!(parsed.phase, "pending");
        assert_eq!(parsed.sequence, 1);

        let mut null_ref = valid.clone();
        null_ref["reference"] = serde_json::Value::Null;
        assert!(parse_lifecycle_barrier(&null_ref).is_ok());

        let mut bad_extra = valid.clone();
        bad_extra["extra"] = serde_json::json!(true);
        assert!(parse_lifecycle_barrier(&bad_extra).is_err());

        let mut bad_kind = valid.clone();
        bad_kind["kind"] = serde_json::json!("unknown");
        assert!(parse_lifecycle_barrier(&bad_kind).is_err());

        let mut bad_seq = valid.clone();
        bad_seq["sequence"] = serde_json::json!(0);
        assert!(parse_lifecycle_barrier(&bad_seq).is_err());

        let mut bad_ref = valid.clone();
        bad_ref["reference"] = serde_json::json!("JOB-000001");
        assert!(parse_lifecycle_barrier(&bad_ref).is_err());
    }

    #[test]
    fn try_enter_writer_refuses_when_barrier_present() {
        let dir = TempLifecycleDir::new();
        let lock_path = dir.join("writer.lock");
        let barrier_path = dir.join("writer-barrier.json");

        File::create(&lock_path).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();

        let ctrl =
            LifecycleAdmissionController::new_with_paths(dir.path(), &barrier_path, &lock_path);
        assert!(ctrl.is_managed());

        let guard = ctrl.try_enter_writer().unwrap().expect("writer admitted");
        assert_eq!(ctrl.active_writers(), 1);
        drop(guard);
        assert_eq!(ctrl.active_writers(), 0);

        let barrier_bytes =
            serde_json::to_vec(&valid_barrier_json("11111111-2222-3333-4444-555555555555"))
                .unwrap();
        fs::write(&barrier_path, &barrier_bytes).unwrap();
        fs::set_permissions(&barrier_path, fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(
            ctrl.try_enter_writer().unwrap_err(),
            LifecycleAdmissionError::Fenced
        );
        assert_eq!(
            ctrl.assert_writes_allowed().unwrap_err(),
            LifecycleAdmissionError::Fenced
        );
        let status = ctrl.public_status();
        assert!(status.active);
        assert_eq!(status.phase, "pending");
        assert_eq!(status.kind.as_deref(), Some("upgrade"));
    }

    #[test]
    fn participant_condvar_drains_active_writer_when_fenced() {
        let dir = TempLifecycleDir::new();
        let lock_path = dir.join("writer.lock");
        let barrier_path = dir.join("writer-barrier.json");
        let rt_dir = dir.join("lifecycle-api");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::set_permissions(&rt_dir, fs::Permissions::from_mode(0o700)).unwrap();

        File::create(&lock_path).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();

        let ctrl = LifecycleAdmissionController::new_for_participant_test(
            dir.path(),
            &barrier_path,
            &lock_path,
            dir.path(),
        );
        let fence_hits = Arc::new(AtomicUsize::new(0));
        let fence_hits_cb = Arc::clone(&fence_hits);
        let participant = ctrl
            .start_participant(
                "api",
                Some(Arc::new(move || {
                    fence_hits_cb.fetch_add(1, Ordering::SeqCst);
                })),
            )
            .expect("participant started");

        let guard = ctrl.try_enter_writer().unwrap().expect("writer admitted");
        assert_eq!(ctrl.active_writers(), 1);

        let barrier_bytes =
            serde_json::to_vec(&valid_barrier_json("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"))
                .unwrap();
        fs::write(&barrier_path, &barrier_bytes).unwrap();
        fs::set_permissions(&barrier_path, fs::Permissions::from_mode(0o644)).unwrap();

        let sock_path = participant.socket_path().to_path_buf();
        let client_thread = thread::spawn(move || {
            let mut stream = UnixStream::connect(&sock_path).unwrap();
            let req = serde_json::json!({
                "nonce": "b".repeat(64),
                "operationId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
            })
            .to_string();
            stream.write_all(format!("{req}\n").as_bytes()).unwrap();
            stream.flush().unwrap();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            resp
        });

        // The answer waits for the writer that is still in.
        thread::sleep(Duration::from_millis(60));
        assert!(!client_thread.is_finished());
        drop(guard);

        let resp_raw = client_thread.join().unwrap();
        let resp: serde_json::Value = serde_json::from_str(resp_raw.trim()).unwrap();
        assert_eq!(resp["fenced"], serde_json::json!(true));
        assert_eq!(resp["activeWriters"], serde_json::json!(0));
        assert_eq!(resp["role"], serde_json::json!("api"));
        assert_eq!(fence_hits.load(Ordering::SeqCst), 1);

        participant.close().unwrap();
    }

    #[test]
    fn exact_mode_is_enforced_for_lock_and_barrier() {
        let dir = TempLifecycleDir::new();
        let lock_path = dir.join("writer.lock");
        let barrier_path = dir.join("writer-barrier.json");

        File::create(&lock_path).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o640)).unwrap();

        let ctrl =
            LifecycleAdmissionController::new_with_paths(dir.path(), &barrier_path, &lock_path);
        assert!(!ctrl.is_managed());
        assert!(ctrl.try_enter_writer().is_err());

        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(ctrl.is_managed());

        let barrier_bytes =
            serde_json::to_vec(&valid_barrier_json("11111111-2222-3333-4444-555555555555"))
                .unwrap();
        fs::write(&barrier_path, &barrier_bytes).unwrap();
        fs::set_permissions(&barrier_path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(ctrl.read_barrier().is_err());

        fs::set_permissions(&barrier_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(ctrl.read_barrier().unwrap().is_some());
    }

    /// It runs in both services for as long as they do: a poll of the socket was close to half of the
    /// agent's idle processor time and nearly all of the API's.
    #[test]
    fn the_participant_sleeps_until_a_peer_connects_or_it_closes() {
        let switches = || -> u64 {
            let status = fs::read_to_string("/proc/thread-self/status").unwrap();
            let line = status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"));
            line.unwrap().trim().parse().unwrap()
        };
        let dir = TempLifecycleDir::new();
        let path = dir.join("participant.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (running, ended) = UnixStream::pair().unwrap();
        let waiter = thread::spawn(move || {
            let before = switches();
            let peer = peer_waits(&listener, &ended);
            let woken = switches() - before;
            drop(listener.accept().unwrap());
            (peer, woken, peer_waits(&listener, &ended))
        });
        thread::sleep(Duration::from_millis(200));
        let _peer = UnixStream::connect(&path).unwrap();
        thread::sleep(Duration::from_millis(20));
        drop(running);
        let (peer, woken, after_close) = waiter.join().unwrap();
        assert!(peer && !after_close);
        assert!(woken <= 2, "woke {woken} times while nobody connected");
    }

    #[test]
    fn participant_checked_maps_fence_error_and_handles_stalled_peer_without_blocking() {
        let dir = TempLifecycleDir::new();
        let lock_path = dir.join("writer.lock");
        let barrier_path = dir.join("writer-barrier.json");
        let rt_dir = dir.join("lifecycle-api");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::set_permissions(&rt_dir, fs::Permissions::from_mode(0o700)).unwrap();

        File::create(&lock_path).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        let barrier_bytes =
            serde_json::to_vec(&valid_barrier_json("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"))
                .unwrap();
        fs::write(&barrier_path, &barrier_bytes).unwrap();
        fs::set_permissions(&barrier_path, fs::Permissions::from_mode(0o644)).unwrap();

        let ctrl = LifecycleAdmissionController::new_for_participant_test(
            dir.path(),
            &barrier_path,
            &lock_path,
            dir.path(),
        );
        let participant = ctrl
            .start_participant_checked(
                "api",
                Some(Arc::new(|| {
                    Err(xpanel_core::XpanelError::new(
                        xpanel_core::ErrorCode::ServiceUnavailable,
                        "fence failed",
                    ))
                })),
            )
            .expect("participant started");

        let sock_path = participant.socket_path().to_path_buf();
        // Hold open a stalled peer that sends nothing (so its worker sits on read timeout)
        let stalled = UnixStream::connect(&sock_path).unwrap();

        let mut fast = UnixStream::connect(&sock_path).unwrap();
        let req = serde_json::json!({
            "nonce": "c".repeat(64),
            "operationId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        })
        .to_string();
        fast.write_all(format!("{req}\n").as_bytes()).unwrap();
        fast.flush().unwrap();
        let mut resp = String::new();
        fast.read_to_string(&mut resp).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(resp.trim()).unwrap();
        assert_eq!(
            parsed["refused"],
            serde_json::json!("LIFECYCLE_WRITER_FENCE_FAILED")
        );

        drop(stalled);
        participant.close().unwrap();
    }
}
