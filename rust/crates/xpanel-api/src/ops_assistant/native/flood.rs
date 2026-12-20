//! Reviewed traffic controls use the same policy and manual confirmation
//! window as the xWHM traffic protection page.
use super::{ApiError, Review, Value, json, request, revision, unavailable, unverified};
use crate::{
    AppState,
    firewall_workspace::{CONFIRM_WINDOW_SECS, traffic},
    routes::is_canonical_uuid,
    session::{RequestMeta, now_ms, parse_iso_ms},
};
use axum::{
    body::to_bytes,
    http::{HeaderMap, Method, StatusCode},
};
use xpanel_state::{SecFloodPolicy, validate::panel_config_revision};

pub(super) const PATH: &str = "/api/server/sec/flood";
const WEB_CEILING: u32 = 100;

fn policy(raw: &Value) -> Result<SecFloodPolicy, ApiError> {
    let policy: SecFloodPolicy = serde_json::from_value(raw.clone()).map_err(|_| unavailable())?;
    // Refuse to drop a field we don't know how to preserve.
    if json!(policy) != *raw {
        return Err(unavailable());
    }
    Ok(policy)
}

fn read(view: &Value) -> Result<SecFloodPolicy, ApiError> {
    let p = policy(&view["policy"])?;
    if !matches!(view["state"].as_str(), Some("saved" | "default"))
        || revision(view)? != panel_config_revision("flood", &view["policy"])
        || view["effective"] != json!(p.effective())
        || view["confirmWindowSeconds"] != CONFIRM_WINDOW_SECS
    {
        return Err(unavailable());
    }
    Ok(p)
}

// Saving arms all network fields. Never wake an inactive profile, convert
// an unreviewed one, or replace computed settings with explicit values.
fn editable(p: &SecFloodPolicy) -> bool {
    !p.adaptive && traffic::editable(p)
}

fn current(view: &Value) -> Result<SecFloodPolicy, ApiError> {
    let p = read(view)?;
    if view.get("pending") != Some(&Value::Null) || !editable(&p) {
        return Err(unavailable());
    }
    Ok(p)
}

pub(super) fn metrics(view: &Value) -> Result<Value, ApiError> {
    let p = read(view)?.effective();
    let transport = u8::from(p.connections_per_address.is_some())
        + u8::from(p.new_connections_per_second.is_some())
        + u8::from(p.udp_packets_per_second.is_some());
    let mut out = json!({"enabled": u8::from(p.enabled), "networkLimits":u8::from(p.ping_per_second.is_some()),
        "transportLimits":transport, "webConnections":p.web_connections_per_address.unwrap_or(0)});
    let evidence = &view["traffic"];
    if let Some(at) = evidence["observedAt"].as_i64() {
        for key in ["echo", "tcp", "udp", "web"] {
            let row = &evidence[key];
            if matches!(
                row["state"].as_str(),
                Some("steady" | "spike" | "sustained")
            ) && let (Some(rate), Some(baseline)) =
                (row["rate"].as_u64(), row["baseline"].as_u64())
            {
                out["trafficAt"] = json!(at);
                out[format!("{key}Rate")] = json!(rate);
                out[format!("{key}Baseline")] = json!(baseline);
                out[format!("{key}Sustained")] = json!(u8::from(row["state"] == "sustained"));
            }
        }
    }
    Ok(out)
}

fn transition(action: &str, plan: &Value) -> Result<(SecFloodPolicy, SecFloodPolicy), ApiError> {
    let before = policy(&plan["before"])?;
    let after = policy(&plan["after"])?;
    if plan != &json!({"action":action,"before":before,"after":after})
        || traffic::proposal(&before, action, &after).as_ref() != Some(&after)
    {
        return Err(unavailable());
    }
    Ok((before, after))
}

