//! Fixed requests to existing xWHM handlers. Retain only aggregate numbers,
//! scope digests and reversible flood settings. Rebuild each request from
//! current, authorized data on approval.
mod checks;
mod flood;

use super::actions::{request, revision, unavailable, unverified};
use super::dispatch::{Actor, host};
use crate::AppState;
use crate::firewall_workspace::traffic;
use crate::routes::{ApiError, is_valid_username};
use crate::session::{RequestMeta, parse_iso_ms, sha256_hex};
use axum::http::HeaderMap;
use serde_json::{Value, json};

pub(super) const ACTIONS: &[&str] = &[
    "mail-check",
    "mail-retry",
    "tls-check",
    "dns-check",
    "autossl",
    "flood-check",
    "flood-protect",
    "network-protect",
    "network-disable",
    traffic::ECHO,
    traffic::TRANSPORT,
    traffic::WEB,
    "performance-check",
    "cache-purge",
    "accounts-check",
    "backup-check",
    "log-rotation-check",
    "drift-check",
    "restore-missing-config",
];

fn source(action: &str) -> Option<(&'static str, &'static str)> {
    Some(match action {
        "mail-check" | "mail-retry" => ("mail", "/api/server/mail-queue"),
        "tls-check" | "autossl" => ("tls-dns", "/api/certificate-workspace"),
        "dns-check" => ("tls-dns", "/api/server/dns/nameserver-report"),
        "flood-check" | "network-protect" | "network-disable" => ("security", flood::PATH),
        name if reversible_traffic(name) => ("security", flood::PATH),
        "performance-check" => ("performance", "/api/server/monitoring/performance"),
        "cache-purge" => ("performance", "/api/server/nginx-proxy"),
        "accounts-check" => ("accounts", "/api/accounts/health"),
        "backup-check" => ("backup", "/api/backups/workspace"),
        "log-rotation-check" => ("logs", "/api/server/monitoring/log-rotation"),
        "drift-check" | "restore-missing-config" => {
            ("infrastructure", "/api/server/configuration-health")
        }
        _ => return None,
    })
}

pub(super) fn module(action: &str) -> Option<&'static str> {
    source(action).map(|(module, _)| module)
}

pub(super) fn reversible_traffic(action: &str) -> bool {
    action == "flood-protect" || traffic::ACTIONS.contains(&action)
}

struct Review {
    plan: Value,
    impact: Value,
    write: Option<(&'static str, Value)>,
}

impl Review {
    fn observation(action: &str, impact: Value) -> Self {
        Self {
            plan: json!({"check":action}),
            impact,
            write: None,
        }
    }

    fn change(path: &'static str, body: Value, impact: Value, scope: &Value) -> Self {
        let digest = sha256_hex(&json!([path, body, scope]).to_string());
        Self {
            plan: json!({"digest":digest}),
            impact,
            write: Some((path, body)),
        }
    }

    fn preview(self) -> (Value, Value) {
        (self.plan, self.impact)
    }
}

fn rows(value: &Value) -> Result<&[Value], ApiError> {
    value.as_array().map(Vec::as_slice).ok_or_else(unavailable)
}

fn count(value: &Value) -> Result<u64, ApiError> {
    value.as_u64().ok_or_else(unavailable)
}

fn mail_retry(view: &Value) -> Result<Review, ApiError> {
    let at = view["observedAt"]
        .as_str()
        .and_then(parse_iso_ms)
        .ok_or_else(unavailable)?;
    if !(0..=300_000).contains(&crate::session::now_ms().saturating_sub(at))
        || view["state"] != "read"
        || view["truncated"] != false
        || view["counts"]["deferred"] != 1
    {
        return Err(unavailable());
    }
    let mut deferred = rows(&view["messages"])?
        .iter()
        .filter(|m| m["queue"] == "deferred");
    let message = deferred.next().ok_or_else(unavailable)?;
    let id = message["queueId"].as_str().ok_or_else(unavailable)?;
    if deferred.next().is_some()
        || message["forcedExpire"] != false
        || !(6..=26).contains(&id.len())
        || !id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(unavailable());
    }
    Ok(Review::change(
        "/api/server/mail-queue/action",
        json!({
            "action":"deliver", "queueId":id, "queue":"deferred", "expectedRevision":revision(view)?
        }),
        json!({"messages":1}),
        message,
    ))
}

