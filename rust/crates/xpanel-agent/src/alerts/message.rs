//! The words and requests of a notice: plain text for mail, Telegram, Slack, Discord, ntfy and
//! browsers, one short line for SMS, a JSON body for webhooks, and the HTTPS request each channel type sends. Text is written in
//! English line by line and put into the panel's language through the backend catalog.

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{Locale, translator};
use xpanel_state::monitoring_alerts::{ChannelKind, PushSubscription, Severity, SmsProvider};

use super::model::{Alert, AlertState, Notice, NoticeKind, Owner};
use super::web_push;
use crate::alerts::{Panel, SendError, webhook_signature};

/// Alerts a digest lists before it points to the inbox.
pub const DIGEST_LISTED: usize = 20;
const TELEGRAM_CHARS: usize = 4000;
const SLACK_CHARS: usize = 4000;
const DISCORD_CHARS: usize = 2000;
const SMS_CHARS: usize = 300;
/// ntfy makes a file of a message over 4096 bytes.
const NTFY_BYTES: usize = 3800;
/// A title and a text whose JSON always fits one push, quotes and line breaks escaped.
const TITLE_BYTES: usize = 250;
const PUSH_BYTES: usize = 1500;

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
        "mail-tls-policy" => "Mail policy of a domain does not hold",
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