pub(super) fn adapt(
    view: &Value,
    action: &str,
    original: Option<&Value>,
) -> Result<Review, ApiError> {
    let before = read(view)?;
    if view.get("pending") != Some(&Value::Null) || !traffic::editable(&before) {
        return Err(unavailable());
    }
    let (after, plan) = if let Some(undo) = original {
        let (prior, applied) = transition(action, undo)?;
        if view["state"] != "saved" || applied != before {
            return Err(unavailable());
        }
        (prior, json!({"restore":undo}))
    } else {
        let next = policy(&view["traffic"]["proposals"][action])?;
        let plan = json!({"action":action,"before":before,"after":next});
        transition(action, &plan)?;
        (next, plan)
    };
    let mut body = json!({"expectedRevision":revision(view)?,"policy":after});
    if original.is_none() {
        body["adapt"] = json!(action);
    }
    let current = json!(before.effective());
    let proposed = json!(after.effective());
    let mut impact = json!({"confirmWindowSeconds":CONFIRM_WINDOW_SECS});
    for (field, prefix) in [
        ("pingPerSecond", "Echo"),
        ("newConnectionsPerSecond", "Tcp"),
        ("udpPacketsPerSecond", "Udp"),
        ("webRequestsPerSecond", "Web"),
    ] {
        if current[field] != proposed[field] {
            impact[format!("previous{prefix}Limit")] = json!(current[field].as_u64().unwrap_or(0));
            impact[format!("proposed{prefix}Limit")] = json!(proposed[field].as_u64().unwrap_or(0));
        }
    }
    Ok(Review {
        plan,
        impact,
        write: Some((PATH, body)),
    })
}

pub(super) fn network(view: &Value, firewall: &Value, enable: bool) -> Result<Review, ApiError> {
    let mut next = current(view)?;
    if firewall["enabled"] != true
        || firewall.get("pending") != Some(&Value::Null)
        || firewall["confirmWindowSeconds"] != CONFIRM_WINDOW_SECS
        || next.connections_per_address.is_some()
        || next.udp_packets_per_second.is_some()
    {
        return Err(unavailable());
    }
    let blocked = firewall["blockPing"].as_bool().ok_or_else(unavailable)?;
    let rates = (
        next.ping_per_second,
        next.new_connections_per_second,
        next.new_connections_burst,
    );
    let empty = (None, None, None);
    let fixed = (Some(25), Some(60), Some(120));
    // Removing the fixed profile must preserve the web settings. An operator
    // with custom packet controls must review them in the full editor.
    if rates != if enable { empty } else { fixed } {
        return Err(unavailable());
    }
    (
        next.ping_per_second,
        next.new_connections_per_second,
        next.new_connections_burst,
    ) = if enable { fixed } else { empty };
    next.enabled = enable
        || next.web_connections_per_address.is_some()
        || next.web_requests_per_second.is_some();
    next.network_reviewed = next.enabled;
    Ok(Review::change(
        PATH,
        json!({"expectedRevision":revision(view)?,"policy":next}),
        json!({"enabled":u8::from(enable),
            "pingPerSecond":if blocked {0}else{next.ping_per_second.unwrap_or(0)},
            "newConnectionsPerSecond":next.new_connections_per_second.unwrap_or(0),
            "newConnectionsBurst":next.new_connections_burst.unwrap_or(0),
            "confirmWindowSeconds":CONFIRM_WINDOW_SECS}),
        &json!([revision(firewall)?, blocked]),
    ))
}

fn protected(before: &SecFloodPolicy) -> Result<SecFloodPolicy, ApiError> {
    if before
        .web_connections_per_address
        .is_some_and(|limit| limit <= WEB_CEILING)
    {
        return Err(unavailable());
    }
    Ok(SecFloodPolicy {
        enabled: true,
        network_reviewed: true,
        web_connections_per_address: Some(WEB_CEILING),
        ..before.clone()
    })
}

pub(super) fn review(view: &Value, original: Option<&Value>) -> Result<Review, ApiError> {
    let before = current(view)?;
    let (after, plan) = if let Some(original) = original {
        let prior = policy(&original["before"])?;
        // A reversal applies only to our exact forward transition. A fresh
        // review must never undo a different administrator's subsequent change.
        if original != &json!({"before":prior})
            || protected(&prior)? != before
            || view["state"] != "saved"
            || !editable(&prior)
        {
            return Err(unavailable());
        }
        (prior, json!({"restore":original}))
    } else {
        (protected(&before)?, json!({"before":before}))
    };
    Ok(Review {
        plan,
        impact: json!({"previousWebConnections":before.web_connections_per_address.unwrap_or(0),
            "webConnections":after.web_connections_per_address.unwrap_or(0),
            "confirmWindowSeconds":CONFIRM_WINDOW_SECS}),
        write: Some((
            PATH,
            json!({"expectedRevision":revision(view)?,"policy":after}),
        )),
    })
}