fn autossl(view: &Value, host: &Value) -> Result<Review, ApiError> {
    let domains = rows(&view["domains"])?;
    let certificates = rows(&view["certificates"])?;
    // The native manual run can override a disabled scheduler. The assistant cannot.
    if domains.is_empty()
        || view["renewalScheduler"]["state"] != "active"
        || host["policy"]["enabled"] != true
        || host["scheduler"] != view["renewalScheduler"]
        || view["capabilities"]["issue"] != true
        || view["capabilities"]["renew"] != true
    {
        return Err(unavailable());
    }
    let scope = json!([
        count(&view["revision"])?,
        // The agent's revision covers the exclusions outside the certificate workspace.
        revision(host)?,
        rows(&view["accounts"])?,
        domains,
        certificates,
        view["renewalScheduler"]
    ]);
    Ok(Review::change(
        "/api/server/ssl/autossl/run",
        json!({}),
        json!({"domains":domains.len(),"certificates":certificates.len()}),
        &scope,
    ))
}

fn cache_purge(view: &Value) -> Result<Review, ApiError> {
    // The native purge only advances the cache key epoch. No files are removed.
    let mut targets = Vec::new();
    for row in rows(&view["accounts"])? {
        if !row["cache"]["enabled"].as_bool().ok_or_else(unavailable)? {
            continue;
        }
        let name = row["username"]
            .as_str()
            .filter(|s| is_valid_username(s))
            .ok_or_else(unavailable)?;
        if targets.len() >= 100 || targets.iter().any(|t: &Value| t["username"] == name) {
            return Err(unavailable());
        }
        targets.push(json!({"username":name,"expectedRevision":revision(&row["cache"])?}));
    }
    if targets.is_empty() {
        return Err(unavailable());
    }
    Ok(Review::change(
        "/api/server/nginx-proxy/cache",
        json!({"op":"purge","accounts":targets}),
        json!({"accounts":targets.len()}),
        &Value::Null,
    ))
}

fn restore_missing(view: &Value) -> Result<Review, ApiError> {
    let [target] = rows(&view["targets"])? else {
        return Err(unavailable());
    };
    let generation = &view["generation"];
    if view["state"] != "read"
        || view["manifest"] != "linked"
        || view["drift"] != "drift"
        || view["canRepair"] != true
        || view["repairReason"] != "ready"
        || generation["checksum"] != view["revision"]
        || !view["revision"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s != "0")
        || target["reason"] != "missing"
        || target["token"] != target["path"]
        || !target["token"]
            .as_str()
            .is_some_and(|s| s.starts_with('/') && s.len() <= 4096)
        || !target["expectedChecksum"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(unavailable());
    }
    Ok(Review::change(
        "/api/server/configuration-health/repair",
        json!({
        "target":target["token"], "expectedReason":"missing", "expectedGenerationId":count(&generation["id"])?,
            "expectedGenerationChecksum":generation["checksum"], "expectedRevision":view["revision"],
            "confirmation":"REPAIR CONFIGURATION"
        }),
        json!({"files":1}),
        target,
    ))
}

// These routes are transparent xWHM wrappers around the agent. Scheduled
// reviews and interactive approvals must bind to exactly the same scope.
fn observed(action: &str, view: &Value) -> Result<Review, ApiError> {
    match action {
        "mail-retry" => mail_retry(view),
        "restore-missing-config" => restore_missing(view),
        _ => Ok(Review::observation(action, checks::metrics(action, view)?)),
    }
}

