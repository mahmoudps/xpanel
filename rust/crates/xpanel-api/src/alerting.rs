//! Alerting: `/api/alerting/*` on xWHM for root and resellers, `/api/account/alerting/*` on xPanel
//! for the account owner. Each request goes to the agent's `/host/alerting/*` with the caller,
//! and the agent takes the scope from the caller alone: a reseller acts on its own channels and
//! sees its accounts' alerts, an owner its own. Root alone saves rules and evaluates now. Every
//! change leaves an audit entry, also when the host refused it or its outcome is unknown; a
//! channel's settings, secret or signing key never enters one.

use axum::body::Bytes;
use axum::http::Method;
use serde_json::{Map, Value, json};
use xpanel_core::{AuditOutcome, ErrorCode};
use xpanel_db::NewAuditEntry;

use crate::AppState;
use crate::routes::{ApiError, AuditScope, CallerContext, parse_json_object};

const MAX_BODY_BYTES: usize = 16 * 1024;

/// What one route does: its audit action (none for a read) and whether it takes a body.
struct Route {
    audit: Option<&'static str>,
    body: bool,
    target: String,
}

fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn route_of(method: &Method, rest: &str) -> Option<Route> {
    let parts: Vec<&str> = rest.split('/').collect();
    let read = |target: &str| Route {
        audit: None,
        body: false,
        target: target.to_owned(),
    };
    let change = |audit, body, target: String| Route {
        audit: Some(audit),
        body,
        target,
    };
    Some(match (method.as_str(), parts.as_slice()) {
        ("GET", ["alerts"]) => read("alerting:alerts"),
        ("POST", ["alerts", id, "acknowledge"]) if is_id(id) => {
            change("alerting.alert_acknowledged", false, format!("alert:{id}"))
        }
        ("POST", ["alerts", id, "resolve"]) if is_id(id) => {
            change("alerting.alert_resolved", false, format!("alert:{id}"))
        }
        ("GET", ["rules"]) => read("alerting:rules"),
        ("PUT", ["rules"]) => change("alerting.rules_saved", true, "alerting:rules".into()),
        ("GET", ["policy"]) => read("alerting:policy"),
        ("PUT", ["policy"]) => change("alerting.policy_saved", true, "alerting:policy".into()),
        ("GET", ["channels"]) => read("alerting:channels"),
        ("POST", ["channels"]) => {
            change("alerting.channel_created", true, "alert-channel:new".into())
        }
        ("PUT", ["channels", id]) if is_id(id) => change(
            "alerting.channel_updated",
            true,
            format!("alert-channel:{id}"),
        ),
        ("DELETE", ["channels", id]) if is_id(id) => change(
            "alerting.channel_deleted",
            false,
            format!("alert-channel:{id}"),
        ),
        ("POST", ["channels", id, "test"]) if is_id(id) => change(
            "alerting.channel_tested",
            false,
            format!("alert-channel:{id}"),
        ),
        ("POST", ["channels", id, "signing-key"]) if is_id(id) => change(
            "alerting.signing_key_rotated",
            false,
            format!("alert-channel:{id}"),
        ),
        ("GET", ["push-key"]) => read("alerting:push-key"),
        ("POST", ["channels", id, "browsers"]) if is_id(id) => change(
            "alerting.browser_added",
            true,
            format!("alert-channel:{id}"),
        ),
        ("DELETE", ["browsers", id]) if is_id(id) => change(
            "alerting.browser_removed",
            false,
            format!("alert-browser:{id}"),
        ),
        ("GET", ["deliveries"]) => read("alerting:deliveries"),
        ("POST", ["evaluate"]) => change("alerting.evaluated", false, "alerting:server".into()),
        _ => return None,
    })
}

/// What the audit entry keeps of a reply: names, kinds and results, never a setting or secret.
fn audit_detail(action: &str, body: &Value, reply: &Value) -> (Map<String, Value>, bool) {
    let mut detail = Map::new();
    let mut ok = true;
    match action {
        "alerting.channel_created" | "alerting.channel_updated" => {
            let c = &reply["channel"];
            detail.insert("channel".into(), c["id"].clone());
            detail.insert("name".into(), c["name"].clone());
            detail.insert("type".into(), c["type"].clone());
            detail.insert("enabled".into(), c["enabled"].clone());
            detail.insert("configured".into(), c["configured"].clone());
            if body.get("secret").is_some() || reply["signingKey"].is_string() {
                detail.insert("secretChanged".into(), json!(true));
            }
        }
        "alerting.channel_tested" => {
            let results: Vec<Value> = reply["results"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .map(|r| json!({ "result": r["result"], "error": r["error"] }))
                        .collect()
                })
                .unwrap_or_default();
            ok = !results.is_empty() && results.iter().all(|r| r["result"] == "sent");
            detail.insert("results".into(), Value::Array(results));
        }
        // The body carries where the browser receives and its keys; only its id and name are kept.
        "alerting.browser_added" => {
            detail.insert("browser".into(), reply["browser"].clone());
            detail.insert("label".into(), body["label"].clone());
        }
        "alerting.browser_removed" => {
            detail.insert("channel".into(), reply["channel"]["id"].clone());
        }
        "alerting.signing_key_rotated" => {
            detail.insert("fingerprint".into(), reply["fingerprint"].clone());
        }
        "alerting.rules_saved" => {
            let enabled = reply["rules"]
                .as_array()
                .map(|r| r.iter().filter(|r| r["enabled"] == true).count())
                .unwrap_or(0);
            detail.insert("enabledRules".into(), json!(enabled));
        }
        "alerting.policy_saved" => {
            detail.insert("policy".into(), reply["policy"].clone());
        }
        "alerting.alert_acknowledged" | "alerting.alert_resolved" => {
            detail.insert("rule".into(), reply["alert"]["rule"].clone());
        }
        _ => {}
    }
    (detail, ok)
}

