//! The server firewall: operator rules, prefix lists, a staged draft and the confirm-or-revert
//! window. Every change is validated, saved to `firewall.json`, applied by the agent (one
//! generation, `nft -c -f` as its config test, then an atomic `nft -f`), and recorded as a pending
//! change. Unless the saving session confirms it within [`CONFIRM_WINDOW_SECS`], the last
//! confirmed rules are restored and applied again, so a change that cuts the operator off undoes
//! itself. A host that refuses the generation gets the previous rules back at once.

use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;
use xpanel_core::{ErrorCode, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_state::types::{
    FirewallPendingChange, FirewallRule, FirewallState, PrefixList, SecFloodPolicy,
    StoredFirewallState,
};
use xpanel_state::validate::{
    FirewallPorts, firewall_policy, firewall_revision, validate_firewall_rule_set,
    validate_prefix_list, validate_stored_firewall_state,
};
use xpanel_state::{MutationOptions, StateStore, now_iso_utc};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

/// How long an applied change waits for the saving session to confirm it.
pub const CONFIRM_WINDOW_SECS: i64 = 120;
const PENDING_REL: &str = "firewall/pending.json";
const STAGED_REL: &str = "firewall/staged.json";
const EXPORT_FORMAT: &str = "xpanel.firewall";
const EXPORT_VERSION: u64 = 1;
const IMPORT_MAX_BYTES: usize = 1024 * 1024;
const RULE_FIELDS: [&str; 9] = [
    "kind",
    "action",
    "protocol",
    "port",
    "source",
    "forwardTo",
    "list",
    "comment",
    "enabled",
];

/// One firewall or SSH change at a time in this process: apply, confirm and revert never
/// interleave.
pub(crate) static FIREWALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StagedDraft {
    version: u32,
    base_revision: String,
    updated_at: String,
    actor: String,
    rules: Vec<FirewallRule>,
    prefix_lists: Vec<PrefixList>,
}

fn invalid(msg: impl Into<String>) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, msg)
}

fn xp(err: XpanelError) -> ApiError {
    ApiError::from_xpanel(err)
}

fn now_plus(secs: i64) -> String {
    (OffsetDateTime::now_utc() + time::Duration::seconds(secs))
        .format(&Rfc3339)
        .unwrap_or_default()
}

fn deadline_passed(deadline: &str) -> bool {
    OffsetDateTime::parse(deadline, &Rfc3339)
        .map(|d| d <= OffsetDateTime::now_utc())
        .unwrap_or(true)
}

fn load(store: &StateStore) -> Result<FirewallState, ApiError> {
    store.get_firewall_state().map(firewall_policy).map_err(xp)
}

fn pending(store: &StateStore) -> Result<Option<FirewallPendingChange>, ApiError> {
    store
        .server_settings()
        .read_if_exists(PENDING_REL)
        .map_err(xp)
}

/// A change still inside its confirm window; SSH changes wait for it.
pub(crate) fn has_pending(store: &StateStore) -> Result<bool, ApiError> {
    Ok(pending(store)?.is_some())
}

fn staged(store: &StateStore) -> Result<Option<StagedDraft>, ApiError> {
    Ok(store
        .server_settings()
        .read_if_exists::<StagedDraft>(STAGED_REL)
        .map_err(xp)?
        .filter(|d| d.version == 1))
}

fn stored_of(state: &FirewallState) -> StoredFirewallState {
    StoredFirewallState {
        rules: state.rules.clone(),
        prefix_lists: state.prefix_lists.clone(),
        enabled: Some(state.enabled),
        block_ping: Some(state.block_ping),
        service_limits: state.service_limits.clone(),
    }
}

/// The saved list must render: rule fields, prefix lists and the server-port checks.
fn validate_next(store: &StateStore, next: &StoredFirewallState) -> Result<(), ApiError> {
    let valid = validate_stored_firewall_state(next).map_err(xp)?;
    if let Some(srv) = store.get_server_settings().map_err(xp)? {
        let s = srv.settings;
        validate_firewall_rule_set(
            &valid.rules,
            &FirewallPorts {
                ssh_port: s.ssh_port,
                panel_port: s.panel_port,
                backend_ports: vec![s.backend_port, s.backend_tls_port],
            },
        )
        .map_err(xp)?;
    }
    Ok(())
}

fn diff_rules(before: &[FirewallRule], after: &[FirewallRule]) -> Value {
    let old: BTreeSet<&str> = before.iter().map(|r| r.id.as_str()).collect();
    let new: BTreeSet<&str> = after.iter().map(|r| r.id.as_str()).collect();
    let changed: Vec<&str> = after
        .iter()
        .filter(|r| before.iter().any(|b| b.id == r.id && b != *r))
        .map(|r| r.id.as_str())
        .collect();
    json!({
        "added": new.difference(&old).collect::<Vec<_>>(),
        "removed": old.difference(&new).collect::<Vec<_>>(),
        "changed": changed,
    })
}

