//! Root-started privilege-dropped confined account file helper (`protocolVersion: 2`)
//! using `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_XDEV)`
//! and `renameat2(RENAME_NOREPLACE)` inside per-account systemd cgroup v2 slices.

pub mod error;
pub mod ops_archive;
pub mod ops_basic;
pub mod ops_trash;
pub mod ops_tree;
pub mod path;
pub mod syscall;

use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use nix::unistd::geteuid;
use serde_json::Value;
use xpanel_core::protocol::{
    ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, AccountFileContextPayload, AccountFileRequest,
    HelperResponseEnvelope, HelperStdinPayload, MAX_ARCHIVE_BYTES, MAX_CONFINED_ACCOUNT_ID,
    MAX_DIR_MODE, MAX_EDIT_BYTES_CEILING, MAX_FILE_MODE, MAX_HELPER_STDIN_BYTES,
    MAX_HELPER_STDOUT_BYTES, MAX_LIST_ENTRIES_CEILING, MIN_CONFINED_ACCOUNT_ID,
};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::error::{HelperError, HelperResult};
use crate::ops_archive::{
    ArchiveProgress, STOP_REQUESTED, install_stop_handler, op_compress, op_extract,
};
use crate::ops_basic::{
    op_chmod, op_copy, op_get_bytes, op_list, op_mkdir, op_move, op_put_bytes, op_read, op_write,
    op_write_checked,
};
use crate::ops_trash::{op_empty_trash, op_list_trash, op_purge_trash, op_restore, op_trash};
use crate::ops_tree::op_digest_tree;
use crate::syscall::{
    close_extra_fds, current_worker_telemetry, drop_privileges_irreversibly,
    open_and_verify_home_root, verify_account_cgroup,
};

/// Confined file operation dispatcher contract.
pub trait AccountFileDispatcher {
    fn execute(
        &self,
        context: &AccountFileContextPayload,
        request: &AccountFileRequest,
    ) -> Result<Value>;
}

/// Production confined account file dispatcher delegating out-of-process to the
/// root-started `xpanel-account-files` helper binary so the caller's UID/GID are never mutated
/// in-process, while enforcing protocol depth and 4 MiB stdio bounds.
#[derive(Debug, Clone)]
pub struct ConfinedAccountFileDispatcher {
    binary_path: PathBuf,
}

impl Default for ConfinedAccountFileDispatcher {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("/opt/xpanel/bin/xpanel-account-files"),
        }
    }
}

impl ConfinedAccountFileDispatcher {
    pub fn new(binary_path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: binary_path.into(),
        }
    }
}

