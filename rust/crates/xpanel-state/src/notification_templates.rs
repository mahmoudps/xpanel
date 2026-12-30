//! WHM notification templates (`/api/server/notification-templates`): one English and one Arabic
//! version of each notice the agent mails about an account, and whether it is mailed at all. A save
//! replaces both versions of one event; a reset returns the event to the product text, which comes
//! from the backend translation catalog.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use xpanel_core::i18n::{Locale, translator};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::StateStore;
use crate::server_settings::revision_of;

pub const TEMPLATES_FILE: &str = "notification-templates.json";

/// The report of an AutoSSL run: the AutoSSL policy says who gets it, not a switch here.
pub const CERTIFICATE_REPORT: &str = "ssl.renewal";
pub const OUTBOUND_HOLD: &str = "mail.outbound_hold";
pub const WEEKLY_REPORT: &str = "account.weekly_report";

/// Each account change that is told outside the server: its webhook event, and the notice of its
/// customer.
pub const ACCOUNT_EVENTS: [(&str, &str); 4] = [
    ("account.created", "account.provisioned"),
    ("account.suspended", "account.suspended"),
    ("account.unsuspended", "account.unsuspended"),
    ("account.deleted", "account.deleted"),
];

/// Event, label, the variables its text may use, and the product subject and body.
const EVENTS: [(&str, &str, &[&str], &str, &str); 7] = [
    (
        "account.provisioned",
        "Account created",
        &["account", "domain", "server"],
        "Your hosting account {account} is ready",
        "The hosting account {account} for {domain} is ready on {server}.",
    ),
    (
        "account.suspended",
        "Account suspended",
        &["account", "domain", "server"],
        "Your hosting account {account} is suspended",
        "The hosting account {account} for {domain} on {server} is suspended. Contact your provider for details.",
    ),
    (
        "account.unsuspended",
        "Account unsuspended",
        &["account", "domain", "server"],
        "Your hosting account {account} is active again",
        "The hosting account {account} for {domain} on {server} is active again.",
    ),
    (
        "account.deleted",
        "Account deleted",
        &["account", "domain", "server"],
        "Your hosting account {account} was deleted",
        "The hosting account {account} for {domain} was deleted from {server}. Contact your provider if you did not expect this.",
    ),
    (
        CERTIFICATE_REPORT,
        "Certificate renewal report",
        &["account", "summary", "server"],
        "Certificate report for {server}",
        "Automatic certificate results for {account}:\n\n{summary}",
    ),
    (
        OUTBOUND_HOLD,
        "Outgoing mail held",
        &["target", "count", "limit", "window", "server"],
        "Outgoing mail from {target} is held",
        "{target} delivered {count} messages this {window}, over its limit of {limit}. Further messages stay on hold on {server} until an administrator releases them.",
    ),
    (
        WEEKLY_REPORT,
        "Weekly report to customers",
        &["account", "domain", "report", "server"],
        "Your week at {domain}",
        "The last seven days of the hosting account {account} on {server}:\n\n{report}",
    ),
];

const SAMPLE: [(&str, &str); 9] = [
    ("account", "alice"),
    ("domain", "example.com"),
    ("server", "server.example.com"),
    ("summary", "example.com: renewed"),
    ("report", "- Attacks stopped at your websites: 128"),
    ("target", "sales@example.com"),
    ("count", "250"),
    ("limit", "200"),
    ("window", "hour"),
];

const SUBJECT_MAX_CHARS: usize = 200;

fn invalid(message: impl Into<String>) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Validation, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn event_of(
    name: &str,
) -> Option<&'static (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static str,
)> {
    EVENTS.iter().find(|e| e.0 == name)
}

fn locale_of(tag: &str) -> Option<Locale> {
    match tag {
        "en" => Some(Locale::En),
        "ar" => Some(Locale::Ar),
        _ => None,
    }
}

fn default_text(event: &str, locale: Locale) -> Value {
    let e = event_of(event).expect("known notification event");
    let t = translator(locale);
    json!({ "subject": t.t(e.3), "body": t.t(e.4) })
}

fn control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}' | '\u{2028}' | '\u{2029}')
}

