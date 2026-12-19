//! The web policy controls nginx. Packet filters require an independent opt-in
//! through the firewall's own confirm-or-revert window.
use super::{ApiError, Review, Value, json, revision, unavailable, unverified};
use crate::{
    AppState,
    firewall_workspace::CONFIRM_WINDOW_SECS,
    routes::is_canonical_uuid,
    session::{RequestMeta, now_ms, parse_iso_ms},
};
use axum::{
    body::to_bytes,
    http::{HeaderMap, Method, StatusCode},
};
use xpanel_state::{SecFloodPolicy, validate::panel_config_revision};

pub(super) const PATH: &str = "/api/server/sec/flood";
pub(super) const FIREWALL_POLICY: &str = "/api/firewall/policy";
const WEB_CEILING: u32 = 100;

pub(super) fn network(view: &Value, enable: bool) -> Result<Review, ApiError> {
    if view["enabled"] != true
        || view.get("pending") != Some(&Value::Null)
        || view["confirmWindowSeconds"] != CONFIRM_WINDOW_SECS
        || view.get("serviceLimits")
            != Some(&json!((!enable).then_some(SecFloodPolicy::SERVICE_LIMITS)))
    {
        return Err(unavailable());
    }
    let blocked = view["blockPing"].as_bool().ok_or_else(unavailable)?;
    let limits = if enable {
        SecFloodPolicy::SERVICE_LIMITS
    } else {
        SecFloodPolicy::default()
    };
    Ok(Review::change(
        FIREWALL_POLICY,
        json!({"expectedRevision":revision(view)?,"serviceLimits":enable}),
        json!({"enabled":u8::from(enable),
            "pingPerSecond":if blocked {0}else{limits.ping_per_second.unwrap_or(0)},
            "newConnectionsPerSecond":limits.new_connections_per_second.unwrap_or(0),
            "newConnectionsBurst":limits.new_connections_burst.unwrap_or(0),
            "confirmWindowSeconds":CONFIRM_WINDOW_SECS}),
        &view["blockPing"],
    ))
}

fn pending_change(body: &Value, reply: &Value, now: i64) -> bool {
    let pending = &reply["pending"];
    let profile = (body["serviceLimits"] == true).then_some(SecFloodPolicy::SERVICE_LIMITS);
    reply["enabled"] == true
        && reply.get("serviceLimits") == Some(&json!(profile))
        && revision(reply).is_ok()
        && reply["revision"] != body["expectedRevision"]
        && pending["serviceLimits"] == true
        && pending["id"].as_str().is_some_and(is_canonical_uuid)
        && pending["id"] == reply["confirmation"]["id"]
        && pending["deadline"] == reply["confirmation"]["deadline"]
        && pending["deadline"]
            .as_str()
            .and_then(parse_iso_ms)
            .is_some_and(|deadline| deadline > now && deadline <= now + CONFIRM_WINDOW_SECS * 1000)
}

pub(super) async fn apply_network(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    body: &Value,
) -> Result<(), ApiError> {
    // The operator must independently verify connectivity and confirm from the
    // firewall page. The assistant never calls the confirmation endpoint.
    let response = crate::api_shell::send(
        state,
        &Method::PUT,
        FIREWALL_POLICY,
        headers,
        Some(meta),
        Some(body.as_object().ok_or_else(unavailable)?),
    )
    .await
    .map_err(|_| unverified())?;
    if response.status() != StatusCode::OK {
        return Err(unverified());
    }
    let data = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| unverified())?;
    let reply: Value = serde_json::from_slice(&data).map_err(|_| unverified())?;
    pending_change(body, &reply, now_ms())
        .then_some(())
        .ok_or_else(unverified)
}

fn policy(raw: &Value) -> Result<SecFloodPolicy, ApiError> {
    let policy: SecFloodPolicy = serde_json::from_value(raw.clone()).map_err(|_| unavailable())?;
    // Refuse to drop a field we don't know how to preserve.
    if json!(policy) != *raw {
        return Err(unavailable());
    }
    Ok(policy)
}

fn read(view: &Value) -> Result<SecFloodPolicy, ApiError> {
    if !matches!(view["state"].as_str(), Some("saved" | "default"))
        || revision(view)? != panel_config_revision("flood", &view["policy"])
    {
        return Err(unavailable());
    }
    policy(&view["policy"])
}

fn layers(p: &SecFloodPolicy) -> (u8, u8) {
    (
        u8::from(p.ping_per_second.is_some()),
        u8::from(p.connections_per_address.is_some())
            + u8::from(p.new_connections_per_second.is_some()),
    )
}

pub(super) fn metrics(view: &Value) -> Result<Value, ApiError> {
    let p = read(view)?;
    let (network, transport) = layers(&p);
    Ok(
        json!({"enabled": u8::from(p.enabled), "networkLimits":network,
        "transportLimits":transport, "webConnections":p.web_connections_per_address.unwrap_or(0)}),
    )
}

fn limit(p: &SecFloodPolicy) -> u32 {
    if p.enabled {
        p.web_connections_per_address.unwrap_or(0)
    } else {
        0
    }
}

