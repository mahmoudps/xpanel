//! Routes alert changes to the channels of every recipient inside its permission boundary, holds
//! what quiet hours or the hourly limit hold for one digest, and sends the outbox with retries on
//! the backoff schedule. The log records each attempt with its real result.

use std::collections::BTreeMap;
use std::path::Path;

use time::{Duration, OffsetDateTime};
use xpanel_core::Locale;
use xpanel_state::monitoring_alerts::{Channel, ChannelKind, Severity, in_quiet_window};

use super::engine::Change;
use super::message::{Request, request};
use super::model::{
    Alert, DeliveryFile, DeliveryResult, LOG_KEPT, LogEntry, Notice, NoticeKind, OUTBOX_KEPT,
    Outgoing, Owner, OwnerSettings, read_owner,
};
use crate::alerts::{AlertTransport, BACKOFF_SECS, MAX_ATTEMPTS, SendError, notice_id};
use crate::server_health::iso_millis;

/// Deliveries attempted in one pass.
pub const SENDS_PER_PASS: usize = 20;

/// The owners' settings, read once per pass; an owner whose files cannot be read has none.
pub struct Owners<'a> {
    pub root: &'a Path,
    /// Reseller usernames by id.
    pub resellers: BTreeMap<String, String>,
    cache: BTreeMap<Owner, OwnerSettings>,
}

impl<'a> Owners<'a> {
    pub fn new(root: &'a Path, resellers: BTreeMap<String, String>) -> Self {
        Self {
            root,
            resellers,
            cache: BTreeMap::new(),
        }
    }

    pub fn get(&mut self, owner: &Owner) -> &OwnerSettings {
        let root = self.root;
        self.cache
            .entry(owner.clone())
            .or_insert_with(|| read_owner(root, owner).unwrap_or_default())
    }

    /// Who an alert reaches, and whether it is about an account from that owner's side: the
    /// account itself, the reseller that owns it and root; a server alert reaches root alone.
    pub fn recipients(&self, alert: &Alert) -> Vec<(Owner, bool)> {
        let Some(acc) = &alert.account else {
            return vec![(Owner::Server, false)];
        };
        let mut out = vec![(Owner::Account(acc.username.clone()), false)];
        if let Some(name) = acc
            .reseller_id
            .as_ref()
            .and_then(|id| self.resellers.get(id))
        {
            out.push((Owner::Reseller(name.clone()), true));
        }
        out.push((Owner::Server, true));
        out
    }
}

fn key(owner: &str, channel: &str) -> String {
    format!("{owner}|{channel}")
}