async fn review(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    action: &str,
    restore: Option<&Value>,
) -> Result<Review, ApiError> {
    let (_, path) = source(action).ok_or_else(unavailable)?;
    let view = request(state, headers, Some(meta), path, None).await?;
    match action {
        "autossl" => {
            let host = request(state, headers, Some(meta), "/api/server/sec/autossl", None).await?;
            autossl(&view, &host)
        }
        "cache-purge" => cache_purge(&view),
        "flood-protect" => flood::review(&view, restore),
        name if traffic::ACTIONS.contains(&name) => flood::adapt(&view, name, restore),
        "network-protect" | "network-disable" => {
            let firewall = request(state, headers, Some(meta), "/api/firewall", None).await?;
            flood::network(&view, &firewall, action == "network-protect")
        }
        "backup-check" => {
            let runs = request(
                state,
                headers,
                Some(meta),
                "/api/backups/workspace/runs",
                None,
            )
            .await?;
            Ok(Review::observation(action, checks::backups(&view, &runs)?))
        }
        _ => observed(action, &view),
    }
}

pub(super) async fn prepare(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    action: &str,
) -> Result<(Value, Value), ApiError> {
    Ok(review(state, headers, meta, action, None).await?.preview())
}

pub(super) async fn prepare_restore(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    action: &str,
    original: &Value,
) -> Result<(Value, Value), ApiError> {
    Ok(review(state, headers, meta, action, Some(original))
        .await?
        .preview())
}

fn outcome(action: &str, body: &Value, reply: &Value) -> Result<&'static str, ApiError> {
    match action {
        "mail-retry"
            if reply["action"] == "deliver"
                && reply["queue"] == "deferred"
                && reply["queueId"] == body["queueId"]
                && reply["observedRevision"] == body["expectedRevision"]
                && reply["outcome"] == "attempted"
                && revision(reply).is_ok() =>
        {
            Ok("verify")
        }
        "autossl" if reply["state"] == "started" => Ok("accepted"),
        "restore-missing-config"
            if reply["outcome"] == "repaired"
                && reply["path"] == body["target"]
                && reply["view"]["manifest"] == "linked"
                && reply["view"]["drift"] == "clean"
                && reply["view"]["targets"]
                    .as_array()
                    .is_some_and(Vec::is_empty) =>
        {
            Ok("verify")
        }
        "cache-purge" => {
            let requested = body["accounts"].as_array().ok_or_else(unverified)?;
            let accounts = reply["accounts"].as_array().ok_or_else(unverified)?;
            if reply["reconcile"] != "applied"
                || reply["changed"] != requested.len() as u64
                || !requested.iter().all(|target| {
                    accounts.iter().any(|row| {
                        row["username"] == target["username"]
                            && row["cache"]["enabled"] == true
                            && revision(&row["cache"]).is_ok()
                            && row["cache"]["revision"] != target["expectedRevision"]
                            && row["cache"]["purgedAt"]
                                .as_str()
                                .and_then(parse_iso_ms)
                                .is_some()
                    })
                })
            {
                return Err(unverified());
            }
            Ok("completed")
        }
        _ => Err(unverified()),
    }
}

pub(super) async fn execute(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    action: &str,
    plan: &Value,
) -> Result<(&'static str, Value), ApiError> {
    let current = review(state, headers, meta, action, plan.get("restore")).await?;
    if &current.plan != plan {
        return Err(unavailable());
    }
    let Some((path, body)) = current.write else {
        return Ok(("completed", current.impact));
    };
    let status = if path == flood::PATH {
        flood::apply(state, headers, meta, &body).await?
    } else {
        let reply = request(state, headers, Some(meta), path, Some(&body)).await?;
        outcome(action, &body, &reply)?
    };
    Ok((status, current.impact))
}

pub(super) async fn acknowledge_traffic(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    history: &mut [super::Entry],
    index: usize,
) -> Result<(), ApiError> {
    let entry = &history[index];
    if reversible_traffic(&entry.action)
        || matches!(entry.action.as_str(), "network-protect" | "network-disable")
    {
        let view = request(state, headers, Some(meta), flood::PATH, None).await?;
        let source = entry.undo_of.unwrap_or(entry.id);
        let reversing = entry.undo_of.is_some() && entry.status == "verify";
        let original = history
            .iter_mut()
            .find(|e| e.id == source)
            .ok_or_else(super::conflict)?;
        flood::settle(&view, original, reversing)?;
    }
    Ok(())
}