/// Every `{name}` must be one of the event's variables, and no brace may stand alone, so a typo
/// cannot reach a customer.
fn check_text(text: &str, vars: &[&str], field: &str) -> Result<()> {
    let mut rest = text;
    while let Some(open) = rest.find(['{', '}']) {
        let tail = &rest[open..];
        let close = tail[1..].find(['{', '}']).map(|i| i + 1);
        match close {
            Some(end) if tail.starts_with('{') && tail[end..].starts_with('}') => {
                let name = &tail[1..end];
                if !vars.contains(&name) {
                    let shown: String = name.chars().take(40).collect();
                    let mut err = invalid(format!("unknown variable {{{shown}}} in {field}"));
                    err.detail
                        .insert("reason".to_owned(), json!("unknown_variable"));
                    err.detail.insert("variable".to_owned(), json!(shown));
                    return Err(err);
                }
                rest = &tail[end + 1..];
            }
            _ => {
                let mut err = invalid(format!("unbalanced braces in {field}"));
                err.detail
                    .insert("reason".to_owned(), json!("unbalanced_braces"));
                return Err(err);
            }
        }
    }
    Ok(())
}

fn parse_template(event: &str, en: &Value, ar: &Value) -> Result<Value> {
    let vars = event_of(event)
        .ok_or_else(|| invalid("choose a notification event"))?
        .2;
    let version = |tag: &str, v: &Value| -> Result<Value> {
        let o = v
            .as_object()
            .filter(|o| o.len() == 2)
            .and_then(|o| Some((o.get("subject")?.as_str()?, o.get("body")?.as_str()?)));
        let (subject, body) =
            o.ok_or_else(|| invalid(format!("the {tag} version needs a subject and a body")))?;
        if subject.trim().is_empty() || body.trim().is_empty() {
            let mut err = invalid(format!("the {tag} version is missing"));
            err.detail
                .insert("reason".to_owned(), json!("missing_translation"));
            return Err(err);
        }
        if subject.chars().count() > SUBJECT_MAX_CHARS
            || subject.contains(['\r', '\n'])
            || subject.chars().any(control)
        {
            return Err(invalid(format!(
                "the {tag} subject must be one line of at most {SUBJECT_MAX_CHARS} characters"
            )));
        }
        if body.chars().count() > 20_000 || body.chars().any(control) {
            return Err(invalid(format!(
                "the {tag} body must be text of at most 20000 characters"
            )));
        }
        check_text(subject, vars, &format!("{tag}.subject"))?;
        check_text(body, vars, &format!("{tag}.body"))?;
        Ok(json!({ "subject": subject, "body": body }))
    };
    Ok(json!({ "en": version("en", en)?, "ar": version("ar", ar)? }))
}

/// What root saved: the texts that replace the product's, and the events that are mailed.
#[derive(Default)]
struct Saved {
    templates: Map<String, Value>,
    sent: BTreeSet<String>,
}

/// The saved templates when every one verifies; an absent file is the product defaults. What a
/// file holds of an event the product no longer has is left behind.
fn read_saved(raw: Option<&Value>) -> Result<Saved> {
    let Some(raw) = raw else {
        return Ok(Saved::default());
    };
    let bad = || {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            "saved templates require review",
        )
    };
    let mut templates = raw["templates"].as_object().ok_or_else(bad)?.clone();
    templates.retain(|event, _| event_of(event).is_some());
    for (event, t) in &templates {
        if parse_template(event, &t["en"], &t["ar"]).ok().as_ref() != Some(t) {
            return Err(bad());
        }
    }
    let sent = raw["sent"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|event| has_switch(event))
        .map(str::to_owned)
        .collect();
    Ok(Saved { templates, sent })
}

fn has_switch(event: &str) -> bool {
    event != CERTIFICATE_REPORT && event_of(event).is_some()
}

/// Whether root switched the mail of `event` on. A mail cannot be called back, so a file that
/// does not verify sends none.
pub fn is_sent(raw: Option<&Value>, event: &str) -> bool {
    read_saved(raw).is_ok_and(|saved| saved.sent.contains(event))
}

/// The subject and body of one notice, with the product text where root saved none that verifies.
pub fn render(
    raw: Option<&Value>,
    event: &str,
    locale: Locale,
    values: &BTreeMap<&str, &str>,
) -> (String, String) {
    let saved = read_saved(raw).unwrap_or_default();
    let text = saved.templates.get(event).map_or_else(
        || default_text(event, locale),
        |t| t[locale.as_str()].clone(),
    );
    fill(&text, values)
}

pub fn view(store: &StateStore) -> Result<Value> {
    let raw = store
        .server_settings()
        .read_value_if_exists(TEMPLATES_FILE)?;
    let saved = read_saved(raw.as_ref())?;
    let events: Vec<Value> = EVENTS
        .iter()
        .map(|(event, label, vars, _, _)| {
            let custom = saved.templates.get(*event);
            let pick = |tag: &str, locale| {
                custom.map_or_else(|| default_text(event, locale), |t| t[tag].clone())
            };
            json!({
                "event": event,
                "label": label,
                "state": if custom.is_some() { "custom" } else { "default" },
                "sent": has_switch(event).then(|| saved.sent.contains(*event)),
                "variables": vars.iter().map(|v| format!("{{{v}}}")).collect::<Vec<_>>().join(" "),
                "en": pick("en", Locale::En),
                "ar": pick("ar", Locale::Ar),
            })
        })
        .collect();
    Ok(json!({
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
        "events": events,
    }))
}