/// One alerting request for `caller`, whose entry point and role the route already checked.
pub async fn forward(
    state: &AppState,
    caller: &CallerContext,
    method: Method,
    rest: &str,
    body: &Bytes,
    scope: Option<AuditScope>,
) -> Result<Value, ApiError> {
    let route = route_of(&method, rest)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "alerting route not found"))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the request body is too large",
        ));
    }
    let sent = if route.body {
        Some(Value::Object(parse_json_object(body)?))
    } else if !body.iter().all(u8::is_ascii_whitespace) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "this request does not accept a body",
        ));
    } else if method == Method::GET || method == Method::DELETE {
        None
    } else {
        Some(json!({}))
    };
    let agent_path = format!("/host/alerting/{rest}");
    let reply = state
        .forward_agent_json(Some(caller), method, &agent_path, sent.clone())
        .await;
    if let Some(action) = route.audit {
        let (mut detail, ok) = match &reply {
            Ok(reply) => audit_detail(action, sent.as_ref().unwrap_or(&Value::Null), reply),
            Err(_) => (Map::new(), false),
        };
        let mut failure = std::collections::BTreeMap::new();
        crate::audit_outcome(&reply, &mut failure);
        detail.extend(failure);
        let created = reply
            .as_ref()
            .ok()
            .and_then(|r| r["channel"]["id"].as_str());
        let target = match created {
            Some(id) if action == "alerting.channel_created" => format!("alert-channel:{id}"),
            _ => route.target,
        };
        state
            .emit_audit(
                NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: action.to_owned(),
                    target,
                    detail: detail.into_iter().collect(),
                    outcome: if ok {
                        AuditOutcome::Ok
                    } else {
                        AuditOutcome::Failed
                    },
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                scope,
            )
            .await?;
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_declared_routes_reach_the_agent() {
        let ok = [
            (Method::GET, "alerts"),
            (Method::POST, "alerts/al_1/acknowledge"),
            (Method::POST, "alerts/al_1/resolve"),
            (Method::PUT, "rules"),
            (Method::PUT, "policy"),
            (Method::POST, "channels"),
            (Method::PUT, "channels/ch_1"),
            (Method::DELETE, "channels/ch_1"),
            (Method::POST, "channels/ch_1/test"),
            (Method::POST, "channels/ch_1/signing-key"),
            (Method::GET, "push-key"),
            (Method::POST, "channels/ch_1/browsers"),
            (Method::DELETE, "browsers/br_1"),
            (Method::GET, "deliveries"),
            (Method::POST, "evaluate"),
        ];
        for (m, p) in ok {
            assert!(route_of(&m, p).is_some(), "{m} {p}");
        }
        for (m, p) in [
            (Method::GET, "channels/ch_1/secret"),
            (Method::GET, "browsers/br_1"),
            (Method::DELETE, "browsers/../rules"),
            (Method::POST, "alerts/../rules"),
            (Method::DELETE, "rules"),
            (Method::POST, "alerts/al 1/resolve"),
            (Method::GET, ""),
        ] {
            assert!(route_of(&m, p).is_none(), "{m} {p}");
        }
        assert!(
            route_of(&Method::GET, "deliveries")
                .unwrap()
                .audit
                .is_none()
        );
    }

    #[test]
    fn audit_entries_keep_results_but_no_settings_or_secrets() {
        let body = json!({ "name": "Ops", "secret": "123:abc", "settings": { "chatId": "42" } });
        let reply = json!({ "channel": { "id": "ch_1", "name": "Ops", "type": "telegram",
            "enabled": true, "settings": { "chatId": "42" } } });
        let (detail, ok) = audit_detail("alerting.channel_created", &body, &reply);
        let text = Value::Object(detail).to_string();
        assert!(ok && text.contains("secretChanged") && text.contains("telegram"));
        assert!(!text.contains("123:abc") && !text.contains("42"));
        let reply = json!({ "results": [
            { "to": "+15550100", "result": "sent", "error": null },
            { "to": "+15550101", "result": "failed", "error": "rejected_status" },
        ] });
        let (detail, ok) = audit_detail("alerting.channel_tested", &Value::Null, &reply);
        assert!(!ok);
        assert!(!Value::Object(detail).to_string().contains("+1555"));
        let reply =
            json!({ "channel": { "id": "ch_1", "configured": false }, "signingKey": "whsec_x" });
        let (detail, _) = audit_detail("alerting.channel_updated", &json!({}), &reply);
        assert_eq!(detail["secretChanged"], true);
        assert_eq!(detail["configured"], false);
        assert!(!Value::Object(detail).to_string().contains("whsec_x"));
        let body = json!({ "endpoint": "https://push.example.net/w/1", "p256dh": "BKEY",
            "auth": "SECRET", "label": "Firefox on Linux" });
        let reply = json!({ "channel": { "id": "ch_1" }, "browser": "br_1" });
        let (detail, _) = audit_detail("alerting.browser_added", &body, &reply);
        assert_eq!(
            Value::Object(detail),
            json!({ "browser": "br_1", "label": "Firefox on Linux" })
        );
    }
}
