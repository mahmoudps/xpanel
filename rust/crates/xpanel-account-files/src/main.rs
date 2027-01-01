use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use xpanel_account_files::error::HelperError;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{
    ACCOUNT_FILE_HELPER_PROTOCOL_VERSION, HelperResponseEnvelope, MAX_HELPER_STDOUT_BYTES,
};

fn main() -> ExitCode {
    // The parts for sites, which the agent starts as the account itself.
    let words: Vec<String> = std::env::args().skip(1).collect();
    if !words.is_empty() {
        return xpanel_account_files::site_copy::main(&words);
    }
    let (envelope, hold_open_ms) = xpanel_account_files::run_stdio_session();

    let mut line = match serde_json::to_string(&envelope) {
        Ok(s) => s,
        Err(err) => {
            let fallback = HelperResponseEnvelope {
                protocol_version: ACCOUNT_FILE_HELPER_PROTOCOL_VERSION,
                ok: false,
                op: envelope.op.clone(),
                worker: envelope.worker.clone(),
                result: None,
                error: Some(
                    HelperError::new(
                        ErrorCode::ConfigTestFailed,
                        libc::EIO,
                        format!("failed to serialize helper response: {err}"),
                    )
                    .into_payload(),
                ),
            };
            serde_json::to_string(&fallback).unwrap_or_default()
        }
    };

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

    {
        let mut stdout = io::stdout().lock();
        if stdout.write_all(line.as_bytes()).is_err() || stdout.flush().is_err() {
            return ExitCode::from(1);
        }
    }

    if hold_open_ms > 0 && hold_open_ms <= 2000 {
        std::thread::sleep(Duration::from_millis(hold_open_ms));
    }

    ExitCode::SUCCESS
}
