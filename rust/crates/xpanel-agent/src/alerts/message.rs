//! The words and requests of a notice: plain text for mail, Telegram, Slack and Discord, one short
//! line for SMS, a JSON body for webhooks, and the HTTPS request each channel type sends. Text is written in
//! English line by line and put into the panel's language through the backend catalog.

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{Locale, translator};
use xpanel_state::monitoring_alerts::{ChannelKind, Severity, SmsProvider};

use super::model::{Alert, AlertState, Notice, NoticeKind};
use crate::alerts::{SendError, webhook_signature};

/// Alerts a digest lists before it points to the inbox.
pub const DIGEST_LISTED: usize = 20;
const TELEGRAM_CHARS: usize = 4000;
const SLACK_CHARS: usize = 4000;
const DISCORD_CHARS: usize = 2000;
const SMS_CHARS: usize = 300;

pub fn rule_title(id: &str) -> &'static str {
    match id {
        "load" => "Load per processor",
        "memory" => "Available memory",
        "swap" => "Swap use",
        "disk-space" => "Disk space per filesystem",
        "disk-inodes" => "Inodes per filesystem",
        "services" => "Services not working",
        "drift" => "Configuration drift",
        "certificates" => "Certificates expiring",
        "reboot" => "Reboot required",
        "bandwidth" => "Monthly bandwidth per account",
        "ssh-login" => "SSH sign-in",
        "panel-login-failures" => "Failed panel sign-ins",
        "panel-lockout" => "Panel sign-in locked",
        "two-factor-disabled" => "Two-factor sign-in turned off",
        "ssh-ban" => "SSH address banned",
        "malware-found" => "Malware found",
        "backup-failed" => "Backup failed or missing",
        "config-apply-failed" => "Configuration change failed",
        "upgrade-failed" => "Panel upgrade failed",
        "job-failed" => "Background job failed",
        "mail-queue" => "Mail queue growing",
        "security-update" => "Panel security update available",
        "update-available" => "Panel update available",
        "repair-needed" => "Repair needed",
        "address-listed" => "Mail address on a block list",
        "account-disk" => "Account disk space",
        "account-bandwidth" => "Account bandwidth limit reached",
        "account-certificate" => "Account certificates expiring",
        "account-domain" => "Domain registrations ending",
        "account-app" => "Application or container stopped",
        _ => "Alert",
    }
}

fn severity_label(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "Critical",
        Severity::Warning => "Warning",
        Severity::Info => "Info",
    }
}

fn state_label(s: AlertState) -> &'static str {
    match s {
        AlertState::Firing => "Firing",
        AlertState::Acknowledged => "Acknowledged",
        AlertState::Resolved => "Resolved",
    }
}

fn stamp(at: &str) -> String {
    format!("{} UTC", at.get(..16).unwrap_or(at).replace('T', " "))
}

/// A message xPanel wrote itself, line by line; a line without a translation stays as it is.
pub fn in_language(locale: Locale, subject: &str, text: &str) -> (String, String) {
    let t = translator(locale);
    let line = |l: &str| t.translation(l).unwrap_or_else(|| l.to_owned());
    let lines: Vec<String> = text.split('\n').map(line).collect();
    (line(subject), lines.join("\n"))
}

fn alert_lines(a: &Alert, server: &str) -> Vec<String> {
    let mut lines = vec![
        format!("Alert: {}", rule_title(&a.rule)),
        format!("Severity: {}", severity_label(a.severity)),
        format!("State: {}", state_label(a.state)),
        format!("Server: {server}"),
    ];
    if let Some(acc) = &a.account {
        lines.push(format!("Account: {}", acc.username));
    }
    if !a.subject.is_empty() {
        lines.push(format!("Subject: {}", a.subject));
    }
    lines.push(format!("First seen: {}", stamp(&a.opened_at)));
    lines.push(format!("Last seen: {}", stamp(&a.last_seen_at)));
    if a.count > 1 {
        lines.push(format!("Occurrences: {}", a.count));
    }
    if let Some(v) = a.value {
        lines.push(match a.threshold {
            Some(t) => format!("Measured: {v} (threshold {t})"),
            None => format!("Measured: {v}"),
        });
    }
    if !a.matches.is_empty() {
        lines.push(format!("Affected: {}", a.matches.join(", ")));
    }
    if !a.evidence.is_empty() {
        lines.push(format!("Evidence: {}", a.evidence));
    }
    lines.push(format!("Alert id: {}", a.id));
    lines
}