/// Rules as the page names their actions: accept is `allow` and drop is `deny`; reject stays.
/// Export keeps the stored form so a file imports back unchanged.
fn ui_rules(rules: &[FirewallRule]) -> Value {
    let mut out = json!(rules);
    for rule in out.as_array_mut().into_iter().flatten() {
        let ui = match rule["action"].as_str() {
            Some("accept") => "allow",
            Some("drop") => "deny",
            _ => continue,
        };
        rule["action"] = json!(ui);
    }
    out
}

fn view(
    store: &StateStore,
    client_ip: Option<&str>,
    session: Option<&str>,
) -> Result<Value, ApiError> {
    let state = load(store)?;
    let revision = firewall_revision(&state);
    let pending = pending(store)?;
    let staged = staged(store)?.map(|d| {
        json!({
            "baseRevision": d.base_revision,
            "stale": d.base_revision != revision,
            "updatedAt": d.updated_at,
            "actor": d.actor,
            "rules": ui_rules(&d.rules),
            "prefixLists": d.prefix_lists,
            "diff": diff_rules(&state.rules, &d.rules),
        })
    });
    Ok(json!({
        "rules": ui_rules(&state.rules),
        "prefixLists": state.prefix_lists,
        "revision": revision,
        "enabled": state.enabled,
        "blockPing": state.block_ping,
        "serviceLimits": state.service_limits,
        "session": { "ip": client_ip },
        "pending": pending.map(|p| json!({ "id": p.id, "deadline": p.deadline, "actor": p.actor,
            "serviceLimits":p.service_session.is_some(),
            "canConfirm": !deadline_passed(&p.deadline) && (p.service_session.is_none() ||
                (p.service_session.as_deref() == session && p.applied_revision == revision)) })),
        "confirmWindowSeconds": CONFIRM_WINDOW_SECS,
        "staged": staged,
    }))
}

fn expected_revision(body: &Value, required: bool) -> Result<Option<String>, ApiError> {
    match body.get("expectedRevision") {
        Some(Value::String(s)) if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(Some(s.to_ascii_lowercase()))
        }
        None | Some(Value::Null) if !required => Ok(None),
        _ => Err(invalid("expectedRevision must be the firewall revision")),
    }
}

fn check_revision(current: &str, expected: Option<&str>) -> Result<(), ApiError> {
    if let Some(e) = expected
        && e != current
    {
        let mut err = ApiError::unchanged(
            ErrorCode::Conflict,
            "the firewall rules changed since they were read; reload before saving",
        );
        err.detail.insert(
            "currentRevision".to_owned(),
            Value::String(current.to_owned()),
        );
        return Err(err);
    }
    Ok(())
}

/// The UI names accept and drop `allow` and `deny`.
fn rule_from_fields(id: &str, fields: &Map<String, Value>) -> Result<FirewallRule, ApiError> {
    let mut obj = Map::new();
    obj.insert("id".to_owned(), Value::String(id.to_owned()));
    for key in RULE_FIELDS {
        let mut v = fields.get(key).cloned().unwrap_or(Value::Null);
        if key == "action" {
            v = match v.as_str() {
                Some("allow") => json!("accept"),
                Some("deny") => json!("drop"),
                _ => v,
            };
        }
        if key == "comment" && v.is_null() {
            v = json!("");
        }
        obj.insert(key.to_owned(), v);
    }
    serde_json::from_value(Value::Object(obj))
        .map_err(|e| invalid(format!("invalid firewall rule: {e}")))
}

fn rule_id(body: &Value) -> Result<String, ApiError> {
    match body.get("id") {
        None | Some(Value::Null) => Ok(Uuid::new_v4().to_string()),
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(invalid("rule id must be a string")),
    }
}

fn reject_unknown(body: &Value, allowed: &[&str]) -> Result<(), ApiError> {
    if let Some(obj) = body.as_object()
        && let Some(extra) = obj.keys().find(|k| !allowed.contains(&k.as_str()))
    {
        return Err(invalid(format!("{extra} is not a known field")));
    }
    Ok(())
}