// Only root-checked agent counterparts. Never infer an agent URL from an
// xWHM URL, synthesize a browser identity or fall back on another route.
fn worker_source(action: &str) -> Option<&'static str> {
    match action {
        "mail-check" | "mail-retry" => Some("/host/mail/queue"),
        "drift-check" | "restore-missing-config" => Some("/host/configuration-health"),
        "log-rotation-check" => Some("/host/monitoring/log-rotation"),
        _ => None,
    }
}

async fn worker_review(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
) -> Result<Review, ApiError> {
    if actor.web.is_some() {
        return Err(unavailable());
    }
    if action == "flood-check" {
        let view = crate::firewall_workspace::flood_observation(state).await?;
        return observed(action, &view);
    }
    let path = worker_source(action).ok_or_else(unavailable)?;
    let view = host(state, actor, path, None).await?;
    observed(action, &view)
}

pub(super) async fn worker_prepare(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
) -> Result<(Value, Value), ApiError> {
    Ok(worker_review(state, actor, action).await?.preview())
}

pub(super) async fn worker_execute(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
    plan: &Value,
) -> Result<(&'static str, Value), ApiError> {
    let current = worker_review(state, actor, action).await?;
    if &current.plan != plan {
        return Err(unavailable());
    }
    let Some((_, body)) = current.write else {
        return Ok(("completed", current.impact));
    };
    let path = match action {
        "mail-retry" => "/host/mail/queue/action",
        "restore-missing-config" => "/host/configuration-health/repair",
        _ => return Err(unavailable()),
    };
    let reply = host(state, actor, path, Some(body.clone()))
        .await
        .map_err(|_| unverified())?;
    Ok((outcome(action, &body, &reply)?, current.impact))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_exact_names_and_static_sources() {
        for (index, id) in ACTIONS.iter().enumerate() {
            assert!(!ACTIONS[..index].contains(id));
            let (category, path) = source(id).unwrap();
            assert_eq!(module(id), Some(category));
            assert!(path.starts_with("/api/") && !path.contains(['?', '{']));
        }
        for id in [
            "*",
            "mail-retry:ALL",
            "autossl ",
            "flood/reset",
            "/api/reconcile",
        ] {
            assert!(module(id).is_none());
        }
    }

    #[test]
    fn workers_use_only_root_checked_counterparts() {
        let allowed: Vec<_> = ACTIONS
            .iter()
            .copied()
            .filter(|id| worker_source(id).is_some())
            .collect();
        assert_eq!(
            allowed,
            [
                "mail-check",
                "mail-retry",
                "log-rotation-check",
                "drift-check",
                "restore-missing-config"
            ]
        );
        assert!(worker_source("/host/mail/queue").is_none());
        assert!(worker_source("mail-retry:ALL").is_none());
        let view = json!({"state":"read","manifest":"linked","drift":"clean","targets":[]});
        assert_eq!(
            observed("drift-check", &view).unwrap().impact,
            json!({"files":0,"missing":0})
        );
        assert!(observed("restore-missing-config", &view).is_err());
        assert!(
            observed(
                "mail-retry",
                &json!({"state":"read","truncated":false,"counts":{"deferred":0}})
            )
            .is_err()
        );
    }

    #[test]
    fn retry_binds_one_deferred_message_without_saving_its_envelope_or_id() {
        let mut view = json!({"state":"read","revision":"a".repeat(64),"counts":{"deferred":1},
            "truncated":false,"messages":[{"queueId":"ABC012","queue":"deferred","forcedExpire":false,
                "sender":"private","arrivalTime":"2026-01-01T00:00:00Z"}]});
        assert!(mail_retry(&view).is_err());
        view["observedAt"] = json!(crate::session::format_ms_iso(
            crate::session::now_ms() - 300_001
        ));
        assert!(mail_retry(&view).is_err());
        view["observedAt"] = json!(crate::session::now_iso_utc());
        let review = mail_retry(&view).unwrap();
        assert_eq!(review.impact, json!({"messages":1}));
        assert!(!review.plan.to_string().contains("ABC012"));
        assert!(!review.plan.to_string().contains("private"));
        let body = review.write.unwrap().1;
        let mut reply = json!({"action":"deliver","queueId":"ABC012","queue":"deferred",
            "observedRevision":view["revision"],"outcome":"attempted","revision":"b".repeat(64)});
        assert_eq!(outcome("mail-retry", &body, &reply).unwrap(), "verify");
        reply["outcome"] = json!("unknown");
        assert!(outcome("mail-retry", &body, &reply).is_err());
        view["messages"][0]["arrivalTime"] = json!("2026-01-02T00:00:00Z");
        assert_ne!(mail_retry(&view).unwrap().plan, review.plan);
        view["truncated"] = json!(true);
        assert!(mail_retry(&view).is_err());
        view["truncated"] = json!(false);
        view["counts"]["deferred"] = json!(2);
        assert!(mail_retry(&view).is_err());
    }

    #[test]
    fn autossl_binds_scope_respects_disabled_policy_and_only_acknowledges_start() {
        let mut view = json!({"accounts":[],"domains":[{"name":"example.test"}],"certificates":[],
            "revision":4,"capabilities":{"issue":true,"renew":true},"renewalScheduler":{"state":"active"}});
        let mut host = json!({"revision":"a".repeat(64),"policy":{"enabled":true},"scheduler":{"state":"active"}});
        let review = autossl(&view, &host).unwrap();
        assert!(!review.plan.to_string().contains("example.test"));
        assert_eq!(
            outcome("autossl", &json!({}), &json!({"state":"started"})).unwrap(),
            "accepted"
        );
        assert!(outcome("autossl", &json!({}), &json!({"ok":true})).is_err());
        view["domains"][0]["name"] = json!("different.test");
        assert_ne!(autossl(&view, &host).unwrap().plan, review.plan);
        view["domains"][0]["name"] = json!("example.test");
        host["revision"] = json!("b".repeat(64));
        assert_ne!(autossl(&view, &host).unwrap().plan, review.plan);
        view["renewalScheduler"]["state"] = json!("disabled");
        assert!(autossl(&view, &host).is_err());
    }

    #[test]
    fn purge_checks_every_enabled_cache_revision_and_host_application() {
        let view = json!({"accounts":[{"username":"private","cache":{"enabled":true,"revision":"a".repeat(64)}},
            {"username":"second","cache":{"enabled":false}}]});
        let review = cache_purge(&view).unwrap();
        assert!(!review.plan.to_string().contains("private"));
        assert_eq!(review.impact, json!({"accounts":1}));
        let body = review.write.unwrap().1;
        let mut reply = json!({"reconcile":"applied","changed":1,"accounts":[{"username":"private",
            "cache":{"enabled":true,"revision":"b".repeat(64),"purgedAt":"2026-01-01T00:00:00Z"}}]});
        assert_eq!(outcome("cache-purge", &body, &reply).unwrap(), "completed");
        reply["accounts"][0]["cache"]["revision"] = json!("a".repeat(64));
        assert!(outcome("cache-purge", &body, &reply).is_err());
        assert!(cache_purge(&json!({"accounts":[]})).is_err());
    }

    #[test]
    fn configuration_repair_only_recreates_one_missing_managed_file() {
        let mut view = json!({"state":"read","manifest":"linked","drift":"drift","revision":"12",
            "generation":{"id":17,"checksum":"12"},"canRepair":true,"repairReason":"ready",
            "targets":[{"token":"/private","path":"/private","reason":"missing","expectedChecksum":"c".repeat(64)}]});
        let review = restore_missing(&view).unwrap();
        assert!(!review.plan.to_string().contains("private"));
        let body = review.write.unwrap().1;
        assert_eq!(body["expectedGenerationId"], 17);
        assert_eq!(body["expectedReason"], "missing");
        let mut reply = json!({"outcome":"repaired","path":"/private","view":{"manifest":"linked","drift":"clean","targets":[]}});
        assert_eq!(
            outcome("restore-missing-config", &body, &reply).unwrap(),
            "verify"
        );
        reply["view"]["manifest"] = json!("missing");
        assert!(outcome("restore-missing-config", &body, &reply).is_err());
        view["targets"][0]["reason"] = json!("content_mismatch");
        assert!(restore_missing(&view).is_err());
    }
}