/// The subject and plain text of a notice, in English.
pub fn text(n: &Notice, server: &str) -> (String, String) {
    let first = n.alerts.first();
    let title = first.map_or("Alert", |a| rule_title(&a.rule));
    let label = match n.kind {
        NoticeKind::Resolved => "Resolved",
        NoticeKind::Escalated => "Not acknowledged",
        NoticeKind::Reopened => "Firing again",
        NoticeKind::Worsened => "Worse",
        _ => severity_label(n.severity()),
    };
    match n.kind {
        NoticeKind::Test => (
            format!("[xPanel] Test message from {server}"),
            format!(
                "This is a test message from xPanel on {server}, sent {}.\nAlerts sent to this channel arrive like this.\n",
                stamp(&n.at)
            ),
        ),
        NoticeKind::Digest => {
            let mut lines = vec![format!(
                "{} notices were held by quiet hours or the hourly limit.",
                n.alerts.len()
            )];
            for a in n.alerts.iter().take(DIGEST_LISTED) {
                lines.push(String::new());
                lines.extend(alert_lines(a, server));
            }
            if n.alerts.len() > DIGEST_LISTED {
                lines.push(String::new());
                lines.push(format!(
                    "{} more are in the alert inbox.",
                    n.alerts.len() - DIGEST_LISTED
                ));
            }
            (
                format!("[xPanel] Summary: {} alerts on {server}", n.alerts.len()),
                lines.join("\n") + "\n",
            )
        }
        _ => (
            format!("[xPanel] {label}: {title} on {server}"),
            first.map_or_else(String::new, |a| alert_lines(a, server).join("\n") + "\n"),
        ),
    }
}

/// The subject and text of a notice as one chat message in `locale`, at most `max` characters.
fn chat_text(n: &Notice, server: &str, locale: Locale, max: usize) -> String {
    let (subject, body) = text(n, server);
    let (subject, text) = in_language(locale, &subject, &body);
    format!("{subject}\n\n{text}").chars().take(max).collect()
}

/// One line for SMS: the translated subject and the alert's subject.
pub fn short(n: &Notice, server: &str, locale: Locale) -> String {
    let (subject, _) = text(n, server);
    let (subject, _) = in_language(locale, &subject, "");
    let about = n
        .alerts
        .first()
        .filter(|_| n.kind != NoticeKind::Digest)
        .map(|a| match (&a.account, a.subject.as_str()) {
            (Some(acc), "") => acc.username.clone(),
            (Some(acc), s) => format!("{} {s}", acc.username),
            (None, s) => s.to_owned(),
        })
        .filter(|s| !s.is_empty());
    let line = match about {
        Some(about) => format!("{subject} | {about}"),
        None => subject,
    };
    line.chars().take(SMS_CHARS).collect()
}

/// The webhook body: the notice, the server and each alert with every field it carries.
pub fn payload(n: &Notice, server: &str) -> Value {
    let alerts: Vec<Value> = n
        .alerts
        .iter()
        .map(|a| {
            json!({
                "id": a.id, "rule": a.rule, "title": rule_title(&a.rule), "category": a.category,
                "severity": a.severity, "state": a.state,
                "account": a.account.as_ref().map(|x| json!({ "id": x.id, "username": x.username })),
                "subject": a.subject, "value": a.value, "threshold": a.threshold,
                "matches": a.matches, "evidence": a.evidence, "count": a.count,
                "openedAt": a.opened_at, "lastSeenAt": a.last_seen_at,
                "acknowledgedAt": a.acknowledged_at, "resolvedAt": a.resolved_at,
            })
        })
        .collect();
    json!({
        "id": n.id, "event": format!("alert.{}", n.kind.as_str()), "server": server, "at": n.at,
        "alerts": alerts,
    })
}

/// What one delivery sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Email {
        to: String,
        subject: String,
        text: String,
    },
    Post {
        url: String,
        body: String,
        headers: Vec<(String, String)>,
    },
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn json_headers() -> Vec<(String, String)> {
    vec![("content-type".into(), "application/json".into())]
}