fn chosen_event(body: &Value) -> Result<&str> {
    body["event"]
        .as_str()
        .filter(|e| event_of(e).is_some())
        .ok_or_else(|| invalid("choose a notification event"))
}

/// `save` (`event`, `en`, `ar`, `expectedRevision`, and `sent` where the event has a switch) or
/// `reset` of the text (`event`, `expectedRevision`).
pub fn change(store: &StateStore, body: &Value, save: bool) -> Result<Value> {
    let event = chosen_event(body)?;
    let mut keys: Vec<&str> = body
        .as_object()
        .map(|o| {
            o.keys()
                .map(String::as_str)
                .filter(|k| save || *k != "locale")
                .collect()
        })
        .unwrap_or_default();
    keys.sort_unstable();
    let want: &[&str] = match (save, has_switch(event)) {
        (true, true) => &["ar", "en", "event", "expectedRevision", "sent"],
        (true, false) => &["ar", "en", "event", "expectedRevision"],
        (false, _) => &["event", "expectedRevision"],
    };
    if keys != want || !(body["sent"].is_null() || body["sent"].is_boolean()) {
        return Err(invalid("unsupported template fields"));
    }
    let expected = body["expectedRevision"]
        .as_str()
        .filter(|r| r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| invalid("the observed templates revision is required"))?;
    let template = save
        .then(|| parse_template(event, &body["en"], &body["ar"]))
        .transpose()?;
    let ext = store.server_settings();
    let raw = ext.read_value_if_exists(TEMPLATES_FILE)?;
    if revision_of(raw.as_ref().unwrap_or(&Value::Null)) != expected {
        let mut err = XpanelError::new(
            ErrorCode::Conflict,
            "notification templates changed since they were read; reload before saving",
        );
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    }
    let Saved {
        mut templates,
        mut sent,
    } = read_saved(raw.as_ref())?;
    let product =
        json!({ "en": default_text(event, Locale::En), "ar": default_text(event, Locale::Ar) });
    // The product's own words, saved with the switch, are not a text of the administrator.
    match template.filter(|t| *t != product) {
        Some(t) => templates.insert(event.to_owned(), t),
        None => templates.remove(event),
    };
    match body["sent"].as_bool() {
        Some(true) => sent.insert(event.to_owned()),
        Some(false) => sent.remove(event),
        None => false,
    };
    let next = json!({ "templates": templates, "sent": sent });
    ext.write_json(TEMPLATES_FILE, &next)?;
    if ext.read_value_if_exists(TEMPLATES_FILE)?.as_ref() != Some(&next) {
        let mut err = XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the saved notification templates could not be verified",
        );
        err.detail.insert("stateChanged".to_owned(), json!(true));
        return Err(err);
    }
    view(store)
}

/// Values fill a template as text; the subject never takes a line break from them.
fn fill(text: &Value, values: &BTreeMap<&str, &str>) -> (String, String) {
    let fill = |source: &str| {
        let mut out = String::with_capacity(source.len());
        let mut rest = source;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let tail = &rest[open + 1..];
            let name_len = tail.find('}').filter(|&n| {
                n > 0
                    && tail.as_bytes()[0].is_ascii_alphabetic()
                    && tail[..n].bytes().all(|b| b.is_ascii_alphanumeric())
            });
            match name_len {
                Some(n) => {
                    out.push_str(values.get(&tail[..n]).copied().unwrap_or_default());
                    rest = &tail[n + 1..];
                }
                None => {
                    out.push('{');
                    rest = tail;
                }
            }
        }
        out.push_str(rest);
        out
    };
    let subject: String = fill(text["subject"].as_str().unwrap_or_default())
        .split(['\r', '\n'])
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(SUBJECT_MAX_CHARS)
        .collect();
    (subject, fill(text["body"].as_str().unwrap_or_default()))
}

