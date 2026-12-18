//! Root's outbound integrations on the WHM Integrations page: signed webhook endpoints
//! (`/api/server/integrations`), the metrics export switch (`/api/server/metrics-export`) and
//! the error reporting DSN (`/api/server/error-reporting`). Each save is checked against the
//! revision the page read and verified by a re-read. Signing secrets live in their own file and
//! never leave the server; the agent sends the test deliveries (`xpanel_agent::integrations`).

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::integrations::{
    ERROR_REPORTING_FILE, MAX_WEBHOOK_DELIVERIES, MAX_WEBHOOK_ENDPOINTS, METRICS_EXPORT_FILE,
    MIN_WEBHOOK_SECRET, WEBHOOK_DELIVERIES_FILE, WEBHOOK_EVENTS, WEBHOOK_SECRETS_FILE,
    WEBHOOKS_FILE, default_error_reporting, is_webhook_url, parse_error_reporting,
    parse_metrics_export, parse_webhooks, webhook_events,
};
use xpanel_state::server_settings::revision_of;

pub(crate) const METRICS_PATH: &str = "/api/metrics";

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn stale(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, message)
}

fn unverified(message: &str) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::ServiceUnavailable, message);
    err.detail.insert("stateChanged".to_owned(), json!(true));
    err.detail
        .insert("verificationRequired".to_owned(), json!(true));
    err
}

/// The body when it holds exactly `keys`.
fn exact<'a>(body: &'a Value, keys: &[&str], message: &str) -> Result<&'a Map<String, Value>> {
    body.as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| invalid(message))
}

fn expected_revision<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .filter(|r| crate::mail_filters::is_revision(r))
        .ok_or_else(|| invalid("the observed revision is required"))
}

/// Writes `next` and proves it by a re-read.
fn write_verified(store: &StateStore, rel: &str, next: &Value, mode: u32) -> Result<()> {
    let ext = store.server_settings();
    ext.write_json_with_mode(rel, next, mode)?;
    if ext.read_value_if_exists(rel)?.as_ref() != Some(next) {
        return Err(unverified("the saved settings could not be verified"));
    }
    Ok(())
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::RngExt::fill(&mut rand::rng(), buf.as_mut_slice());
    hex::encode(buf)
}

// --- Webhooks ------------------------------------------------------------------------------------