fn protected(before: &SecFloodPolicy) -> Result<SecFloodPolicy, ApiError> {
    // Never switch on dormant network/transport rules or relax a tighter cap.
    if !before.enabled && (layers(before) != (0, 0) || before.new_connections_burst.is_some()) {
        return Err(unavailable());
    }
    if before
        .web_connections_per_address
        .is_some_and(|limit| limit < WEB_CEILING || (before.enabled && limit == WEB_CEILING))
    {
        return Err(unavailable());
    }
    Ok(SecFloodPolicy {
        enabled: true,
        web_connections_per_address: Some(WEB_CEILING),
        ..before.clone()
    })
}

pub(super) fn review(view: &Value, original: Option<&Value>) -> Result<Review, ApiError> {
    let before = read(view)?;
    let (after, plan) = if let Some(original) = original {
        let prior = policy(&original["before"])?;
        // A reversal applies only to our exact forward transition. A fresh
        // review must never undo a different administrator's subsequent change.
        if original != &json!({"before":prior})
            || protected(&prior)? != before
            || view["state"] != "saved"
        {
            return Err(unavailable());
        }
        (prior, json!({"restore":original}))
    } else {
        (protected(&before)?, json!({"before":before}))
    };
    Ok(Review {
        plan,
        impact: json!({"previousWebConnections":limit(&before),"webConnections":limit(&after)}),
        write: Some((
            PATH,
            json!({"expectedRevision":revision(view)?,"policy":after}),
        )),
    })
}

pub(super) fn outcome(
    body: &Value,
    reply: &Value,
    observed: &Value,
) -> Result<&'static str, ApiError> {
    if reply["state"] != "saved"
        || reply["reconcile"] != "requested"
        || reply["policy"] != body["policy"]
        || observed["state"] != "saved"
        || observed["policy"] != body["policy"]
        || observed["revision"] != reply["revision"]
        || read(observed).is_err()
    {
        return Err(unverified());
    }
    // Readback proves persisted intent. It cannot prove live traffic is limited.
    Ok("verify")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_limits_require_review_and_an_open_confirmation_window() {
        let mut view = json!({"enabled":true,"blockPing":true,"serviceLimits":null,
            "pending":null,"revision":"b".repeat(64),"confirmWindowSeconds":120});
        let review = network(&view, true).unwrap();
        assert_eq!(
            review.impact,
            json!({"enabled":1,"pingPerSecond":0,
            "newConnectionsPerSecond":60,"newConnectionsBurst":120,"confirmWindowSeconds":120})
        );
        let body = review.write.unwrap().1;
        assert_eq!(
            body,
            json!({"expectedRevision":"b".repeat(64),"serviceLimits":true})
        );
        assert!(network(&view, false).is_err());
        view["serviceLimits"] = json!(SecFloodPolicy::SERVICE_LIMITS);
        assert!(network(&view, true).is_err());
        assert!(network(&view, false).is_ok());
        view["revision"] = json!("c".repeat(64));
        view["pending"] = json!({"serviceLimits":true,"id":"00000000-0000-4000-8000-000000000001",
            "deadline":"2026-01-01T00:02:00Z"});
        view["confirmation"] = view["pending"].clone();
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        assert!(pending_change(&body, &view, now));
        assert!(!pending_change(&body, &view, now + 120_000));
        assert!(network(&view, false).is_err());
        view["confirmation"] = Value::Null;
        assert!(!pending_change(&body, &view, now));
    }

    fn saved(policy: &SecFloodPolicy) -> Value {
        json!({"state":"saved","policy":policy,"revision":panel_config_revision("flood",&json!(policy))})
    }

    #[test]
    fn rollback_restores_exact_values_only_from_the_reviewed_change() {
        let initial = SecFloodPolicy {
            enabled: true,
            connections_per_address: Some(70),
            web_connections_per_address: Some(150),
            ..Default::default()
        };
        let forward = review(&saved(&initial), None).unwrap();
        let body = forward.write.unwrap().1;
        let next = policy(&body["policy"]).unwrap();
        assert_eq!(next.connections_per_address, Some(70));
        assert_eq!(next.web_connections_per_address, Some(WEB_CEILING));
        let applied = saved(&next);
        let reverse = review(&applied, Some(&forward.plan)).unwrap();
        assert_eq!(reverse.write.unwrap().1["policy"], json!(initial));
        assert!(review(&saved(&initial), Some(&forward.plan)).is_err());
        let mut reply = applied.clone();
        reply["reconcile"] = json!("requested");
        assert_eq!(outcome(&body, &reply, &applied).unwrap(), "verify");
        assert!(outcome(&body, &reply, &saved(&initial)).is_err());
    }

    #[test]
    fn dormant_rules_unknown_fields_and_stricter_limits_stop_writes() {
        let dormant = SecFloodPolicy {
            ping_per_second: Some(20),
            ..Default::default()
        };
        assert!(protected(&dormant).is_err());
        assert_eq!(
            metrics(&saved(&dormant)).unwrap(),
            json!({
                "enabled":0,"networkLimits":1,"transportLimits":0,"webConnections":0
            })
        );
        let strict = SecFloodPolicy {
            enabled: true,
            web_connections_per_address: Some(10),
            ..Default::default()
        };
        assert!(protected(&strict).is_err());
        assert!(
            protected(&SecFloodPolicy {
                enabled: false,
                ..strict.clone()
            })
            .is_err()
        );
        let mut raw = json!(strict);
        raw["extra"] = json!(true);
        assert!(policy(&raw).is_err());
        let mut stale = saved(&strict);
        stale["revision"] = json!("b".repeat(64));
        assert!(read(&stale).is_err());
    }
}
