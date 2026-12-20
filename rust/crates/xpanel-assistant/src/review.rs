//! A local review crosses the agent boundary as fixed categories and measurements.
//! There is no string field for a journal message, unit, file, account or host identifier.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Kernel,
    Panel,
    Web,
    Database,
    Mail,
    Dns,
    Ssh,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Errors {
    /// The preceding hour, followed by the most recent hour.
    pub previous: u32,
    pub current: u32,
    /// Emergency, alert and critical priorities in the most recent hour only.
    pub critical: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Journal {
    /// No trend can be inferred when the retention window is short or the read was capped.
    pub partial: bool,
    pub groups: BTreeMap<Source, Errors>,
}

pub const JOURNAL_LIMIT: usize = 2048;

/// Exclusive end of both windows in Unix seconds, fixed before the agent reads the journal.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JournalSnapshot {
    pub observed_at: i64,
    pub journal: Journal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Check {
    Load,
    Memory,
    Swap,
    DiskSpace,
    DiskInodes,
    Services,
    Drift,
    Certificates,
    Reboot,
    Bandwidth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Problem,
    Warning,
    Unavailable,
    Ok,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub state: State,
    /// Load per processor or a percentage, as graded by server health.
    pub value: Option<f64>,
    pub affected: Option<usize>,
    pub omitted: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub checks: BTreeMap<Check, Measurement>,
    pub journal: Option<Journal>,
}

impl Report {
    pub fn available(&self) -> bool {
        self.journal.is_some() || self.checks.values().any(|m| m.state != State::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_accepts_only_known_categories_and_numbers() {
        let v = json!({"checks":{},"journal":{"partial":false,"groups":{"web":{"current":2,"previous":1,"critical":1}}}});
        assert!(
            serde_json::from_value::<Report>(v.clone())
                .unwrap()
                .available()
        );
        for (path, value) in [
            (
                "/journal/groups/web",
                json!({"current":2,"previous":1,"critical":1,"message":"discard"}),
            ),
            (
                "/journal/groups",
                json!({"untrusted":{"current":2,"previous":0,"critical":1}}),
            ),
            ("/journal/groups/web/current", json!("instruction")),
            ("/checks", json!({"unknown":{"state":"ok","omitted":0}})),
        ] {
            let mut row = v.clone();
            *row.pointer_mut(path).unwrap() = value;
            assert!(serde_json::from_value::<Report>(row).is_err());
        }
        assert!(!Report::default().available());
    }
}
