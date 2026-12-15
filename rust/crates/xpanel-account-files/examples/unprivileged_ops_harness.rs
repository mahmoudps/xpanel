//! Unprivileged test harness for `apps/agent/src/account-file-helper-ops.test.ts` and
//! `apps/agent/src/account-file-archive-ops.test.ts`.
//!
//! Invoked directly as an unprivileged user against a temporary directory:
//!   `unprivileged_ops_harness <home_dir> <max_entries> [quota_bytes]`
//! Reads a single `AccountFileRequest` JSON object from stdin, dispatches through the
//! production `xpanel_account_files` operation handlers, writes `HelperResponseEnvelope`
//! to stdout, and exits 0.

use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;

use nix::fcntl::{OFlag, open};
use nix::sys::stat::{Mode, umask};
use nix::unistd::geteuid;
use serde_json::Value;
use xpanel_account_files::error::HelperError;
use xpanel_account_files::execute_dispatched_op;
use xpanel_account_files::syscall::current_worker_telemetry;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{
    ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, HelperResponseEnvelope, MAX_DIR_MODE,
    MAX_EDIT_BYTES_CEILING, MAX_FILE_MODE, MAX_HELPER_STDIN_BYTES, MAX_HELPER_STDOUT_BYTES,
};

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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 && args.len() != 4 {
        return ExitCode::from(2);
    }

    if args.len() == 4 {
        umask(Mode::from_bits_truncate(0o027));
    }

    let Ok(max_entries) = args[2].parse::<usize>() else {
        return ExitCode::from(2);
    };
    let quota_bytes = if args.len() == 4 {
        match args[3].parse::<u64>() {
            Ok(q) => q,
            Err(_) => return ExitCode::from(2),
        }
    } else {
        0
    };

    let mut stdin_buf = Vec::with_capacity(4096);
    {
        let mut stdin = io::stdin().lock();
        let mut chunk = [0u8; 65536];
        loop {
            match stdin.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if stdin_buf.len() + n >= MAX_HELPER_STDIN_BYTES {
                        return ExitCode::from(3);
                    }
                    stdin_buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return ExitCode::from(3),
            }
        }
    }

    let Ok(req_str) = std::str::from_utf8(&stdin_buf) else {
        return ExitCode::from(4);
    };
    let Ok(req) = serde_json::from_str::<Value>(req_str) else {
        return ExitCode::from(4);
    };
    if !req.is_object() || !json_within_depth(&req, 0) {
        return ExitCode::from(4);
    }
    let Some(op) = req.get("op").and_then(Value::as_str) else {
        return ExitCode::from(4);
    };
    if op.is_empty() || op.len() >= 32 {
        return ExitCode::from(4);
    }

    let Ok(home_fd) = open(
        Path::new(&args[1]),
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    ) else {
        return ExitCode::from(5);
    };

    let uid = geteuid().as_raw();
    let outcome = execute_dispatched_op(
        op,
        home_fd.as_fd(),
        uid,
        &req,
        MAX_EDIT_BYTES_CEILING,
        i64::from(MAX_FILE_MODE),
        i64::from(MAX_DIR_MODE),
        max_entries,
        quota_bytes,
    );

    let worker = current_worker_telemetry(None);
    let envelope = match outcome {
        Ok(result) => HelperResponseEnvelope {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            ok: true,
            op: op.to_string(),
            worker,
            result: Some(result),
            error: None,
        },
        Err(err) => HelperResponseEnvelope {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            ok: false,
            op: op.to_string(),
            worker,
            result: None,
            error: Some(err.into_payload()),
        },
    };

    let mut line = serde_json::to_string(&envelope).unwrap_or_default();
    if line.len() + 1 > MAX_HELPER_STDOUT_BYTES {
        let bounded = HelperResponseEnvelope {
            protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
            ok: false,
            op: envelope.op,
            worker: envelope.worker,
            result: None,
            error: Some(
                HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::EFBIG,
                    "response exceeds maximum stdout size",
                )
                .into_payload(),
            ),
        };
        line = serde_json::to_string(&bounded).unwrap_or_default();
    }
    line.push('\n');

    let mut stdout = io::stdout().lock();
    if stdout.write_all(line.as_bytes()).is_err() || stdout.flush().is_err() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