fn active_revision(endpoints: &[Value]) -> String {
    let mut rows: Vec<Value> = endpoints
        .iter()
        .map(|e| {
            let mut events: Vec<&str> = e["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            events.sort_unstable();
            json!([e["url"], events, e["active"]])
        })
        .collect();
    rows.sort_by(|a, b| a[0].as_str().cmp(&b[0].as_str()));
    revision_of(&Value::Array(rows))
}

/// `IntegrationsResponse`: endpoints with whether each has a signing secret, never the secret.
pub(crate) fn webhooks_view(store: &StateStore) -> Result<Value> {
    let ext = store.server_settings();
    let raw = ext.read_value_if_exists(WEBHOOKS_FILE)?;
    let parsed = raw.as_ref().map(parse_webhooks);
    let invalid = matches!(parsed, Some(None));
    let endpoints = parsed.flatten().unwrap_or_default();
    let secrets = ext
        .read_value_if_exists(WEBHOOK_SECRETS_FILE)?
        .unwrap_or(Value::Null);
    let deliveries: Vec<Value> = ext
        .read_value_if_exists(WEBHOOK_DELIVERIES_FILE)?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .rev()
        .take(MAX_WEBHOOK_DELIVERIES)
        .map(|r| {
            let last = r["attempts"].as_array().and_then(|a| a.last()).cloned();
            let status = last.as_ref().map_or(Value::Null, |l| l["status"].clone());
            json!({
                "id": r["id"], "endpointId": r["endpointId"], "event": r["event"], "at": r["createdAt"],
                "state": r["state"], "status": status, "ok": r["state"] == "delivered",
                "attempts": r["attempts"].as_array().map_or(0, Vec::len),
            })
        })
        .collect();
    Ok(json!({
        "endpoints": endpoints.iter().map(|e| {
            let id = e["id"].as_str().unwrap_or_default();
            let present = secrets[id].as_str().is_some_and(|s| s.len() >= MIN_WEBHOOK_SECRET);
            json!({ "id": id, "url": e["url"], "events": e["events"], "active": e["active"], "secretPresent": present })
        }).collect::<Vec<_>>(),
        "events": WEBHOOK_EVENTS,
        "signatureScheme": "hmac-sha256-t-v1",
        "savedRevision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
        "activeRevision": active_revision(&endpoints),
        "invalid": invalid,
        "egress": { "state": "available", "reason": null },
        "deliveries": deliveries,
    }))
}

/// One endpoint of the page's list: a kept `id` or none for a new one, the URL, events and switch,
/// and optionally a signing secret of its own. `secretPresent` from the read is ignored.
fn parse_endpoint(raw: &Value) -> Result<(Option<String>, Value, Option<String>)> {
    let obj = raw
        .as_object()
        .ok_or_else(|| invalid("each endpoint must be an object"))?;
    const KEYS: [&str; 6] = ["id", "url", "events", "active", "secret", "secretPresent"];
    if obj.keys().any(|k| !KEYS.contains(&k.as_str())) {
        return Err(invalid(
            "an endpoint holds only id, url, events, active and secret",
        ));
    }
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| {
                    s.len() == 20
                        && s.starts_with("whk_")
                        && s[4..]
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                .ok_or_else(|| invalid("an endpoint id is invalid"))?
                .to_owned(),
        ),
    };
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| is_webhook_url(u))
        .ok_or_else(|| invalid("each endpoint needs an https URL to a public host"))?;
    let events = obj
        .get("events")
        .and_then(webhook_events)
        .ok_or_else(|| invalid("each endpoint needs at least one known event, each once"))?;
    let active = obj
        .get("active")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("active must be true or false"))?;
    let secret = match obj.get("secret") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| {
                    (MIN_WEBHOOK_SECRET..=256).contains(&s.len())
                        && s.bytes().all(|b| b.is_ascii_graphic())
                })
                .ok_or_else(|| {
                    invalid("a signing secret is 32 to 256 printable characters without spaces")
                })?
                .to_owned(),
        ),
    };
    Ok((
        id,
        json!({ "url": url, "events": events, "active": active }),
        secret,
    ))
}

/// `PUT /api/server/integrations`: `config.endpoints` and `expectedSavedRevision`. Every endpoint
/// gets a signing secret: its own when given, the kept one, or a new random one.
pub(crate) fn webhooks_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = exact(
        body,
        &["config", "expectedSavedRevision"],
        "a config and the observed saved revision are required",
    )?;
    let expected = expected_revision(obj, "expectedSavedRevision")?;
    let list = exact(
        &obj["config"],
        &["endpoints"],
        "the config holds only endpoints",
    )?["endpoints"]
        .as_array()
        .filter(|l| l.len() <= MAX_WEBHOOK_ENDPOINTS)
        .ok_or_else(|| invalid("a bounded list of webhook endpoints is required"))?;
    let ext = store.server_settings();
    let current = ext.read_value_if_exists(WEBHOOKS_FILE)?;
    if revision_of(current.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(stale(
            "the webhook registry changed since it was read; reload before saving",
        ));
    }
    let known: Vec<String> = current
        .as_ref()
        .and_then(parse_webhooks)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    let previous = ext
        .read_value_if_exists(WEBHOOK_SECRETS_FILE)?
        .unwrap_or(Value::Null);
    let mut endpoints = Vec::with_capacity(list.len());
    let mut secrets = Map::new();
    for raw in list {
        let (id, mut endpoint, secret) = parse_endpoint(raw)?;
        let id = match id {
            Some(id) if known.contains(&id) => id,
            Some(_) => return Err(invalid("an endpoint id is not registered")),
            None => format!("whk_{}", random_hex(8)),
        };
        if secrets.contains_key(&id) {
            return Err(invalid("each endpoint id appears once"));
        }
        let kept = previous[id.as_str()]
            .as_str()
            .filter(|s| s.len() >= MIN_WEBHOOK_SECRET)
            .map(str::to_owned);
        let secret = secret
            .or(kept)
            .unwrap_or_else(|| format!("whsec_{}", random_hex(24)));
        secrets.insert(id.clone(), Value::String(secret));
        endpoint["id"] = Value::String(id);
        endpoints.push(endpoint);
    }
    let next = json!({ "endpoints": endpoints });
    // Secrets first: an endpoint is never saved without its signing secret.
    write_verified(store, WEBHOOK_SECRETS_FILE, &Value::Object(secrets), 0o600)?;
    write_verified(store, WEBHOOKS_FILE, &next, 0o640)?;
    webhooks_view(store)
}

