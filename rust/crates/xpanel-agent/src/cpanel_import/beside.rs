//! What an import keeps beside its archive for a later step. The result of a job is no place for
//! it: whoever follows the job sees that, and it is cleaned and cut before it is saved. Only root
//! reads these files, and the panel removes them with the archive.

use std::path::{Path, PathBuf};

use serde_json::Value;
use xpanel_core::Result;

/// What the source server said of the account (`cpanel_fetch::facts`).
pub(crate) const FACTS: &str = "facts";
/// What the last restore or sync did (`super::finished`).
pub(crate) const DONE: &str = "done";
/// The contacts and identities of the source's webmail (`super::webmail`).
pub(crate) const WEBMAIL: &str = "webmail";

fn path(state_root: &Path, id: &str, what: &str) -> PathBuf {
    state_root.join(format!("server/transfers/cpanel/{id}.{what}.json"))
}

pub(crate) fn keep(state_root: &Path, id: &str, what: &str, value: &Value) -> Result<()> {
    let path = path(state_root, id, what);
    crate::state_store::atomic_write_root_only(&path, value.to_string().as_bytes())
}

/// The kept value; `None` when there is no such file, `unread` when it cannot be read.
pub(crate) fn kept(state_root: &Path, id: &str, what: &str, unread: &str) -> Result<Option<Value>> {
    let path = path(state_root, id, what);
    if !path.exists() {
        return Ok(None);
    }
    let file = crate::peer_auth::open_nofollow_readonly(&path);
    file.ok()
        .and_then(|f| serde_json::from_reader(std::io::BufReader::new(f)).ok())
        .map(Some)
        .ok_or_else(|| crate::error::xpanel_err(xpanel_core::ErrorCode::ServiceUnavailable, unread))
}
