//! Outbound sending limits (WHM, Email, Outbound limits). The agent counts each sender's remote
//! deliveries from the mail log into `server/mail/outbound-usage.json`; a sender over its limit
//! is held there, and the holds render the mail policy `outbound` section, which Postfix applies
//! as a sender (and local UID) hold. The panel lifts a hold from the same file.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Domain, Plan, StoredAccount};

pub const USAGE_FILE: &str = "mail/outbound-usage.json";
/// The saved policy of the outbound limits page.
pub const POLICY_FILE: &str = "security-tools/outbound-spam.json";

#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Counter {
    pub hourly: u64,
    pub daily: u64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Hold {
    pub key: String,
    /// `mailbox`, `domain` or `account`.
    pub scope: String,
    /// `hourly` or `daily`.
    pub window: String,
    pub count: u64,
    pub limit: u64,
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Usage {
    pub version: u8,
    /// The end of the last counted log window.
    pub cursor: Option<String>,
    pub hour: Option<String>,
    pub day: Option<String>,
    pub mailboxes: BTreeMap<String, Counter>,
    #[serde(default)]
    pub domains: BTreeMap<String, Counter>,
    pub accounts: BTreeMap<String, Counter>,
    pub holds: Vec<Hold>,
    /// The system user of each message a program gave to sendmail, while it is in the queue.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub queued: BTreeMap<String, u32>,
    /// A hold Postfix has not taken yet; applied again on the next tick.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unapplied: bool,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            version: 1,
            cursor: None,
            hour: None,
            day: None,
            mailboxes: BTreeMap::new(),
            domains: BTreeMap::new(),
            accounts: BTreeMap::new(),
            holds: Vec::new(),
            queued: BTreeMap::new(),
            unapplied: false,
        }
    }
}

impl Usage {
    /// The saved usage; `None` when the file is not a version 1 usage record.
    pub fn parse(v: &Value) -> Option<Self> {
        serde_json::from_value::<Self>(v.clone())
            .ok()
            .filter(|u| u.version == 1)
    }

    /// The page's live usage rows, busiest first.
    pub fn rows(&self) -> Vec<Value> {
        let mut rows: Vec<(u64, Value)> = [
            ("account", &self.accounts),
            ("domain", &self.domains),
            ("mailbox", &self.mailboxes),
        ]
        .into_iter()
        .flat_map(|(scope, table)| {
            table.iter().map(move |(target, c)| {
                (
                    c.hourly,
                    serde_json::json!({ "scope": scope, "target": target, "hourly": c.hourly, "daily": c.daily }),
                )
            })
        })
        .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        rows.into_iter().take(200).map(|r| r.1).collect()
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Rule {
    pub scope: String,
    pub target: String,
    pub hourly: u64,
    pub daily: u64,
}

/// A record that lacks a value takes the default of it: limits never end because one is missing.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Policy {
    pub enabled: bool,
    pub mailbox_hourly: u64,
    pub mailbox_daily: u64,
    pub account_hourly: u64,
    pub account_daily: u64,
    pub domain_hourly: u64,
    pub domain_daily: u64,
    pub rules: Vec<Rule>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            mailbox_hourly: 120,
            mailbox_daily: 600,
            account_hourly: 300,
            account_daily: 2000,
            domain_hourly: 250,
            domain_daily: 1500,
            rules: Vec::new(),
        }
    }
}

impl Policy {
    /// A rule for the target beats the server default; an account rule beats its plan rule.
    fn limits(&self, scope: &str, key: &str, plan: Option<&str>) -> Counter {
        let rule = |scope: &str, name: &str| {
            self.rules
                .iter()
                .find(|r| r.scope == scope && r.target.eq_ignore_ascii_case(name))
                .map(|r| Counter {
                    hourly: r.hourly,
                    daily: r.daily,
                })
        };
        match scope {
            "mailbox" => rule("mailbox", key).unwrap_or(Counter {
                hourly: self.mailbox_hourly,
                daily: self.mailbox_daily,
            }),
            "domain" => rule("domain", key).unwrap_or(Counter {
                hourly: self.domain_hourly,
                daily: self.domain_daily,
            }),
            _ => rule("account", key)
                .or_else(|| plan.and_then(|p| rule("plan", p)))
                .unwrap_or(Counter {
                    hourly: self.account_hourly,
                    daily: self.account_daily,
                }),
        }
    }
}