fn prefix_lists_of(raw: &Value) -> Result<Vec<PrefixList>, ApiError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| invalid("prefixLists must be an object of name to CIDR list"))?;
    if obj.len() > 256 {
        return Err(invalid("at most 256 prefix lists"));
    }
    let mut out = Vec::with_capacity(obj.len());
    for (name, entries) in obj {
        let entries: Vec<String> = serde_json::from_value(entries.clone())
            .map_err(|_| invalid("prefix list entries must be CIDR strings"))?;
        out.push(validate_prefix_list(name, &entries).map_err(xp)?);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The versioned bundle: rules plus the prefix lists they name; bans are never exported.
fn export_bundle(state: &FirewallState) -> Value {
    let lists: Map<String, Value> = state
        .prefix_lists
        .iter()
        .map(|l| (l.name.clone(), json!(l.entries)))
        .collect();
    json!({
        "format": EXPORT_FORMAT,
        "version": EXPORT_VERSION,
        "exportedAt": now_iso_utc(),
        "rules": state.rules,
        "prefixLists": lists,
    })
}

/// Parses a bundle; unknown formats, versions and fields are refused, and every prefix-list rule
/// names a list the bundle carries.
fn import_bundle(document: &Value) -> Result<(Vec<FirewallRule>, Vec<PrefixList>), ApiError> {
    let doc: Value = match document {
        Value::String(text) => {
            if text.len() > IMPORT_MAX_BYTES {
                return Err(invalid("the import is larger than 1 MiB"));
            }
            serde_json::from_str(text).map_err(|_| invalid("import is not valid JSON"))?
        }
        other => other.clone(),
    };
    reject_unknown(
        &doc,
        &["format", "version", "exportedAt", "rules", "prefixLists"],
    )?;
    if doc.get("format").and_then(Value::as_str) != Some(EXPORT_FORMAT) {
        return Err(invalid("not an xPanel firewall export"));
    }
    if doc.get("version").and_then(Value::as_u64) != Some(EXPORT_VERSION) {
        return Err(invalid("unsupported export version"));
    }
    if !doc
        .get("exportedAt")
        .and_then(Value::as_str)
        .is_some_and(|t| OffsetDateTime::parse(t, &Rfc3339).is_ok())
    {
        return Err(invalid("exportedAt must be an RFC 3339 timestamp"));
    }
    let rules: Vec<FirewallRule> =
        serde_json::from_value(doc.get("rules").cloned().unwrap_or(Value::Null))
            .map_err(|e| invalid(format!("invalid rules: {e}")))?;
    let lists = prefix_lists_of(doc.get("prefixLists").unwrap_or(&json!({})))?;
    for r in &rules {
        if let Some(list) = &r.list
            && !lists.iter().any(|l| &l.name == list)
        {
            return Err(invalid(format!(
                "rule {} uses prefix list {list}, which is not in the bundle",
                r.id
            )));
        }
    }
    let checked = validate_stored_firewall_state(&StoredFirewallState {
        rules,
        prefix_lists: lists,
        enabled: None,
        block_ping: None,
        service_limits: None,
    })
    .map_err(xp)?;
    Ok((checked.rules, checked.prefix_lists))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "firewall worker failed"))?
}

async fn audit(state: &AppState, actor: &str, action: &str, detail: Value, ok: bool) {
    let detail = detail
        .as_object()
        .map(|m| m.clone().into_iter().collect())
        .unwrap_or_default();
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: actor.to_owned(),
                action: action.to_owned(),
                target: "firewall".to_owned(),
                detail,
                outcome: if ok {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            },
            None,
        )
        .await;
}

async fn apply_on_host(state: &AppState, principal: Option<&str>) -> Result<(), ApiError> {
    let response = state
        .agent
        .call_json(Method::POST, "/state/apply", principal, Some(json!({})))
        .await
        .map_err(xp)?;
    if !matches!(response["status"].as_str(), Some("applied" | "noop"))
        || response["rolledBack"] == true
        || response["verificationRequired"] == true
    {
        return Err(ApiError::new(
            ErrorCode::ServiceUnavailable,
            "operation unavailable",
        ));
    }
    Ok(())
}

enum RevertOutcome {
    Reverted,
    Superseded,
    Missing,
}

/// Restores the last confirmed rules when the pending change `id` is still the live one.
async fn revert(state: &AppState, id: &str, reason: &str) -> Result<RevertOutcome, ApiError> {
    let store = state.store.clone();
    let id_owned = id.to_owned();
    let (outcome, principal) = blocking(move || {
        let Some(p) = pending(&store)?.filter(|p| p.id == id_owned) else {
            return Ok((RevertOutcome::Missing, None));
        };
        let current = load(&store)?;
        // A crash may leave the previous settings saved but not yet applied.
        let outcome = if current == p.previous {
            RevertOutcome::Reverted
        } else if firewall_revision(&current) == p.applied_revision {
            store
                .save_firewall_state(&stored_of(&p.previous), &MutationOptions::default())
                .map_err(xp)?;
            RevertOutcome::Reverted
        } else {
            RevertOutcome::Superseded
        };
        Ok((outcome, p.principal_id))
    })
    .await?;
    match outcome {
        RevertOutcome::Reverted => {
            // The protected agent revalidates the original principal. No session
            // credential is retained. Keep the journal until the host answers.
            let applied = apply_on_host(state, principal.as_deref()).await;
            audit(
                state,
                "system",
                "firewall.change.reverted",
                json!({ "id": id, "reason": reason, "applied": applied.is_ok(),
                    "error": applied.as_ref().err().map(crate::audit_error) }),
                applied.is_ok(),
            )
            .await;
            applied?;
        }
        RevertOutcome::Superseded => {
            audit(
                state,
                "system",
                "firewall.change.superseded",
                json!({ "id": id, "reason": reason }),
                true,
            )
            .await;
        }
        RevertOutcome::Missing => return Ok(outcome),
    }
    state
        .store
        .server_settings()
        .remove(PENDING_REL)
        .map_err(xp)?;
    Ok(outcome)
}

