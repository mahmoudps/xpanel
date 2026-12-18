//! Root notification channels and event selection (`/api/server/panel/notifications`): the view
//! of the saved settings, the revision-checked update and the reset. The webhook signing key and
//! test messages belong to the agent (`xpanel_agent::alerts`): the key file is root-only and its
//! value is shown once, when it is created. The Telegram bot token is never returned.

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::monitoring_alerts::{
    ALERT_NOTIFICATION_EVENT, NOTIFICATIONS_FILE, is_webhook_url,
};
use xpanel_state::server_settings::revision_of;

use crate::routes::CallerContext;

/// `monitoring.alert` is delivered by the agent's alert evaluation; the others are audit actions
/// the panel writes, selectable before an event source sends them.
pub(crate) const NOTIFICATION_EVENTS: [&str; 9] = [
    ALERT_NOTIFICATION_EVENT,
    "auth.lockout",
    "auth.login_failed",
    "auth.2fa_disabled",
    "reconcile.failed",
    "reconcile.rolled_back",
    "upgrade.handoff_failed",
    "agent.internal_error",
    "api.internal_error",
];
const MAX_RECIPIENTS: usize = 10;
const SEVERITIES: [&str; 4] = ["all", "warning", "critical", "high"];

fn invalid(message: impl Into<String>) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Validation, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn keys_within(o: &Map<String, Value>, required: &[&str], optional: &[&str]) -> bool {
    required.iter().all(|k| o.contains_key(*k))
        && o.keys()
            .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
}

fn recipients_of(v: &Value) -> Result<Vec<String>> {
    let list = v
        .as_array()
        .filter(|l| l.len() <= MAX_RECIPIENTS)
        .ok_or_else(|| {
            invalid(format!(
                "recipients must list at most {MAX_RECIPIENTS} email addresses"
            ))
        })?;
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        let email = item
            .as_str()
            .and_then(|s| xpanel_core::validation::assert_email(s, "recipient").ok())
            .ok_or_else(|| invalid("each recipient must be an email address"))?
            .to_ascii_lowercase();
        if out.contains(&email) {
            return Err(invalid("recipients must not repeat"));
        }
        out.push(email);
    }
    Ok(out)
}

fn events_of(v: &Value) -> Result<Vec<String>> {
    let msg = "events must be a set of known notification events";
    let list = v.as_array().ok_or_else(|| invalid(msg))?;
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        match item.as_str() {
            Some(e) if NOTIFICATION_EVENTS.contains(&e) && !out.iter().any(|x| x == e) => {
                out.push(e.to_owned());
            }
            _ => return Err(invalid(msg)),
        }
    }
    Ok(out)
}

fn webhook_of(v: &Value) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    match v.as_object() {
        Some(o)
            if keys_within(o, &["enabled", "url"], &[])
                && o["enabled"].is_boolean()
                && o["url"].as_str().is_some_and(is_webhook_url) =>
        {
            Ok(json!({ "url": o["url"], "enabled": o["enabled"] }))
        }
        _ => Err(invalid(
            "the webhook needs an https URL on a public host and an enabled flag, or null",
        )),
    }
}

fn severity_of(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|s| SEVERITIES.contains(s))
        .map(str::to_owned)
        .ok_or_else(|| invalid("emailMinimumSeverity must be all, warning, critical or high"))
}

fn chat_id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128
}

fn token_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256
}

/// The Telegram part of an update: `botToken` omitted keeps the saved token, `null` clears it.
/// Bot token (`None` keeps the saved one, `Some(None)` clears it), chat id, enabled.
type TelegramInput = (Option<Option<String>>, String, bool);

fn telegram_input_of(v: &Value) -> Result<Option<TelegramInput>> {
    if v.is_null() {
        return Ok(None);
    }
    let o = v
        .as_object()
        .ok_or_else(|| invalid("telegram must be an object or null"))?;
    if !keys_within(o, &[], &["botToken", "chatId", "enabled"]) {
        return Err(invalid(
            "telegram accepts only botToken, chatId and enabled",
        ));
    }
    let chat = o
        .get("chatId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| chat_id_ok(s))
        .ok_or_else(|| invalid("telegram.chatId is required"))?;
    let enabled = match o.get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(invalid("telegram.enabled must be a boolean")),
    };
    let token = match o.get("botToken") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(t)) if token_ok(t.trim()) => Some(Some(t.trim().to_owned())),
        Some(_) => {
            return Err(invalid(
                "telegram.botToken must be a non-empty string or null",
            ));
        }
    };
    Ok(Some((token, chat.to_owned(), enabled)))
}