impl AccountFileDispatcher for ConfinedAccountFileDispatcher {
    fn execute(
        &self,
        context: &AccountFileContextPayload,
        request: &AccountFileRequest,
    ) -> Result<Value> {
        let payload = HelperStdinPayload {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            context: context.clone(),
            request: request.clone(),
        };
        let payload_val = serde_json::to_value(&payload)
            .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))?;
        if !json_within_depth(&payload_val, 0) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "account file request exceeds maximum JSON nesting depth",
            ));
        }
        let expected_op = payload_val
            .get("request")
            .and_then(|r| r.get("op"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let stdin_bytes = serde_json::to_vec(&payload_val)
            .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))?;
        if stdin_bytes.len() > MAX_HELPER_STDIN_BYTES {
            return Err(XpanelError::new(
                ErrorCode::LimitExceeded,
                "account file request exceeds maximum helper stdin size",
            ));
        }

        let mut child = Command::new(&self.binary_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    format!("confined account file helper could not be executed: {e}"),
                )
            })?;

        if let Some(mut child_stdin) = child.stdin.take() {
            let write_res = child_stdin.write_all(&stdin_bytes);
            drop(child_stdin);
            if let Err(e) = write_res
                && e.kind() != io::ErrorKind::BrokenPipe
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(XpanelError::new(
                    ErrorCode::ConfigTestFailed,
                    format!("failed to write request to confined file helper: {e}"),
                ));
            }
        }

        let mut stdout_bytes = Vec::new();
        if let Some(child_stdout) = child.stdout.take() {
            let mut limited = child_stdout.take((MAX_HELPER_STDOUT_BYTES + 1) as u64);
            if let Err(e) = limited.read_to_end(&mut stdout_bytes) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(XpanelError::new(
                    ErrorCode::ConfigTestFailed,
                    format!("failed to read confined file helper stdout: {e}"),
                ));
            }
        }
        if stdout_bytes.len() > MAX_HELPER_STDOUT_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return Err(XpanelError::new(
                ErrorCode::LimitExceeded,
                "confined file helper response exceeds maximum stdout size",
            ));
        }

        let status = child.wait().map_err(|e| {
            XpanelError::new(
                ErrorCode::ConfigTestFailed,
                format!("confined file helper wait failed: {e}"),
            )
        })?;

        let envelope: HelperResponseEnvelope =
            serde_json::from_slice(&stdout_bytes).map_err(|_| {
                XpanelError::new(
                    ErrorCode::ConfigTestFailed,
                    "confined file helper returned malformed JSON",
                )
            })?;
        if envelope.protocol_version != ACCOUNT_FILE_HELPER_PROTOCOL_VERSION {
            return Err(XpanelError::new(
                ErrorCode::ConfigTestFailed,
                "confined file helper returned an unsupported protocol version",
            ));
        }
        if envelope.op != expected_op && !(!envelope.ok && envelope.op == "init") {
            return Err(XpanelError::new(
                ErrorCode::ConfigTestFailed,
                "confined file helper operation mismatch",
            ));
        }

        if !envelope.ok {
            let Some(err_payload) = envelope.error else {
                return Err(XpanelError::new(
                    ErrorCode::ConfigTestFailed,
                    "confined file helper returned an invalid error payload",
                ));
            };
            let code = serde_json::from_value::<ErrorCode>(Value::String(err_payload.code))
                .unwrap_or(ErrorCode::ConfigTestFailed);
            let mut detail = std::collections::BTreeMap::new();
            detail.insert("errno".to_string(), Value::from(err_payload.errno));
            detail.insert("errnoName".to_string(), Value::from(err_payload.errno_name));
            if let Some(reason) = err_payload.reason {
                detail.insert("reason".to_string(), Value::from(reason));
            }
            return Err(XpanelError::with_detail(code, err_payload.message, detail));
        }

        if !status.success() {
            return Err(XpanelError::new(
                ErrorCode::ConfigTestFailed,
                "confined file helper reported ok with non-zero exit status",
            ));
        }

        Ok(envelope.result.unwrap_or(Value::Null))
    }
}

fn json_within_depth(v: &Value, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    match v {
        Value::Array(arr) => arr.iter().all(|item| json_within_depth(item, depth + 1)),
        Value::Object(map) => map.values().all(|val| json_within_depth(val, depth + 1)),
        _ => true,
    }
}