/// Reverts a pending change whose window has passed (after a restart the timer is gone).
async fn expire(state: &AppState) -> Result<(), ApiError> {
    if let Some(p) = pending(&state.store)?
        && deadline_passed(&p.deadline)
    {
        revert(state, &p.id, "not-confirmed").await?;
    }
    Ok(())
}

fn schedule_revert(state: &AppState, id: String, deadline: &str) {
    let delay = |deadline: &str| {
        OffsetDateTime::parse(deadline, &Rfc3339)
            .map(|d| (d - OffsetDateTime::now_utc()).whole_milliseconds().max(0) as u64)
            .unwrap_or(0)
    };
    let mut wait = delay(deadline);
    let state = state.clone();
    tokio::spawn(async move {
        let mut retries = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            let _guard = FIREWALL_LOCK.lock().await;
            // The actual deadline is armed only after a successful host apply.
            match pending(&state.store) {
                Ok(Some(p)) if p.id == id => {
                    if !deadline_passed(&p.deadline) {
                        wait = delay(&p.deadline).max(1);
                        continue;
                    }
                    if revert(&state, &id, "not-confirmed").await.is_ok() {
                        return;
                    }
                }
                Ok(_) => return,
                Err(_) => {}
            }
            tracing::error!("firewall auto-revert failed");
            // Leave a durable journal for startup and the next firewall read.
            if retries == 3 {
                return;
            }
            wait = 15_000 << retries;
            retries += 1;
        }
    });
}

/// Arms the revert of a change left pending by a previous run of the API.
pub fn resume_pending(state: &AppState) {
    if let Ok(Some(p)) = pending(&state.store) {
        schedule_revert(state, p.id, &p.deadline);
    }
}

struct Change {
    action: &'static str,
    rules: Vec<FirewallRule>,
    prefix_lists: Option<Vec<PrefixList>>,
    policy: Option<(bool, bool, Option<SecFloodPolicy>)>,
    rule_id: Option<String>,
}

fn service_session(caller: &CallerContext) -> Option<String> {
    if !caller.is_root()
        || !caller.mfa_verified
        || caller.force_password_change
        || caller.team.is_some()
        || caller.impersonator.is_some()
        || caller.cli_peer
        || caller.api_token_id.is_some()
    {
        return None;
    }
    caller.session_id.as_deref().map(crate::session::sha256_hex)
}

fn pending_conflict() -> ApiError {
    ApiError::unchanged(ErrorCode::Conflict, "review the operation again")
}

fn policy_change(
    current: &FirewallState,
    body: &Value,
) -> Result<(bool, bool, Option<SecFloodPolicy>), ApiError> {
    if let Some(raw) = body.get("serviceLimits") {
        reject_unknown(body, &["serviceLimits", "expectedRevision"])?;
        let enabled = raw
            .as_bool()
            .ok_or_else(|| invalid("operation unavailable"))?;
        if !current.enabled || current.service_limits.is_some() == enabled {
            return Err(pending_conflict());
        }
        return Ok((
            true,
            current.block_ping,
            enabled.then_some(SecFloodPolicy::SERVICE_LIMITS),
        ));
    }
    reject_unknown(body, &["enabled", "blockPing", "expectedRevision"])?;
    let (Some(enabled), Some(block_ping)) = (
        body.get("enabled").and_then(Value::as_bool),
        body.get("blockPing").and_then(Value::as_bool),
    ) else {
        return Err(invalid("enabled and blockPing must be booleans"));
    };
    // Switching the whole firewall off also clears the opt-in. Switching
    // the firewall back on must not re-enable any service rates by surprise.
    Ok((
        enabled,
        block_ping,
        current.service_limits.clone().filter(|_| enabled),
    ))
}

fn save_pending(store: &StateStore, record: &FirewallPendingChange) -> Result<(), ApiError> {
    store
        .server_settings()
        .write_json_with_mode(PENDING_REL, record, 0o600)
        .map_err(xp)
}