// --- Metrics export ------------------------------------------------------------------------------

/// The saved switch and sources; an unreadable file reads as turned off.
pub(crate) fn metrics_export_config(store: &StateStore) -> Result<(bool, Vec<String>)> {
    Ok(store
        .server_settings()
        .read_value_if_exists(METRICS_EXPORT_FILE)?
        .map_or(Some((false, Vec::new())), |raw| parse_metrics_export(&raw))
        .unwrap_or((false, Vec::new())))
}

/// `MetricsExportResponse`.
pub(crate) fn metrics_export_view(store: &StateStore) -> Result<Value> {
    let raw = store
        .server_settings()
        .read_value_if_exists(METRICS_EXPORT_FILE)?;
    let invalid = raw
        .as_ref()
        .is_some_and(|r| parse_metrics_export(r).is_none());
    let (enabled, allow) = metrics_export_config(store)?;
    Ok(json!({
        "config": { "enabled": enabled, "allow": allow },
        "invalid": invalid,
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
        "path": METRICS_PATH,
        "scope": "metrics:read",
    }))
}

/// `PUT /api/server/metrics-export`: `config` (`enabled`, `allow`) and `expectedRevision`.
pub(crate) fn metrics_export_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = exact(
        body,
        &["config", "expectedRevision"],
        "a config and the observed revision are required",
    )?;
    let expected = expected_revision(obj, "expectedRevision")?;
    let (enabled, allow) = parse_metrics_export(&obj["config"]).ok_or_else(|| {
        invalid("the switch or a source address is invalid; list at most 32 distinct addresses in canonical form")
    })?;
    let current = store
        .server_settings()
        .read_value_if_exists(METRICS_EXPORT_FILE)?;
    if revision_of(current.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(stale(
            "metrics export settings changed since they were read; reload before saving",
        ));
    }
    write_verified(
        store,
        METRICS_EXPORT_FILE,
        &json!({ "enabled": enabled, "allow": allow }),
        0o640,
    )?;
    metrics_export_view(store)
}

// --- Error reporting -----------------------------------------------------------------------------

/// `ErrorReportingResponse`.
pub(crate) fn error_reporting_view(store: &StateStore) -> Result<Value> {
    let raw = store
        .server_settings()
        .read_value_if_exists(ERROR_REPORTING_FILE)?;
    let parsed = raw.as_ref().map(parse_error_reporting);
    Ok(json!({
        "config": parsed.clone().flatten().unwrap_or_else(default_error_reporting),
        "invalid": matches!(parsed, Some(None)),
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
    }))
}

/// `PUT /api/server/error-reporting`: `config` (`dsn`, `environment`, `sampleRate`) and `expectedRevision`.
pub(crate) fn error_reporting_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = exact(
        body,
        &["config", "expectedRevision"],
        "a config and the observed revision are required",
    )?;
    let expected = expected_revision(obj, "expectedRevision")?;
    let config = parse_error_reporting(&obj["config"])
        .ok_or_else(|| invalid("the DSN, environment or sample rate is invalid"))?;
    let current = store
        .server_settings()
        .read_value_if_exists(ERROR_REPORTING_FILE)?;
    if revision_of(current.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(stale(
            "error reporting settings changed since they were read; reload before saving",
        ));
    }
    write_verified(store, ERROR_REPORTING_FILE, &config, 0o640)?;
    error_reporting_view(store)
}
