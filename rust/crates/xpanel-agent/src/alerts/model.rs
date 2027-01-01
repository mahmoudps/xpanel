//! The records the alert pipeline keeps: alerts, the delivery outbox and log, and the source
//! cursors, all written by the agent alone, and the owners whose policy and channels route them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use xpanel_core::Result;
use xpanel_state::monitoring_alerts::{
    Browser, Category, Channel, ChannelKind, MAX_CHANNELS, Policy, PushSubscription, Secret,
    Severity,
};
use xpanel_state::paths::{AlertingFile, Scope, alerting_file};

use crate::state_store::{atomic_write_json, atomic_write_root_only, read_json_if_exists};

/// Resolved alerts kept, newest first, and for how long.
pub const RESOLVED_KEPT: usize = 300;
pub const RESOLVED_KEPT_DAYS: i64 = 30;
pub const LOG_KEPT: usize = 500;
/// Deliveries that wait, for each owner.
pub const OUTBOX_KEPT: usize = 200;

/// Who an alert reaches and whose policy and channels apply.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner {
    Server,
    /// A reseller, by username.
    Reseller(String),
    /// An account, by username.
    Account(String),
}

impl Owner {
    pub fn scope(&self) -> Scope<'_> {
        match self {
            Self::Server => Scope::Server,
            Self::Reseller(name) => Scope::Reseller(name),
            Self::Account(name) => Scope::Account(name),
        }
    }

    /// `server`, `reseller:<name>` or `account:<name>`, as the delivery log records it.
    pub fn key(&self) -> String {
        match self {
            Self::Server => "server".to_owned(),
            Self::Reseller(name) => format!("reseller:{name}"),
            Self::Account(name) => format!("account:{name}"),
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key.split_once(':') {
            None if key == "server" => Some(Self::Server),
            Some(("reseller", name)) if !name.is_empty() => Some(Self::Reseller(name.to_owned())),
            Some(("account", name)) if !name.is_empty() => Some(Self::Account(name.to_owned())),
            _ => None,
        }
    }

    pub fn is_account(&self) -> bool {
        matches!(self, Self::Account(_))
    }

    pub fn path(&self, root: &Path, file: AlertingFile) -> PathBuf {
        root.join(alerting_file(self.scope(), file))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertState {
    Firing,
    Acknowledged,
    Resolved,
}

/// The account an alert is about, as it was when the alert opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertAccount {
    pub id: String,
    pub username: String,
    /// The owning reseller's id; `None` when root owns the account.
    pub reseller_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alert {
    pub id: String,
    pub fingerprint: String,
    pub rule: String,
    pub category: Category,
    pub severity: Severity,
    pub state: AlertState,
    pub account: Option<AlertAccount>,
    /// What the alert is about inside its scope (an address, a mount); empty when the rule makes
    /// one alert per scope.
    pub subject: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub matches: Vec<String>,
    pub evidence: String,
    /// Occurrences of an event; evaluations that found a condition.
    pub count: u32,
    pub opened_at: String,
    pub last_seen_at: String,
    /// Clear evaluations in a row of a firing condition.
    pub clear_count: u8,
    pub acknowledged_at: Option<String>,
    pub acknowledged_by: Option<String>,
    pub resolved_at: Option<String>,
    /// `auto`, `window`, `rules`, `account-removed` or the person who resolved it.
    pub resolved_by: Option<String>,
    pub reopened: u32,
    pub reopen_noticed_at: Option<String>,
    /// It fires again so soon after the last notice of it that nobody was told yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untold: bool,
    /// Owners whose escalation channels were told.
    pub escalated: Vec<String>,
}

impl Alert {
    pub fn is_open(&self) -> bool {
        self.state != AlertState::Resolved
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlertsFile {
    pub alerts: Vec<Alert>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoticeKind {
    Fired,
    Worsened,
    Reopened,
    Escalated,
    Resolved,
    Digest,
    Test,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::Worsened => "worsened",
            Self::Reopened => "reopened",
            Self::Escalated => "escalated",
            Self::Resolved => "resolved",
            Self::Digest => "digest",
            Self::Test => "test",
        }
    }
}

/// One message: the alerts it is about as they were when it was made (a digest has many).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub id: String,
    pub kind: NoticeKind,
    pub at: String,
    pub alerts: Vec<Alert>,
}

impl Notice {
    /// The highest severity among its alerts; a test is `info`.
    pub fn severity(&self) -> Severity {
        self.alerts
            .iter()
            .map(|a| a.severity)
            .max()
            .unwrap_or(Severity::Info)
    }
}

/// A notice queued for one recipient of one channel (`to` names the address, number or browser of
/// an email, SMS or browser channel, which are sent one by one).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outgoing {
    pub notice: Notice,
    pub owner: String,
    pub channel: String,
    pub to: Option<String>,
    pub attempts: u32,
    pub next_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryResult {
    Sent,
    Failed,
    GaveUp,
    Held,
    NotConfigured,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub at: String,
    pub notice_id: String,
    pub kind: NoticeKind,
    pub alert_ids: Vec<String>,
    pub rule: Option<String>,
    pub severity: Severity,
    pub owner: String,
    pub channel: String,
    pub channel_type: String,
    pub channel_name: String,
    pub to: Option<String>,
    pub result: DeliveryResult,
    pub attempt: u32,
    pub error: Option<String>,
    pub status: Option<u16>,
    /// The provider's own words about a refusal, one bounded line without the channel's secret.
    pub provider_message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryFile {
    pub outbox: Vec<Outgoing>,
    /// Notices waiting for quiet hours to end or for the hourly limit, per `<owner>|<channel>`.
    pub held: BTreeMap<String, Vec<Notice>>,
    /// Send times of the last hour per `<owner>|<channel>`, for the hourly limit.
    pub sent: BTreeMap<String, Vec<String>>,
    pub log: Vec<LogEntry>,
}

/// Where each event source stopped reading. `None` is a source not read yet, which starts at the
/// present instead of replaying history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursors {
    pub audit_id: Option<i64>,
    pub lockouts_at: Option<String>,
    pub jobs_at: Option<String>,
    /// Unix seconds, as the ban ledger records them.
    pub bans_since: Option<i64>,
    pub backups_at: Option<String>,
    #[serde(default)]
    pub cleaner_at: Option<String>,
    pub conditions_at: Option<String>,
}

impl Cursors {
    /// Reads on from now where a clock that ran ahead left a later time.
    pub fn not_after(&mut self, now: OffsetDateTime) {
        let at = crate::server_health::iso_millis(now);
        for cursor in [
            &mut self.lockouts_at,
            &mut self.jobs_at,
            &mut self.backups_at,
            &mut self.cleaner_at,
        ] {
            *cursor = cursor.take().map(|c| c.min(at.clone()));
        }
        self.bans_since = self.bans_since.map(|b| b.min(now.unix_timestamp()));
    }
}

/// An owner's saved channels, policy and secrets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnerSettings {
    pub channels: Vec<Channel>,
    pub policy: Policy,
    pub secrets: BTreeMap<String, Secret>,
}

impl OwnerSettings {
    /// The browsers of a browser channel.
    pub fn browsers_mut(&mut self, channel: &str) -> Option<&mut Vec<Browser>> {
        match &mut self.channels.iter_mut().find(|c| c.id == channel)?.kind {
            ChannelKind::Browser { browsers } => Some(browsers),
            _ => None,
        }
    }

    /// Takes a browser off its channel with what reaches it; answers the place of that channel.
    pub fn remove_browser(&mut self, browser: &str) -> Option<usize> {
        let at = self.channels.iter_mut().position(|c| match &mut c.kind {
            ChannelKind::Browser { browsers } => {
                let before = browsers.len();
                browsers.retain(|b| b.id != browser);
                browsers.len() < before
            }
            _ => false,
        })?;
        self.secrets.remove(browser);
        Some(at)
    }

    /// The browser of a channel that receives at `endpoint`.
    pub fn browser_at(&mut self, channel: &str, endpoint: &str) -> Option<String> {
        let ids: Vec<String> = self
            .browsers_mut(channel)?
            .iter()
            .map(|b| b.id.clone())
            .collect();
        ids.into_iter().find(|id| {
            self.secrets
                .get(id)
                .and_then(|s| serde_json::from_str::<PushSubscription>(&s.value).ok())
                .is_some_and(|s| s.endpoint == endpoint)
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelsFile {
    pub channels: Vec<Channel>,
}

fn read_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(read_json_if_exists(path)?.unwrap_or_default())
}

pub fn read_alerts(root: &Path) -> Result<AlertsFile> {
    read_or_default(&Owner::Server.path(root, AlertingFile::Alerts))
}

pub fn write_alerts(root: &Path, file: &AlertsFile) -> Result<()> {
    atomic_write_json(&Owner::Server.path(root, AlertingFile::Alerts), file, 0o640)
}

pub fn read_deliveries(root: &Path) -> Result<DeliveryFile> {
    read_or_default(&Owner::Server.path(root, AlertingFile::Deliveries))
}

pub fn write_deliveries(root: &Path, file: &DeliveryFile) -> Result<()> {
    atomic_write_json(
        &Owner::Server.path(root, AlertingFile::Deliveries),
        file,
        0o640,
    )
}

pub fn read_cursors(root: &Path) -> Result<Cursors> {
    read_or_default(&Owner::Server.path(root, AlertingFile::Cursors))
}

pub fn write_cursors(root: &Path, file: &Cursors) -> Result<()> {
    atomic_write_json(
        &Owner::Server.path(root, AlertingFile::Cursors),
        file,
        0o640,
    )
}

/// Channels beyond the limit or saved twice are not used.
pub fn read_owner(root: &Path, owner: &Owner) -> Result<OwnerSettings> {
    let mut channels: ChannelsFile = read_or_default(&owner.path(root, AlertingFile::Channels))?;
    channels.channels.truncate(MAX_CHANNELS);
    Ok(OwnerSettings {
        channels: channels.channels,
        policy: read_or_default(&owner.path(root, AlertingFile::Policy))?,
        secrets: read_or_default(&owner.path(root, AlertingFile::Secrets))?,
    })
}

pub fn write_channels(root: &Path, owner: &Owner, channels: &[Channel]) -> Result<()> {
    let file = ChannelsFile {
        channels: channels.to_vec(),
    };
    atomic_write_json(&owner.path(root, AlertingFile::Channels), &file, 0o640)
}

pub fn write_policy(root: &Path, owner: &Owner, policy: &Policy) -> Result<()> {
    atomic_write_json(&owner.path(root, AlertingFile::Policy), policy, 0o640)
}

/// Secrets are root-only (0600) and never leave the agent.
pub fn write_secrets(root: &Path, owner: &Owner, secrets: &BTreeMap<String, Secret>) -> Result<()> {
    let mut body = serde_json::to_vec_pretty(secrets).unwrap_or_default();
    body.push(b'\n');
    atomic_write_root_only(&owner.path(root, AlertingFile::Secrets), &body)
}

/// Takes the browsers whose subscription ended off their channels; called under the alerting lock.
pub fn remove_gone_browsers(root: &Path, gone: &[(Owner, String)]) -> Result<()> {
    for (owner, browser) in gone {
        let mut s = read_owner(root, owner)?;
        if s.remove_browser(browser).is_some() {
            write_channels(root, owner, &s.channels)?;
            write_secrets(root, owner, &s.secrets)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_round_trip_through_their_keys() {
        for owner in [
            Owner::Server,
            Owner::Reseller("bob".into()),
            Owner::Account("alice".into()),
        ] {
            assert_eq!(Owner::from_key(&owner.key()), Some(owner));
        }
        for bad in ["", "account:", "team:x", "server:x"] {
            assert_eq!(Owner::from_key(bad), None, "{bad}");
        }
    }
}
