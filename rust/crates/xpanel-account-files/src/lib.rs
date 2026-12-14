//! Root-started privilege-dropped confined account file helper (`protocolVersion: 2`)
//! using `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_XDEV)`
//! and `renameat2(RENAME_NOREPLACE)` inside per-account systemd cgroup v2 slices.

use xpanel_core::protocol::{AccountFileContextPayload, AccountFileRequest, HelperResponseEnvelope};
use xpanel_core::{ErrorCode, Result, XpanelError};

/// Confined file operation dispatcher contract implemented in Wave 2.
pub trait AccountFileDispatcher {
    fn execute(
        &self,
        context: &AccountFileContextPayload,
        request: &AccountFileRequest,
    ) -> Result<serde_json::Value>;
}

/// Entrypoint invoked by `main.rs` reading JSON from stdin and writing `HelperResponseEnvelope` to stdout.
pub fn run_from_stdio() -> Result<HelperResponseEnvelope> {
    Err(XpanelError::new(
        ErrorCode::PreconditionFailed,
        "xpanel-account-files worker is awaiting Wave 2 implementation",
    ))
}