fn read_bounded_stdin() -> HelperResult<String> {
    let mut stdin = io::stdin().lock();
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 65536];
    loop {
        match stdin.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_HELPER_STDIN_BYTES {
                    return Err(HelperError::new(
                        ErrorCode::LimitExceeded,
                        libc::E2BIG,
                        "request exceeds maximum stdin size",
                    ));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(HelperError::from_io(&e, "read stdin failed")),
        }
    }
    if buf.is_empty() {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "stdin request must be non-empty valid UTF-8 JSON",
        ));
    }
    String::from_utf8(buf).map_err(|_| {
        HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "stdin request must be non-empty valid UTF-8 JSON",
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn execute_dispatched_op(
    op: &str,
    home_dirfd: std::os::fd::BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_edit_bytes: usize,
    max_file_mode: i64,
    max_dir_mode: i64,
    max_list_entries: usize,
    archive_quota_bytes: u64,
) -> HelperResult<Value> {
    run_operation(
        op,
        home_dirfd,
        uid,
        req,
        max_edit_bytes,
        max_file_mode,
        max_dir_mode,
        max_list_entries,
        archive_quota_bytes,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_operation(
    op: &str,
    home_dirfd: std::os::fd::BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_edit_bytes: usize,
    max_file_mode: i64,
    max_dir_mode: i64,
    max_list_entries: usize,
    archive_quota_bytes: u64,
) -> HelperResult<Value> {
    match op {
        "list" => op_list(home_dirfd, uid, req, max_list_entries),
        "read" => op_read(home_dirfd, uid, req, max_edit_bytes),
        "write" => op_write(home_dirfd, uid, req, max_edit_bytes, max_file_mode),
        "write-checked" => op_write_checked(home_dirfd, uid, req, max_edit_bytes, max_file_mode),
        "put-bytes" => op_put_bytes(home_dirfd, uid, req, max_file_mode),
        "get-bytes" => op_get_bytes(home_dirfd, uid, req),
        "mkdir" => op_mkdir(home_dirfd, uid, req, max_dir_mode),
        "chmod" => op_chmod(home_dirfd, uid, req, max_file_mode, max_dir_mode),
        "move" => op_move(home_dirfd, uid, req),
        "copy" => op_copy(
            home_dirfd,
            uid,
            req,
            max_file_mode,
            max_dir_mode,
            max_list_entries,
        ),
        "compress" => op_compress(
            home_dirfd,
            uid,
            req,
            max_file_mode,
            max_list_entries,
            archive_quota_bytes,
            &mut ArchiveProgress::new(&mut io::stderr(), &STOP_REQUESTED),
        ),
        "extract" => op_extract(
            home_dirfd,
            uid,
            req,
            max_list_entries,
            archive_quota_bytes,
            &mut ArchiveProgress::new(&mut io::stderr(), &STOP_REQUESTED),
        ),
        "digest-tree" => op_digest_tree(home_dirfd, uid, req, max_file_mode),
        "trash" => op_trash(home_dirfd, uid, req),
        "list-trash" => op_list_trash(home_dirfd, uid, max_list_entries),
        "restore" => op_restore(home_dirfd, uid, req, max_file_mode, max_dir_mode),
        "empty-trash" => op_empty_trash(home_dirfd, uid, req),
        "purge-trash" => op_purge_trash(home_dirfd, uid, req),
        _ => Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "unsupported account file operation",
        )),
    }
}

fn execute_context_and_request(
    ctx: &Value,
    req: &Value,
    op_out: &mut String,
    verified_cgroup: &mut Option<String>,
    hold_open_ms_out: &mut u64,
) -> HelperResult<Value> {
    let Some(op) = req.get("op").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "request.op is required",
        ));
    };
    if op.is_empty() || op.len() >= 32 {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "request.op is required",
        ));
    }
    *op_out = op.to_string();

    let (Some(_username), Some(uid_i64), Some(gid_i64), Some(home_root)) = (
        ctx.get("username").and_then(Value::as_str),
        ctx.get("uid").and_then(Value::as_i64),
        ctx.get("gid").and_then(Value::as_i64),
        ctx.get("homeRoot").and_then(Value::as_str),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "context requires username, uid, gid, and homeRoot",
        ));
    };

    let max_edit_bytes = ctx
        .get("maxEditBytes")
        .and_then(Value::as_i64)
        .unwrap_or(MAX_EDIT_BYTES_CEILING as i64);
    let max_file_mode = ctx
        .get("maxFileMode")
        .and_then(Value::as_i64)
        .unwrap_or(MAX_FILE_MODE as i64);
    let max_dir_mode = ctx
        .get("maxDirMode")
        .and_then(Value::as_i64)
        .unwrap_or(MAX_DIR_MODE as i64);
    let max_list_entries = ctx
        .get("maxListEntries")
        .and_then(Value::as_i64)
        .unwrap_or(MAX_LIST_ENTRIES_CEILING as i64);

    let mut archive_quota_bytes = 0u64;
    if let Some(disk_quota_mb) = ctx.get("diskQuotaMb").and_then(Value::as_i64)
        && disk_quota_mb > 0
        && (disk_quota_mb as u64) <= MAX_ARCHIVE_BYTES / (1024 * 1024)
    {
        archive_quota_bytes = (disk_quota_mb as u64) * 1024 * 1024;
    }

    if max_edit_bytes <= 0
        || max_edit_bytes > MAX_EDIT_BYTES_CEILING as i64
        || max_file_mode <= 0
        || max_file_mode > 0o640
        || (max_file_mode & !0o640) != 0
        || max_dir_mode <= 0
        || max_dir_mode > 0o750
        || (max_dir_mode & !0o750) != 0
        || max_list_entries <= 0
        || max_list_entries > MAX_LIST_ENTRIES_CEILING as i64
    {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "context limits exceed helper safety ceilings",
        ));
    }

    if uid_i64 < i64::from(MIN_CONFINED_ACCOUNT_ID)
        || uid_i64 > i64::from(MAX_CONFINED_ACCOUNT_ID)
        || gid_i64 < i64::from(MIN_CONFINED_ACCOUNT_ID)
        || gid_i64 > i64::from(MAX_CONFINED_ACCOUNT_ID)
    {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "account UID and GID must be in 1000..65533",
        ));
    }
    let account_uid = uid_i64 as u32;
    let account_gid = gid_i64 as u32;

    if geteuid().as_raw() != 0 {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EPERM,
            "xpanel-account-files supervisor must start as root (UID 0)",
        ));
    }

    let Some(require_cgroup) = ctx.get("requireCgroup").and_then(Value::as_bool) else {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "confined systemd file worker context is required",
        ));
    };
    let (Some(cgroup_path), Some(worker_unit)) = (
        ctx.get("cgroupPath").and_then(Value::as_str),
        ctx.get("workerUnit").and_then(Value::as_str),
    ) else {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "confined systemd file worker context is required",
        ));
    };
    if !require_cgroup || cgroup_path.bytes().any(|b| b == 0) || worker_unit.bytes().any(|b| b == 0)
    {
        return Err(HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EINVAL,
            "confined systemd file worker context is required",
        ));
    }

    if let Some(hold_open_ms) = ctx.get("holdOpenMs").and_then(Value::as_i64) {
        if !(0..=2000).contains(&hold_open_ms) {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "holdOpenMs must be in 0..2000",
            ));
        }
        *hold_open_ms_out = hold_open_ms as u64;
    }

    // 1. Verify systemd placement and worker budgets before any tenant home access.
    let actual_cgroup = verify_account_cgroup(cgroup_path, worker_unit, account_uid)?;
    *verified_cgroup = Some(actual_cgroup);

    // 2. Open and verify the trusted homeRoot descriptor while still root.
    let home_dirfd = open_and_verify_home_root(home_root, account_uid, account_gid)?;

    // 3. Irreversibly drop supplementary groups, GID, UID, and set PR_SET_NO_NEW_PRIVS.
    drop_privileges_irreversibly(home_dirfd.as_fd(), account_uid, account_gid)?;

    // 4. Dispatch operation strictly relative to home_dirfd.
    run_operation(
        op,
        home_dirfd.as_fd(),
        account_uid,
        req,
        max_edit_bytes as usize,
        max_file_mode,
        max_dir_mode,
        max_list_entries as usize,
        archive_quota_bytes,
    )
}

