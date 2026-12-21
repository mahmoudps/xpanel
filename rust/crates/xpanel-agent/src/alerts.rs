//! Server alerts: the saved rules applied to the health report, one firing and one resolved notice
//! per alert episode, and their delivery by local mail, a signed HTTPS webhook or Telegram, with
//! retries on the webhook backoff schedule and a bounded delivery log.
//!
//! HTTPS goes through curl with a fixed argv; the URL, headers and body travel in a config on its
//! standard input, so a bot token or signature never shows in the process list. Every address the
//! host name resolves to must be public, and curl is pinned to the checked address.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Locale, Result, translator};

use crate::error::xpanel_err;
use xpanel_state::monitoring_alerts::{
    ALERT_DELIVERY_FILE, ALERT_NOTIFICATION_EVENT, ALERT_RULES_FILE, ALERT_STATE_FILE, AlertRule,
    Channels, NOTIFICATION_SIGNING_KEY_FILE, NOTIFICATIONS_FILE, QuietWindow, alert_bound,
    channels_of, default_rules, https_target, in_quiet_window, read_saved_rules,
};

use crate::crypto_util::{Sha256, sha256_hex};
use crate::server_health::{HealthCheck, HealthReport, HealthState, iso_millis};
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const ALERTS_INTERVAL_SECS: u64 = xpanel_state::monitoring_alerts::ALERT_EVERY_MINUTES * 60;
pub const BACKOFF_SECS: [i64; 6] = [0, 30, 120, 300, 900, 1800];
pub const MAX_ATTEMPTS: u32 = BACKOFF_SECS.len() as u32;
const LOG_LIMIT: usize = 200;
const OUTBOX_LIMIT: usize = 50;
const SENDS_PER_CYCLE: usize = 20;
const MAX_MATCHES: usize = 25;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertResult {
    pub id: String,
    pub enabled: bool,
    pub threshold: Option<f64>,
    pub state: String,
    pub severity: Option<String>,
    pub health: HealthState,
    pub value: Option<f64>,
    pub matches: Vec<String>,
    pub evidence: String,
    pub first_fired_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evaluation {
    pub evaluated_at: String,
    pub observed_at: String,
    pub host: String,
    pub rules_revision: String,
    pub quiet: bool,
    pub results: Vec<AlertResult>,
}

/// `Some(true)` is proven, `Some(false)` is proven clear, `None` could not be verified.
fn probe(check: &HealthCheck, threshold: Option<f64>) -> (Option<bool>, Option<f64>, Vec<String>) {
    let (Some(bound), Some(threshold)) = (alert_bound(&check.id), threshold) else {
        if check.state == HealthState::Unavailable {
            return (None, None, vec![]);
        }
        let matches = check.items.iter().flatten();
        let matches = matches
            .filter(|i| matches!(i.state, HealthState::Problem | HealthState::Warning))
            .map(|i| i.name.clone())
            .collect();
        return (Some(check.state != HealthState::Ok), None, matches);
    };
    let fires = |v: f64| {
        if bound.above {
            v >= threshold
        } else {
            v < threshold
        }
    };
    if matches!(check.id.as_str(), "load" | "memory" | "swap") {
        if check.reason == "swap_none" {
            return (Some(false), None, vec![]);
        }
        return match check.value {
            Some(v) if check.state != HealthState::Unavailable => (Some(fires(v)), Some(v), vec![]),
            _ => (None, None, vec![]),
        };
    }
    let items = check.items.as_deref().unwrap_or_default();
    if check.state == HealthState::Unavailable && items.is_empty() {
        return (None, None, vec![]);
    }
    // Unlisted entries (omitted, or certificates beyond the health window) could match, so only a
    // listed match is proof.
    let mut hidden = check.omitted.unwrap_or(0) > 0
        || (check.id == "certificates"
            && threshold > crate::server_health::CERTIFICATE_EXPIRY_DAYS as f64);
    let (mut values, mut matches) = (Vec::new(), Vec::new());
    for item in items {
        let Some(v) = item
            .value
            .filter(|_| item.state != HealthState::Unavailable)
        else {
            if check.id == "certificates" && item.state == HealthState::Problem {
                matches.push(item.name.clone());
            } else {
                hidden = true;
            }
            continue;
        };
        values.push(v);
        if fires(v) {
            matches.push(item.name.clone());
        }
    }
    let pick = if bound.above { f64::max } else { f64::min };
    let value = values
        .into_iter()
        .reduce(pick)
        .map(|v| (v * 100.0).round() / 100.0);
    let fired = if !matches.is_empty() {
        Some(true)
    } else if hidden {
        None
    } else {
        Some(false)
    };
    (fired, value, matches)
}

/// Applies the rules to one health report; firing-since carries over only while the same rule
/// keeps firing at the same threshold.
pub fn evaluate_rules(
    report: &HealthReport,
    rules: &[AlertRule],
    quiet: Option<&QuietWindow>,
    previous: Option<&Evaluation>,
    at: OffsetDateTime,
    rules_revision: &str,
) -> Evaluation {
    let stamp = iso_millis(at);
    let results = rules
        .iter()
        .filter_map(|rule| {
            let check = report.checks.iter().find(|c| c.id == rule.id)?;
            let mut r = AlertResult {
                id: rule.id.clone(),
                enabled: rule.enabled,
                threshold: rule.threshold,
                state: "disabled".to_owned(),
                severity: None,
                health: check.state,
                value: None,
                matches: vec![],
                evidence: check.evidence.clone(),
                first_fired_at: None,
            };
            if !rule.enabled {
                return Some(r);
            }
            let (fires, value, mut matches) = probe(check, rule.threshold);
            matches.truncate(MAX_MATCHES);
            let before = previous.and_then(|p| p.results.iter().find(|b| b.id == rule.id));
            r.state = match fires {
                Some(true) => "firing",
                Some(false) => "ok",
                None => "unavailable",
            }
            .to_owned();
            r.value = value;
            r.matches = matches;
            if fires == Some(true) {
                r.severity = Some(
                    if check.state == HealthState::Problem {
                        "critical"
                    } else {
                        "warning"
                    }
                    .to_owned(),
                );
                r.first_fired_at = before
                    .filter(|b| b.state == "firing" && b.threshold == rule.threshold)
                    .and_then(|b| b.first_fired_at.clone())
                    .or_else(|| Some(stamp.clone()));
            }
            Some(r)
        })
        .collect();
    let minute = u32::from(at.hour()) * 60 + u32::from(at.minute());
    Evaluation {
        evaluated_at: stamp,
        observed_at: report.observed_at.clone(),
        host: report.host.to_owned(),
        rules_revision: rules_revision.to_owned(),
        quiet: in_quiet_window(quiet, minute),
        results,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub id: String,
    pub kind: String,
    pub rule_id: Option<String>,
    pub severity: Option<String>,
    pub first_fired_at: Option<String>,
    pub evaluated_at: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub matches: Vec<String>,
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEntry {
    pub notice: Notice,
    pub channel: String,
    pub attempts: u32,
    pub next_at: String,
}

impl OutboxEntry {
    fn new(notice: Notice, channel: &str, at: &str) -> Self {
        Self {
            notice,
            channel: channel.to_owned(),
            attempts: 0,
            next_at: at.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub at: String,
    pub notice_id: String,
    pub kind: String,
    pub rule_id: Option<String>,
    pub channel: Option<String>,
    pub result: String,
    pub attempt: u32,
    pub error: Option<String>,
    pub status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    pub at: String,
    pub result: String,
}

/// `told`: the firing episode (firstFiredAt) last planned for each rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryState {
    pub told: BTreeMap<String, String>,
    /// Rules whose current episode in `told` deferred only the email channel.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub awaiting_critical_email: BTreeSet<String>,
    pub outbox: Vec<OutboxEntry>,
    pub log: Vec<LogEntry>,
    pub last_run: Option<LastRun>,
}

pub(crate) fn notice_id(parts: &[&str]) -> String {
    let text = serde_json::to_string(parts).unwrap_or_default();
    format!("aln_{}", &sha256_hex(text.as_bytes())[..24])
}

/// One firing per channel per episode, then one resolution. A deferred email goes directly
/// to the retry queue so escalation cannot notify the other channels again. Quiet or
/// unverified results leave the episode open. Disabling the rule closes it silently.
pub fn plan_notices(e: &Evaluation, state: &mut DeliveryState) -> Vec<Notice> {
    if e.quiet {
        return vec![];
    }
    let mut notices = Vec::new();
    for r in &e.results {
        let since = state.told.get(&r.id);
        let notice = |kind: &str, first: &str| Notice {
            id: notice_id(&[kind, &r.id, first]),
            kind: kind.to_owned(),
            rule_id: Some(r.id.clone()),
            severity: if kind == "firing" {
                r.severity.clone()
            } else {
                None
            },
            first_fired_at: Some(first.to_owned()),
            evaluated_at: e.evaluated_at.clone(),
            value: r.value,
            threshold: r.threshold,
            matches: r.matches.clone(),
            evidence: r.evidence.chars().take(1024).collect(),
        };
        match (r.state.as_str(), &r.first_fired_at, since) {
            ("firing", Some(first), s) if s != Some(first) => {
                notices.push(notice("firing", first));
                state.awaiting_critical_email.remove(&r.id);
                state.told.insert(r.id.clone(), first.clone());
            }
            ("firing", Some(first), _)
                if r.severity.as_deref() == Some("critical")
                    && state.awaiting_critical_email.remove(&r.id) =>
            {
                state.outbox.push(OutboxEntry::new(
                    notice("firing", first),
                    "email",
                    &e.evaluated_at,
                ));
            }
            ("ok" | "disabled", _, Some(s)) => {
                if r.state == "ok" {
                    notices.push(notice("resolved", s));
                }
                state.told.remove(&r.id);
                state.awaiting_critical_email.remove(&r.id);
            }
            _ => {}
        }
    }
    notices
}

const TITLES: [(&str, &str); 10] = [
    ("load", "Load per processor"),
    ("memory", "Available memory"),
    ("swap", "Swap use"),
    ("disk-space", "Disk space per filesystem"),
    ("disk-inodes", "Inodes per filesystem"),
    ("services", "Failed services"),
    ("drift", "Configuration drift"),
    ("certificates", "Certificates expiring"),
    ("reboot", "Reboot required"),
    ("bandwidth", "Monthly bandwidth per account"),
];

fn title_of(id: Option<&str>) -> &'static str {
    TITLES
        .iter()
        .find(|t| Some(t.0) == id)
        .map_or("Alert", |t| t.1)
}

fn stamp(at: &str) -> String {
    format!("{} UTC", at.get(..16).unwrap_or(at).replace('T', " "))
}

/// The default language of the panel, which its own messages use.
fn panel_locale(server_dir: &Path) -> Locale {
    let saved = read_json_if_exists::<Value>(&server_dir.join("panel/languages.json"));
    match saved {
        Ok(Some(v)) if v["defaultLocale"] == Locale::Ar.as_str() => Locale::Ar,
        _ => Locale::En,
    }
}

/// A message xPanel wrote itself, line by line; a line without a translation stays as it is.
fn in_language(locale: Locale, subject: &str, text: &str) -> (String, String) {
    let t = translator(locale);
    let line = |l: &str| t.translation(l).unwrap_or_else(|| l.to_owned());
    let lines: Vec<String> = text.split('\n').map(line).collect();
    (line(subject), lines.join("\n"))
}

pub(crate) fn in_panel_language(server_dir: &Path, subject: &str, text: &str) -> (String, String) {
    in_language(panel_locale(server_dir), subject, text)
}

/// Plain-text system mail; the subject names the state, rule and server.
pub fn alert_message(n: &Notice, server: &str) -> (String, String) {
    if let [user, address, port, method] = n.matches.as_slice()
        && n.kind == "login"
    {
        let at = stamp(n.first_fired_at.as_deref().unwrap_or_default());
        return (
            format!("[xPanel] SSH sign-in: {user} from {address} on {server}"),
            format!(
                "SSH sign-in on {server}\nUser: {user}\nFrom: {address} port {port}\nMethod: {method}\nTime: {at}\n"
            ),
        );
    }
    if n.kind == "test" {
        return (
            format!("[xPanel] Test notification from {server}"),
            format!(
                "This is a test message from xPanel on {server}, sent {}.\nAlert notifications for this server are delivered to this address.\n",
                stamp(&n.evaluated_at)
            ),
        );
    }
    let title = title_of(n.rule_id.as_deref());
    let resolved = n.kind == "resolved";
    let severity = n.severity.as_deref().unwrap_or("warning");
    let label = if resolved {
        "Resolved"
    } else if severity == "critical" {
        "Critical"
    } else {
        "Warning"
    };
    let first = stamp(n.first_fired_at.as_deref().unwrap_or_default());
    let mut lines = vec![
        format!("Alert: {title}"),
        format!(
            "State: {}",
            if resolved {
                "resolved".to_owned()
            } else {
                format!("firing ({severity})")
            }
        ),
        format!("Server: {server}"),
        format!(
            "{}: {first}",
            if resolved { "Fired at" } else { "Firing since" }
        ),
        format!("Evaluated: {}", stamp(&n.evaluated_at)),
    ];
    if let Some(v) = n.value {
        lines.push(match n.threshold {
            Some(t) => format!("Measured: {v} (threshold {t})"),
            None => format!("Measured: {v}"),
        });
    }
    if !n.matches.is_empty() {
        lines.push(format!("Affected: {}", n.matches.join(", ")));
    }
    if !n.evidence.is_empty() {
        lines.push(format!("Evidence: {}", n.evidence));
    }
    (
        format!("[xPanel] {label}: {title} on {server}"),
        lines.join("\n") + "\n",
    )
}

fn event_of(n: &Notice) -> String {
    if n.kind == "login" {
        return "ssh.login".to_owned();
    }
    format!("{ALERT_NOTIFICATION_EVENT}.{}", n.kind)
}

pub fn alert_payload(n: &Notice, server: &str) -> Value {
    if let [user, address, port, method] = n.matches.as_slice()
        && n.kind == "login"
    {
        return json!({
            "id": n.id, "event": event_of(n), "server": server, "alert": null,
            "login": {
                "user": user, "address": address, "port": port.parse::<u16>().ok(),
                "method": method, "at": n.first_fired_at,
            },
        });
    }
    let alert = (n.kind != "test").then(|| {
        json!({
            "rule": n.rule_id, "title": title_of(n.rule_id.as_deref()), "severity": n.severity,
            "firstFiredAt": n.first_fired_at, "evaluatedAt": n.evaluated_at, "value": n.value,
            "threshold": n.threshold, "matches": n.matches, "evidence": n.evidence,
        })
    });
    json!({ "id": n.id, "event": event_of(n), "server": server, "alert": alert })
}

/// The saved channels with the webhook signing key; `None` when nothing is saved.
pub fn read_channels(server_dir: &Path) -> Option<Channels> {
    let raw: Value = read_json_if_exists(&server_dir.join(NOTIFICATIONS_FILE))
        .ok()
        .flatten()?;
    let key: Option<Value> = read_json_if_exists(&server_dir.join(NOTIFICATION_SIGNING_KEY_FILE))
        .ok()
        .flatten();
    Some(Channels {
        locale: panel_locale(server_dir),
        ..channels_of(&raw, key.as_ref())
    })
}

/// A stable delivery error code and the HTTP status when one was received.
pub type SendError = (&'static str, Option<u16>);

/// How notices leave the host; tests replace it.
pub trait AlertTransport {
    fn email(
        &self,
        to: &[String],
        subject: &str,
        text: &str,
    ) -> impl Future<Output = std::result::Result<(), SendError>> + Send;
    fn post(
        &self,
        url: &str,
        body: &str,
        headers: &[(String, String)],
    ) -> impl Future<Output = std::result::Result<u16, SendError>> + Send;
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha256::new();
        h.update(key);
        block[..32].copy_from_slice(&h.finalize());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let (mut inner, mut outer) = (Sha256::new(), Sha256::new());
    inner.update(&block.map(|b| b ^ 0x36));
    inner.update(message);
    outer.update(&block.map(|b| b ^ 0x5c));
    outer.update(&inner.finalize());
    outer.finalize_hex()
}

/// `t=<unix>,v1=<hex hmac of "<unix>.<body>">`, as the webhook receivers verify.
pub fn webhook_signature(secret: &str, timestamp: i64, body: &str) -> Option<String> {
    (secret.len() >= 32).then(|| {
        format!(
            "t={timestamp},v1={}",
            hmac_sha256_hex(secret.as_bytes(), format!("{timestamp}.{body}").as_bytes())
        )
    })
}

async fn send_notice<T: AlertTransport>(
    n: &Notice,
    channel: &str,
    ch: &Channels,
    t: &T,
    server: &str,
    now: OffsetDateTime,
) -> std::result::Result<Option<u16>, SendError> {
    let ok = |status: u16| {
        if (200..300).contains(&status) {
            Ok(Some(status))
        } else {
            Err(("rejected_status", Some(status)))
        }
    };
    let message = || {
        let (subject, text) = alert_message(n, server);
        in_language(ch.locale, &subject, &text)
    };
    match channel {
        "email" => {
            let (subject, text) = message();
            t.email(&ch.recipients, &subject, &text)
                .await
                .map(|()| None)
        }
        "telegram" => {
            let (Some(token), chat) = ch.telegram.clone().ok_or(("no_token", None))? else {
                return Err(("no_token", None));
            };
            let (subject, text) = message();
            let body = json!({ "chat_id": chat, "text": format!("{subject}\n{text}") }).to_string();
            let url = format!("https://api.telegram.org/bot{token}/sendMessage");
            ok(t.post(
                &url,
                &body,
                &[("content-type".into(), "application/json".into())],
            )
            .await?)
        }
        _ => {
            let (url, key) = ch.webhook.clone().ok_or(("no_signing_key", None))?;
            let body = alert_payload(n, server).to_string();
            let signature = key
                .and_then(|k| webhook_signature(&k, now.unix_timestamp(), &body))
                .ok_or(("no_signing_key", None))?;
            let headers = [
                ("content-type".to_owned(), "application/json".to_owned()),
                ("x-xpanel-signature".to_owned(), signature),
                ("x-xpanel-event".to_owned(), event_of(n)),
                ("x-xpanel-delivery".to_owned(), n.id.clone()),
            ];
            ok(t.post(&url, &body, &headers).await?)
        }
    }
}

fn log_entry(
    at: &str,
    n: &Notice,
    channel: Option<&str>,
    result: &str,
    attempt: u32,
    sent: Option<SendError>,
) -> LogEntry {
    LogEntry {
        at: at.to_owned(),
        notice_id: n.id.clone(),
        kind: n.kind.clone(),
        rule_id: n.rule_id.clone(),
        channel: channel.map(str::to_owned),
        result: result.to_owned(),
        attempt,
        error: sent.map(|s| s.0.to_owned()),
        status: sent.and_then(|s| s.1),
    }
}

/// Queues new notices on every configured channel, then attempts each due entry once. A failure is
/// retried on the backoff schedule until MAX_ATTEMPTS, then given up. Inside the quiet window
/// nothing is sent, except a login notice, which is reported at once. A login goes to every
/// configured channel whether or not the alert event is selected. A notice with no configured
/// channel is logged as `no_channel`.
pub async fn dispatch<T: AlertTransport>(
    mut state: DeliveryState,
    notices: Vec<Notice>,
    channels: Option<&Channels>,
    t: &T,
    server: &str,
    now: OffsetDateTime,
    quiet: bool,
) -> DeliveryState {
    let at = iso_millis(now);
    let mut added = Vec::new();
    let mut queue = std::mem::take(&mut state.outbox);
    for n in notices {
        let suppress_email = channels
            .is_some_and(|c| c.critical_only_email && c.configured("email", false))
            && n.kind == "firing"
            && n.severity.as_deref() != Some("critical");
        if suppress_email && let Some(id) = &n.rule_id {
            state.awaiting_critical_email.insert(id.clone());
        }
        let targets: Vec<&str> = channels
            .map(|c| c.active(n.kind == "login"))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !(*c == "email" && suppress_email))
            .collect();
        if targets.is_empty() && !suppress_email {
            added.push(log_entry(&at, &n, None, "no_channel", 0, None));
        }
        for c in targets {
            queue.push(OutboxEntry::new(n.clone(), c, &at));
        }
    }
    while queue.len() > OUTBOX_LIMIT {
        let dropped = queue.remove(0);
        added.push(log_entry(
            &at,
            &dropped.notice,
            Some(&dropped.channel),
            "gave_up",
            dropped.attempts,
            None,
        ));
    }
    let mut budget = SENDS_PER_CYCLE;
    for item in queue {
        let due = OffsetDateTime::parse(
            &item.next_at,
            &time::format_description::well_known::Rfc3339,
        )
        .map_or(true, |t| t <= now);
        let login = item.notice.kind == "login";
        if quiet && !login || !due || budget == 0 {
            state.outbox.push(item);
            continue;
        }
        let Some(ch) = channels.filter(|c| c.configured(&item.channel, login)) else {
            added.push(log_entry(
                &at,
                &item.notice,
                Some(&item.channel),
                "no_channel",
                item.attempts,
                None,
            ));
            continue;
        };
        budget -= 1;
        let attempt = item.attempts + 1;
        match send_notice(&item.notice, &item.channel, ch, t, server, now).await {
            Ok(status) => added.push(LogEntry {
                status,
                ..log_entry(
                    &at,
                    &item.notice,
                    Some(&item.channel),
                    "sent",
                    attempt,
                    None,
                )
            }),
            Err(e) if attempt >= MAX_ATTEMPTS => added.push(log_entry(
                &at,
                &item.notice,
                Some(&item.channel),
                "gave_up",
                attempt,
                Some(e),
            )),
            Err(e) => {
                added.push(log_entry(
                    &at,
                    &item.notice,
                    Some(&item.channel),
                    "failed",
                    attempt,
                    Some(e),
                ));
                let next = now + time::Duration::seconds(BACKOFF_SECS[attempt as usize]);
                state.outbox.push(OutboxEntry {
                    attempts: attempt,
                    next_at: iso_millis(next),
                    ..item
                });
            }
        }
    }
    added.reverse();
    added.append(&mut state.log);
    added.truncate(LOG_LIMIT);
    state.log = added;
    state
}

/// The revision of a saved file (of `null` when it is absent), as the API reports it.
pub fn revision_of(raw: Option<&Value>) -> String {
    xpanel_state::server_settings::revision_of(raw.unwrap_or(&Value::Null))
}

/// One evaluation of the saved rules and its delivery. A scheduled run records its last run; rules
/// that cannot be verified are not evaluated, but queued retries still run.
pub async fn run_cycle<T: AlertTransport>(
    server_dir: &Path,
    report: HealthReport,
    t: &T,
    server: &str,
    now: OffsetDateTime,
    scheduled: bool,
) -> Result<String> {
    let raw_rules: Option<Value> = read_json_if_exists(&server_dir.join(ALERT_RULES_FILE))
        .ok()
        .flatten();
    let saved = raw_rules.as_ref().map(read_saved_rules);
    let delivery_path = server_dir.join(ALERT_DELIVERY_FILE);
    let _guard = DELIVERY_LOCK.lock().await;
    let mut before: DeliveryState = read_json_if_exists(&delivery_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let channels = read_channels(server_dir);
    let (outcome, evaluation) = match saved {
        Some(None) => ("rules_invalid", None),
        settings => {
            let (rules, quiet) = settings
                .flatten()
                .map_or_else(|| (default_rules(), None), |s| (s.rules, s.quiet));
            let previous: Option<Evaluation> =
                read_json_if_exists(&server_dir.join(ALERT_STATE_FILE))
                    .ok()
                    .flatten();
            let e = evaluate_rules(
                &report,
                &rules,
                quiet.as_ref(),
                previous.as_ref(),
                now,
                &revision_of(raw_rules.as_ref()),
            );
            atomic_write_json(&server_dir.join(ALERT_STATE_FILE), &e, 0o640)?;
            ("evaluated", Some(e))
        }
    };
    let notices = evaluation
        .as_ref()
        .map_or_else(Vec::new, |e| plan_notices(e, &mut before));
    let quiet = evaluation.as_ref().is_some_and(|e| e.quiet);
    let mut after = dispatch(before, notices, channels.as_ref(), t, server, now, quiet).await;
    if scheduled {
        after.last_run = Some(LastRun {
            at: iso_millis(now),
            result: outcome.to_owned(),
        });
    }
    atomic_write_json(&delivery_path, &after, 0o640)?;
    Ok(format!("{outcome}; {} queued", after.outbox.len()))
}

/// Serializes every read-modify-write of the delivery record (alert and SSH login cycles, tests).
pub(crate) static DELIVERY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const ACTOR_MAX: usize = 64;

fn actor_ok(s: &str) -> bool {
    (1..=ACTOR_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b))
}

/// `whsec_` and the URL-safe base64 of 32 random bytes, as the webhook receivers expect.
fn signing_key_ok(key: &str) -> bool {
    key.strip_prefix("whsec_").is_some_and(|k| {
        k.len() == 43
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// A short, non-reversible identifier of a key, so a receiver's copy can be matched.
pub fn signing_key_fingerprint(key: &str) -> String {
    sha256_hex(key.as_bytes())[..16].to_owned()
}

/// `{ fingerprint, createdAt, createdBy }` of the saved key, or `null`; never the key itself.
pub fn signing_key_view(server_dir: &Path) -> Value {
    let raw: Option<Value> = read_json_if_exists(&server_dir.join(NOTIFICATION_SIGNING_KEY_FILE))
        .ok()
        .flatten();
    let record = raw.as_ref().and_then(Value::as_object).filter(|o| {
        o.len() == 3
            && o["key"].as_str().is_some_and(signing_key_ok)
            && o["createdAt"].is_string()
            && o["createdBy"].as_str().is_some_and(actor_ok)
    });
    json!({ "signingKey": record.map(|o| json!({
        "fingerprint": signing_key_fingerprint(o["key"].as_str().unwrap_or_default()),
        "createdAt": o["createdAt"],
        "createdBy": o["createdBy"],
    })) })
}

/// Creates or replaces the webhook signing key in a root-only file. The key is returned once,
/// here; afterwards only its fingerprint is readable.
pub fn create_signing_key(
    server_dir: &Path,
    created_by: &str,
    now: OffsetDateTime,
) -> Result<Value> {
    use std::io::Read;
    if !actor_ok(created_by) {
        return Err(crate::error::xpanel_err(
            xpanel_core::ErrorCode::Validation,
            "createdBy must name the acting administrator",
        ));
    }
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| {
            crate::error::xpanel_err(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "no random source for the signing key",
            )
        })?;
    let key = format!("whsec_{}", crate::crypto_util::base64url_encode(&bytes));
    let record = json!({ "key": key, "createdAt": iso_millis(now), "createdBy": created_by });
    let path = server_dir.join(NOTIFICATION_SIGNING_KEY_FILE);
    crate::state_store::atomic_write_root_only(&path, format!("{record}\n").as_bytes())?;
    let saved: Option<Value> = read_json_if_exists(&path).ok().flatten();
    if saved.as_ref() != Some(&record) {
        let mut err = crate::error::xpanel_err(
            xpanel_core::ErrorCode::ServiceUnavailable,
            "the new signing key could not be verified",
        );
        err.detail.insert("stateChanged".to_owned(), json!(true));
        return Err(err);
    }
    Ok(json!({
        "key": key,
        "fingerprint": signing_key_fingerprint(&key),
        "createdAt": record["createdAt"],
        "createdBy": created_by,
    }))
}

/// Sends one test message on every saved channel, whatever the event selection, and logs each
/// attempt in the delivery record. Each channel reports its own outcome.
pub async fn send_test<T: AlertTransport>(
    server_dir: &Path,
    t: &T,
    server: &str,
    now: OffsetDateTime,
) -> Result<Value> {
    let channels = read_channels(server_dir).filter(|c| !c.active(true).is_empty());
    let Some(channels) = channels else {
        let mut err = crate::error::xpanel_err(
            xpanel_core::ErrorCode::PreconditionFailed,
            "save at least one recipient or an enabled webhook before sending a test",
        );
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    };
    let at = iso_millis(now);
    let notice = Notice {
        id: notice_id(&["test", &at]),
        kind: "test".to_owned(),
        rule_id: None,
        severity: None,
        first_fired_at: None,
        evaluated_at: at.clone(),
        value: None,
        threshold: None,
        matches: vec![],
        evidence: String::new(),
    };
    let _guard = DELIVERY_LOCK.lock().await;
    let mut entries = Vec::new();
    let mut results = Vec::new();
    for channel in channels.active(true) {
        let sent = send_notice(&notice, channel, &channels, t, server, now).await;
        let (result, error) = match sent {
            Ok(status) => (
                LogEntry {
                    status,
                    ..log_entry(&at, &notice, Some(channel), "sent", 1, None)
                },
                None,
            ),
            Err(e) => (
                log_entry(&at, &notice, Some(channel), "failed", 1, Some(e)),
                Some(e.0),
            ),
        };
        results.push(json!({ "channel": channel, "error": error, "status": result.status }));
        entries.push(result);
    }
    let path = server_dir.join(ALERT_DELIVERY_FILE);
    let mut state: DeliveryState = read_json_if_exists(&path)
        .ok()
        .flatten()
        .unwrap_or_default();
    entries.reverse();
    entries.append(&mut state.log);
    entries.truncate(LOG_LIMIT);
    state.log = entries;
    atomic_write_json(&path, &state, 0o640)?;
    Ok(json!({ "at": at, "results": results }))
}

/// Local mail through the MTA and HTTPS through curl pinned to a checked public address.
pub struct HostTransport<'a> {
    pub executor: &'a crate::executor::LinuxHostExecutor,
    pub sender: String,
}

/// A quoted curl config value: backslash and double quote escaped, nothing on a new line.
fn quoted(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The only argv curl runs with: everything else, secrets included, is in the stdin config.
pub const CURL_ARGV: [&str; 4] = ["/usr/bin/curl", "-q", "--config", "-"];

/// One HTTPS request through curl, pinned to a checked public address.
pub struct HttpsRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub body: Option<&'a str>,
}

/// The curl config for `req` pinned to `address`; it carries every secret, so it goes on stdin.
pub fn curl_config(
    req: &HttpsRequest<'_>,
    host: &str,
    port: u16,
    address: std::net::IpAddr,
) -> String {
    curl_config_bounded(req, host, port, address, 10, 65_536)
}

/// [`curl_config`] with its own time limit in seconds and response size limit in bytes.
pub fn curl_config_bounded(
    req: &HttpsRequest<'_>,
    host: &str,
    port: u16,
    address: std::net::IpAddr,
    max_secs: u32,
    max_bytes: u64,
) -> String {
    let pinned = match address {
        std::net::IpAddr::V6(a) => format!("[{a}]"),
        std::net::IpAddr::V4(a) => a.to_string(),
    };
    let mut lines = vec![
        format!("url = {}", quoted(req.url)),
        format!("resolve = {}", quoted(&format!("{host}:{port}:{pinned}"))),
        "proto = \"=https\"".to_owned(),
        format!("request = {}", quoted(req.method)),
        format!("max-time = {max_secs}"),
        "max-redirs = 0".to_owned(),
        format!("max-filesize = {max_bytes}"),
        "silent".to_owned(),
        "user-agent = \"xPanel\"".to_owned(),
        "write-out = \"%{stderr}xpanel-status=%{http_code}\\n\"".to_owned(),
    ];
    lines.extend(
        req.headers
            .iter()
            .map(|(k, v)| format!("header = {}", quoted(&format!("{k}: {v}")))),
    );
    if let Some(body) = req.body {
        lines.push(format!("data-binary = {}", quoted(body)));
    }
    lines.join("\n") + "\n"
}

/// Checks that every address of `host` is public and returns the one to pin.
pub async fn public_address(
    host: &str,
    port: u16,
) -> std::result::Result<std::net::IpAddr, SendError> {
    let found: Vec<std::net::IpAddr> = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| ("unreachable", None))?
            .map(|a| a.ip())
            .collect(),
    };
    let first = *found.first().ok_or(("unreachable", None))?;
    if !found
        .iter()
        .all(|ip| xpanel_core::validation::is_public_ip(&ip.to_string()))
    {
        return Err(("address_not_public", None));
    }
    Ok(first)
}

/// Runs curl with the config on stdin and returns the HTTP status it reports and the body.
pub async fn curl_send(
    executor: &crate::executor::LinuxHostExecutor,
    config: &str,
) -> std::result::Result<(u16, String), SendError> {
    let argv = CURL_ARGV.map(str::to_owned);
    let res = executor
        .run_command_input(&argv, None, Some(config.as_bytes()))
        .await
        .map_err(|_| ("unreachable", None))?;
    let status = res
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("xpanel-status="))
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|s| *s > 0);
    match (status, res.code) {
        (Some(s), _) => Ok((s, res.stdout)),
        (None, 28) => Err(("timed_out", None)),
        (None, 7) => Err(("refused", None)),
        _ => Err(("unreachable", None)),
    }
}