// An acknowledgement never confirms the firewall. Preserve an inverse if the
// host restored the forward change after the reversal timed out. Discard a
// stale snapshot after unrelated edits, without reporting a successful undo.
pub(super) fn settle(
    view: &Value,
    source: &mut super::super::Entry,
    reversing: bool,
) -> Result<(), ApiError> {
    let observed = read(view)?;
    if view.get("pending") != Some(&Value::Null) {
        return Err(super::super::conflict());
    }
    if super::reversible_traffic(&source.action)
        && let Some(undo) = source.rollback.as_ref()
    {
        let (prior, applied) = if source.action == "flood-protect" {
            let prior = policy(&undo.snapshot["before"])?;
            let applied = protected(&prior)?;
            (prior, applied)
        } else {
            transition(&source.action, &undo.snapshot)?
        };
        if observed != applied {
            source.rollback = None;
            if reversing && observed == prior {
                source.status = "rolled-back".into();
            }
        }
    }
    Ok(())
}

fn outcome(
    body: &Value,
    reply: &Value,
    observed: &Value,
    now: i64,
) -> Result<&'static str, ApiError> {
    let pending = &reply["pending"];
    if reply["state"] != "saved"
        || reply["policy"] != body["policy"]
        || reply["revision"] == body["expectedRevision"]
        || read(reply).is_err()
        || observed["state"] != "saved"
        || observed["policy"] != body["policy"]
        || observed["revision"] != reply["revision"]
        || read(observed).is_err()
        || pending != &observed["pending"]
        || pending["kind"] != "flood"
        || pending["canConfirm"] != true
        || !pending["id"].as_str().is_some_and(is_canonical_uuid)
        || !pending["deadline"]
            .as_str()
            .and_then(parse_iso_ms)
            .is_some_and(|deadline| deadline > now && deadline <= now + CONFIRM_WINDOW_SECS * 1000)
    {
        return Err(unverified());
    }
    Ok("verify")
}