/// The start of `text` that fits `max` bytes, without a cut character.
fn clip(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

/// The title and the text of a notification. The title names the alert, its severity, its state and
/// the server, so the text of one alert starts after those lines.
fn notification(n: &Notice, server: &str, locale: Locale) -> (String, String) {
    let (subject, body) = text(n, server);
    let body = match n.kind {
        NoticeKind::Test | NoticeKind::Digest => body,
        _ => body.lines().skip(4).collect::<Vec<_>>().join("\n"),
    };
    let (title, mut text) = in_language(locale, &subject, body.trim_end());
    text.retain(|c| c == '\n' || !c.is_control());
    (clip(&title, TITLE_BYTES).to_owned(), text)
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
    /// An encrypted message for one browser.
    Push {
        url: String,
        body: Vec<u8>,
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

/// The request of one delivery. `to` is the address or number of an email or SMS delivery, and
/// `secret` the channel's own or, for a browser, how it is reached. A channel whose secret is
/// missing is not configured.
pub fn request(
    kind: &ChannelKind,
    secret: Option<&str>,
    to: Option<&str>,
    n: &Notice,
    owner: &Owner,
    panel: &Panel,
    now: OffsetDateTime,
) -> Result<Request, SendError> {
    let (server, locale) = (panel.server.as_str(), panel.locale);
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
        ChannelKind::Ntfy { server: at, topic } => {
            let (title, text) = notification(n, server, locale);
            let (priority, tag) = match (n.kind, n.severity()) {
                (NoticeKind::Resolved, _) => (3, "white_check_mark"),
                (_, Severity::Critical) => (5, "rotating_light"),
                (_, Severity::Warning) => (4, "warning"),
                (_, Severity::Info) => (3, "information_source"),
            };
            let mut body = json!({
                "topic": topic, "title": title, "message": clip(&text, NTFY_BYTES),
                "priority": priority, "tags": [tag],
            });
            if let (Some(origin), page) = panel.alerts_page(owner) {
                body["click"] = json!(format!("{origin}{page}"));
            }
            let mut headers = json_headers();
            headers.extend(secret.map(|t| ("authorization".into(), format!("Bearer {t}"))));
            Ok(Request::Post {
                url: format!("{at}/"),
                body: body.to_string(),
                headers,
            })
        }
        ChannelKind::Browser { .. } => {
            let browser: PushSubscription = secret
                .and_then(|s| serde_json::from_str(s).ok())
                .ok_or(("no_browser", None))?;
            let (title, text) = notification(n, server, locale);
            // A later notice about the same alert takes the place of the one before.
            let tag = match n.alerts.as_slice() {
                [alert] => &alert.id,
                _ => &n.id,
            };
            let body = json!({
                "title": title, "body": clip(&text, PUSH_BYTES), "tag": tag,
                "url": panel.alerts_page(owner).1,
            });
            let urgent = n.kind == NoticeKind::Test || n.severity() == Severity::Critical;
            let urgency = if urgent { "high" } else { "normal" };
            let sealed = panel.push_key.as_ref().and_then(|key| {
                Some((
                    web_push::encrypt(&browser, body.to_string().as_bytes())?,
                    key.headers(&browser.endpoint, server, urgency, now)?,
                ))
            });
            let (body, headers) = sealed.ok_or(("push_not_signed", None))?;
            Ok(Request::Push {
                url: browser.endpoint,
                body,
                headers,
            })
        }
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

    pub(crate) fn panel(server: &str) -> Panel {
        Panel {
            server: server.into(),
            locale: Locale::En,
            xwhm: Some("https://whm.example.test:2087".into()),
            xpanel: Some("https://panel.example.test:2083".into()),
            push_key: Some(web_push::tests::push_key()),
        }
    }

    fn post(r: Request) -> (String, String, Vec<(String, String)>) {
        match r {
            Request::Post { url, body, headers } => (url, body, headers),
            Request::Email { .. } | Request::Push { .. } => panic!("not a post"),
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
            request(&telegram, None, None, &n, &Owner::Server, &panel("h"), NOW),
            Err(("secret_missing", None))
        );
        let (url, body, _) = post(
            request(
                &telegram,
                Some("123:abc"),
                None,
                &n,
                &Owner::Server,
                &panel("h"),
                NOW,
            )
            .unwrap(),
        );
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
                &Owner::Server,
                &panel("h"),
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
                &Owner::Server,
                &panel("h"),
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
        let (_, body, headers) = post(
            request(
                &hook,
                Some(&key),
                None,
                &n,
                &Owner::Server,
                &panel("h"),
                NOW,
            )
            .unwrap(),
        );
        let signature = webhook_signature(&key, NOW.unix_timestamp(), &body).unwrap();
        assert!(headers.contains(&("x-xpanel-signature".into(), signature)));
        assert!(headers.contains(&("x-xpanel-event".into(), "alert.fired".into())));
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["alerts"][0]["account"]["username"], "alice");

        let slack_url = "https://hooks.slack.com/services/T0/B0/x";
        assert_eq!(
            request(
                &ChannelKind::Slack {},
                None,
                None,
                &n,
                &Owner::Server,
                &panel("h"),
                NOW
            ),
            Err(("secret_missing", None))
        );
        let (url, body, _) = post(
            request(
                &ChannelKind::Slack {},
                Some(slack_url),
                None,
                &n,
                &Owner::Server,
                &panel("<h&>"),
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
                &Owner::Server,
                &panel("h"),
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
                &Owner::Server,
                &panel("h"),
                NOW
            ),
            Ok(Request::Email { .. })
        ));
    }

    #[test]
    fn ntfy_gets_the_documented_json_with_the_severity_and_a_link() {
        let kind = ChannelKind::Ntfy {
            server: "https://ntfy.example.com".into(),
            topic: "ops".into(),
        };
        let ask = |n: &Notice, owner: &Owner, secret: Option<&str>, panel: &Panel| {
            let (url, body, headers) =
                post(request(&kind, secret, None, n, owner, panel, NOW).unwrap());
            assert_eq!(url, "https://ntfy.example.com/");
            (serde_json::from_str::<Value>(&body).unwrap(), headers)
        };
        let fired = notice(NoticeKind::Fired);
        let (body, headers) = ask(&fired, &Owner::Server, None, &panel("h.test"));
        assert_eq!(headers, json_headers(), "an open topic needs no token");
        assert_eq!(body["topic"], "ops");
        assert_eq!(
            body["title"],
            "[xPanel] Warning: Account disk space on h.test"
        );
        let text = body["message"].as_str().unwrap();
        assert!(
            text.starts_with("Account: alice\n") && text.contains("Evidence: "),
            "{text}"
        );
        assert_eq!(
            (&body["priority"], &body["tags"]),
            (&json!(4), &json!(["warning"]))
        );
        assert_eq!(
            body["click"],
            "https://whm.example.test:2087/whm/monitoring/alerts"
        );

        let mut critical = notice(NoticeKind::Fired);
        critical.alerts[0].severity = Severity::Critical;
        critical.alerts[0].evidence = "é".repeat(9000);
        let alice = Owner::Account("alice".into());
        let mut arabic = panel("h.test");
        arabic.locale = Locale::Ar;
        let (body, headers) = ask(&critical, &alice, Some("tk_secret"), &arabic);
        assert!(headers.contains(&("authorization".into(), "Bearer tk_secret".into())));
        assert_eq!(body["priority"], 5);
        assert_eq!(body["click"], "https://panel.example.test:2083/alerts");
        assert!(!body["title"].as_str().unwrap().contains("Critical"));
        assert!(body["message"].as_str().unwrap().len() <= NTFY_BYTES);

        let nameless = Panel {
            xwhm: None,
            ..panel("localhost")
        };
        let resolved = notice(NoticeKind::Resolved);
        let (body, _) = ask(&resolved, &Owner::Server, None, &nameless);
        assert_eq!((&body["priority"], body.get("click")), (&json!(3), None));
    }

    #[test]
    fn a_browser_gets_one_encrypted_push_at_its_own_address() {
        let kind = ChannelKind::Browser { browsers: vec![] };
        let at = "https://push.example.net/w/1";
        let saved = serde_json::to_string(&web_push::tests::subscription(at)).unwrap();
        let mut n = notice(NoticeKind::Fired);
        n.alerts[0].evidence = "\"\\".repeat(4000);
        let ask = |secret: Option<&str>, panel: &Panel| {
            request(&kind, secret, Some("br_1"), &n, &Owner::Server, panel, NOW)
        };
        let Ok(Request::Push { url, body, headers }) = ask(Some(&saved), &panel("h.test")) else {
            panic!("not a push");
        };
        assert_eq!(url, at);
        assert!(body.len() <= 4096 && !body.windows(5).any(|w| w == b"alice"));
        assert!(headers.contains(&("urgency".into(), "normal".into())));
        assert_eq!(ask(None, &panel("h.test")), Err(("no_browser", None)));
        let unsigned = Panel {
            push_key: None,
            ..panel("h.test")
        };
        assert_eq!(ask(Some(&saved), &unsigned), Err(("push_not_signed", None)));
    }
}