/// GETs `url` with curl pinned to a checked public address, within `max_secs` and `max_bytes`.
pub async fn https_get_bounded(
    executor: &crate::executor::LinuxHostExecutor,
    url: &str,
    max_secs: u32,
    max_bytes: u64,
) -> std::result::Result<(u16, String), SendError> {
    let (host, port) = https_target(url).ok_or(("address_not_public", None))?;
    let address = public_address(&host, port).await?;
    let req = HttpsRequest {
        method: "GET",
        url,
        headers: &[],
        body: None,
    };
    curl_send(
        executor,
        &curl_config_bounded(&req, &host, port, address, max_secs, max_bytes),
    )
    .await
}

/// Sends `req` with curl and returns the HTTP status and the response body.
pub async fn https_request(
    executor: &crate::executor::LinuxHostExecutor,
    req: &HttpsRequest<'_>,
) -> std::result::Result<(u16, String), SendError> {
    let (host, port) = https_target(req.url).ok_or(("address_not_public", None))?;
    let address = public_address(&host, port).await?;
    curl_send(executor, &curl_config(req, &host, port, address)).await
}

impl AlertTransport for HostTransport<'_> {
    async fn email(
        &self,
        to: &[String],
        subject: &str,
        text: &str,
    ) -> std::result::Result<(), SendError> {
        let mut any = false;
        for r in to {
            any |= crate::schedulers::send_alert(self.executor, &self.sender, r, subject, text)
                .await
                .is_ok();
        }
        any.then_some(()).ok_or(("refused", None))
    }

    async fn post(
        &self,
        url: &str,
        body: &str,
        headers: &[(String, String)],
    ) -> std::result::Result<u16, SendError> {
        let req = HttpsRequest {
            method: "POST",
            url,
            headers,
            body: Some(body),
        };
        https_request(self.executor, &req).await.map(|(s, _)| s)
    }
}

