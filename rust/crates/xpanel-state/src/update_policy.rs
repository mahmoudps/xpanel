//! The panel update preferences: whether a published release installs itself, how far it may move
//! from the running version, and the daily time it may start.
//!
//! A signed release names no channel, so the tier is a bound on the version number and nothing
//! more. The signed release index marks the releases that fix a security problem.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::backup_cron::BackupCron;

pub const PREFERENCES_FILE: &str = "ops-update-prefs.json";
pub const SCHEDULE_FILE: &str = "maintenance-schedule.json";
/// The updater time while none is saved.
pub const DEFAULT_SCHEDULE: &str = "30 3 * * *";
pub const MAX_MAJOR_DELAY_DAYS: u16 = 365;
/// How long after its scheduled minute an automatic update may still start.
pub const START_WINDOW: time::Duration = time::Duration::hours(1);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    /// Patches of the running minor version.
    LongTerm,
    /// Every release of the running major version.
    #[default]
    Stable,
    /// Every newer release.
    Current,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// Every release the tier admits.
    Automatic,
    /// Only the releases the signed index marks as a security fix.
    Security,
    #[default]
    Manual,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePreferences {
    pub tier: Tier,
    pub updates: Mode,
    /// Days a release of another major version waits after the host first saw it.
    pub major_delay_days: u16,
}

impl UpdatePreferences {
    /// What the updater follows: a missing or unreadable file never installs anything.
    pub fn from_saved(saved: Option<&serde_json::Value>) -> Self {
        saved
            .and_then(|v| serde_json::from_value::<Self>(v.clone()).ok())
            .filter(Self::valid)
            .unwrap_or_default()
    }

    pub fn valid(&self) -> bool {
        self.major_delay_days <= MAX_MAJOR_DELAY_DAYS
    }
}

pub type Version = (u64, u64, u64);

/// `major.minor.patch`; a pre-release is not a version an automatic update takes.
pub fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|p| p.parse::<u64>().ok());
    let out = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(out)
}

/// The newest of `releases` an automatic update may take now. `security` names those that fix a
/// security problem. A version in `tried` already ran or was started here: after a rollback or a
/// failed upgrade nothing is taken before a newer one, or every night would try the next older one.
pub fn select<'a>(
    current: &str,
    releases: &'a [String],
    security: &BTreeSet<String>,
    prefs: &UpdatePreferences,
    first_seen: &BTreeMap<String, String>,
    tried: &BTreeSet<String>,
    now: OffsetDateTime,
) -> Option<&'a str> {
    let from = version(current)?;
    let waited = |v: &str| {
        first_seen
            .get(v)
            .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok())
            .is_some_and(|at| now - at >= time::Duration::days(prefs.major_delay_days.into()))
    };
    releases
        .iter()
        .filter(|v| prefs.updates != Mode::Security || security.contains(*v))
        .filter_map(|v| Some((version(v)?, v.as_str())))
        .filter(|(to, v)| {
            let admitted = match prefs.tier {
                Tier::LongTerm => (to.0, to.1) == (from.0, from.1),
                Tier::Stable => to.0 == from.0,
                Tier::Current => true,
            };
            *to > from && admitted && (to.0 == from.0 || prefs.major_delay_days == 0 || waited(v))
        })
        .max()
        .map(|(_, v)| v)
        .filter(|v| !tried.contains(*v))
}

/// Whether the schedule fired within the start window and the updater has not run since.
pub fn due(schedule: &BackupCron, last_run_at: Option<&str>, now: OffsetDateTime) -> bool {
    let last = crate::saved_time(last_run_at, now);
    let from = last.map_or(now - START_WINDOW, |l| l.max(now - START_WINDOW));
    schedule.fired_between(from, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn the_tier_and_the_major_delay_bound_the_version() {
        let now = datetime!(2026-12-20 03:30 UTC);
        let staged = ["1.2.9", "1.3.0", "2.0.0", "1.2.3", "3.0.0-rc1"].map(String::from);
        let seen = BTreeMap::from([("2.0.0".to_owned(), "2026-12-18T03:30:00Z".to_owned())]);
        let choose = |updates, tier, major_delay_days, tried: &[&str]| {
            let prefs = UpdatePreferences {
                tier,
                updates,
                major_delay_days,
            };
            let tried = tried.iter().map(|v| v.to_string()).collect();
            let fixes = ["1.2.9".to_owned(), "2.0.0".to_owned()].into();
            select("1.2.3", &staged, &fixes, &prefs, &seen, &tried, now).map(str::to_owned)
        };
        let pick = |tier, days, tried: &[&str]| choose(Mode::Automatic, tier, days, tried);
        assert_eq!(pick(Tier::LongTerm, 0, &[]).as_deref(), Some("1.2.9"));
        assert_eq!(pick(Tier::Stable, 0, &[]).as_deref(), Some("1.3.0"));
        assert_eq!(pick(Tier::Current, 0, &[]).as_deref(), Some("2.0.0"));
        // The major release waits its days; the newest of the same major goes meanwhile.
        assert_eq!(pick(Tier::Current, 3, &[]).as_deref(), Some("1.3.0"));
        assert_eq!(pick(Tier::Current, 2, &[]).as_deref(), Some("2.0.0"));
        // A release already tried here is the operator's to start, and an older one does not
        // take its place.
        assert_eq!(pick(Tier::LongTerm, 0, &["1.2.9"]), None);
        assert_eq!(pick(Tier::Stable, 0, &["1.3.0"]), None);
        // Security fixes only: 1.3.0 is newer and fixes nothing.
        let fix = |tier, days| choose(Mode::Security, tier, days, &[]);
        assert_eq!(fix(Tier::Stable, 0).as_deref(), Some("1.2.9"));
        assert_eq!(fix(Tier::Current, 0).as_deref(), Some("2.0.0"));
        assert_eq!(fix(Tier::Current, 3).as_deref(), Some("1.2.9"));
    }

    #[test]
    fn an_unreadable_preference_file_never_installs() {
        let broken =
            serde_json::json!({ "tier": "weekly", "updates": "automatic", "majorDelayDays": 0 });
        for saved in [None, Some(&broken)] {
            assert_eq!(UpdatePreferences::from_saved(saved).updates, Mode::Manual);
        }
    }

    #[test]
    fn an_update_starts_once_and_only_inside_the_window() {
        let nightly = BackupCron::parse(DEFAULT_SCHEDULE).unwrap();
        let at = datetime!(2026-12-20 03:30 UTC);
        assert!(!due(&nightly, None, at - time::Duration::minutes(1)));
        assert!(due(&nightly, None, at));
        assert!(due(
            &nightly,
            Some("2026-12-19T03:31:00Z"),
            at + time::Duration::minutes(59)
        ));
        assert!(!due(
            &nightly,
            Some("2026-12-20T03:31:00Z"),
            at + time::Duration::minutes(5)
        ));
        assert!(!due(&nightly, None, at + time::Duration::minutes(61)));
    }
}
