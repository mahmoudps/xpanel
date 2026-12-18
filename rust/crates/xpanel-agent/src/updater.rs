//! The panel update check. It lists the signed releases staged in the trusted release directory
//! that are newer than the running version and records when each was first seen.
//!
//! It never installs: an upgrade is started by root from the Update page, which runs every
//! preflight, lock and signature check of `xpanel-lifecycle`. This host has no release fetcher and
//! no saved principal to start an unattended upgrade as, so automatic installation stays off.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use xpanel_core::Result;

use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const UPDATER_LEDGER: &str = "/var/lib/xpanel/updater.json";
pub const UPDATER_INTERVAL_SECS: u64 = 3600;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterLedger {
    pub checked_at: Option<String>,
    pub current: Option<String>,
    #[serde(default)]
    pub available: Vec<String>,
    /// Version to the first check that saw it staged.
    #[serde(default)]
    pub first_seen: BTreeMap<String, String>,
}

fn core_version(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let out = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(out)
}

/// Signed staged versions newer than `current`, newest first.
pub fn newer_releases(current: &str, staged: &[serde_json::Value]) -> Vec<String> {
    let Some(cur) = core_version(current) else {
        return Vec::new();
    };
    let mut out: Vec<(u64, u64, u64, String)> = staged
        .iter()
        .filter(|s| {
            s.get("hasManifest").and_then(serde_json::Value::as_bool) == Some(true)
                && s.get("hasSignature").and_then(serde_json::Value::as_bool) == Some(true)
        })
        .filter_map(|s| {
            let v = s.get("version")?.as_str()?;
            let (a, b, c) = core_version(v).filter(|t| *t > cur)?;
            Some((a, b, c, v.to_owned()))
        })
        .collect();
    out.sort_by(|x, y| y.cmp(x));
    out.into_iter().map(|t| t.3).collect()
}

pub fn tick(st: &AgentAppState, ledger_path: &Path, checked_at: &str) -> Result<String> {
    let current = st.lifecycle.current_version.clone();
    let available = newer_releases(&current, &st.lifecycle.list_staged_releases());
    let saved: UpdaterLedger = read_json_if_exists(ledger_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let first_seen = available
        .iter()
        .map(|v| {
            let at = saved.first_seen.get(v).cloned();
            (v.clone(), at.unwrap_or_else(|| checked_at.to_owned()))
        })
        .collect();
    let outcome = match available.first() {
        Some(v) => format!("{v} is staged and signed; start it from the Update page"),
        None => "up to date".to_owned(),
    };
    atomic_write_json(
        ledger_path,
        &UpdaterLedger {
            checked_at: Some(checked_at.to_owned()),
            current: Some(current),
            available,
            first_seen,
        },
        0o600,
    )?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_signed_newer_releases_are_offered_newest_first() {
        let staged = [
            json!({ "version": "0.2.0", "hasManifest": true, "hasSignature": true }),
            json!({ "version": "0.1.10", "hasManifest": true, "hasSignature": true }),
            json!({ "version": "0.3.0", "hasManifest": true, "hasSignature": false }),
            json!({ "version": "0.1.9", "hasManifest": true, "hasSignature": true }),
        ];
        assert_eq!(newer_releases("0.1.9", &staged), ["0.2.0", "0.1.10"]);
        assert!(newer_releases("0.2.0", &staged).is_empty());
        assert!(newer_releases("garbage", &staged).is_empty());
    }
}
