//! Root-only server alert rules (`/api/server/monitoring-alerts`): the view of the saved rules,
//! the agent's last evaluation and delivery record, and the revision-checked rules update. The
//! agent evaluates and delivers (`xpanel_agent::alerts`).

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::monitoring_alerts::{
    ALERT_DELIVERY_FILE, ALERT_EVERY_MINUTES, ALERT_RULES_FILE, ALERT_STATE_FILE,
    NOTIFICATION_SIGNING_KEY_FILE, NOTIFICATIONS_FILE, bounds_json, channels_of, default_rules,
    parse_quiet, parse_rules, read_saved_rules,
};
use xpanel_state::server_settings::revision_of;

use crate::routes::CallerContext;

const LOG_VIEW_LIMIT: usize = 50;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// `MonitoringAlertsView`.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    let ext = store.server_settings();
    let raw_rules = ext.read_value_if_exists(ALERT_RULES_FILE)?;
    let saved = raw_rules.as_ref().and_then(read_saved_rules);
    let raw_state = ext.read_value_if_exists(ALERT_STATE_FILE)?;
    let evaluation = raw_state.as_ref().filter(|v| {
        v["results"].as_array().is_some_and(|r| r.len() == 10) && v["evaluatedAt"].is_string()
    });
    let raw_delivery = ext.read_value_if_exists(ALERT_DELIVERY_FILE)?;
    let delivery = raw_delivery
        .as_ref()
        .filter(|d| d["outbox"].is_array() && d["log"].is_array() && d["told"].is_object());
    let channels = ext.read_value_if_exists(NOTIFICATIONS_FILE)?.map(|raw| {
        let key = ext
            .read_value_if_exists(NOTIFICATION_SIGNING_KEY_FILE)
            .ok()
            .flatten();
        channels_of(&raw, key.as_ref())
    });
    let pending: Vec<Value> = delivery
        .and_then(|d| d["outbox"].as_array())
        .into_iter()
        .flatten()
        .map(|o| {
            json!({
                "noticeId": o["notice"]["id"], "kind": o["notice"]["kind"], "ruleId": o["notice"]["ruleId"],
                "channel": o["channel"], "attempts": o["attempts"], "nextAt": o["nextAt"],
            })
        })
        .collect();
    let log: Vec<Value> = delivery
        .and_then(|d| d["log"].as_array())
        .into_iter()
        .flatten()
        .take(LOG_VIEW_LIMIT)
        .cloned()
        .collect();
    Ok(json!({
        "state": match (&raw_rules, &saved) { (None, _) => "default", (Some(_), Some(_)) => "saved", _ => "invalid" },
        "rules": saved.as_ref().map_or_else(default_rules, |s| s.rules.clone()),
        "quiet": saved.as_ref().and_then(|s| s.quiet.clone()),
        "updatedAt": saved.as_ref().map(|s| s.updated_at.clone()),
        "updatedBy": saved.as_ref().map(|s| s.updated_by.clone()),
        "revision": revision_of(raw_rules.as_ref().unwrap_or(&Value::Null)),
        "bounds": bounds_json(),
        "delivery": {
            "scheduler": {
                "everyMinutes": ALERT_EVERY_MINUTES,
                "lastRun": delivery.map_or(Value::Null, |d| d["lastRun"].clone()),
            },
            "state": match (&raw_delivery, delivery) { (None, _) => "none", (Some(_), Some(_)) => "read", _ => "invalid" },
            "channels": {
                "alerts": channels.as_ref().is_some_and(|c| c.alerts),
                "email": channels.as_ref().map_or(0, |c| c.recipients.len()),
                "webhook": channels.as_ref().is_some_and(|c| c.webhook.is_some()),
                "active": channels.as_ref().map(|c| c.active(false)).unwrap_or_default(),
            },
            "pending": pending,
            "log": log,
        },
        "evaluationState": match (&raw_state, evaluation) { (None, _) => "none", (Some(_), Some(_)) => "read", _ => "invalid" },
        "evaluation": evaluation,
    }))
}

/// `PUT /api/server/monitoring-alerts`: `rules`, `quiet` and `expectedRevision` only.
pub(crate) fn put(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .filter(|o| {
            o.len() == 3
                && ["expectedRevision", "quiet", "rules"]
                    .iter()
                    .all(|k| o.contains_key(*k))
        })
        .ok_or_else(|| {
            invalid("rules, quiet and expectedRevision are required and nothing else is accepted")
        })?;
    let expected = obj["expectedRevision"]
        .as_str()
        .filter(|r| crate::mail_filters::is_revision(r))
        .ok_or_else(|| invalid("the observed rules revision is required"))?;
    let rules = parse_rules(&obj["rules"])?;
    let quiet = parse_quiet(&obj["quiet"])?;
    let ext = store.server_settings();
    let current = ext.read_value_if_exists(ALERT_RULES_FILE)?;
    if revision_of(current.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "alert rules changed since they were read; reload before saving",
        ));
    }
    let by: String = caller
        .username()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_.@-".contains(*c))
        .take(64)
        .collect();
    let next = json!({
        "rules": rules,
        "quiet": quiet,
        "updatedAt": xpanel_state::now_iso_utc(),
        "updatedBy": if by.is_empty() { "root".to_owned() } else { by },
    });
    ext.write_json(ALERT_RULES_FILE, &next)?;
    if ext.read_value_if_exists(ALERT_RULES_FILE)?.as_ref() != Some(&next) {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the saved alert rules could not be verified",
        ));
    }
    view(store)
}