/// Validate, save, apply and arm the revert; a refused generation restores the previous rules.
async fn apply(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<&str>,
    expected: Option<String>,
    change: Change,
) -> Result<Value, ApiError> {
    let store = state.store.clone();
    let id = Uuid::new_v4().to_string();
    let actor = caller.username().to_owned();
    let session_ip = client_ip.unwrap_or("unknown").to_owned();
    let (id_c, actor_c) = (id.clone(), actor.clone());
    let principal_id = caller.principal_id().to_owned();
    let session = service_session(caller);
    let recovery = state.clone();
    let next_rules = change.rules.clone();
    let next_lists = change.prefix_lists.clone();
    let policy = change.policy;
    let (before, mut record) = blocking(move || {
        let current = load(&store)?;
        check_revision(&firewall_revision(&current), expected.as_deref())?;
        let (enabled, block_ping, service_limits) = policy.unwrap_or((
            current.enabled,
            current.block_ping,
            current.service_limits.clone(),
        ));
        let limits_changed = current.service_limits != service_limits;
        let next = StoredFirewallState {
            rules: next_rules,
            prefix_lists: next_lists.unwrap_or_else(|| current.prefix_lists.clone()),
            enabled: Some(enabled),
            block_ping: Some(block_ping),
            service_limits,
        };
        validate_next(&store, &next)?;
        // A chain of unconfirmed changes reverts to the last confirmed rules.
        let open = pending(&store)?;
        if open
            .as_ref()
            .is_some_and(|p| limits_changed || p.service_session.is_some())
        {
            return Err(pending_conflict());
        }
        let previous = open.map(|p| p.previous).unwrap_or_else(|| current.clone());
        let record = FirewallPendingChange {
            id: id_c,
            deadline: now_iso_utc(),
            actor: actor_c,
            session_ip,
            applied_revision: firewall_revision(&firewall_policy(
                validate_stored_firewall_state(&next).map_err(xp)?,
            )),
            previous,
            principal_id: Some(principal_id),
            service_session: if limits_changed {
                Some(session.ok_or_else(pending_conflict)?)
            } else {
                None
            },
        };
        // A service opt-in cannot be saved without its recovery record. An
        // interrupted request leaves an expired change, including after restart.
        if limits_changed {
            save_pending(&store, &record)?;
        }
        let saved = store.save_firewall_state(&next, &MutationOptions::default());
        if !limits_changed && saved.is_ok() {
            save_pending(&store, &record)?;
        }
        if limits_changed || saved.is_ok() {
            schedule_revert(&recovery, record.id.clone(), &record.deadline);
        }
        saved.map_err(xp)?;
        Ok((current, record))
    })
    .await?;

    let applied = async {
        apply_on_host(state, record.principal_id.as_deref()).await?;
        record.deadline = now_plus(CONFIRM_WINDOW_SECS);
        save_pending(&state.store, &record)
    }
    .await;
    if let Err(host) = applied {
        let reverted = matches!(
            revert(state, &id, "apply-failed").await,
            Ok(RevertOutcome::Reverted)
        );
        audit(
            state,
            &actor,
            change.action,
            json!({ "applied": false, "reverted": reverted, "error": crate::audit_error(&host) }),
            false,
        )
        .await;
        let mut err = if reverted {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "the host refused the new firewall generation; the previous rules were restored",
            )
        } else {
            ApiError::new(ErrorCode::ServiceUnavailable, "operation unavailable")
        };
        err.detail.insert("reverted".to_owned(), json!(reverted));
        err.detail.insert("reason".to_owned(), json!(host.message));
        return Err(err);
    }
    let deadline = record.deadline;
    let store = state.store.clone();
    let ip = client_ip.map(str::to_owned);
    let session = service_session(caller);
    let (mut out, after) = blocking(move || {
        Ok((
            view(&store, ip.as_deref(), session.as_deref())?,
            load(&store)?.rules,
        ))
    })
    .await?;
    audit(
        state,
        &actor,
        change.action,
        json!({ "revision": out["revision"], "confirmBy": deadline, "diff": diff_rules(&before.rules, &after) }),
        true,
    )
    .await;
    if let Some(obj) = out.as_object_mut() {
        if let Some(rid) = change.rule_id
            && let Some(rule) = after.iter().find(|r| r.id == rid)
        {
            obj.insert(
                "rule".to_owned(),
                ui_rules(std::slice::from_ref(rule))[0].clone(),
            );
        }
        obj.insert(
            "confirmation".to_owned(),
            json!({ "id": id, "deadline": deadline }),
        );
        obj.insert("diff".to_owned(), diff_rules(&before.rules, &after));
    }
    Ok(out)
}

/// `GET /api/firewall`, `/api/firewall/export` and `/api/firewall/staged`.
pub(crate) async fn read(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    op: &str,
) -> Result<Value, ApiError> {
    let _guard = FIREWALL_LOCK.lock().await;
    expire(state).await?;
    let store = state.store.clone();
    let op = op.to_owned();
    let session = service_session(caller);
    blocking(move || match op.as_str() {
        "export" => Ok(export_bundle(&load(&store)?)),
        "staged" => Ok(
            json!({ "staged": view(&store, client_ip.as_deref(),session.as_deref())?["staged"] }),
        ),
        _ => view(&store, client_ip.as_deref(), session.as_deref()),
    })
    .await
}