pub(super) async fn apply(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    body: &Value,
) -> Result<&'static str, ApiError> {
    // The operator must independently verify connectivity and confirm in
    // the same session. Never call the confirmation endpoint here.
    let response = crate::api_shell::send(
        state,
        &Method::PUT,
        PATH,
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
    let observed = request(state, headers, Some(meta), PATH, None)
        .await
        .map_err(|_| unverified())?;
    outcome(body, &reply, &observed, now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(policy: &SecFloodPolicy) -> Value {
        json!({"state":"saved","policy":policy,"effective":policy.effective(),
            "revision":panel_config_revision("flood",&json!(policy)),
            "confirmWindowSeconds":CONFIRM_WINDOW_SECS,"pending":null})
    }

    fn firewall() -> Value {
        json!({"enabled":true,"blockPing":false,"pending":null,"revision":"b".repeat(64),"confirmWindowSeconds":120})
    }

    #[test]
    fn adaptive_rollback_is_bound_to_the_exact_layer_and_policy() {
        let before = SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            adaptive: true,
            web_request_burst: Some(0),
            ping_per_second: Some(10),
            ..Default::default()
        };
        let after = SecFloodPolicy {
            web_requests_per_second: Some(22),
            ..before.clone()
        };
        let mut view = saved(&before);
        assert!(adapt(&view, "adapt-web", None).is_err());
        view["traffic"] = json!({"proposals":{"adapt-web":after}, "observedAt":1000,
            "web":{"rate":520,"baseline":11,"state":"sustained"}, "tcp":{"state":"missing"}});
        let facts = metrics(&view).unwrap();
        assert_eq!(facts["webSustained"], 1);
        assert!(facts.get("tcpRate").is_none());
        let forward = adapt(&view, "adapt-web", None).unwrap();
        assert_eq!(forward.impact["previousWebLimit"], 45);
        assert_eq!(forward.impact["proposedWebLimit"], 22);
        assert_eq!(forward.write.unwrap().1["adapt"], "adapt-web");
        let applied = saved(&after);
        let restore = adapt(&applied, "adapt-web", Some(&forward.plan))
            .unwrap()
            .write
            .unwrap()
            .1;
        assert_eq!(restore["policy"], json!(before));
        assert!(restore.get("adapt").is_none());
        assert!(adapt(&applied, "adapt-echo", Some(&forward.plan)).is_err());
        assert!(adapt(&view, "adapt-web", Some(&forward.plan)).is_err());
        view["traffic"]["proposals"]["adapt-web"]["pingPerSecond"] = json!(9);
        assert!(adapt(&view, "adapt-web", None).is_err());
    }

    #[test]
    fn network_review_binds_the_firewall_and_preserves_independent_web_controls() {
        let mut firewall = firewall();
        let initial = SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            web_requests_per_second: Some(22),
            web_request_burst: Some(0),
            ..Default::default()
        };
        let view = saved(&initial);
        let review = network(&view, &firewall, true).unwrap();
        assert_eq!(
            review.impact,
            json!({"enabled":1,"pingPerSecond":25,
            "newConnectionsPerSecond":60,"newConnectionsBurst":120,"confirmWindowSeconds":120})
        );
        let (path, body) = review.write.unwrap();
        assert_eq!(path, PATH);
        assert_eq!(body["expectedRevision"], view["revision"]);
        let next = policy(&body["policy"]).unwrap();
        assert_eq!(next.web_request_burst, Some(0));
        assert_eq!(next.web_requests_per_second, Some(22));
        let applied = saved(&next);
        assert!(network(&applied, &firewall, true).is_err());
        assert_eq!(
            network(&applied, &firewall, false)
                .unwrap()
                .write
                .unwrap()
                .1["policy"],
            json!(initial)
        );
        firewall["blockPing"] = json!(true);
        let blocked = network(&view, &firewall, true).unwrap();
        assert_ne!(review.plan, blocked.plan);
        assert_eq!(blocked.impact["pingPerSecond"], 0);
        firewall["pending"] = json!({"kind":"rules"});
        assert!(network(&view, &firewall, true).is_err());
        firewall["pending"] = Value::Null;
        firewall["enabled"] = json!(false);
        assert!(network(&view, &firewall, true).is_err());
    }

    #[test]
    fn network_disable_only_removes_the_reviewed_fixed_profile() {
        let empty = SecFloodPolicy::default();
        let body = network(&saved(&empty), &firewall(), true)
            .unwrap()
            .write
            .unwrap()
            .1;
        let mut active = policy(&body["policy"]).unwrap();
        assert!(active.enabled && active.network_reviewed);
        assert_eq!(
            network(&saved(&active), &firewall(), false)
                .unwrap()
                .write
                .unwrap()
                .1["policy"],
            json!(empty)
        );
        active.new_connections_per_second = Some(12);
        assert!(network(&saved(&active), &firewall(), false).is_err());
        assert!(network(&saved(&active), &firewall(), true).is_err());
        active.new_connections_per_second = Some(60);
        active.udp_packets_per_second = Some(10);
        assert!(network(&saved(&active), &firewall(), false).is_err());
    }

    #[test]
    fn rollback_restores_exact_values_only_from_the_reviewed_change() {
        let initial = SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            connections_per_address: Some(70),
            web_connections_per_address: Some(150),
            ..Default::default()
        };
        let forward = review(&saved(&initial), None).unwrap();
        let body = forward.write.unwrap().1;
        let mut next = policy(&body["policy"]).unwrap();
        assert_eq!(next.connections_per_address, Some(70));
        assert_eq!(next.web_connections_per_address, Some(WEB_CEILING));
        let mut applied = saved(&next);
        let reverse = review(&applied, Some(&forward.plan)).unwrap();
        assert_eq!(reverse.write.unwrap().1["policy"], json!(initial));
        assert!(review(&saved(&initial), Some(&forward.plan)).is_err());
        applied["pending"] = json!({"kind":"flood"});
        assert!(review(&applied, Some(&forward.plan)).is_err());
        next.connections_per_address = Some(80);
        assert!(review(&saved(&next), Some(&forward.plan)).is_err());
    }

    #[test]
    fn acknowledgement_checks_recovery_before_retiring_the_inverse() {
        use crate::ops_assistant::ledger::{Entry, Mode, Rule, Undo};
        let rule = Rule {
            mode: Mode::Approval,
            revision: 0,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        };
        let mut original = Entry::new("flood-protect", &rule, "acknowledged");
        let prior = SecFloodPolicy::default();
        let applied = protected(&prior).unwrap();
        original.rollback = Some(Undo {
            action: original.action.clone(),
            snapshot: json!({"before":prior}),
        });
        let mut pending = saved(&prior);
        pending["pending"] = json!({"kind":"flood"});
        assert!(settle(&pending, &mut original, true).is_err());
        assert!(original.rollback.is_some());
        // The inverse timed out and the host restored the forward change.
        settle(&saved(&applied), &mut original, true).unwrap();
        assert_eq!(original.status, "acknowledged");
        assert!(original.rollback.is_some());
        // An external edit invalidates the inverse without reporting a rollback.
        let mut external = original.clone();
        let changed = SecFloodPolicy {
            web_connections_per_address: Some(20),
            ..applied
        };
        settle(&saved(&changed), &mut external, true).unwrap();
        assert_eq!(external.status, "acknowledged");
        assert!(external.rollback.is_none());
        let mut timed_out = original.clone();
        settle(&saved(&prior), &mut timed_out, false).unwrap();
        assert!(timed_out.rollback.is_none());
        assert_eq!(timed_out.status, "acknowledged");
        settle(&saved(&prior), &mut original, true).unwrap();
        assert_eq!(original.status, "rolled-back");
        assert!(original.rollback.is_none());
    }

    #[test]
    fn only_a_matching_open_confirmation_window_is_accepted() {
        let forward = review(&saved(&SecFloodPolicy::default()), None).unwrap();
        let body = forward.write.unwrap().1;
        let mut reply = saved(&policy(&body["policy"]).unwrap());
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        assert!(outcome(&body, &reply, &reply, now).is_err());
        reply["pending"] = json!({"kind":"flood","canConfirm":true,"id":"00000000-0000-4000-8000-000000000001",
            "deadline":"2026-01-01T00:02:00Z"});
        assert_eq!(outcome(&body, &reply, &reply, now).unwrap(), "verify");
        assert!(outcome(&body, &reply, &reply, now + 120_000).is_err());
        for (field, value) in [
            ("canConfirm", json!(false)),
            ("kind", json!("rules")),
            ("id", json!("bad")),
        ] {
            let mut observed = reply.clone();
            observed["pending"][field] = value;
            assert!(outcome(&body, &observed, &observed, now).is_err());
            assert!(outcome(&body, &reply, &observed, now).is_err());
        }
        let mut stale = reply.clone();
        stale["effective"]["webConnectionsPerAddress"] = Value::Null;
        assert!(outcome(&body, &reply, &stale, now).is_err());
    }

    #[test]
    fn dormant_rules_unknown_fields_and_stricter_limits_stop_writes() {
        let mut dormant = SecFloodPolicy {
            ping_per_second: Some(20),
            ..Default::default()
        };
        assert_eq!(
            metrics(&saved(&dormant)).unwrap(),
            json!({"enabled":0,"networkLimits":0,"transportLimits":0,"webConnections":0})
        );
        for (enabled, reviewed, adaptive) in [
            (false, false, false),
            (true, false, false),
            (true, true, true),
        ] {
            dormant.enabled = enabled;
            dormant.network_reviewed = reviewed;
            dormant.adaptive = adaptive;
            let view = saved(&dormant);
            assert!(review(&view, None).is_err());
            assert!(network(&view, &firewall(), true).is_err());
        }
        let strict = SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            web_connections_per_address: Some(10),
            ..Default::default()
        };
        assert!(review(&saved(&strict), None).is_err());
        let mut raw = json!(strict);
        raw["extra"] = json!(true);
        assert!(policy(&raw).is_err());
        let mut stale = saved(&strict);
        stale["revision"] = json!("b".repeat(64));
        assert!(read(&stale).is_err());
    }
}