/// The server name alerts carry, from the saved hostname; mail comes from `xpanel@<name>`.
pub(crate) fn server_name(st: &crate::routes::AgentAppState) -> String {
    st.store
        .get_server_settings()
        .ok()
        .flatten()
        .map(|s| s.hostname.to_ascii_lowercase())
        .filter(|h| {
            h.contains('.')
                && h.len() <= 253
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

pub(crate) fn host_transport(st: &crate::routes::AgentAppState) -> (HostTransport<'_>, String) {
    let server = server_name(st);
    let sender = if server.contains('.') {
        format!("xpanel@{server}")
    } else {
        "xpanel@localhost.localdomain".to_owned()
    };
    (
        HostTransport {
            executor: &st.executor,
            sender,
        },
        server,
    )
}

fn sender_of(server: &str) -> String {
    if server.contains('.') {
        format!("xpanel@{server}")
    } else {
        "xpanel@localhost.localdomain".to_owned()
    }
}

/// `POST /host/resellers/email`: one plain-text message per recipient from the panel sender,
/// so no recipient sees another's address. A refused hand-off fails only its own recipient.
pub async fn send_reseller_email(
    st: &crate::routes::AgentAppState,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let subject = body["subject"].as_str().unwrap_or_default();
    let text = body["text"].as_str().unwrap_or_default();
    let recipients = body["recipients"].as_array().cloned().unwrap_or_default();
    if subject.trim().is_empty() || text.trim().is_empty() || recipients.is_empty() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "subject, text and recipients are required",
        ));
    }
    let sender = sender_of(&server_name(st));
    let (mut sent, mut failed) = (Vec::new(), Vec::new());
    for r in &recipients {
        let username = r["username"].as_str().unwrap_or_default();
        let to = r["to"].as_str().unwrap_or_default();
        match crate::schedulers::send_alert(&st.executor, &sender, to, subject, text).await {
            Ok(()) => sent.push(username.to_owned()),
            Err(e) => failed.push(serde_json::json!({
                "username": username,
                "error": if e.code == ErrorCode::Validation { "invalid_address" } else { "unreachable" },
            })),
        }
    }
    Ok(serde_json::json!({ "sent": sent, "failed": failed }))
}