fn saved_telegram_ok(v: &Value) -> bool {
    v.is_null()
        || v.as_object().is_some_and(|o| {
            keys_within(o, &["botToken", "chatId", "enabled"], &[])
                && o["chatId"].as_str().is_some_and(chat_id_ok)
                && o["enabled"].is_boolean()
                && (o["botToken"].is_null() || o["botToken"].as_str().is_some_and(token_ok))
        })
}

/// The saved settings when every field verifies; anything else is reported invalid, never used.
pub(crate) fn read_saved(raw: &Value) -> Option<&Map<String, Value>> {
    let o = raw.as_object().filter(|o| {
        keys_within(
            o,
            &["events", "recipients", "updatedAt", "updatedBy", "webhook"],
            &["emailMinimumSeverity", "telegram"],
        )
    })?;
    let stamp_ok = o["updatedAt"]
        .as_str()
        .is_some_and(|s| (20..=40).contains(&s.len()));
    let by_ok = o["updatedBy"].as_str().is_some_and(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b))
    });
    let ok = stamp_ok
        && by_ok
        && recipients_of(&o["recipients"]).is_ok_and(|r| Value::from(r) == o["recipients"])
        && events_of(&o["events"]).is_ok()
        && webhook_of(&o["webhook"]).is_ok()
        && o.get("emailMinimumSeverity")
            .is_none_or(|v| severity_of(v).is_ok())
        && o.get("telegram").is_none_or(saved_telegram_ok);
    ok.then_some(o)
}

/// `NotificationChannelsView`; `signing_key` is the agent's `{ fingerprint, createdAt, createdBy }`.
pub(crate) fn view(store: &StateStore, signing_key: &Value) -> Result<Value> {
    let raw = store
        .server_settings()
        .read_value_if_exists(NOTIFICATIONS_FILE)?;
    let saved = raw.as_ref().and_then(read_saved);
    let settings = saved.map(|o| {
        let mut out = o.clone();
        if let Some(t) = o.get("telegram").and_then(Value::as_object) {
            out.insert(
                "telegram".to_owned(),
                json!({
                    "chatId": t["chatId"],
                    "enabled": t["enabled"],
                    "tokenSet": t["botToken"].is_string(),
                }),
            );
        }
        Value::Object(out)
    });
    Ok(json!({
        "state": match (&raw, saved) { (None, _) => "default", (Some(_), Some(_)) => "saved", _ => "invalid" },
        "settings": settings,
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
        "events": NOTIFICATION_EVENTS,
        "delivery": {
            "events": [ALERT_NOTIFICATION_EVENT],
            "email": "local_mta",
            "webhook": "https_signed",
            "telegram": "bot_api",
            "test": "available",
        },
        "signingKey": signing_key,
    }))
}

fn expected_revision(o: &Map<String, Value>) -> Result<&str> {
    o.get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| crate::mail_filters::is_revision(r))
        .ok_or_else(|| invalid("the observed settings revision is required"))
}

fn check_revision(current: Option<&Value>, expected: &str, verb: &str) -> Result<()> {
    if revision_of(current.unwrap_or(&Value::Null)) != expected {
        let mut err = XpanelError::new(
            ErrorCode::Conflict,
            format!("notification settings changed since they were read; reload before {verb}"),
        );
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    }
    Ok(())
}

fn unverified(message: &str) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::ServiceUnavailable, message);
    err.detail.insert("stateChanged".to_owned(), json!(true));
    err.detail
        .insert("verificationRequired".to_owned(), json!(true));
    err
}

