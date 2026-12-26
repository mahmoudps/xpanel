//! Routes alert changes to the channels of every recipient inside its permission boundary, holds
//! what quiet hours or the hourly limit hold for one digest, and sends the outbox with retries on
//! the backoff schedule. Due deliveries are taken under the alerting lock, sent without it, a few
//! at a time, and their results recorded under it again, so a slow receiver holds up no route.
//! The log records each attempt with its real result and the provider's own words.

use std::collections::BTreeMap;
use std::path::Path;

use futures::stream::{self, StreamExt};
use serde_json::Value;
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
/// Sends in flight at once: the five numbers of an SMS channel go together.
pub const SENDS_AT_ONCE: usize = 5;
/// How long a taken delivery stays out of other passes while it is sent; after a crash it is due
/// again then, so it is retried instead of lost.
const LEASE_SECS: i64 = 300;
/// Characters of a provider's answer the log keeps.
const PROVIDER_MESSAGE_CHARS: usize = 200;

/// How an attempt ended beyond its result: the HTTP status when one came back and, for anything
/// not sent, a stable code and the provider's own words.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub error: Option<&'static str>,
    pub status: Option<u16>,
    pub message: Option<String>,
}

impl From<SendError> for Outcome {
    fn from((code, status): SendError) -> Self {
        Self {
            error: Some(code),
            status,
            message: None,
        }
    }
}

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
    outcome: Outcome,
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
        error: outcome.error.map(str::to_owned),
        status: outcome.status,
        provider_message: outcome.message,
    }
}

