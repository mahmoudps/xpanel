//! Terminal PTY session manager invoking `/opt/xpanel/bin/xpanel-terminal-pty`
//! inside `systemd-run` with framed stdin `[type:u8][len:u16 BE][payload]` and NDJSON output.

use crate::account_files::read_installed_helper_digest;
use crate::crypto_util::{base64_encode, constant_time_eq, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, is_active_account_status, is_valid_uuid, now_iso_utc,
};
use crate::state_store::FileDesiredStateStore;
use bytes::Bytes;
use futures::Stream;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use xpanel_core::protocol::PtyFrameType;
use xpanel_core::{ErrorCode, Result, ShellAccess};

pub const DEFAULT_TERMINAL_PTY_HELPER: &str = "/opt/xpanel/bin/xpanel-terminal-pty";
pub const MAX_TERMINAL_SESSIONS: usize = 8;
/// Of the host's sessions, those one account holds at most, one that is ending included.
const ACCOUNT_TERMINAL_SESSIONS: usize = 2;
/// Of the host's sessions, the places only the administrator's own terminal takes.
const ROOT_TERMINAL_PLACES: usize = 2;
pub const TERMINAL_MAX_INPUT_BYTES: usize = 4096;
pub const TERMINAL_IDLE_TIMEOUT_MS: u64 = 15 * 60_000;
pub const TERMINAL_ABSOLUTE_TIMEOUT_MS: u64 = 60 * 60_000;
pub const TERMINAL_OUTPUT_BYTES_PER_SEC: usize = 64 * 1024;
pub const TERMINAL_OUTPUT_BURST_BYTES: usize = 256 * 1024;
pub const TERMINAL_MAX_BUFFERED_BYTES: usize = 256 * 1024;
pub const TERMINAL_MIN_COLS: u16 = 20;
pub const TERMINAL_MAX_COLS: u16 = 500;
pub const TERMINAL_MIN_ROWS: u16 = 5;
pub const TERMINAL_MAX_ROWS: u16 = 200;
pub const TERMINAL_EXIT_GRACE_MS: u64 = 3000;

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum TerminalTarget {
    Root,
    Account {
        account: AccountRecord,
        /// Shell Fork Bomb Protection is on: the session starts without PAM, so it carries the
        /// limits itself.
        fork_bomb: bool,
    },
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionInfo {
    pub id: String,
    pub started_at: String,
    pub idle_timeout_seconds: u64,
    pub absolute_timeout_seconds: u64,
}

#[derive(Debug, Clone)]
enum TerminalCommand {
    Input(Vec<u8>),
    Resize(u16, u16),
    Hangup(&'static str),
}

struct SessionHandle {
    id: String,
    principal_id: String,
    account_id: Option<String>,
    cmd_tx: mpsc::Sender<TerminalCommand>,
    output_rx: Option<mpsc::Receiver<Bytes>>,
    ending: bool,
}

pub struct TerminalSessionManager {
    helper_path: Option<PathBuf>,
    sessions: Arc<Mutex<HashMap<String, SessionHandle>>>,
}

/// Whether one more terminal opens beside the open ones, each named by its account (`None` for
/// the administrator's own). An account keeps to its share and leaves the administrator's places
/// free.
fn has_place(open: &[Option<&str>], account: Option<&str>) -> bool {
    let own = open.iter().filter(|o| **o == account).count();
    let accounts = open.iter().flatten().count();
    open.len() < MAX_TERMINAL_SESSIONS
        && (account.is_none()
            || (own < ACCOUNT_TERMINAL_SESSIONS
                && accounts < MAX_TERMINAL_SESSIONS - ROOT_TERMINAL_PLACES))
}

impl TerminalSessionManager {
    pub fn initialize(helper_path: impl Into<PathBuf>) -> Self {
        let path = helper_path.into();
        let verified = if verify_terminal_pty_helper(&path) {
            Some(path)
        } else {
            None
        };
        Self {
            helper_path: verified,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_available(&self) -> bool {
        self.helper_path.is_some()
    }

    pub fn capability_json(&self) -> serde_json::Value {
        if self.helper_path.is_some() {
            serde_json::json!({
                "execution": {
                    "state": "available",
                    "idleTimeoutSeconds": TERMINAL_IDLE_TIMEOUT_MS / 1000,
                    "absoluteTimeoutSeconds": TERMINAL_ABSOLUTE_TIMEOUT_MS / 1000,
                    "maxInputBytes": TERMINAL_MAX_INPUT_BYTES,
                }
            })
        } else {
            serde_json::json!({
                "execution": {
                    "state": "unavailable",
                    "reason": "terminal_helper_not_installed",
                }
            })
        }
    }

    pub async fn open_session(
        &self,
        principal_id: &str,
        target: TerminalTarget,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalSessionInfo> {
        let Some(ref helper_path) = self.helper_path else {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "terminal sessions are unavailable on this host",
                &[("stateChanged", serde_json::json!(false))],
            ));
        };
        if !(TERMINAL_MIN_COLS..=TERMINAL_MAX_COLS).contains(&cols) {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                format!(
                    "terminal columns must be an integer from {TERMINAL_MIN_COLS} to {TERMINAL_MAX_COLS}"
                ),
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        if !(TERMINAL_MIN_ROWS..=TERMINAL_MAX_ROWS).contains(&rows) {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                format!(
                    "terminal rows must be an integer from {TERMINAL_MIN_ROWS} to {TERMINAL_MAX_ROWS}"
                ),
                &[("stateChanged", serde_json::json!(false))],
            ));
        }

        let mut map = self.sessions.lock().await;
        if map
            .values()
            .any(|s| s.principal_id == principal_id && !s.ending)
        {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                "a terminal session is already open for this user",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let account = match &target {
            TerminalTarget::Root => None,
            TerminalTarget::Account { account, .. } => Some(account.account.id.as_str()),
        };
        let open: Vec<_> = map.values().map(|s| s.account_id.as_deref()).collect();
        if !has_place(&open, account) {
            return Err(xpanel_err_detail(
                ErrorCode::LimitExceeded,
                "the host terminal session limit is reached",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }

        let id = uuid::Uuid::new_v4().to_string();
        let started_at = now_iso_utc();
        let account_id = match &target {
            TerminalTarget::Root => None,
            TerminalTarget::Account { account, .. } => {
                if account.account.shell != ShellAccess::Jailed {
                    return Err(xpanel_err_detail(
                        ErrorCode::Forbidden,
                        "jailed shell access is disabled for this account",
                        &[("stateChanged", serde_json::json!(false))],
                    ));
                }
                Some(account.account.id.clone())
            }
        };

        let argv = build_terminal_systemd_argv(&id, &target, cols, rows, helper_path);
        let (cmd_tx, cmd_rx) = mpsc::channel::<TerminalCommand>(64);
        let (out_tx, out_rx) = mpsc::channel::<Bytes>(128);

        map.insert(
            id.clone(),
            SessionHandle {
                id: id.clone(),
                principal_id: principal_id.to_string(),
                account_id,
                cmd_tx,
                output_rx: Some(out_rx),
                ending: false,
            },
        );
        drop(map);

        let sessions_ref = Arc::clone(&self.sessions);
        let session_id = id.clone();
        tokio::spawn(async move {
            run_pty_session_task(session_id.clone(), argv, cmd_rx, out_tx).await;
            sessions_ref.lock().await.remove(&session_id);
        });

        Ok(TerminalSessionInfo {
            id,
            started_at,
            idle_timeout_seconds: TERMINAL_IDLE_TIMEOUT_MS / 1000,
            absolute_timeout_seconds: TERMINAL_ABSOLUTE_TIMEOUT_MS / 1000,
        })
    }

    pub async fn attach_output(
        &self,
        id: &str,
        principal_id: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = std::result::Result<Bytes, std::io::Error>> + Send>>>
    {
        if self.helper_path.is_none() {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "terminal sessions are unavailable on this host",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        if !is_valid_uuid(id) {
            return Err(xpanel_err_detail(
                ErrorCode::NotFound,
                "terminal session not found",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let mut map = self.sessions.lock().await;
        let session = map
            .get_mut(id)
            .filter(|s| s.principal_id == principal_id && !s.ending)
            .ok_or_else(|| {
                xpanel_err_detail(
                    ErrorCode::NotFound,
                    "terminal session not found",
                    &[("stateChanged", serde_json::json!(false))],
                )
            })?;
        let rx = session.output_rx.take().ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::Conflict,
                "the terminal output is already attached",
                &[("stateChanged", serde_json::json!(false))],
            )
        })?;
        let cmd_tx = session.cmd_tx.clone();
        let stream = async_stream_from_rx(rx, cmd_tx);
        Ok(Box::pin(stream))
    }

    pub async fn send_input(&self, id: &str, principal_id: &str, data: &str) -> Result<()> {
        if self.helper_path.is_none() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "terminal sessions are unavailable on this host",
            ));
        }
        if data.is_empty() {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                "terminal input must be a non-empty string",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let bytes = data.as_bytes();
        if bytes.len() > TERMINAL_MAX_INPUT_BYTES {
            return Err(xpanel_err_detail(
                ErrorCode::LimitExceeded,
                format!(
                    "terminal input is limited to {TERMINAL_MAX_INPUT_BYTES} bytes per message"
                ),
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let tx = self.owned_tx(id, principal_id).await?;
        let _ = tx.send(TerminalCommand::Input(bytes.to_vec())).await;
        Ok(())
    }

    pub async fn resize(&self, id: &str, principal_id: &str, cols: u16, rows: u16) -> Result<()> {
        if self.helper_path.is_none() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "terminal sessions are unavailable on this host",
            ));
        }
        if !(TERMINAL_MIN_COLS..=TERMINAL_MAX_COLS).contains(&cols)
            || !(TERMINAL_MIN_ROWS..=TERMINAL_MAX_ROWS).contains(&rows)
        {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                "terminal dimensions out of range",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let tx = self.owned_tx(id, principal_id).await?;
        let _ = tx.send(TerminalCommand::Resize(cols, rows)).await;
        Ok(())
    }

    pub async fn close_session(&self, id: &str, principal_id: &str) -> Result<()> {
        if self.helper_path.is_none() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "terminal sessions are unavailable on this host",
            ));
        }
        let tx = {
            let mut map = self.sessions.lock().await;
            let session = map
                .get_mut(id)
                .filter(|s| s.principal_id == principal_id && !s.ending)
                .ok_or_else(|| {
                    xpanel_err_detail(
                        ErrorCode::NotFound,
                        "terminal session not found",
                        &[("stateChanged", serde_json::json!(false))],
                    )
                })?;
            session.ending = true;
            session.cmd_tx.clone()
        };
        let _ = tx.send(TerminalCommand::Hangup("closed")).await;
        Ok(())
    }

    pub async fn close_all(&self) {
        let txs: Vec<_> = {
            let mut map = self.sessions.lock().await;
            map.values_mut()
                .filter(|s| !s.ending)
                .map(|s| {
                    s.ending = true;
                    s.cmd_tx.clone()
                })
                .collect()
        };
        for tx in txs {
            let _ = tx.send(TerminalCommand::Hangup("closed")).await;
        }
    }

    pub async fn revoke_unauthorized(
        &self,
        db: &dyn AgentDbPort,
        store: &FileDesiredStateStore,
    ) -> usize {
        let live: Vec<(
            String,
            String,
            Option<String>,
            mpsc::Sender<TerminalCommand>,
        )> = {
            let map = self.sessions.lock().await;
            map.values()
                .filter(|s| !s.ending)
                .map(|s| {
                    (
                        s.id.clone(),
                        s.principal_id.clone(),
                        s.account_id.clone(),
                        s.cmd_tx.clone(),
                    )
                })
                .collect()
        };
        let mut revoked = 0usize;
        for (id, pid, aid, tx) in live {
            let p_ok = db
                .get_principal(&pid)
                .await
                .ok()
                .flatten()
                .map(|p| !p.disabled)
                .unwrap_or(false);
            let a_ok = match aid.as_deref() {
                None => true,
                Some(account_id) => store
                    .get_account(account_id)
                    .ok()
                    .flatten()
                    .map(|a| is_active_account_status(a.account.status))
                    .unwrap_or(false),
            };
            if !p_ok || !a_ok {
                if let Some(s) = self.sessions.lock().await.get_mut(&id) {
                    s.ending = true;
                }
                let _ = tx.send(TerminalCommand::Hangup("revoked")).await;
                revoked += 1;
            }
        }
        revoked
    }

    async fn owned_tx(
        &self,
        id: &str,
        principal_id: &str,
    ) -> Result<mpsc::Sender<TerminalCommand>> {
        if !is_valid_uuid(id) {
            return Err(xpanel_err_detail(
                ErrorCode::NotFound,
                "terminal session not found",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let map = self.sessions.lock().await;
        map.get(id)
            .filter(|s| s.principal_id == principal_id && !s.ending)
            .map(|s| s.cmd_tx.clone())
            .ok_or_else(|| {
                xpanel_err_detail(
                    ErrorCode::NotFound,
                    "terminal session not found",
                    &[("stateChanged", serde_json::json!(false))],
                )
            })
    }
}

fn async_stream_from_rx(
    rx: mpsc::Receiver<Bytes>,
    cmd_tx: mpsc::Sender<TerminalCommand>,
) -> impl Stream<Item = std::result::Result<Bytes, std::io::Error>> + Send {
    struct DropGuard {
        cmd_tx: mpsc::Sender<TerminalCommand>,
    }
    impl Drop for DropGuard {
        fn drop(&mut self) {
            let _ = self.cmd_tx.try_send(TerminalCommand::Hangup("closed"));
        }
    }
    let guard = DropGuard { cmd_tx };
    futures::stream::unfold((rx, guard), |(mut rx, guard)| async move {
        rx.recv().await.map(|chunk| (Ok(chunk), (rx, guard)))
    })
}

pub fn terminal_frame(frame_type: PtyFrameType, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(3 + payload.len());
    frame.push(frame_type as u8);
    let len = payload.len() as u16;
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

pub fn resize_frame(cols: u16, rows: u16) -> Vec<u8> {
    let mut payload = [0u8; 4];
    payload[0..2].copy_from_slice(&cols.to_be_bytes());
    payload[2..4].copy_from_slice(&rows.to_be_bytes());
    terminal_frame(PtyFrameType::Resize, &payload)
}

pub fn verify_terminal_pty_helper(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || meta.uid() != 0
        || (meta.mode() & 0o6022) != 0
        || (meta.mode() & 0o111) == 0
    {
        return false;
    }
    let Ok(Some(expected)) = read_installed_helper_digest(path) else {
        return false;
    };
    let Ok(mut f) = open_nofollow_readonly(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return false;
    }
    let actual = sha256_hex(&bytes);
    constant_time_eq(actual.as_bytes(), expected.as_bytes())
}

fn build_terminal_systemd_argv(
    session_id: &str,
    target: &TerminalTarget,
    cols: u16,
    rows: u16,
    helper_path: &Path,
) -> Vec<String> {
    let unit = format!("--unit=xpanel-terminal-{session_id}");
    let runtime_max = format!(
        "RuntimeMaxSec={}s",
        TERMINAL_ABSOLUTE_TIMEOUT_MS / 1000 + 30
    );
    let helper = helper_path.to_string_lossy().into_owned();
    let mut argv = vec![
        "--pipe".to_string(),
        "--wait".to_string(),
        "--collect".to_string(),
        "--quiet".to_string(),
        unit,
        "--property".to_string(),
        runtime_max,
        "--property".to_string(),
        "KillMode=control-group".to_string(),
        "--property".to_string(),
        "TimeoutStopSec=2s".to_string(),
        "--property".to_string(),
        "SendSIGKILL=yes".to_string(),
    ];

    match target {
        TerminalTarget::Root => {
            argv.extend([
                "--working-directory=/root".to_string(),
                "--setenv=HOME=/root".to_string(),
                "--setenv=USER=root".to_string(),
                "--setenv=LOGNAME=root".to_string(),
                "--setenv=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
                    .to_string(),
                "--setenv=TERM=xterm-256color".to_string(),
                "--".to_string(),
                helper,
                cols.to_string(),
                rows.to_string(),
                "/bin/bash".to_string(),
                "-l".to_string(),
            ]);
        }
        TerminalTarget::Account { account, fork_bomb } => {
            let acc = &account.account;
            argv.extend(
                crate::compiler::account_isolation_lines(
                    &acc.username,
                    acc.uid,
                    &acc.home,
                    "",
                    false,
                )
                .lines()
                .map(|l| format!("--property={l}")),
            );
            if *fork_bomb {
                argv.extend(crate::fork_bomb::systemd_properties());
            }
            argv.extend([
                "--property=TasksMax=64".to_string(),
                format!("--working-directory={}", acc.home),
                format!("--setenv=HOME={}", acc.home),
                format!("--setenv=USER={}", acc.username),
                format!("--setenv=LOGNAME={}", acc.username),
                "--setenv=PATH=/usr/local/bin:/usr/bin:/bin".to_string(),
                "--setenv=TERM=xterm-256color".to_string(),
                "--".to_string(),
            ]);
            argv.extend(crate::compiler::bind_guard(None));
            argv.extend([
                helper,
                cols.to_string(),
                rows.to_string(),
                "/bin/bash".to_string(),
                "--norc".to_string(),
                "--noprofile".to_string(),
                "--restricted".to_string(),
            ]);
        }
    }
    argv
}

async fn run_pty_session_task(
    session_id: String,
    argv: Vec<String>,
    mut cmd_rx: mpsc::Receiver<TerminalCommand>,
    out_tx: mpsc::Sender<Bytes>,
) {
    let mut cmd = Command::new(crate::systemd_run::SYSTEMD_RUN);
    cmd.args(crate::systemd_run::host_options(&argv).as_ref())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("SYSTEMD_PAGER", "")
        .env("SYSTEMD_COLORS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            let end = serde_json::json!({ "end": { "reason": "error", "code": null } });
            let _ = out_tx.send(Bytes::from(format!("{end}\n"))).await;
            return;
        }
    };

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();

    let idle_dur = Duration::from_millis(TERMINAL_IDLE_TIMEOUT_MS);
    let abs_deadline =
        tokio::time::Instant::now() + Duration::from_millis(TERMINAL_ABSOLUTE_TIMEOUT_MS);
    let mut idle_deadline = tokio::time::Instant::now() + idle_dur;

    let mut end_reason: Option<&'static str> = None;
    let mut read_buf = [0u8; 8192];
    let mut exit_code: Option<i32> = None;
    let mut tokens = TERMINAL_OUTPUT_BURST_BYTES as f64;
    let mut last_refill = Instant::now();
    let mut pending_chunks: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_bytes = 0usize;

    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(abs_deadline) => {
                end_reason.get_or_insert("absolute");
                drop(stdin.take());
                break;
            }
            _ = tokio::time::sleep_until(idle_deadline) => {
                end_reason.get_or_insert("idle");
                drop(stdin.take());
                break;
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(TerminalCommand::Input(data)) => {
                        idle_deadline = tokio::time::Instant::now() + idle_dur;
                        if let Some(ref mut s) = stdin {
                            let frame = terminal_frame(PtyFrameType::Input, &data);
                            if s.write_all(&frame).await.is_err() {
                                end_reason.get_or_insert("error");
                                break;
                            }
                        }
                    }
                    Some(TerminalCommand::Resize(c, r)) => {
                        if let Some(ref mut s) = stdin {
                            let frame = resize_frame(c, r);
                            let _ = s.write_all(&frame).await;
                        }
                    }
                    Some(TerminalCommand::Hangup(reason)) => {
                        end_reason.get_or_insert(reason);
                        drop(stdin.take());
                        break;
                    }
                    None => {
                        end_reason.get_or_insert("closed");
                        drop(stdin.take());
                        break;
                    }
                }
            }
            read_res = async {
                match stdout.as_mut() {
                    Some(s) => s.read(&mut read_buf).await,
                    None => Ok(0),
                }
            } => {
                match read_res {
                    Ok(0) => {
                        break;
                    }
                    Ok(n) => {
                        let now_inst = Instant::now();
                        let elapsed = now_inst.duration_since(last_refill).as_secs_f64();
                        tokens = (tokens + elapsed * TERMINAL_OUTPUT_BYTES_PER_SEC as f64)
                            .min(TERMINAL_OUTPUT_BURST_BYTES as f64);
                        last_refill = now_inst;
                        tokens -= n as f64;
                        if tokens < 0.0 {
                            let wait_ms = ((-tokens / TERMINAL_OUTPUT_BYTES_PER_SEC as f64) * 1000.0).ceil() as u64;
                            tokio::time::sleep(Duration::from_millis(wait_ms.min(500))).await;
                        }
                        let encoded = base64_encode(&read_buf[..n]);
                        let line = format!("{{\"o\":\"{encoded}\"}}\n");
                        if pending_bytes + n <= TERMINAL_MAX_BUFFERED_BYTES {
                            pending_bytes += n;
                            pending_chunks.push_back(line.into_bytes());
                        }
                        while let Some(front) = pending_chunks.pop_front() {
                            pending_bytes = pending_bytes.saturating_sub(front.len());
                            if out_tx.send(Bytes::from(front)).await.is_err() {
                                end_reason.get_or_insert("closed");
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        end_reason.get_or_insert("error");
                        break;
                    }
                }
            }
        }
    }

    match tokio::time::timeout(Duration::from_millis(TERMINAL_EXIT_GRACE_MS), child.wait()).await {
        Ok(Ok(status)) => {
            exit_code = status.code();
        }
        _ => {
            let _ = Command::new("/usr/bin/systemctl")
                .args([
                    "stop",
                    "--no-block",
                    "--no-ask-password",
                    &format!("xpanel-terminal-{session_id}.service"),
                ])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            let _ = child.kill().await;
            if let Ok(status) = child.wait().await {
                exit_code = status.code();
            }
        }
    }

    let reason = end_reason.unwrap_or("exit");
    let end_line = serde_json::json!({
        "end": {
            "reason": reason,
            "code": exit_code,
        }
    });
    let _ = out_tx.send(Bytes::from(format!("{end_line}\n"))).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_at_its_share_leaves_places_to_others_and_the_administrator() {
        let mut open = vec![Some("a"); ACCOUNT_TERMINAL_SESSIONS];
        assert!(!has_place(&open, Some("a")));
        assert!(has_place(&open, Some("b")));
        open.extend(["b", "c", "d", "e"].map(Some));
        assert!(!has_place(&open, Some("f")));
        assert!(has_place(&open, None));
        open.extend([None; ROOT_TERMINAL_PLACES]);
        assert!(!has_place(&open, None));
    }
}