/// `PUT`: `recipients`, `events`, `webhook` and `expectedRevision`, with optional
/// `emailMinimumSeverity` and `telegram`. Omitted optional fields keep their saved values.
pub(crate) fn put(store: &StateStore, caller: &CallerContext, params: &Value) -> Result<Value> {
    let signing_key = &params["signingKey"];
    let body = params["body"]
        .as_object()
        .filter(|o| {
            keys_within(
                o,
                &["events", "expectedRevision", "recipients", "webhook"],
                &["emailMinimumSeverity", "telegram"],
            )
        })
        .ok_or_else(|| {
            invalid("recipients, events, webhook and expectedRevision are required and nothing else is accepted")
        })?;
    let expected = expected_revision(body)?;
    let recipients = recipients_of(&body["recipients"])?;
    let events = events_of(&body["events"])?;
    let webhook = webhook_of(&body["webhook"])?;
    let severity = body
        .get("emailMinimumSeverity")
        .map(severity_of)
        .transpose()?;
    let telegram = body.get("telegram").map(telegram_input_of).transpose()?;
    let webhook_on = webhook["enabled"] == true;
    let telegram_on = matches!(telegram, Some(Some((_, _, true))));
    if !events.is_empty() && recipients.is_empty() && !webhook_on && !telegram_on {
        return Err(invalid(
            "choose at least one recipient or an enabled webhook for the selected events",
        ));
    }
    let ext = store.server_settings();
    let existing = ext.read_value_if_exists(NOTIFICATIONS_FILE)?;
    check_revision(existing.as_ref(), expected, "saving")?;
    if webhook_on && signing_key.is_null() {
        return Err(invalid("create a signing key before enabling the webhook"));
    }
    let before = existing.as_ref().and_then(read_saved);
    let mut next = Map::new();
    next.insert("recipients".to_owned(), json!(recipients));
    next.insert("events".to_owned(), json!(events));
    next.insert("webhook".to_owned(), webhook);
    if let Some(s) = severity.or_else(|| {
        before
            .and_then(|b| b.get("emailMinimumSeverity"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }) {
        next.insert("emailMinimumSeverity".to_owned(), json!(s));
    }
    let saved_telegram = before.and_then(|b| b.get("telegram"));
    let telegram = match telegram {
        None => saved_telegram.cloned(),
        Some(None) => Some(Value::Null),
        Some(Some((token, chat, enabled))) => Some(json!({
            "botToken": token.unwrap_or_else(|| {
                saved_telegram.and_then(|t| t["botToken"].as_str()).map(str::to_owned)
            }),
            "chatId": chat,
            "enabled": enabled,
        })),
    };
    if let Some(t) = telegram {
        next.insert("telegram".to_owned(), t);
    }
    let by: String = caller
        .username()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_.@-".contains(*c))
        .take(64)
        .collect();
    next.insert("updatedAt".to_owned(), json!(xpanel_state::now_iso_utc()));
    next.insert(
        "updatedBy".to_owned(),
        json!(if by.is_empty() { "root".to_owned() } else { by }),
    );
    let next = Value::Object(next);
    ext.write_json(NOTIFICATIONS_FILE, &next)?;
    let saved = ext.read_value_if_exists(NOTIFICATIONS_FILE)?;
    if saved.as_ref() != Some(&next) || saved.as_ref().and_then(read_saved).is_none() {
        return Err(unverified(
            "the saved notification settings could not be verified",
        ));
    }
    view(store, signing_key)
}

/// `POST /reset`: `expectedRevision` only; the saved settings are removed.
pub(crate) fn reset(store: &StateStore, params: &Value) -> Result<Value> {
    let body = params["body"]
        .as_object()
        .filter(|o| keys_within(o, &["expectedRevision"], &[]))
        .ok_or_else(|| invalid("the observed settings revision is required"))?;
    let expected = expected_revision(body)?;
    let ext = store.server_settings();
    check_revision(
        ext.read_value_if_exists(NOTIFICATIONS_FILE)?.as_ref(),
        expected,
        "resetting",
    )?;
    ext.remove(NOTIFICATIONS_FILE)?;
    if ext.read_value_if_exists(NOTIFICATIONS_FILE)?.is_some() {
        return Err(unverified(
            "the reset notification settings could not be verified",
        ));
    }
    view(store, &params["signingKey"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_parse_strictly() {
        assert!(
            webhook_of(&json!({ "url": "https://hooks.example.com/x", "enabled": true })).is_ok()
        );
        for bad in [
            json!({ "url": "http://hooks.example.com/x", "enabled": true }),
            json!({ "url": "https://127.0.0.1/x", "enabled": true }),
            json!({ "url": "https://10.0.0.5/x", "enabled": false }),
            json!({ "url": "https://localhost/x", "enabled": true }),
            json!({ "url": "https://panel.example.com:2087/x", "enabled": true }),
            json!({ "url": "https://hooks.example.com/x" }),
        ] {
            assert!(webhook_of(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            recipients_of(&json!(["Ops@Example.com"])).unwrap(),
            ["ops@example.com"]
        );
        assert!(recipients_of(&json!(["a@example.com", "A@example.com"])).is_err());
        assert!(recipients_of(&json!(["not-an-address"])).is_err());
        assert!(events_of(&json!(["monitoring.alert", "monitoring.alert"])).is_err());
        assert!(events_of(&json!(["unknown.event"])).is_err());
        assert!(severity_of(&json!("info")).is_err());
        assert_eq!(
            telegram_input_of(&json!({ "chatId": " 42 " })).unwrap(),
            Some((None, "42".to_owned(), true))
        );
        assert_eq!(
            telegram_input_of(&json!({ "chatId": "42", "botToken": null })).unwrap(),
            Some((Some(None), "42".to_owned(), true))
        );
        assert!(telegram_input_of(&json!({ "chatId": "42", "token": "x" })).is_err());
        assert!(telegram_input_of(&json!({ "chatId": "" })).is_err());
    }
}