/// One cycle on the host: read the health report, evaluate and deliver.
pub async fn tick(st: &crate::routes::AgentAppState, scheduled: bool) -> Result<String> {
    let report = crate::server_health::evaluate(st).await;
    let (transport, server) = host_transport(st);
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    run_cycle(
        &server_dir,
        report,
        &transport,
        &server,
        OffsetDateTime::now_utc(),
        scheduled,
    )
    .await
}

/// Mails one message to the server's administrator address through the local MTA.
pub async fn admin_mail(
    st: &crate::routes::AgentAppState,
    subject: &str,
    text: &str,
) -> Result<Value> {
    let to = st
        .store
        .get_server_settings()?
        .and_then(|s| s.admin_email)
        .filter(|e| !e.is_empty());
    let Some(to) = to else {
        let mut err = crate::error::xpanel_err(
            xpanel_core::ErrorCode::PreconditionFailed,
            "the server has no administrator address",
        );
        err.detail
            .insert("reason".to_owned(), json!("contact_unavailable"));
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    };
    let (transport, _) = host_transport(st);
    crate::schedulers::send_alert(&st.executor, &transport.sender, &to, subject, text).await?;
    Ok(json!({ "sentTo": to }))
}

/// One test message on every saved channel, from the host.
pub async fn test_tick(st: &crate::routes::AgentAppState) -> Result<Value> {
    let (transport, server) = host_transport(st);
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    send_test(&server_dir, &transport, &server, OffsetDateTime::now_utc()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use time::macros::datetime;

    fn health(load: f64) -> HealthReport {
        let mut l = crate::server_health::load_check(
            Some(&format!("1 {} 1", load * 2.0)),
            Some("processor : 0\nprocessor : 1"),
        );
        l.value = Some(load);
        let [disk, inode] = crate::server_health::disk_checks(
            Some("h t b u a c m\n/dev/a ext4 100 90 10 90% /\n/dev/b ext4 100 20 80 20% /srv\n"),
            None,
        );
        crate::server_health::report(datetime!(2026-12-16 10:00 UTC), vec![l, disk, inode])
    }

    #[test]
    fn system_mail_follows_the_default_language_of_the_panel() {
        let dir = crate::test_dir::TestDir::new("mail-language");
        let notice: Notice = serde_json::from_value(json!({
            "id": "t", "kind": "test", "evaluatedAt": "2026-12-16T10:00:00Z", "matches": [], "evidence": "",
        }))
        .unwrap();
        let (subject, text) = alert_message(&notice, "h.example.test");
        let say = || in_panel_language(&dir, &subject, &text);
        assert_eq!(say(), (subject.clone(), text.clone()));
        std::fs::create_dir_all(dir.join("panel")).unwrap();
        std::fs::write(
            dir.join("panel/languages.json"),
            r#"{"defaultLocale":"ar"}"#,
        )
        .unwrap();
        let (subject, text) = say();
        assert_eq!(subject, "[xPanel] إشعار تجريبي من h.example.test");
        assert!(text.contains("2026-12-16 10:00 UTC"), "{text}");
        assert!(
            text.lines()
                .all(|l| !l.starts_with("This") && !l.starts_with("Alert"))
        );
        // What is not one of the panel's own messages stays as it was written.
        assert_eq!(
            in_panel_language(&dir, "Mine", "a\nb\n"),
            ("Mine".into(), "a\nb\n".into())
        );
    }

    #[test]
    fn rules_fire_on_measured_values_and_keep_the_episode_start() {
        let rules = default_rules();
        let at = datetime!(2026-12-16 10:00 UTC);
        let e = evaluate_rules(&health(1.5), &rules, None, None, at, "r");
        let load = &e.results[0];
        assert_eq!(
            (load.state.as_str(), load.severity.as_deref(), load.value),
            ("firing", Some("warning"), Some(1.5))
        );
        let disk = e.results.iter().find(|r| r.id == "disk-space").unwrap();
        assert_eq!(
            (disk.state.as_str(), disk.matches.clone(), disk.value),
            ("firing", vec!["/".to_owned()], Some(90.0))
        );
        let inode = e.results.iter().find(|r| r.id == "disk-inodes").unwrap();
        assert_eq!(inode.state, "unavailable");

        let later = evaluate_rules(
            &health(1.5),
            &rules,
            None,
            Some(&e),
            at + time::Duration::minutes(5),
            "r",
        );
        assert_eq!(
            later.results[0].first_fired_at,
            Some("2026-12-16T10:00:00.000Z".to_owned())
        );
        let clear = evaluate_rules(&health(0.2), &rules, None, Some(&later), at, "r");
        assert_eq!(clear.results[0].state, "ok");

        let mut state = DeliveryState::default();
        let notices = plan_notices(&e, &mut state);
        assert_eq!(
            notices.iter().map(|n| n.kind.as_str()).collect::<Vec<_>>(),
            ["firing", "firing"]
        );
        assert_eq!(
            plan_notices(&later, &mut state).len(),
            0,
            "one notice per episode"
        );
        let resolved = plan_notices(&clear, &mut state);
        assert_eq!(
            (resolved[0].kind.as_str(), resolved[0].rule_id.as_deref()),
            ("resolved", Some("load"))
        );
        assert!(!state.told.contains_key("load"));
        let quiet = Evaluation { quiet: true, ..e };
        assert!(plan_notices(&quiet, &mut DeliveryState::default()).is_empty());
    }

    struct Fake {
        sent: Mutex<Vec<String>>,
        webhook_status: u16,
    }

    impl AlertTransport for Fake {
        async fn email(
            &self,
            to: &[String],
            subject: &str,
            _: &str,
        ) -> std::result::Result<(), SendError> {
            self.sent
                .lock()
                .unwrap()
                .push(format!("mail {} {subject}", to.join(",")));
            Ok(())
        }
        async fn post(
            &self,
            url: &str,
            _: &str,
            headers: &[(String, String)],
        ) -> std::result::Result<u16, SendError> {
            self.sent
                .lock()
                .unwrap()
                .push(format!("post {url} {}", headers.len()));
            Ok(self.webhook_status)
        }
    }

    #[tokio::test]
    async fn critical_email_survives_quiet_hours_and_restarts_once_per_episode() {
        let dir = crate::test_dir::TestDir::new("xpanel-alerts");
        let at = datetime!(2026-12-16 10:00 UTC);
        let fake = Fake {
            sent: Mutex::new(vec![]),
            webhook_status: 200,
        };
        atomic_write_json(
            &dir.join(NOTIFICATIONS_FILE),
            &json!({ "events": ["monitoring.alert"], "recipients": ["ops@example.test"],
                     "emailMinimumSeverity": "critical" }),
            0o600,
        )
        .unwrap();
        atomic_write_json(
            &dir.join(ALERT_RULES_FILE),
            &json!({ "rules": default_rules(), "quiet": {"start": "10:05", "end": "10:10"},
                     "updatedBy": "root", "updatedAt": iso_millis(at) }),
            0o640,
        )
        .unwrap();
        // Each cycle reloads both files. A second escalation in this episode is silent.
        for (minute, load, sent) in [
            (0, 1.5, 0),
            (5, 2.5, 0),
            (10, 2.5, 1),
            (15, 2.5, 1),
            (20, 1.5, 1),
            (25, 2.5, 1),
            (30, 0.2, 2),
            (35, 0.2, 2),
            (40, 1.5, 2),
            (45, 2.5, 3),
        ] {
            let mut report = health(load);
            report.checks.retain(|check| check.id == "load");
            run_cycle(
                &dir,
                report,
                &fake,
                "host.example.test",
                at + time::Duration::minutes(minute),
                true,
            )
            .await
            .unwrap();
            assert_eq!(fake.sent.lock().unwrap().len(), sent, "minute {minute}");
            let saved = read_json_if_exists::<DeliveryState>(&dir.join(ALERT_DELIVERY_FILE))
                .unwrap()
                .unwrap();
            assert!(saved.outbox.is_empty());
            assert_eq!(
                saved.awaiting_critical_email.contains("load"),
                matches!(minute, 0 | 5 | 40)
            );
            assert!(saved.log.iter().all(|l| l.result == "sent"));
            if minute == 10 {
                assert_eq!(
                    saved.log[0].notice_id,
                    notice_id(&["firing", "load", &iso_millis(at)])
                );
            }
        }
        let sent = fake.sent.lock().unwrap();
        assert!(sent[0].contains("Critical: Load"));
        assert!(sent[1].contains("Resolved: Load"));
        assert!(sent[2].contains("Critical: Load"));
    }

    #[tokio::test]
    async fn escalation_only_queues_email_when_the_warning_was_suppressed() {
        let at = datetime!(2026-12-16 10:00 UTC);
        let rules = default_rules();
        let warning = evaluate_rules(&health(1.5), &rules[..1], None, None, at, "r");
        let now = at + time::Duration::minutes(5);
        let critical = evaluate_rules(&health(2.5), &rules[..1], None, Some(&warning), now, "r");
        for minimum in ["critical", "warning"] {
            let fake = Fake {
                sent: Mutex::new(vec![]),
                webhook_status: 200,
            };
            let channels = channels_of(
                &json!({ "events": ["monitoring.alert"], "recipients": ["ops@example.test"],
                         "emailMinimumSeverity": minimum, "webhook": { "url": "https://hooks.example.test/x" } }),
                Some(&json!({ "key": "x".repeat(32) })),
            );
            let mut state = DeliveryState::default();
            let notices = plan_notices(&warning, &mut state);
            state = dispatch(state, notices, Some(&channels), &fake, "host", at, false).await;
            let notices = plan_notices(&critical, &mut state);
            assert!(notices.is_empty());
            let state = dispatch(state, notices, Some(&channels), &fake, "host", now, false).await;
            assert!(state.outbox.is_empty());
            let sent = fake.sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(sent.iter().filter(|s| s.starts_with("post ")).count(), 1);
            let severity = if minimum == "critical" {
                "Critical"
            } else {
                "Warning"
            };
            assert!(
                sent.iter()
                    .any(|s| s.starts_with("mail ") && s.contains(severity))
            );
        }
    }

    #[tokio::test]
    async fn delivery_sends_logs_and_retries_on_the_backoff_schedule() {
        let e = evaluate_rules(
            &health(1.5),
            &default_rules(),
            None,
            None,
            datetime!(2026-12-16 10:00 UTC),
            "r",
        );
        let notices = plan_notices(&e, &mut DeliveryState::default());
        let channels = channels_of(
            &json!({ "events": ["monitoring.alert"], "recipients": ["ops@example.com"],
                     "webhook": { "url": "https://hooks.example.com/x", "enabled": true } }),
            Some(&json!({ "key": "k".repeat(32) })),
        );
        let fake = Fake {
            sent: Mutex::new(vec![]),
            webhook_status: 503,
        };
        let now = datetime!(2026-12-16 10:00 UTC);
        let state = dispatch(
            DeliveryState::default(),
            notices.clone(),
            Some(&channels),
            &fake,
            "host.example.com",
            now,
            false,
        )
        .await;
        let sent = fake.sent.lock().unwrap().clone();
        assert!(
            sent.contains(
                &"mail ops@example.com [xPanel] Warning: Load per processor on host.example.com"
                    .to_owned()
            )
        );
        assert!(sent.contains(&"post https://hooks.example.com/x 4".to_owned()));
        assert_eq!(
            state.outbox.len(),
            2,
            "both webhook notices wait for a retry"
        );
        assert_eq!(
            (state.outbox[0].attempts, state.outbox[0].next_at.as_str()),
            (1, "2026-12-16T10:00:30.000Z")
        );
        let failed = state.log.iter().find(|l| l.result == "failed").unwrap();
        assert_eq!(
            (failed.error.as_deref(), failed.status),
            (Some("rejected_status"), Some(503))
        );
        assert_eq!(state.log.iter().filter(|l| l.result == "sent").count(), 2);

        let none = dispatch(
            DeliveryState::default(),
            notices,
            None,
            &fake,
            "h",
            now,
            false,
        )
        .await;
        assert!(none.log.iter().all(|l| l.result == "no_channel") && none.outbox.is_empty());
    }

    #[tokio::test]
    async fn signing_key_is_root_only_shown_once_and_tests_reach_every_channel() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::TestDir::new("xpanel-alerts");
        let now = datetime!(2026-12-16 10:00 UTC);
        assert_eq!(signing_key_view(&dir), json!({ "signingKey": null }));
        assert!(create_signing_key(&dir, "bad actor", now).is_err());
        let created = create_signing_key(&dir, "root", now).unwrap();
        let key = created["key"].as_str().unwrap().to_owned();
        assert!(signing_key_ok(&key));
        let path = dir.join(NOTIFICATION_SIGNING_KEY_FILE);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let view = signing_key_view(&dir);
        assert_eq!(
            view["signingKey"]["fingerprint"],
            signing_key_fingerprint(&key)
        );
        assert!(!view.to_string().contains(&key));
        assert_ne!(
            create_signing_key(&dir, "root", now).unwrap()["key"],
            key.as_str()
        );

        let fake = Fake {
            sent: Mutex::new(vec![]),
            webhook_status: 503,
        };
        assert!(
            send_test(&dir, &fake, "host.example.com", now)
                .await
                .is_err()
        );
        atomic_write_json(
            &dir.join(NOTIFICATIONS_FILE),
            &json!({ "events": [], "recipients": ["ops@example.com"],
                     "webhook": { "url": "https://hooks.example.com/x", "enabled": true } }),
            0o600,
        )
        .unwrap();
        let sent = send_test(&dir, &fake, "host.example.com", now)
            .await
            .unwrap();
        assert_eq!(
            sent["results"],
            json!([
                { "channel": "email", "error": null, "status": null },
                { "channel": "webhook", "error": "rejected_status", "status": 503 },
            ])
        );
        assert_eq!(
            fake.sent.lock().unwrap().clone(),
            [
                "mail ops@example.com [xPanel] Test notification from host.example.com",
                "post https://hooks.example.com/x 4",
            ]
        );
        let log: DeliveryState = read_json_if_exists(&dir.join(ALERT_DELIVERY_FILE))
            .unwrap()
            .unwrap();
        assert_eq!(
            log.log
                .iter()
                .map(|l| (l.kind.as_str(), l.result.as_str()))
                .collect::<Vec<_>>(),
            [("test", "failed"), ("test", "sent")]
        );
    }

    #[test]
    fn https_posts_carry_secrets_only_in_the_stdin_config() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert!(webhook_signature("short", 1, "{}").is_none());
        assert_eq!(
            xpanel_state::integrations::https_host("https://api.telegram.org/bot1:x/sendMessage"),
            Some(("api.telegram.org".to_owned(), 443))
        );
        assert_eq!(
            xpanel_state::integrations::https_host("https://[2001:db8::1]:8443/x"),
            Some(("2001:db8::1".to_owned(), 8443))
        );
        for bad in [
            "http://a.example/x",
            "https://u:p@a.example/",
            "https://a.example/#x",
            "https://a.example/\nx",
        ] {
            assert!(
                xpanel_state::integrations::https_host(bad).is_none(),
                "{bad}"
            );
        }
        let config = curl_config(
            &HttpsRequest {
                method: "POST",
                url: "https://api.telegram.org/bot123:SECRET/sendMessage",
                headers: &[("content-type".to_owned(), "application/json".to_owned())],
                body: Some(r#"{"text":"a \"b\" \\ c"}"#),
            },
            "api.telegram.org",
            443,
            "149.154.167.220".parse().unwrap(),
        );
        assert!(config.contains("url = \"https://api.telegram.org/bot123:SECRET/sendMessage\"\n"));
        assert!(config.contains("resolve = \"api.telegram.org:443:149.154.167.220\"\n"));
        assert!(config.contains(r#"data-binary = "{\"text\":\"a \\\"b\\\" \\\\ c\"}""#));
        assert!(config.contains("max-redirs = 0") && config.contains("proto = \"=https\""));
        assert!(config.contains("request = \"POST\""));
        let read = curl_config(
            &HttpsRequest {
                method: "GET",
                url: "https://api.example/x",
                headers: &[],
                body: None,
            },
            "api.example",
            443,
            "192.0.2.1".parse().unwrap(),
        );
        assert!(read.contains("request = \"GET\"") && !read.contains("data-binary"));
    }
}