/// `preview` and the text of `test`: the saved or product template filled with sample values.
pub fn preview(store: &StateStore, body: &Value) -> Result<Value> {
    let event = chosen_event(body)?;
    let tag = body.get("locale").map_or(Some("en"), Value::as_str);
    let locale = tag
        .and_then(locale_of)
        .ok_or_else(|| invalid("choose English or Arabic"))?;
    let raw = store
        .server_settings()
        .read_value_if_exists(TEMPLATES_FILE)?;
    read_saved(raw.as_ref())?;
    let (subject, text) = render(raw.as_ref(), event, locale, &SAMPLE.into_iter().collect());
    Ok(json!({ "event": event, "locale": locale.as_str(), "subject": subject, "body": text }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_check_variables_and_fill_as_text() {
        let ok = json!({ "subject": "Hi {account}", "body": "On {server}" });
        assert!(parse_template("account.provisioned", &ok, &ok).is_ok());
        for bad in [
            json!({ "subject": "Hi {acount}", "body": "x" }),
            json!({ "subject": "Hi {account", "body": "x" }),
            json!({ "subject": "Hi } x", "body": "x" }),
            json!({ "subject": "two\nlines", "body": "x" }),
            json!({ "subject": " ", "body": "x" }),
            json!({ "subject": "x", "body": "x", "extra": 1 }),
        ] {
            assert!(
                parse_template("account.provisioned", &ok, &bad).is_err(),
                "{bad}"
            );
        }
        let values = BTreeMap::from([("account", "a\nb"), ("server", "s.test")]);
        let (subject, body) = fill(
            &json!({ "subject": "Hi {account} {missing}", "body": "{account} on {server} {x" }),
            &values,
        );
        assert_eq!(subject, "Hi a b ");
        assert_eq!(body, "a\nb on s.test {x");
        let ar = default_text("account.suspended", Locale::Ar);
        assert!(ar["subject"].as_str().unwrap().contains("{account}"));
        assert_ne!(
            ar["subject"],
            default_text("account.suspended", Locale::En)["subject"]
        );
        for (event, ..) in EVENTS {
            let t = default_text(event, Locale::Ar);
            assert!(parse_template(event, &t, &t).is_ok(), "{event}");
        }
    }

    #[test]
    fn a_notice_is_mailed_only_where_root_switched_it_on() {
        let dir = std::env::temp_dir().join(format!("xpanel-templates-{}", uuid::Uuid::new_v4()));
        let store = StateStore::new(crate::StateStoreConfig {
            root: dir.clone(),
            state_gid: None,
        });
        let file = || {
            store
                .server_settings()
                .read_value_if_exists(TEMPLATES_FILE)
                .unwrap()
        };
        let row = |view: &Value, event: &str| {
            let rows = view["events"].as_array().unwrap();
            rows.iter().find(|e| e["event"] == event).unwrap().clone()
        };
        // A file from before the switch, with an event the product no longer has, still loads.
        let own = json!({ "subject": "Off: {account}", "body": "{domain}" });
        let old = json!({ "templates": {
            "account.suspended": { "en": own, "ar": own },
            "quota.warning": { "en": own, "ar": own },
        } });
        store
            .server_settings()
            .write_json(TEMPLATES_FILE, &old)
            .unwrap();
        let seen = view(&store).unwrap();
        assert_eq!(row(&seen, "account.suspended")["state"], "custom");
        assert_eq!(row(&seen, "account.suspended")["sent"], false);
        assert_eq!(row(&seen, CERTIFICATE_REPORT)["sent"], Value::Null);
        assert!(!is_sent(file().as_ref(), "account.suspended"));

        // Switching the mail on keeps the product text the product's.
        let created = row(&seen, "account.provisioned");
        let save = json!({
            "event": "account.provisioned", "en": created["en"], "ar": created["ar"],
            "sent": true, "expectedRevision": seen["revision"],
        });
        let seen = change(&store, &save, true).unwrap();
        assert_eq!(row(&seen, "account.provisioned")["state"], "default");
        assert_eq!(row(&seen, "account.provisioned")["sent"], true);
        assert!(is_sent(file().as_ref(), "account.provisioned"));
        let values = BTreeMap::from([("account", "alice"), ("domain", "a.test"), ("server", "s")]);
        let (subject, _) = render(file().as_ref(), "account.suspended", Locale::En, &values);
        assert_eq!(subject, "Off: alice");

        // The original text comes back; the switch stays.
        let reset = json!({ "event": "account.provisioned", "expectedRevision": seen["revision"] });
        let seen = change(&store, &reset, false).unwrap();
        assert_eq!(row(&seen, "account.provisioned")["sent"], true);

        // The certificate report has no switch, and a broken file mails nothing.
        let report = row(&seen, CERTIFICATE_REPORT);
        let save = json!({
            "event": CERTIFICATE_REPORT, "en": report["en"], "ar": report["ar"],
            "sent": true, "expectedRevision": seen["revision"],
        });
        assert!(change(&store, &save, true).is_err());
        let broken =
            json!({ "templates": { "account.suspended": 1 }, "sent": ["account.suspended"] });
        assert!(!is_sent(Some(&broken), "account.suspended"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