fn execute_stdio_inner(
    op_out: &mut String,
    verified_cgroup: &mut Option<String>,
    hold_open_ms: &mut u64,
) -> HelperResult<Value> {
    if std::env::args_os().count() != 1 {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "xpanel-account-files accepts no command-line arguments",
        ));
    }

    let raw = read_bounded_stdin()?;
    let root: Value = serde_json::from_str(&raw).map_err(|_| {
        HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "request body must be a single valid JSON object",
        )
    })?;
    if !root.is_object() || !json_within_depth(&root, 0) {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "request body must be a single valid JSON object",
        ));
    }

    let Some(proto) = root.get("protocolVersion").and_then(Value::as_i64) else {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EPROTO,
            "unsupported helper protocol version",
        ));
    };
    if proto != i64::from(ACCOUNT_FILE_HELPER_PROTOCOL_VERSION) {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EPROTO,
            "unsupported helper protocol version",
        ));
    }

    let (Some(ctx), Some(req)) = (root.get("context"), root.get("request")) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "context and request objects are required",
        ));
    };
    if !ctx.is_object() || !req.is_object() {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "context and request objects are required",
        ));
    }

    execute_context_and_request(ctx, req, op_out, verified_cgroup, hold_open_ms)
}

/// Runs the complete stdio session and returns the wire envelope plus optional `holdOpenMs` window.
pub fn run_stdio_session() -> (HelperResponseEnvelope, u64) {
    close_extra_fds();
    install_stop_handler();
    let mut op = "init".to_string();
    let mut verified_cgroup: Option<String> = None;
    let mut hold_open_ms: u64 = 0;

    let outcome = execute_stdio_inner(&mut op, &mut verified_cgroup, &mut hold_open_ms);
    let worker = current_worker_telemetry(verified_cgroup.as_deref());

    let envelope = match outcome {
        Ok(result) => HelperResponseEnvelope {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            ok: true,
            op,
            worker,
            result: Some(result),
            error: None,
        },
        Err(err) => HelperResponseEnvelope {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            ok: false,
            op,
            worker,
            result: None,
            error: Some(err.into_payload()),
        },
    };
    (envelope, hold_open_ms)
}

/// Entrypoint invoked by `main.rs` reading JSON from stdin and returning `HelperResponseEnvelope`.
pub fn run_from_stdio() -> Result<HelperResponseEnvelope> {
    Ok(run_stdio_session().0)
}