/// The request of one delivery. `to` is the address or number of an email or SMS delivery;
/// a channel whose secret is missing is not configured.
pub fn request(
    kind: &ChannelKind,
    secret: Option<&str>,
    to: Option<&str>,
    n: &Notice,
    server: &str,
    locale: Locale,
    now: OffsetDateTime,
) -> Result<Request, SendError> {
    let missing = ("secret_missing", None);
    let recipient = || to.map(str::to_owned).ok_or(("no_recipient", None));
    match kind {
        ChannelKind::Email { .. } => {
            let (subject, body) = text(n, server);
            let (subject, text) = in_language(locale, &subject, &body);
            Ok(Request::Email {
                to: recipient()?,
                subject,
                text,
            })
        }
        ChannelKind::Telegram { chat_id } => {
            let token = secret.ok_or(missing)?;
            let message = chat_text(n, server, locale, TELEGRAM_CHARS);
            Ok(Request::Post {
                url: format!("https://api.telegram.org/bot{token}/sendMessage"),
                body:
                    json!({ "chat_id": chat_id, "text": message, "disable_web_page_preview": true })
                        .to_string(),
                headers: json_headers(),
            })
        }
        ChannelKind::Sms { provider, .. } => {
            let token = secret.ok_or(missing)?;
            let number = recipient()?;
            let line = short(n, server, locale);
            match provider {
                SmsProvider::Twilio { account_sid, from } => {
                    let sender = if from.starts_with("MG") {
                        "MessagingServiceSid"
                    } else {
                        "From"
                    };
                    let auth = crate::crypto_util::base64_encode(
                        format!("{account_sid}:{token}").as_bytes(),
                    );
                    Ok(Request::Post {
                        url: format!(
                            "https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json"
                        ),
                        body: form_encode(&[("To", &number), (sender, from), ("Body", &line)]),
                        headers: vec![
                            (
                                "content-type".into(),
                                "application/x-www-form-urlencoded".into(),
                            ),
                            ("authorization".into(), format!("Basic {auth}")),
                        ],
                    })
                }
                SmsProvider::Http { url } => Ok(Request::Post {
                    url: url.clone(),
                    body: json!({ "to": number, "text": line }).to_string(),
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("authorization".into(), format!("Bearer {token}")),
                    ],
                }),
            }
        }
        // Slack reads `&`, `<` and `>` as markup, so they are escaped as its docs require.
        ChannelKind::Slack {} => Ok(Request::Post {
            url: secret.ok_or(missing)?.to_owned(),
            body: json!({
                "text": chat_text(n, server, locale, SLACK_CHARS)
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;"),
            })
            .to_string(),
            headers: json_headers(),
        }),
        // No mention in an alert pings anyone.
        ChannelKind::Discord {} => Ok(Request::Post {
            url: secret.ok_or(missing)?.to_owned(),
            body: json!({
                "content": chat_text(n, server, locale, DISCORD_CHARS),
                "allowed_mentions": { "parse": [] },
            })
            .to_string(),
            headers: json_headers(),
        }),
        ChannelKind::Webhook { url } => {
            let key = secret.ok_or(missing)?;
            let body = payload(n, server).to_string();
            let signature = webhook_signature(key, now.unix_timestamp(), &body).ok_or(missing)?;
            Ok(Request::Post {
                url: url.clone(),
                body,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("x-xpanel-signature".into(), signature),
                    (
                        "x-xpanel-event".into(),
                        format!("alert.{}", n.kind.as_str()),
                    ),
                    ("x-xpanel-delivery".into(), n.id.clone()),
                ],
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::alerts::model::AlertAccount;
    use time::macros::datetime;
    use xpanel_state::monitoring_alerts::Category;

    pub(crate) fn alert() -> Alert {
        Alert {
            id: "aln_1".into(),
            fingerprint: "account-disk|account:acc-1|".into(),
            rule: "account-disk".into(),
            category: Category::Monitoring,
            severity: Severity::Warning,
            state: AlertState::Firing,
            account: Some(AlertAccount {
                id: "acc-1".into(),
                username: "alice".into(),
                reseller_id: None,
            }),
            subject: String::new(),
            value: Some(95.0),
            threshold: Some(90.0),
            matches: vec![],
            evidence: "950 MiB used of 1000 MiB".into(),
            count: 1,
            opened_at: "2026-12-21T10:00:00.000Z".into(),
            last_seen_at: "2026-12-21T10:05:00.000Z".into(),
            clear_count: 0,
            acknowledged_at: None,
            acknowledged_by: None,
            resolved_at: None,
            resolved_by: None,
            reopened: 0,
            reopen_noticed_at: None,
            untold: false,
            escalated: vec![],
        }
    }

    fn notice(kind: NoticeKind) -> Notice {
        Notice {
            id: "ntc_1".into(),
            kind,
            at: "2026-12-21T10:05:00.000Z".into(),
            alerts: vec![alert()],
        }
    }

    const NOW: OffsetDateTime = datetime!(2026-12-21 10:05 UTC);

    fn post(r: Request) -> (String, String, Vec<(String, String)>) {
        match r {
            Request::Post { url, body, headers } => (url, body, headers),
            Request::Email { .. } => panic!("not a post"),
        }
    }

    #[test]
    fn text_names_the_alert_its_account_and_measure() {
        let (subject, body) = text(&notice(NoticeKind::Fired), "host.example.test");
        assert_eq!(
            subject,
            "[xPanel] Warning: Account disk space on host.example.test"
        );
        assert!(body.contains("Account: alice\n"));
        assert!(body.contains("Measured: 95 (threshold 90)\n"));
        let (subject, _) = text(&notice(NoticeKind::Resolved), "h.test");
        assert_eq!(subject, "[xPanel] Resolved: Account disk space on h.test");
        let (ar, _) = in_language(Locale::Ar, &subject, "");
        assert_ne!(ar, subject, "the subject has Arabic");
        assert_eq!(
            short(&notice(NoticeKind::Fired), "h.test", Locale::En),
            "[xPanel] Warning: Account disk space on h.test | alice"
        );
    }

    #[test]
    fn each_channel_type_builds_its_provider_request() {
        let n = notice(NoticeKind::Fired);
        let telegram = ChannelKind::Telegram {
            chat_id: "-1001".into(),
        };
        assert_eq!(
            request(&telegram, None, None, &n, "h", Locale::En, NOW),
            Err(("secret_missing", None))
        );
        let (url, body, _) =
            post(request(&telegram, Some("123:abc"), None, &n, "h", Locale::En, NOW).unwrap());
        assert_eq!(url, "https://api.telegram.org/bot123:abc/sendMessage");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["chat_id"], "-1001");

        let twilio = ChannelKind::Sms {
            provider: SmsProvider::Twilio {
                account_sid: format!("AC{}", "a".repeat(32)),
                from: "+15005550006".into(),
            },
            to: vec!["+15005550001".into()],
        };
        let (url, body, headers) = post(
            request(
                &twilio,
                Some("tok"),
                Some("+15005550001"),
                &n,
                "h",
                Locale::En,
                NOW,
            )
            .unwrap(),
        );
        assert!(url.ends_with(&format!("/Accounts/AC{}/Messages.json", "a".repeat(32))));
        assert!(body.starts_with("To=%2B15005550001&From=%2B15005550006&Body=%5BxPanel%5D"));
        let auth =
            crate::crypto_util::base64_encode(format!("AC{}:tok", "a".repeat(32)).as_bytes());
        assert!(headers.contains(&("authorization".into(), format!("Basic {auth}"))));

        let gateway = ChannelKind::Sms {
            provider: SmsProvider::Http {
                url: "https://sms.example.com/send".into(),
            },
            to: vec![],
        };
        let (_, body, headers) = post(
            request(
                &gateway,
                Some("tok"),
                Some("+15005550001"),
                &n,
                "h",
                Locale::En,
                NOW,
            )
            .unwrap(),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["to"],
            "+15005550001"
        );
        assert!(headers.contains(&("authorization".into(), "Bearer tok".into())));

        let hook = ChannelKind::Webhook {
            url: "https://hooks.example.com/x".into(),
        };
        let key = format!("whsec_{}", "k".repeat(43));
        let (_, body, headers) =
            post(request(&hook, Some(&key), None, &n, "h", Locale::En, NOW).unwrap());
        let signature = webhook_signature(&key, NOW.unix_timestamp(), &body).unwrap();
        assert!(headers.contains(&("x-xpanel-signature".into(), signature)));
        assert!(headers.contains(&("x-xpanel-event".into(), "alert.fired".into())));
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["alerts"][0]["account"]["username"], "alice");

        let slack_url = "https://hooks.slack.com/services/T0/B0/x";
        assert_eq!(
            request(&ChannelKind::Slack {}, None, None, &n, "h", Locale::En, NOW),
            Err(("secret_missing", None))
        );
        let (url, body, _) = post(
            request(
                &ChannelKind::Slack {},
                Some(slack_url),
                None,
                &n,
                "<h&>",
                Locale::En,
                NOW,
            )
            .unwrap(),
        );
        assert_eq!(url, slack_url);
        let text = serde_json::from_str::<Value>(&body).unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            text.contains("on &lt;h&amp;&gt;") && !text.contains("<h"),
            "{text}"
        );
        let discord_url = "https://discord.com/api/webhooks/1/abc";
        let (url, body, _) = post(
            request(
                &ChannelKind::Discord {},
                Some(discord_url),
                None,
                &n,
                "h",
                Locale::En,
                NOW,
            )
            .unwrap(),
        );
        assert_eq!(url, discord_url);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(
            body["content"]
                .as_str()
                .unwrap()
                .starts_with("[xPanel] Warning")
        );
        assert!(body["content"].as_str().unwrap().chars().count() <= DISCORD_CHARS);
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));

        let email = ChannelKind::Email {
            addresses: vec!["ops@example.com".into()],
        };
        assert!(matches!(
            request(
                &email,
                None,
                Some("ops@example.com"),
                &n,
                "h",
                Locale::En,
                NOW
            ),
            Ok(Request::Email { .. })
        ));
    }
}