/// One sender's remote deliveries in a log window: the authenticated user (or envelope sender),
/// its domain, the system user whose program gave the mail to sendmail and the recipients reached.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Sent {
    pub user: String,
    pub domain: String,
    pub uid: Option<u32>,
    pub recipients: u64,
}

#[derive(Clone, Copy)]
pub enum Sender<'a> {
    Uid(u32),
    Domain(&'a str),
}

/// The hosting account of a domain, or of a system user: its username and plan name.
pub fn sender_owners<'a>(
    accounts: &'a [StoredAccount],
    domains: &'a [Domain],
    plans: &'a [Plan],
) -> impl Fn(Sender<'_>) -> Option<(&'a str, Option<&'a str>)> {
    move |sender| {
        let a = match sender {
            Sender::Uid(uid) => accounts.iter().find(|a| a.uid == uid)?,
            Sender::Domain(domain) => {
                let d = domains
                    .iter()
                    .find(|d| d.name.eq_ignore_ascii_case(domain))?;
                accounts.iter().find(|a| a.id == d.account_id)?
            }
        };
        let plan = plans
            .iter()
            .find(|p| p.id == a.plan_id)
            .map(|p| p.name.as_str());
        Some((a.username.as_str(), plan))
    }
}

/// Adds a log window to the rolling counters (`now` as `YYYY-MM-DDTHH...`) and returns the holds
/// it newly causes. The mail of an account's program counts for that account alone, whatever sender
/// it names. Other mail of a domain no hosting account owns is not counted; a key already held is
/// not raised again; a limit of 0 never holds.
pub fn apply_usage<'a>(
    state: &mut Usage,
    sent: &[Sent],
    policy: &Policy,
    owner: impl Fn(Sender<'_>) -> Option<(&'a str, Option<&'a str>)>,
    now: &str,
) -> Vec<Hold> {
    let (hour, day) = (now.get(..13).unwrap_or(now), now.get(..10).unwrap_or(now));
    if state.day.as_deref() != Some(day) {
        state.day = Some(day.to_owned());
        state.hour = Some(hour.to_owned());
        state.mailboxes.clear();
        state.domains.clear();
        state.accounts.clear();
    } else if state.hour.as_deref() != Some(hour) {
        state.hour = Some(hour.to_owned());
        for c in state
            .mailboxes
            .values_mut()
            .chain(state.domains.values_mut())
            .chain(state.accounts.values_mut())
        {
            c.hourly = 0;
        }
    }
    let mut held: BTreeSet<(String, String)> = state
        .holds
        .iter()
        .map(|h| (h.scope.clone(), h.key.clone()))
        .collect();
    let mut added = Vec::new();
    let mut check = |scope: &str, key: &str, c: Counter, limits: Counter| {
        if held.contains(&(scope.to_owned(), key.to_owned())) {
            return;
        }
        let window = if limits.hourly > 0 && c.hourly > limits.hourly {
            ("hourly", c.hourly, limits.hourly)
        } else if limits.daily > 0 && c.daily > limits.daily {
            ("daily", c.daily, limits.daily)
        } else {
            return;
        };
        held.insert((scope.to_owned(), key.to_owned()));
        added.push(Hold {
            key: key.to_owned(),
            scope: scope.to_owned(),
            window: window.0.to_owned(),
            count: window.1,
            limit: window.2,
            at: now.to_owned(),
        });
    };
    let bump = |table: &mut BTreeMap<String, Counter>, key: &str, n: u64| {
        let c = table.entry(key.to_owned()).or_default();
        c.hourly += n;
        c.daily += n;
        *c
    };
    let mut touched = BTreeMap::new();
    for row in sent {
        let program = row.uid.and_then(|uid| owner(Sender::Uid(uid)));
        let Some((username, plan)) = program.or_else(|| owner(Sender::Domain(&row.domain))) else {
            continue;
        };
        bump(&mut state.accounts, username, row.recipients);
        touched.insert(username, plan);
        // It can name any sender, and only the hold of its account stops it.
        if program.is_some() {
            continue;
        }
        let c = bump(&mut state.domains, &row.domain, row.recipients);
        check(
            "domain",
            &row.domain,
            c,
            policy.limits("domain", &row.domain, None),
        );
        if row.user.contains('@') {
            let c = bump(&mut state.mailboxes, &row.user, row.recipients);
            check(
                "mailbox",
                &row.user,
                c,
                policy.limits("mailbox", &row.user, None),
            );
        }
    }
    for (username, plan) in touched {
        let c = state.accounts[username];
        check(
            "account",
            username,
            c,
            policy.limits("account", username, plan),
        );
    }
    state.holds.extend(added.iter().cloned());
    added
}