/// Every firewall mutation; answers the firewall view plus the change's confirmation.
pub(crate) async fn mutate(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    op: &str,
    params: Value,
) -> Result<(StatusCode, Value), ApiError> {
    let guard = FIREWALL_LOCK.lock().await;
    // A disconnected client must not release the lock while a blocking save
    // is still running. Finish arming the timer or restoring the old rules.
    let (state, caller, op) = (state.clone(), caller.clone(), op.to_owned());
    tokio::spawn(async move {
        let _guard = guard;
        mutate_locked(&state, &caller, client_ip, &op, params).await
    })
    .await
    .map_err(|_| ApiError::new(ErrorCode::ServiceUnavailable, "firewall worker failed"))?
}

async fn mutate_locked(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    op: &str,
    params: Value,
) -> Result<(StatusCode, Value), ApiError> {
    expire(state).await?;
    let body = params.get("body").cloned().unwrap_or(json!({}));
    let ip = client_ip.as_deref();
    let current = load(&state.store)?;
    let revision = firewall_revision(&current);
    let ok = |v: Value| Ok((StatusCode::OK, v));
    match op {
        "confirm" => {
            reject_unknown(&body, &["id"])?;
            let id = body
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("the pending change id is required"))?;
            let store = state.store.clone();
            let id_c = id.to_owned();
            let session = service_session(caller);
            let confirmed = blocking(move || {
                if let Some(p) =
                    pending(&store)?.filter(|p| p.id == id_c && !deadline_passed(&p.deadline))
                {
                    if p.service_session.is_some()
                        && (p.service_session != session
                            || firewall_revision(&load(&store)?) != p.applied_revision)
                    {
                        return Err(pending_conflict());
                    }
                    store.server_settings().remove(PENDING_REL).map_err(xp)?;
                    return Ok(true);
                }
                Ok(false)
            })
            .await?;
            if !confirmed {
                return Err(ApiError::unchanged(
                    ErrorCode::NotFound,
                    "no pending firewall change has this id; it was confirmed, reverted or replaced",
                ));
            }
            audit(
                state,
                caller.username(),
                "firewall.change.confirmed",
                json!({ "id": id }),
                true,
            )
            .await;
            let mut out = view(&state.store, ip, service_session(caller).as_deref())?;
            out["confirmed"] = json!(true);
            ok(out)
        }
        "policy" => {
            let limits_only = body.get("serviceLimits").is_some();
            let policy = policy_change(&current, &body)?;
            let change = Change {
                action: if limits_only {
                    "firewall.service_limits.updated"
                } else {
                    "firewall.policy.updated"
                },
                rules: current.rules,
                prefix_lists: None,
                policy: Some(policy),
                rule_id: None,
            };
            ok(apply(
                state,
                caller,
                ip,
                expected_revision(&body, limits_only)?,
                change,
            )
            .await?)
        }
        "rules.create" => {
            let mut allowed = RULE_FIELDS.to_vec();
            allowed.extend(["id", "position", "expectedRevision"]);
            reject_unknown(&body, &allowed)?;
            let id = rule_id(&body)?;
            if current.rules.iter().any(|r| r.id == id) {
                return Err(ApiError::unchanged(
                    ErrorCode::Conflict,
                    "a rule with this id already exists",
                ));
            }
            let rule = rule_from_fields(&id, body.as_object().unwrap_or(&Map::new()))?;
            let pos = match body.get("position") {
                None | Some(Value::Null) => current.rules.len(),
                Some(v) => v
                    .as_u64()
                    .map(|p| p as usize)
                    .filter(|p| *p <= current.rules.len())
                    .ok_or_else(|| {
                        invalid(format!("position must be 0..{}", current.rules.len()))
                    })?,
            };
            let mut rules = current.rules;
            rules.insert(pos, rule);
            let change = Change {
                action: "firewall.rule.created",
                rules,
                prefix_lists: None,
                policy: None,
                rule_id: Some(id),
            };
            let out = apply(state, caller, ip, expected_revision(&body, false)?, change).await?;
            Ok((StatusCode::CREATED, out))
        }
        "rules.update" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            let mut allowed = RULE_FIELDS.to_vec();
            allowed.push("expectedRevision");
            reject_unknown(&body, &allowed)?;
            let existing = current.rules.iter().find(|r| r.id == id).ok_or_else(|| {
                ApiError::unchanged(ErrorCode::NotFound, "firewall rule not found")
            })?;
            let mut fields = serde_json::to_value(existing)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            let mut patched = false;
            for key in RULE_FIELDS {
                if let Some(v) = body.get(key) {
                    fields.insert(key.to_owned(), v.clone());
                    patched = true;
                }
            }
            if !patched {
                return Err(invalid("nothing to change"));
            }
            let rule = rule_from_fields(id, &fields)?;
            let rules = current
                .rules
                .iter()
                .map(|r| if r.id == id { rule.clone() } else { r.clone() })
                .collect();
            let change = Change {
                action: "firewall.rule.updated",
                rules,
                prefix_lists: None,
                policy: None,
                rule_id: Some(id.to_owned()),
            };
            ok(apply(state, caller, ip, expected_revision(&body, true)?, change).await?)
        }
        "rules.move" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            reject_unknown(&body, &["position", "expectedRevision"])?;
            let from = current
                .rules
                .iter()
                .position(|r| r.id == id)
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::NotFound, "firewall rule not found")
                })?;
            let to = body
                .get("position")
                .and_then(Value::as_u64)
                .map(|p| p as usize)
                .filter(|p| *p < current.rules.len())
                .ok_or_else(|| {
                    invalid(format!(
                        "position must be 0..{}",
                        current.rules.len().saturating_sub(1)
                    ))
                })?;
            let mut rules = current.rules;
            let rule = rules.remove(from);
            rules.insert(to, rule);
            let change = Change {
                action: "firewall.rule.moved",
                rules,
                prefix_lists: None,
                policy: None,
                rule_id: Some(id.to_owned()),
            };
            ok(apply(state, caller, ip, expected_revision(&body, true)?, change).await?)
        }
        "rules.delete" => {
            let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
            if !current.rules.iter().any(|r| r.id == id) {
                return Err(ApiError::unchanged(
                    ErrorCode::NotFound,
                    "firewall rule not found",
                ));
            }
            let rules = current.rules.into_iter().filter(|r| r.id != id).collect();
            let change = Change {
                action: "firewall.rule.deleted",
                rules,
                prefix_lists: None,
                policy: None,
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "import" => {
            reject_unknown(&body, &["document", "expectedRevision", "dryRun"])?;
            let expected = expected_revision(&body, true)?;
            let (rules, lists) = import_bundle(body.get("document").unwrap_or(&Value::Null))?;
            if body.get("dryRun").and_then(Value::as_bool) == Some(true) {
                check_revision(&revision, expected.as_deref())?;
                let next = StoredFirewallState {
                    rules: rules.clone(),
                    prefix_lists: lists,
                    enabled: Some(current.enabled),
                    block_ping: Some(current.block_ping),
                    service_limits: current.service_limits.clone(),
                };
                let errors: Vec<String> = validate_next(&state.store, &next)
                    .err()
                    .map(|e| vec![e.message])
                    .unwrap_or_default();
                return ok(json!({
                    "dryRun": true,
                    "valid": errors.is_empty(),
                    "errors": errors,
                    "diff": diff_rules(&current.rules, &rules),
                    "rules": rules.len(),
                }));
            }
            let change = Change {
                action: "firewall.imported",
                rules,
                prefix_lists: Some(lists),
                policy: None,
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected, change).await?)
        }
        "prefix_lists.put" => {
            reject_unknown(&body, &["entries", "action", "ports", "expectedRevision"])?;
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let entries: Vec<String> = match body.get("entries") {
                Some(Value::String(text)) => text
                    .lines()
                    .map(|l| l.split('#').next().unwrap_or("").trim().to_owned())
                    .filter(|l| !l.is_empty())
                    .collect(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|_| invalid("entries must be CIDR strings or one per line"))?,
                None => return Err(invalid("entries are required")),
            };
            let list = validate_prefix_list(name, &entries).map_err(xp)?;
            let mut lists: Vec<PrefixList> = current
                .prefix_lists
                .iter()
                .filter(|l| l.name != name)
                .cloned()
                .collect();
            let replaced = lists.len() != current.prefix_lists.len();
            lists.push(list);
            lists.sort_by(|a, b| a.name.cmp(&b.name));
            let mut rules = current.rules.clone();
            let has_rule = rules.iter().any(|r| r.list.as_deref() == Some(name));
            if let Some(action) = body.get("action").filter(|v| !v.is_null())
                && !has_rule
            {
                let ports = body
                    .get("ports")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut fields = Map::new();
                fields.insert("kind".to_owned(), json!("prefix-list"));
                fields.insert("action".to_owned(), action.clone());
                fields.insert(
                    "protocol".to_owned(),
                    if ports.is_some() {
                        json!("both")
                    } else {
                        Value::Null
                    },
                );
                fields.insert("port".to_owned(), json!(ports));
                fields.insert("list".to_owned(), json!(name));
                fields.insert("comment".to_owned(), json!(format!("prefix list {name}")));
                fields.insert("enabled".to_owned(), json!(true));
                rules.insert(0, rule_from_fields(&format!("list-{name}"), &fields)?);
            }
            let change = Change {
                action: if replaced {
                    "firewall.prefix_list.replaced"
                } else {
                    "firewall.prefix_list.uploaded"
                },
                rules,
                prefix_lists: Some(lists),
                policy: None,
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "prefix_lists.delete" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !current.prefix_lists.iter().any(|l| l.name == name) {
                return Err(ApiError::unchanged(
                    ErrorCode::NotFound,
                    "prefix list not found",
                ));
            }
            let change = Change {
                action: "firewall.prefix_list.deleted",
                rules: current
                    .rules
                    .iter()
                    .filter(|r| r.list.as_deref() != Some(name))
                    .cloned()
                    .collect(),
                prefix_lists: Some(
                    current
                        .prefix_lists
                        .iter()
                        .filter(|l| l.name != name)
                        .cloned()
                        .collect(),
                ),
                policy: None,
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "staged.put" => {
            reject_unknown(
                &body,
                &["rules", "prefixLists", "document", "expectedRevision"],
            )?;
            let expected = expected_revision(&body, true)?;
            check_revision(&revision, expected.as_deref())?;
            let (rules, lists) = if let Some(doc) = body.get("document") {
                import_bundle(doc)?
            } else if let Some(raw) = body.get("rules") {
                let rules: Vec<FirewallRule> = serde_json::from_value(raw.clone())
                    .map_err(|e| invalid(format!("invalid rules: {e}")))?;
                let lists = match body.get("prefixLists") {
                    Some(v) if v.is_array() => serde_json::from_value::<Vec<PrefixList>>(v.clone())
                        .map_err(|_| invalid("invalid prefixLists"))?,
                    Some(v) => prefix_lists_of(v)?,
                    None => current.prefix_lists.clone(),
                };
                (rules, lists)
            } else {
                return Err(invalid(
                    "a staged firewall draft requires rules or document",
                ));
            };
            let next = StoredFirewallState {
                rules,
                prefix_lists: lists,
                enabled: Some(current.enabled),
                block_ping: Some(current.block_ping),
                service_limits: current.service_limits.clone(),
            };
            validate_next(&state.store, &next)?;
            let valid = validate_stored_firewall_state(&next).map_err(xp)?;
            let draft = StagedDraft {
                version: 1,
                base_revision: revision,
                updated_at: now_iso_utc(),
                actor: caller.username().to_owned(),
                rules: valid.rules,
                prefix_lists: valid.prefix_lists,
            };
            state
                .store
                .server_settings()
                .write_json_with_mode(STAGED_REL, &draft, 0o600)
                .map_err(xp)?;
            audit(
                state,
                caller.username(),
                "firewall.staged.updated",
                json!({ "rules": draft.rules.len() }),
                true,
            )
            .await;
            ok(view(&state.store, ip, service_session(caller).as_deref())?)
        }
        "staged.delete" => {
            state
                .store
                .server_settings()
                .remove(STAGED_REL)
                .map_err(xp)?;
            audit(
                state,
                caller.username(),
                "firewall.staged.discarded",
                json!({}),
                true,
            )
            .await;
            ok(view(&state.store, ip, service_session(caller).as_deref())?)
        }
        "staged.apply" => {
            reject_unknown(&body, &["expectedRevision"])?;
            let expected = expected_revision(&body, true)?;
            let draft = staged(&state.store)?.ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::NotFound,
                    "no staged firewall ruleset is waiting for review",
                )
            })?;
            if draft.base_revision != revision {
                check_revision(&revision, Some(&draft.base_revision))?;
            }
            let change = Change {
                action: "firewall.staged.applied",
                rules: draft.rules.clone(),
                prefix_lists: Some(draft.prefix_lists.clone()),
                policy: None,
                rule_id: None,
            };
            let out = apply(state, caller, ip, expected, change).await?;
            state
                .store
                .server_settings()
                .remove(STAGED_REL)
                .map_err(xp)?;
            let mut out = out;
            out["staged"] = Value::Null;
            ok(out)
        }
        _ => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown firewall operation",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_limits_are_a_separate_explicit_change() {
        let mut current = firewall_policy(StoredFirewallState::default());
        let change = json!({"serviceLimits":true,"expectedRevision":"a".repeat(64)});
        assert!(policy_change(&current, &change).is_err());
        current.enabled = true;
        current.block_ping = true;
        assert!(policy_change(&current, &json!({"serviceLimits":true,"enabled":true})).is_err());
        assert!(policy_change(&current, &json!({"serviceLimits":{"pingPerSecond":10}})).is_err());
        let profile = policy_change(&current, &change).unwrap();
        assert_eq!(profile, (true, true, Some(SecFloodPolicy::SERVICE_LIMITS)));
        current.service_limits = profile.2;
        assert!(policy_change(&current, &change).is_err());
        let off = json!({"enabled":false,"blockPing":true});
        assert_eq!(policy_change(&current, &off).unwrap(), (false, true, None));
        assert_eq!(
            policy_change(&current, &json!({"serviceLimits":false})).unwrap(),
            (true, true, None)
        );
    }
}
