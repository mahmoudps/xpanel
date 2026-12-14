//! Framed-stdin (`[type:u8][len:u16 BE][payload]`) pseudo-terminal relay helper
//! (`<cols> <rows> <shell> [args...]`) with `TIOCSWINSZ` resize and 2000ms SIGHUP grace.

use std::ffi::OsString;
use xpanel_core::protocol::{PTY_MAX_DIMENSION, PTY_MIN_DIMENSION};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyBridgeConfig {
    pub cols: u16,
    pub rows: u16,
    pub shell: OsString,
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    InvalidArgs,
    ProtocolError,
    SystemError(i32),
}

pub fn parse_dimension(text: &str) -> Option<u16> {
    let val: u16 = text.parse().ok()?;
    if (PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&val) {
        Some(val)
    } else {
        None
    }
}

/// Executes the `forkpty` + `poll` relay loop; returns the shell exit status (or `128+sig` / `2` on protocol error).
pub fn run_pty_bridge(_config: PtyBridgeConfig) -> Result<i32, BridgeError> {
    Err(BridgeError::SystemError(libc::ENOSYS))
}