/// What Postfix must hold for these holds: a mailbox or domain by its name, an account by every
/// domain it owns and by its UID for local sendmail.
pub fn hold_maps(
    holds: &[Hold],
    accounts: &[StoredAccount],
    domains: &[Domain],
) -> (Vec<String>, Vec<u32>) {
    let (mut senders, mut uids) = (BTreeSet::new(), BTreeSet::new());
    for hold in holds {
        if hold.scope != "account" {
            senders.insert(hold.key.clone());
            continue;
        }
        let Some(account) = accounts.iter().find(|a| a.username == hold.key) else {
            continue;
        };
        senders.extend(
            domains
                .iter()
                .filter(|d| d.account_id == account.id)
                .map(|d| d.name.to_ascii_lowercase()),
        );
        if account.uid >= 1000 {
            uids.insert(account.uid);
        }
    }
    (senders.into_iter().collect(), uids.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_record_without_a_value_keeps_the_default_limit() {
        let policy: Policy =
            serde_json::from_value(serde_json::json!({ "accountHourly": 1000 })).expect("read");
        let expected = Policy {
            account_hourly: 1000,
            ..Policy::default()
        };
        assert_eq!(policy, expected);
        let wrong = serde_json::json!({ "accountHourly": "many" });
        assert!(serde_json::from_value::<Policy>(wrong).is_err());
    }

    #[test]
    fn senders_over_a_limit_are_held_once_and_hourly_counts_roll_over() {
        let policy = Policy {
            mailbox_hourly: 3,
            rules: vec![Rule {
                scope: "plan".into(),
                target: "Small".into(),
                hourly: 0,
                daily: 5,
            }],
            ..Policy::default()
        };
        let owner = |s: Sender<'_>| {
            matches!(s, Sender::Domain("alice.test")).then_some(("alice", Some("Small")))
        };
        let sent = |user: &str, n| Sent {
            user: user.into(),
            domain: user.rsplit_once('@').unwrap().1.into(),
            uid: None,
            recipients: n,
        };
        let mut usage = Usage::default();
        let held = apply_usage(
            &mut usage,
            &[sent("a@alice.test", 3), sent("x@nobody.test", 900)],
            &policy,
            owner,
            "2026-12-16T10:00:00.000Z",
        );
        assert!(held.is_empty());
        assert!(!usage.domains.contains_key("nobody.test"));

        let held = apply_usage(
            &mut usage,
            &[sent("a@alice.test", 1)],
            &policy,
            owner,
            "2026-12-16T10:01:00.000Z",
        );
        assert_eq!(
            held.iter()
                .map(|h| (
                    h.scope.as_str(),
                    h.key.as_str(),
                    h.window.as_str(),
                    h.count,
                    h.limit
                ))
                .collect::<Vec<_>>(),
            [("mailbox", "a@alice.test", "hourly", 4, 3)]
        );

        // A new hour starts the hourly count again; the plan's daily limit holds the account,
        // and the held mailbox is not held twice.
        let held = apply_usage(
            &mut usage,
            &[sent("a@alice.test", 2)],
            &policy,
            owner,
            "2026-12-16T11:00:00.000Z",
        );
        assert_eq!(usage.mailboxes["a@alice.test"].hourly, 2);
        assert_eq!(
            held.iter()
                .map(|h| (h.scope.as_str(), h.window.as_str(), h.count, h.limit))
                .collect::<Vec<_>>(),
            [("account", "daily", 6, 5)]
        );
        assert_eq!(usage.holds.len(), 2);

        // A new day clears every counter but keeps the holds.
        apply_usage(&mut usage, &[], &policy, owner, "2026-12-17T00:00:00.000Z");
        assert!(usage.accounts.is_empty() && usage.holds.len() == 2);
    }
}