impl DeliveryFile {
    /// Adds entries to the log, newest first, within `LOG_KEPT`.
    pub(crate) fn record(&mut self, mut added: Vec<LogEntry>) {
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
                            (why, None).into(),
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

/// The provider's own words about a refused message, for the log: the error text of a JSON
/// answer (Telegram's `description`, Twilio's and Discord's `message`) or a short plain-text answer
/// (Slack), on one line of at most `PROVIDER_MESSAGE_CHARS`, with the channel's secret masked. An
/// HTML page or a JSON answer without such a field gives nothing.
pub fn provider_message(body: &str, secret: Option<&str>) -> Option<String> {
    let raw = match serde_json::from_str::<Value>(body) {
        Ok(v) => ["description", "message", "error_description", "error"]
            .into_iter()
            .find_map(|k| v[k].as_str().or_else(|| v[k]["message"].as_str()))
            .or_else(|| v.as_str())?
            .to_owned(),
        Err(_) if body.trim_start().starts_with('<') => return None,
        Err(_) => body.to_owned(),
    };
    let mut text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(secret) = secret.filter(|s| s.len() >= 4) {
        text = text.replace(secret, "[hidden]");
    }
    text.retain(|c| !c.is_control());
    if text.is_empty() {
        return None;
    }
    let mut out: String = text.chars().take(PROVIDER_MESSAGE_CHARS).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    Some(out)
}

/// Sends one request: mail through the transport, HTTPS by POST. Only a 2xx answer, or mail the
/// local MTA accepted, is sent; a refusal keeps the provider's own words.
pub async fn send<T: AlertTransport>(
    t: &T,
    req: &Request,
    secret: Option<&str>,
) -> Result<Option<u16>, Outcome> {
    match req {
        Request::Email { to, subject, text } => t
            .email(to, subject, text)
            .await
            .map(|()| None)
            .map_err(Outcome::from),
        Request::Post { url, body, headers } => {
            let (status, answer) = t.post(url, body, headers).await?;
            if (200..300).contains(&status) {
                Ok(Some(status))
            } else {
                Err(Outcome {
                    error: Some("rejected_status"),
                    status: Some(status),
                    message: provider_message(&answer, secret),
                })
            }
        }
    }
}

/// A refusal a retry cannot change: a malformed request, wrong credentials, a receiver that does
/// not exist or an address the mail server will not take. A rate limit (429), a server error and
/// a network failure are retried.
fn permanent(o: &Outcome) -> bool {
    matches!(o.status, Some(400 | 401 | 403 | 404 | 410 | 422))
        || o.error == Some("invalid_address")
}

/// One due delivery taken from the outbox, with the request it sends.
pub struct Job {
    item: Outgoing,
    channel: Channel,
    request: Request,
    secret: Option<String>,
}

/// What one taken delivery did.
pub type Done = (Job, Result<Option<u16>, Outcome>);

fn same(a: &Outgoing, b: &Outgoing) -> bool {
    a.notice.id == b.notice.id && a.owner == b.owner && a.channel == b.channel && a.to == b.to
}

/// Takes the due deliveries, at most `SENDS_PER_PASS`, and builds their requests. A taken delivery
/// stays in the outbox, out of other passes for `LEASE_SECS`, until its result is recorded. One
/// whose channel was removed, turned off or lacks its secret is logged as not configured.
pub fn take_due(
    d: &mut DeliveryFile,
    owners: &mut Owners<'_>,
    server: &str,
    locale: Locale,
    now: OffsetDateTime,
) -> Vec<Job> {
    let at = iso_millis(now);
    let lease = iso_millis(now + Duration::seconds(LEASE_SECS));
    // The longest wait between two tries: a later time was saved while the clock ran ahead.
    let latest = now + Duration::seconds(LEASE_SECS.max(BACKOFF_SECS[BACKOFF_SECS.len() - 1]));
    let mut added = Vec::new();
    let mut jobs = Vec::new();
    let queue = std::mem::take(&mut d.outbox);
    let excess = queue.len().saturating_sub(OUTBOX_KEPT);
    for (i, mut o) in queue.into_iter().enumerate() {
        if i < excess {
            added.push(entry(
                &at,
                &o.notice,
                &o.owner,
                None,
                &o.channel,
                o.to.clone(),
                DeliveryResult::GaveUp,
                o.attempts,
                ("outbox_full", None).into(),
            ));
            continue;
        }
        let due = at_of(&o.next_at).is_none_or(|t| t <= now || t > latest);
        if !due || jobs.len() == SENDS_PER_PASS {
            d.outbox.push(o);
            continue;
        }
        let settings = Owner::from_key(&o.owner).map(|owner| owners.get(&owner).clone());
        let ch = settings
            .as_ref()
            .and_then(|s| s.channels.iter().find(|c| c.id == o.channel))
            .cloned();
        let secret = settings
            .as_ref()
            .and_then(|s| s.secrets.get(&o.channel))
            .map(|s| s.value.clone());
        let built = match &ch {
            None => Err(("channel_removed", None)),
            Some(c) if !c.enabled => Err(("channel_off", None)),
            Some(c) => request(
                &c.kind,
                secret.as_deref(),
                o.to.as_deref(),
                &o.notice,
                server,
                locale,
                now,
            ),
        };
        match (built, ch) {
            (Ok(request), Some(channel)) => {
                jobs.push(Job {
                    item: o.clone(),
                    channel,
                    request,
                    secret,
                });
                o.next_at = lease.clone();
                d.outbox.push(o);
            }
            (built, ch) => added.push(entry(
                &at,
                &o.notice,
                &o.owner,
                ch.as_ref(),
                &o.channel,
                o.to.clone(),
                DeliveryResult::NotConfigured,
                o.attempts,
                built.err().unwrap_or(("channel_removed", None)).into(),
            )),
        }
    }
    d.record(added);
    jobs
}

/// Sends the taken deliveries, `SENDS_AT_ONCE` at a time; called without the alerting lock.
pub async fn send_jobs<T: AlertTransport>(t: &T, jobs: Vec<Job>) -> Vec<Done> {
    stream::iter(jobs)
        .map(|job| async move {
            let res = send(t, &job.request, job.secret.as_deref()).await;
            (job, res)
        })
        .buffered(SENDS_AT_ONCE)
        .collect()
        .await
}

/// Records what the sends did: a sent or given-up delivery leaves the outbox, a failure waits
/// there on the backoff schedule until `MAX_ATTEMPTS`. A permanent refusal gives up at once.
pub fn record_results(d: &mut DeliveryFile, done: Vec<Done>, now: OffsetDateTime) {
    let at = iso_millis(now);
    let mut added = Vec::new();
    for (job, res) in done {
        let o = job.item;
        let attempt = o.attempts + 1;
        let queued = d.outbox.iter().position(|q| same(q, &o));
        let (result, outcome) = match res {
            Ok(status) => (
                DeliveryResult::Sent,
                Outcome {
                    status,
                    ..Outcome::default()
                },
            ),
            // A delivery no longer queued (the outbox overflowed meanwhile) is not retried.
            Err(e) if attempt >= MAX_ATTEMPTS || permanent(&e) || queued.is_none() => {
                (DeliveryResult::GaveUp, e)
            }
            Err(e) => (DeliveryResult::Failed, e),
        };
        if let Some(i) = queued {
            if result == DeliveryResult::Failed {
                d.outbox[i].attempts = attempt;
                d.outbox[i].next_at =
                    iso_millis(now + Duration::seconds(BACKOFF_SECS[attempt as usize]));
            } else {
                d.outbox.remove(i);
            }
        }
        added.push(entry(
            &at,
            &o.notice,
            &o.owner,
            Some(&job.channel),
            &o.channel,
            o.to,
            result,
            attempt,
            outcome,
        ));
    }
    d.record(added);
}

/// One test message to every recipient of a channel, now, whatever quiet hours or the hourly
/// limit say, `SENDS_AT_ONCE` at a time; each recipient's result, for the caller to log.
pub async fn send_test<T: AlertTransport>(
    owner: &Owner,
    settings: &OwnerSettings,
    channel: &Channel,
    t: &T,
    server: &str,
    locale: Locale,
    now: OffsetDateTime,
) -> Vec<LogEntry> {
    let at = iso_millis(now);
    let owner_key = owner.key();
    let notice = Notice {
        id: notice_id(&["test", &owner_key, &channel.id, &at]),
        kind: NoticeKind::Test,
        at: at.clone(),
        alerts: vec![],
    };
    let secret = settings.secrets.get(&channel.id).map(|s| s.value.as_str());
    let (notice, at, owner_key) = (&notice, &at, &owner_key);
    stream::iter(recipients_of(&channel.kind))
        .map(|to| async move {
            let built = request(
                &channel.kind,
                secret,
                to.as_deref(),
                notice,
                server,
                locale,
                now,
            );
            let (result, outcome) = match built {
                Err(e) => (DeliveryResult::NotConfigured, e.into()),
                Ok(req) => match send(t, &req, secret).await {
                    Ok(status) => (
                        DeliveryResult::Sent,
                        Outcome {
                            status,
                            ..Outcome::default()
                        },
                    ),
                    Err(e) => (DeliveryResult::Failed, e),
                },
            };
            entry(
                at,
                notice,
                owner_key,
                Some(channel),
                &channel.id,
                to,
                result,
                1,
                outcome,
            )
        })
        .buffered(SENDS_AT_ONCE)
        .collect()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::model::{AlertAccount, AlertState, write_channels, write_policy};
    use std::sync::Mutex;
    use time::macros::datetime;
    use xpanel_state::monitoring_alerts::{Category, Policy, QuietHours, Secret};

    #[derive(Default)]
    struct Fake {
        posts: Mutex<Vec<String>>,
        mails: Mutex<Vec<String>>,
        /// The status every post answers with; `None` times out.
        status: Mutex<Option<u16>>,
        /// The body every post answers with.
        answer: Mutex<String>,
        /// Addresses the local MTA refuses.
        refused: Vec<String>,
    }

    impl AlertTransport for Fake {
        async fn email(&self, to: &str, subject: &str, _: &str) -> Result<(), SendError> {
            if self.refused.iter().any(|r| r == to) {
                return Err(("mail_refused", None));
            }
            self.mails.lock().unwrap().push(format!("{to} {subject}"));
            Ok(())
        }
        async fn post(
            &self,
            url: &str,
            _: &str,
            _: &[(String, String)],
        ) -> Result<(u16, String), SendError> {
            self.posts.lock().unwrap().push(url.to_owned());
            let status = *self.status.lock().unwrap();
            match status {
                Some(s) => Ok((s, self.answer.lock().unwrap().clone())),
                None => Err(("timed_out", None)),
            }
        }
    }

    /// A receiver that answers only when the test lets it.
    #[derive(Default)]
    struct Slow {
        started: tokio::sync::Notify,
        answer: tokio::sync::Notify,
    }

    impl AlertTransport for Slow {
        async fn email(&self, _: &str, _: &str, _: &str) -> Result<(), SendError> {
            Err(("mail_refused", None))
        }
        async fn post(
            &self,
            _: &str,
            _: &str,
            _: &[(String, String)],
        ) -> Result<(u16, String), SendError> {
            self.started.notify_one();
            self.answer.notified().await;
            Ok((200, String::new()))
        }
    }

    /// One delivery pass on `d`: take, send and record.
    async fn deliver(d: &mut DeliveryFile, owners: &mut Owners<'_>, t: &Fake, now: OffsetDateTime) {
        let jobs = take_due(d, owners, "h", Locale::En, now);
        let done = send_jobs(t, jobs).await;
        record_results(d, done, now);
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
        deliver(&mut d, &mut owners, &fake, now).await;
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
            deliver(&mut d, &mut owners, &fake, now).await;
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
        deliver(&mut d, &mut owners, &fake, now).await;
        assert_eq!(d.log[0].result, DeliveryResult::NotConfigured);
        assert_eq!(d.log[0].error.as_deref(), Some("secret_missing"));
        assert!(fake.posts.lock().unwrap().is_empty());
        let settings = owners.get(&Owner::Server).clone();
        let tested = send_test(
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

    #[tokio::test]
    async fn a_slow_receiver_does_not_hold_the_alerting_lock() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-unlocked");
        write_channels(
            &root,
            &Owner::Server,
            &[channel("s1", hook("https://s.example.com/"), false, false)],
        )
        .unwrap();
        secret(&root, &Owner::Server, &["s1"]);
        let mut owners = Owners::new(&root, BTreeMap::new());
        let mut d = DeliveryFile::default();
        let now = datetime!(2026-12-21 10:00 UTC);
        route(
            &mut d,
            &[change(NoticeKind::Fired, alert(false, Severity::Warning))],
            &mut owners,
            now,
        );
        let jobs = take_due(&mut d, &mut owners, "h", Locale::En, now);
        assert_eq!(
            d.outbox.len(),
            1,
            "a taken delivery stays queued until recorded"
        );
        assert!(take_due(&mut d, &mut owners, "h", Locale::En, now).is_empty());
        super::super::model::write_deliveries(&root, &d).unwrap();
        let slow = Slow::default();
        let pipeline = super::super::pipeline::send_and_record(&root, jobs, &slow, now);
        // A route that needs the lock while the receiver has not answered yet.
        let route = async {
            slow.started.notified().await;
            let lock = super::super::pipeline::ALERTING_LOCK.lock();
            let free = tokio::time::timeout(std::time::Duration::from_secs(5), lock)
                .await
                .is_ok();
            slow.answer.notify_one();
            free
        };
        let (recorded, free) = tokio::join!(pipeline, route);
        recorded.unwrap();
        assert!(free, "the lock is free while a receiver answers");
        let saved = super::super::model::read_deliveries(&root).unwrap();
        assert!(saved.outbox.is_empty());
        assert_eq!(saved.log[0].result, DeliveryResult::Sent);
    }

    #[tokio::test]
    async fn a_permanent_refusal_gives_up_at_once_with_the_providers_words() {
        let root = crate::test_dir::TestDir::new("xpanel-alert-permanent");
        let telegram = ChannelKind::Telegram {
            chat_id: "-100".into(),
        };
        write_channels(
            &root,
            &Owner::Server,
            &[channel("t1", telegram, false, false)],
        )
        .unwrap();
        secret(&root, &Owner::Server, &["t1"]);
        let mut owners = Owners::new(&root, BTreeMap::new());
        let now = datetime!(2026-12-21 10:00 UTC);
        let fired = [change(NoticeKind::Fired, alert(false, Severity::Warning))];
        let fake = Fake::default();
        *fake.answer.lock().unwrap() =
            r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#.into();
        for (status, result, queued) in [
            (400, DeliveryResult::GaveUp, 0),
            (404, DeliveryResult::GaveUp, 0),
            (429, DeliveryResult::Failed, 1),
            (503, DeliveryResult::Failed, 1),
        ] {
            let mut d = DeliveryFile::default();
            route(&mut d, &fired, &mut owners, now);
            *fake.status.lock().unwrap() = Some(status);
            deliver(&mut d, &mut owners, &fake, now).await;
            let e = &d.log[0];
            assert_eq!((e.result, e.status), (result, Some(status)));
            assert_eq!(e.error.as_deref(), Some("rejected_status"));
            assert_eq!(
                e.provider_message.as_deref(),
                Some("Bad Request: chat not found")
            );
            assert_eq!(d.outbox.len(), queued, "{status}");
        }
    }

    #[test]
    fn provider_words_are_one_short_line_without_the_secret() {
        let say = |body: &str| provider_message(body, None);
        assert_eq!(
            say(r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#)
                .as_deref(),
            Some("Bad Request: chat not found")
        );
        assert_eq!(
            say(r#"{"code":21211,"message":"The 'To' number is not valid.","status":400}"#)
                .as_deref(),
            Some("The 'To' number is not valid.")
        );
        assert_eq!(say("invalid_token\n").as_deref(), Some("invalid_token"));
        assert_eq!(
            say(r#"{"error":{"message":"bad key"}}"#).as_deref(),
            Some("bad key")
        );
        assert_eq!(say("a\u{7}b\r\n\tc").as_deref(), Some("ab c"));
        for nothing in [
            "<html><body>502</body></html>",
            r#"{"ok":false}"#,
            "",
            " \n",
        ] {
            assert_eq!(say(nothing), None, "{nothing}");
        }
        assert_eq!(
            provider_message("token tok_SECRET1 is bad", Some("tok_SECRET1")).as_deref(),
            Some("token [hidden] is bad")
        );
        let long = say(&"x".repeat(500)).unwrap();
        assert_eq!(long.chars().count(), PROVIDER_MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[tokio::test]
    async fn each_mail_recipient_reports_its_own_result() {
        let email = ChannelKind::Email {
            addresses: vec!["a@example.com".into(), "b@example.com".into()],
        };
        let mut settings = OwnerSettings::default();
        settings.channels.push(channel("m1", email, false, false));
        let fake = Fake {
            refused: vec!["b@example.com".into()],
            ..Fake::default()
        };
        let tested = send_test(
            &Owner::Server,
            &settings,
            &settings.channels[0],
            &fake,
            "h",
            Locale::En,
            datetime!(2026-12-21 10:00 UTC),
        )
        .await;
        let results: Vec<_> = tested
            .iter()
            .map(|e| (e.to.as_deref(), e.result, e.error.as_deref()))
            .collect();
        assert_eq!(
            results,
            [
                (Some("a@example.com"), DeliveryResult::Sent, None),
                (
                    Some("b@example.com"),
                    DeliveryResult::Failed,
                    Some("mail_refused")
                ),
            ]
        );
    }
}