fn at_of(s: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

/// The addresses or numbers an email or SMS channel sends to one by one; `[None]` for the others.
fn recipients_of(kind: &ChannelKind) -> Vec<Option<String>> {
    match kind {
        ChannelKind::Email { addresses } => addresses.iter().cloned().map(Some).collect(),
        ChannelKind::Sms { to, .. } => to.iter().cloned().map(Some).collect(),
        _ => vec![None],
    }
}

#[allow(clippy::too_many_arguments)]
fn entry(
    at: &str,
    n: &Notice,
    owner: &str,
    ch: Option<&Channel>,
    channel: &str,
    to: Option<String>,
    result: DeliveryResult,
    attempt: u32,
    (error, status): (Option<&'static str>, Option<u16>),
) -> LogEntry {
    LogEntry {
        at: at.to_owned(),
        notice_id: n.id.clone(),
        kind: n.kind,
        alert_ids: n.alerts.iter().map(|a| a.id.clone()).collect(),
        rule: (n.alerts.len() == 1).then(|| n.alerts[0].rule.clone()),
        severity: n.severity(),
        owner: owner.to_owned(),
        channel: channel.to_owned(),
        channel_type: ch.map_or_else(String::new, |c| c.kind.type_name().to_owned()),
        channel_name: ch.map_or_else(String::new, |c| c.name.clone()),
        to,
        result,
        attempt,
        error: error.map(str::to_owned),
        status,
    }
}

impl DeliveryFile {
    fn record(&mut self, mut added: Vec<LogEntry>) {
        added.reverse();
        added.append(&mut self.log);
        added.truncate(LOG_KEPT);
        self.log = added;
    }

    fn sent_in_hour(&mut self, k: &str, now: OffsetDateTime) -> usize {
        let cutoff = now - Duration::hours(1);
        let times = self.sent.entry(k.to_owned()).or_default();
        times.retain(|t| at_of(t).is_some_and(|t| t > cutoff));
        times.len()
    }

    fn enqueue(&mut self, n: &Notice, owner: &str, ch: &Channel, at: &str) {
        for to in recipients_of(&ch.kind) {
            self.outbox.push(Outgoing {
                notice: n.clone(),
                owner: owner.to_owned(),
                channel: ch.id.clone(),
                to,
                attempts: 0,
                next_at: at.to_owned(),
            });
        }
        self.sent
            .entry(key(owner, &ch.id))
            .or_default()
            .push(at.to_owned());
    }
}

fn quiet_for(s: &OwnerSettings, severity: Severity, now: OffsetDateTime) -> bool {
    let minute = u32::from(now.hour()) * 60 + u32::from(now.minute());
    let quiet = s.policy.quiet.as_ref();
    in_quiet_window(quiet, minute)
        && !(severity == Severity::Critical && quiet.is_some_and(|q| q.allow_critical))
}

/// Queues each change on the matching channels of its recipients: escalation channels take only
/// escalations, an owner's muted rules are skipped, and quiet hours or the hourly limit hold it.
pub fn route(
    d: &mut DeliveryFile,
    changes: &[Change],
    owners: &mut Owners<'_>,
    now: OffsetDateTime,
) {
    let at = iso_millis(now);
    let mut added = Vec::new();
    for change in changes {
        let notice = Notice {
            id: notice_id(&[change.kind.as_str(), &change.alert.id, &at]),
            kind: change.kind,
            at: at.clone(),
            alerts: vec![change.alert.clone()],
        };
        for (owner, about_account) in owners.recipients(&change.alert) {
            let owner_key = owner.key();
            if change.only.as_ref().is_some_and(|o| *o != owner_key) {
                continue;
            }
            let settings = owners.get(&owner).clone();
            if settings.policy.muted.contains(&change.alert.rule) {
                continue;
            }
            let quiet = quiet_for(&settings, change.alert.severity, now);
            for ch in settings.channels.iter().filter(|c| {
                c.wants(change.alert.severity, change.alert.category, about_account)
                    && c.escalation == (change.kind == NoticeKind::Escalated)
            }) {
                let k = key(&owner_key, &ch.id);
                let held = if quiet {
                    Some("quiet_hours")
                } else if d.sent_in_hour(&k, now) >= ch.kind.hourly_limit() {
                    Some("rate_limited")
                } else {
                    None
                };
                match held {
                    Some(why) => {
                        d.held.entry(k).or_default().push(notice.clone());
                        added.push(entry(
                            &at,
                            &notice,
                            &owner_key,
                            Some(ch),
                            &ch.id,
                            None,
                            DeliveryResult::Held,
                            0,
                            (Some(why), None),
                        ));
                    }
                    None => d.enqueue(&notice, &owner_key, ch, &at),
                }
            }
        }
    }
    d.record(added);
}

/// Held notices of a channel become one digest once quiet hours end and the hour allows it.
pub fn flush_held(d: &mut DeliveryFile, owners: &mut Owners<'_>, now: OffsetDateTime) {
    let at = iso_millis(now);
    let keys: Vec<String> = d.held.keys().cloned().collect();
    for k in keys {
        let Some((owner_key, channel)) = k.split_once('|') else {
            d.held.remove(&k);
            continue;
        };
        let Some(owner) = Owner::from_key(owner_key) else {
            d.held.remove(&k);
            continue;
        };
        let settings = owners.get(&owner).clone();
        let Some(ch) = settings.channels.iter().find(|c| c.id == channel) else {
            d.held.remove(&k);
            continue;
        };
        let notices = d.held.get(&k).cloned().unwrap_or_default();
        let severity = notices
            .iter()
            .map(Notice::severity)
            .max()
            .unwrap_or(Severity::Info);
        if quiet_for(&settings, severity, now) || d.sent_in_hour(&k, now) >= ch.kind.hourly_limit()
        {
            continue;
        }
        d.held.remove(&k);
        let alerts: Vec<Alert> = notices.into_iter().flat_map(|n| n.alerts).collect();
        let digest = Notice {
            id: notice_id(&["digest", &k, &at]),
            kind: NoticeKind::Digest,
            at: at.clone(),
            alerts,
        };
        d.enqueue(&digest, owner_key, ch, &at);
    }
}

/// Sends what one delivery sends; mail through the transport, HTTPS by POST. Only a 2xx answer,
/// or mail the local MTA accepted, is sent.
pub async fn send<T: AlertTransport>(t: &T, req: Request) -> Result<Option<u16>, SendError> {
    match req {
        Request::Email { to, subject, text } => {
            t.email(&[to], &subject, &text).await.map(|()| None)
        }
        Request::Post { url, body, headers } => {
            let status = t.post(&url, &body, &headers).await?;
            if (200..300).contains(&status) {
                Ok(Some(status))
            } else {
                Err(("rejected_status", Some(status)))
            }
        }
    }
}

/// Attempts each due delivery once, at most `SENDS_PER_PASS`; a failure retries on the backoff
/// schedule until `MAX_ATTEMPTS`, then gives up. A channel that was removed, turned off or lacks
/// its secret is logged as not configured.
pub async fn deliver<T: AlertTransport>(
    d: &mut DeliveryFile,
    owners: &mut Owners<'_>,
    t: &T,
    server: &str,
    locale: Locale,
    now: OffsetDateTime,
) {
    let at = iso_millis(now);
    let mut added = Vec::new();
    let mut queue = std::mem::take(&mut d.outbox);
    while queue.len() > OUTBOX_KEPT {
        let o = queue.remove(0);
        added.push(entry(
            &at,
            &o.notice,
            &o.owner,
            None,
            &o.channel,
            o.to.clone(),
            DeliveryResult::GaveUp,
            o.attempts,
            (Some("outbox_full"), None),
        ));
    }
    let mut budget = SENDS_PER_PASS;
    for o in queue {
        let due = at_of(&o.next_at).is_none_or(|t| t <= now);
        if !due || budget == 0 {
            d.outbox.push(o);
            continue;
        }
        let settings = Owner::from_key(&o.owner).map(|owner| owners.get(&owner).clone());
        let ch = settings
            .as_ref()
            .and_then(|s| s.channels.iter().find(|c| c.id == o.channel));
        let reason = match ch {
            None => Some("channel_removed"),
            Some(c) if !c.enabled => Some("channel_off"),
            _ => None,
        };
        let secret = settings
            .as_ref()
            .and_then(|s| s.secrets.get(&o.channel))
            .map(|s| s.value.as_str());
        let built = ch.map(|c| {
            request(
                &c.kind,
                secret,
                o.to.as_deref(),
                &o.notice,
                server,
                locale,
                now,
            )
        });
        let req = match (reason, built) {
            (Some(why), _) => Err((why, None)),
            (None, Some(Ok(req))) => Ok(req),
            (None, Some(Err(e))) => Err(e),
            (None, None) => Err(("channel_removed", None)),
        };
        let req = match req {
            Ok(req) => req,
            Err(e) => {
                added.push(entry(
                    &at,
                    &o.notice,
                    &o.owner,
                    ch,
                    &o.channel,
                    o.to.clone(),
                    DeliveryResult::NotConfigured,
                    o.attempts,
                    (Some(e.0), e.1),
                ));
                continue;
            }
        };
        budget -= 1;
        let attempt = o.attempts + 1;
        let (result, outcome) = match send(t, req).await {
            Ok(status) => (DeliveryResult::Sent, (None, status)),
            Err(e) if attempt >= MAX_ATTEMPTS => (DeliveryResult::GaveUp, (Some(e.0), e.1)),
            Err(e) => (DeliveryResult::Failed, (Some(e.0), e.1)),
        };
        added.push(entry(
            &at,
            &o.notice,
            &o.owner,
            ch,
            &o.channel,
            o.to.clone(),
            result,
            attempt,
            outcome,
        ));
        if result == DeliveryResult::Failed {
            let next = now + Duration::seconds(BACKOFF_SECS[attempt as usize]);
            d.outbox.push(Outgoing {
                attempts: attempt,
                next_at: iso_millis(next),
                ..o
            });
        }
    }
    d.record(added);
}

/// One test message to every recipient of a channel, now, whatever quiet hours or the hourly
/// limit say; each recipient's result is logged and returned.
#[allow(clippy::too_many_arguments)]
pub async fn send_test<T: AlertTransport>(
    d: &mut DeliveryFile,
    owner: &Owner,
    settings: &OwnerSettings,
    channel: &Channel,
    t: &T,
    server: &str,
    locale: Locale,
    now: OffsetDateTime,
) -> Vec<LogEntry> {
    let at = iso_millis(now);
    let notice = Notice {
        id: notice_id(&["test", &owner.key(), &channel.id, &at]),
        kind: NoticeKind::Test,
        at: at.clone(),
        alerts: vec![],
    };
    let secret = settings.secrets.get(&channel.id).map(|s| s.value.as_str());
    let mut out = Vec::new();
    for to in recipients_of(&channel.kind) {
        let (result, outcome) = match request(
            &channel.kind,
            secret,
            to.as_deref(),
            &notice,
            server,
            locale,
            now,
        ) {
            Err(e) => (DeliveryResult::NotConfigured, (Some(e.0), e.1)),
            Ok(req) => match send(t, req).await {
                Ok(status) => (DeliveryResult::Sent, (None, status)),
                Err(e) => (DeliveryResult::Failed, (Some(e.0), e.1)),
            },
        };
        out.push(entry(
            &at,
            &notice,
            &owner.key(),
            Some(channel),
            &channel.id,
            to,
            result,
            1,
            outcome,
        ));
    }
    d.record(out.clone());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::model::{AlertAccount, AlertState, write_channels, write_policy};
    use std::sync::Mutex;
    use time::macros::datetime;
    use xpanel_state::monitoring_alerts::{Category, Policy, QuietHours, Secret};

    #[derive(Default)]
    pub(crate) struct Fake {
        pub posts: Mutex<Vec<String>>,
        pub mails: Mutex<Vec<String>>,
        pub status: Mutex<Option<u16>>,
    }

    impl AlertTransport for Fake {
        async fn email(&self, to: &[String], subject: &str, _: &str) -> Result<(), SendError> {
            self.mails
                .lock()
                .unwrap()
                .push(format!("{} {subject}", to.join(",")));
            Ok(())
        }
        async fn post(&self, url: &str, _: &str, _: &[(String, String)]) -> Result<u16, SendError> {
            self.posts.lock().unwrap().push(url.to_owned());
            match *self.status.lock().unwrap() {
                Some(s) => Ok(s),
                None => Err(("timed_out", None)),
            }
        }
    }

    fn channel(id: &str, kind: ChannelKind, escalation: bool, accounts: bool) -> Channel {
        Channel {
            id: id.into(),
            name: id.into(),
            enabled: true,
            min_severity: Severity::Info,
            categories: vec![Category::Monitoring, Category::Security],
            escalation,
            accounts,
            kind,
            created_at: String::new(),
            updated_at: String::new(),
            updated_by: "root".into(),
        }
    }

    fn alert(account: bool, severity: Severity) -> Alert {
        Alert {
            severity,
            state: AlertState::Firing,
            account: account.then(|| AlertAccount {
                id: "acc-1".into(),
                username: "alice".into(),
                reseller_id: Some("res-1".into()),
            }),
            ..super::super::message::tests::alert()
        }
    }

    fn change(kind: NoticeKind, a: Alert) -> Change {
        Change {
            kind,
            alert: a,
            only: None,
        }
    }

    fn hook(url: &str) -> ChannelKind {
        ChannelKind::Webhook { url: url.into() }
    }

    /// Writes the owner's whole secrets file: one signing key for each of `ids`.
    fn secret(root: &Path, owner: &Owner, ids: &[&str]) {
        let s: BTreeMap<_, _> = ids
            .iter()
            .map(|id| {
                let key = Secret {
                    value: format!("whsec_{}", "k".repeat(43)),
                    updated_at: String::new(),
                };
                ((*id).to_owned(), key)
            })
            .collect();
        super::super::model::write_secrets(root, owner, &s).unwrap();
    }

    #[tokio::test]
    async fn account_alerts_reach_the_account_its_reseller_and_root_only_where_they_opt_in() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-route");
        let alice = Owner::Account("alice".into());
        let bob = Owner::Reseller("bob".into());
        write_channels(
            &root,
            &alice,
            &[channel("a1", hook("https://a.example.com/"), false, false)],
        )
        .unwrap();
        write_channels(
            &root,
            &bob,
            &[channel("b1", hook("https://b.example.com/"), false, true)],
        )
        .unwrap();
        write_channels(
            &root,
            &Owner::Server,
            &[
                channel("s1", hook("https://s.example.com/"), false, false),
                channel("s2", hook("https://e.example.com/"), true, true),
            ],
        )
        .unwrap();
        secret(&root, &alice, &["a1"]);
        secret(&root, &bob, &["b1"]);
        secret(&root, &Owner::Server, &["s1", "s2"]);
        let resellers = BTreeMap::from([("res-1".to_owned(), "bob".to_owned())]);
        let mut owners = Owners::new(&root, resellers);
        let mut d = DeliveryFile::default();
        let now = datetime!(2026-12-21 10:00 UTC);
        route(
            &mut d,
            &[change(NoticeKind::Fired, alert(true, Severity::Critical))],
            &mut owners,
            now,
        );
        let targets: Vec<_> = d
            .outbox
            .iter()
            .map(|o| (o.owner.as_str(), o.channel.as_str()))
            .collect();
        assert_eq!(targets, [("account:alice", "a1"), ("reseller:bob", "b1")]);
        route(
            &mut d,
            &[change(
                NoticeKind::Escalated,
                alert(true, Severity::Critical),
            )],
            &mut owners,
            now,
        );
        assert_eq!(
            d.outbox.last().unwrap().channel,
            "s2",
            "escalation channels take escalations"
        );
        route(
            &mut d,
            &[change(NoticeKind::Fired, alert(false, Severity::Warning))],
            &mut owners,
            now,
        );
        assert_eq!(d.outbox.last().unwrap().channel, "s1");

        let fake = Fake::default();
        *fake.status.lock().unwrap() = Some(204);
        deliver(&mut d, &mut owners, &fake, "h", Locale::En, now).await;
        assert!(d.outbox.is_empty());
        assert_eq!(fake.posts.lock().unwrap().len(), 4);
        assert!(
            d.log
                .iter()
                .all(|e| e.result == DeliveryResult::Sent && e.status == Some(204))
        );
    }

    #[tokio::test]
    async fn failures_retry_on_the_backoff_then_give_up_and_never_count_as_sent() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-retry");
        write_channels(
            &root,
            &Owner::Server,
            &[channel("s1", hook("https://s.example.com/"), false, false)],
        )
        .unwrap();
        secret(&root, &Owner::Server, &["s1"]);
        let mut owners = Owners::new(&root, BTreeMap::new());
        let mut d = DeliveryFile::default();
        let mut now = datetime!(2026-12-21 10:00 UTC);
        route(
            &mut d,
            &[change(NoticeKind::Fired, alert(false, Severity::Warning))],
            &mut owners,
            now,
        );
        let fake = Fake::default();
        for _ in 0..MAX_ATTEMPTS {
            deliver(&mut d, &mut owners, &fake, "h", Locale::En, now).await;
            now += Duration::hours(1);
        }
        let results: Vec<_> = d.log.iter().rev().map(|e| e.result).collect();
        assert_eq!(results.len() as u32, MAX_ATTEMPTS);
        assert_eq!(*results.last().unwrap(), DeliveryResult::GaveUp);
        assert!(
            results[..results.len() - 1]
                .iter()
                .all(|r| *r == DeliveryResult::Failed)
        );
        assert_eq!(d.log[0].error.as_deref(), Some("timed_out"));
        assert!(d.outbox.is_empty());
    }

    #[tokio::test]
    async fn quiet_hours_and_the_hourly_limit_hold_notices_for_one_digest() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-quiet");
        let email = ChannelKind::Email {
            addresses: vec!["a@example.com".into(), "b@example.com".into()],
        };
        write_channels(&root, &Owner::Server, &[channel("m1", email, false, false)]).unwrap();
        let quiet = Policy {
            quiet: Some(QuietHours {
                start: "22:00".into(),
                end: "06:00".into(),
                allow_critical: true,
            }),
            ..Policy::default()
        };
        write_policy(&root, &Owner::Server, &quiet).unwrap();
        let mut owners = Owners::new(&root, BTreeMap::new());
        let mut d = DeliveryFile::default();
        let night = datetime!(2026-12-21 23:00 UTC);
        route(
            &mut d,
            &[
                change(NoticeKind::Fired, alert(false, Severity::Warning)),
                change(NoticeKind::Fired, alert(false, Severity::Critical)),
            ],
            &mut owners,
            night,
        );
        assert_eq!(
            d.outbox.len(),
            2,
            "the critical notice passes, once per address"
        );
        assert_eq!(d.held["server|m1"].len(), 1);
        flush_held(&mut d, &mut owners, night);
        assert_eq!(d.held.len(), 1, "still quiet");
        let morning = datetime!(2026-12-22 06:00 UTC);
        flush_held(&mut d, &mut owners, morning);
        assert!(d.held.is_empty());
        assert_eq!(d.outbox.last().unwrap().notice.kind, NoticeKind::Digest);

        let mut d = DeliveryFile::default();
        let many: Vec<Change> = (0..22)
            .map(|_| change(NoticeKind::Fired, alert(false, Severity::Info)))
            .collect();
        route(&mut d, &many, &mut owners, morning);
        assert_eq!(d.sent["server|m1"].len(), 20);
        assert_eq!(d.held["server|m1"].len(), 2);
        assert!(
            d.log
                .iter()
                .any(|e| e.error.as_deref() == Some("rate_limited"))
        );
    }

    #[tokio::test]
    async fn a_channel_without_its_secret_or_removed_is_not_configured() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-unset");
        let telegram = ChannelKind::Telegram {
            chat_id: "-100".into(),
        };
        write_channels(
            &root,
            &Owner::Server,
            &[channel("t1", telegram, false, false)],
        )
        .unwrap();
        let mut owners = Owners::new(&root, BTreeMap::new());
        let mut d = DeliveryFile::default();
        let now = datetime!(2026-12-21 10:00 UTC);
        route(
            &mut d,
            &[change(NoticeKind::Fired, alert(false, Severity::Warning))],
            &mut owners,
            now,
        );
        let fake = Fake::default();
        deliver(&mut d, &mut owners, &fake, "h", Locale::En, now).await;
        assert_eq!(d.log[0].result, DeliveryResult::NotConfigured);
        assert_eq!(d.log[0].error.as_deref(), Some("secret_missing"));
        assert!(fake.posts.lock().unwrap().is_empty());
        let settings = owners.get(&Owner::Server).clone();
        let tested = send_test(
            &mut d,
            &Owner::Server,
            &settings,
            &settings.channels[0],
            &fake,
            "h",
            Locale::En,
            now,
        )
        .await;
        assert_eq!(tested[0].result, DeliveryResult::NotConfigured);
    }
}
