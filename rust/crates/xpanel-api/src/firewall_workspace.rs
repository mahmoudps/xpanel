//! One confirm-or-revert window for firewall rules and traffic protection. Rules stay in
//! `firewall.json` and traffic policy stays in `sec-flood.json`. The durable pending record
//! keeps the previous settings until the operator confirms or the host verifies the rollback.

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
    AttackMode, CountryPolicy, FirewallDoor, FirewallPendingChange, FirewallRule, FirewallState,
    FloodLevel, PrefixList, SecFloodPolicy, StoredFirewallState,
};
use xpanel_state::validate::{
    ATTACK_MAX_MINUTES, FirewallPorts, firewall_policy, firewall_revision, panel_config_revision,
    validate_firewall_rule_set, validate_prefix_list, validate_sec_flood_policy,
    validate_stored_firewall_state,
};
use xpanel_state::{MutationOptions, StateStore, now_iso_utc};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

pub(crate) mod traffic;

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

fn write_pending(store: &StateStore, record: &FirewallPendingChange) -> Result<(), ApiError> {
    store
        .server_settings()
        .write_json_with_mode(PENDING_REL, record, 0o600)
        .map_err(xp)
}

// A second login by the same root user is a separate confirmation authority.
// The existing request gate validates root, Origin, CSRF, scopes and CLI peers.
fn confirmation_owner(caller: &CallerContext) -> Result<String, ApiError> {
    let identity = match (
        caller.session_id.as_deref(),
        caller.api_token_id.as_deref(),
        caller.cli_peer,
    ) {
        (Some(id), None, false) if !id.is_empty() => ("session", id),
        (None, Some(id), false) if !id.is_empty() => ("token", id),
        (None, None, true) => ("cli", caller.principal_id()),
        _ => return Err(owner_error()),
    };
    Ok(crate::session::sha256_hex(
        &json!([caller.principal_id(), identity]).to_string(),
    ))
}

fn owner_error() -> ApiError {
    ApiError::unchanged(
        ErrorCode::Forbidden,
        "only the initiating session can confirm or replace this firewall change",
    )
}

fn pending_view(p: &FirewallPendingChange, owner: &str) -> Value {
    json!({ "id": p.id, "deadline": p.deadline, "kind": kind(p),
        "canConfirm": !deadline_passed(&p.deadline) && !p.principal_id.is_empty() && p.confirmation_owner == owner })
}

fn kind(record: &FirewallPendingChange) -> &'static str {
    if record.previous_flood.is_some() {
        "flood"
    } else {
        "rules"
    }
}

fn flood_revision(policy: &SecFloodPolicy) -> String {
    panel_config_revision("flood", &json!(policy))
}

fn flood_policy(store: &StateStore) -> Result<SecFloodPolicy, ApiError> {
    Ok(store
        .get_sec_flood()
        .map_err(xp)?
        .map(|r| r.policy)
        .unwrap_or_default())
}

fn flood_view(
    store: &StateStore,
    owner: Option<&str>,
    preview: Option<&SecFloodPolicy>,
    db: Option<&xpanel_db::Db>,
) -> Result<Value, ApiError> {
    let saved = store.get_sec_flood().map_err(xp)?;
    let policy = preview
        .cloned()
        .or_else(|| saved.as_ref().map(|r| r.policy.clone()))
        .unwrap_or_default();
    let mut out = crate::format_sec_record_view("flood", saved, SecFloodPolicy::default);
    if preview.is_some() {
        out["policy"] = json!(policy);
        out["dryRun"] = json!(true);
    }
    out["effective"] = json!(policy.effective());
    let levels: Map<String, Value> = FloodLevel::ALL
        .into_iter()
        .filter_map(|level| Some((json!(level).as_str()?.to_owned(), json!(level.limits()))))
        .collect();
    out["levels"] = Value::Object(levels);
    let attack = store.get_attack_mode().map_err(xp)?;
    out["attack"] = attack
        .filter(|mode| mode.until_ms > now_ms())
        .map_or(Value::Null, |mode| attack_view(&mode));
    if let Some(owner) = owner {
        out["pending"] = json!(pending(store)?.map(|p| pending_view(&p, owner)));
    }
    if let Some(db) = db {
        out["traffic"] = json!(traffic::observe(Some(db), &policy, &load(store)?));
    }
    out["confirmWindowSeconds"] = json!(CONFIRM_WINDOW_SECS);
    Ok(out)
}

/// Read-only scheduled assessment under the same lock. No browser identity,
/// confirmation token, pending details or changes to the host.
pub(crate) async fn flood_observation(state: &AppState) -> Result<Value, ApiError> {
    let _guard = FIREWALL_LOCK.lock().await;
    let store = state.store.clone();
    let db = state.db.clone();
    blocking(move || flood_view(&store, None, None, db.as_deref())).await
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
        doors: state.doors.clone(),
        countries: state.countries.clone(),
        trusted: state.trusted.clone(),
        every_port: state.every_port,
    }
}

/// A new save holds the rules on every port: see [`StoredFirewallState::every_port`]. The way back
/// keeps what was saved before.
fn next_of(state: &FirewallState) -> StoredFirewallState {
    StoredFirewallState {
        every_port: true,
        ..stored_of(state)
    }
}

/// The saved list must render: rule fields, prefix lists and the server-port checks.
fn validate_next(
    store: &StateStore,
    next: &StoredFirewallState,
) -> Result<StoredFirewallState, ApiError> {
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
    Ok(valid)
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

fn view(store: &StateStore, owner: &str, client_ip: Option<&str>) -> Result<Value, ApiError> {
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
        "doors": state.doors,
        "countries": state.countries,
        "trusted": state.trusted,
        "everyPort": state.every_port,
        "session": { "ip": client_ip },
        "pending": pending.map(|p| {
            let mut item = pending_view(&p, owner);
            item["actor"] = json!(p.actor);
            item
        }),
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
        ..Default::default()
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
    if let Err(e) = state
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
        .await
    {
        tracing::error!(error = %e.code, action, "firewall audit write failed");
    }
}

async fn apply_on_host(state: &AppState, principal: &str) -> Result<(), ApiError> {
    if principal.is_empty() {
        return Err(owner_error());
    }
    let applied = state
        .agent
        .call_json(
            Method::POST,
            "/state/apply",
            Some(principal),
            Some(json!({})),
        )
        .await
        .map_err(xp)?;
    if !matches!(applied["status"].as_str(), Some("applied" | "noop"))
        || applied["verificationRequired"] == true
        || applied["rolledBack"] == true
    {
        return Err(ApiError::new(
            ErrorCode::ServiceUnavailable,
            "the host did not verify the firewall generation",
        ));
    }
    Ok(())
}

enum RevertOutcome {
    Reverted,
    Superseded,
    Missing,
}

/// A process can stop after restoring the file but before reapplying it. In that case the
/// saved revision already matches the previous one and the host still needs to acknowledge it.
async fn revert(state: &AppState, id: &str, reason: &str) -> Result<RevertOutcome, ApiError> {
    let store = state.store.clone();
    let id_owned = id.to_owned();
    let (outcome, change_kind, principal) = blocking(move || {
        let Some(p) = pending(&store)?.filter(|p| p.id == id_owned) else {
            return Ok((RevertOutcome::Missing, "", String::new()));
        };
        let outcome = if let Some(previous) = &p.previous_flood {
            let current = flood_policy(&store)?;
            if current == *previous {
                RevertOutcome::Reverted
            } else if flood_revision(&current) == p.applied_revision {
                store.save_sec_flood(previous).map_err(xp)?;
                RevertOutcome::Reverted
            } else {
                RevertOutcome::Superseded
            }
        } else {
            let current = load(&store)?;
            let revision = firewall_revision(&current);
            if current == p.previous {
                RevertOutcome::Reverted
            } else if revision == p.applied_revision
                || p.replacing_revision.as_ref() == Some(&revision)
            {
                store
                    .save_firewall_state(&stored_of(&p.previous), &MutationOptions::default())
                    .map_err(xp)?;
                RevertOutcome::Reverted
            } else {
                RevertOutcome::Superseded
            }
        };
        Ok((outcome, kind(&p), p.principal_id))
    })
    .await?;
    match outcome {
        RevertOutcome::Reverted => {
            let applied = apply_on_host(state, &principal).await;
            audit(
                state,
                "system",
                "firewall.change.reverted",
                json!({ "id": id, "kind": change_kind, "reason": reason, "applied": applied.is_ok(),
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
                json!({ "id": id, "kind": change_kind, "reason": reason }),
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
            // Host verification can move the deadline. A stale timer must never
            // roll back a replacement or shorten the live confirmation window.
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
            // Keep the journal for recovery on the next read or API startup.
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

/// The record starts expired. An interruption before the host verifies the change causes
/// immediate recovery on restart. Only a verified generation opens a confirmation window.
async fn apply_pending(
    state: &AppState,
    caller: &CallerContext,
    mut record: FirewallPendingChange,
    action: &str,
) -> Result<FirewallPendingChange, ApiError> {
    let activated = async {
        apply_on_host(state, caller.principal_id()).await?;
        record.replacing_revision = None;
        record.deadline = now_plus(CONFIRM_WINDOW_SECS);
        write_pending(&state.store, &record)
    }
    .await;
    if let Err(host) = activated {
        let reverted = matches!(
            revert(state, &record.id, "apply-failed").await,
            Ok(RevertOutcome::Reverted)
        );
        if !reverted {
            schedule_revert(state, record.id.clone(), &now_iso_utc());
        }
        audit(
            state,
            caller.username(),
            action,
            json!({ "id": record.id, "kind": kind(&record), "applied": false, "reverted": reverted,
                "error": crate::audit_error(&host) }),
            false,
        )
        .await;
        let message = if reverted {
            "the host refused the firewall change and the previous settings were restored"
        } else {
            "the firewall change failed and the host has not verified recovery"
        };
        let mut err = ApiError::new(ErrorCode::ServiceUnavailable, message);
        err.detail.insert("reverted".to_owned(), json!(reverted));
        err.detail
            .insert("stateChanged".to_owned(), json!(!reverted));
        return Err(err);
    }
    schedule_revert(state, record.id.clone(), &record.deadline);
    Ok(record)
}

async fn flood_change(
    state: &AppState,
    caller: &CallerContext,
    ip: Option<&str>,
    body: &Value,
    reset: bool,
) -> Result<Value, ApiError> {
    if reset {
        reject_unknown(body, &["expectedRevision", "dryRun"])?;
    } else {
        reject_unknown(body, &["expectedRevision", "policy", "dryRun", "adapt"])?;
    }
    let dry_run = match body.get("dryRun") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(invalid("dryRun must be a boolean")),
    };
    let expected = expected_revision(body, true)?;
    let previous = flood_policy(&state.store)?;
    check_revision(&flood_revision(&previous), expected.as_deref())?;
    let proposal = if reset {
        SecFloodPolicy::default()
    } else {
        serde_json::from_value(body["policy"].clone())
            .map_err(|_| invalid("invalid flood policy"))?
    };
    let mut next = validate_sec_flood_policy(&proposal).map_err(xp)?;
    // Only this revision-checked change path can arm packet filtering.
    // Preview reflects the proposed state without modifying the saved record.
    next.network_reviewed = next.enabled;
    let owner = confirmation_owner(caller)?;
    if let Some(adapt) = body.get("adapt") {
        if !caller.is_root()
            || !caller.in_person()
            || caller.cli_peer
            || !caller.mfa_verified
            || caller.force_password_change
        {
            return Err(owner_error());
        }
        let scope = adapt
            .as_str()
            .filter(|s| traffic::ACTIONS.contains(s))
            .ok_or_else(|| invalid("invalid flood policy"))?;
        // Re-evaluate the exact scoped proposal under FIREWALL_LOCK on both
        // preview and save. No stale evidence or client-provided rate is trusted.
        let db = state.db.clone();
        let firewall = load(&state.store)?;
        let saved = previous.clone();
        let report =
            blocking(move || Ok(traffic::observe(db.as_deref(), &saved, &firewall))).await?;
        if report.proposals.get(scope) != Some(&next) {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "the server changed since the plan was made; review the new plan",
            ));
        }
    }
    if dry_run {
        return flood_view(&state.store, Some(&owner), Some(&next), None);
    }
    let record = FirewallPendingChange {
        id: Uuid::new_v4().to_string(),
        deadline: now_iso_utc(),
        actor: caller.username().to_owned(),
        session_ip: ip.unwrap_or("unknown").to_owned(),
        principal_id: caller.principal_id().to_owned(),
        confirmation_owner: owner.clone(),
        replacing_revision: None,
        applied_revision: flood_revision(&next),
        previous: load(&state.store)?,
        previous_flood: Some(previous),
    };
    let action = if reset {
        "firewall.flood.reset"
    } else {
        "firewall.flood.updated"
    };
    state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "firewall.flood.requested".to_owned(),
                target: "firewall".to_owned(),
                detail: [
                    ("id".to_owned(), json!(record.id)),
                    ("reset".to_owned(), json!(reset)),
                    ("adapt".to_owned(), body["adapt"].clone()),
                    ("previousRevision".to_owned(), json!(expected)),
                    ("revision".to_owned(), json!(record.applied_revision)),
                ]
                .into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: ip.map(str::to_owned),
            },
            None,
        )
        .await?;
    // Persist recovery before the new policy can be observed by any host apply.
    write_pending(&state.store, &record)?;
    if let Err(e) = state.store.save_sec_flood(&next) {
        schedule_revert(state, record.id.clone(), &record.deadline);
        audit(
            state,
            caller.username(),
            action,
            json!({ "id": record.id, "applied": false, "error": e.code.as_str() }),
            false,
        )
        .await;
        return Err(xp(e));
    }
    let active = apply_pending(state, caller, record, action).await?;
    audit(
        state,
        caller.username(),
        action,
        json!({ "id": active.id, "previousRevision": expected, "revision": active.applied_revision,
            "confirmBy": active.deadline, "enabled": next.enabled }),
        true,
    )
    .await;
    flood_view(&state.store, Some(&owner), None, None)
}

/// The attack mode without the secret its cookies are signed with.
fn attack_view(mode: &AttackMode) -> Value {
    json!({
        "startedMs": mode.started_ms,
        "untilMs": mode.until_ms,
        "actor": mode.actor,
        "checkVisitors": mode.check_visitors,
        "openSites": mode.open_sites,
    })
}

fn now_ms() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp() * 1000
}

/// The attack mode changes no port an operator signs in at and ends by itself, so it has no
/// confirm window.
async fn attack_changed(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    detail: Value,
) -> Result<(), ApiError> {
    let applied = apply_on_host(state, caller.principal_id()).await;
    audit(state, caller.username(), action, detail, applied.is_ok()).await;
    applied
}

/// Changes the addresses refused for a while, which the host keeps, and writes down who asked.
async fn on_blocks(
    state: &AppState,
    caller: &CallerContext,
    path: &str,
    action: &str,
    asked: Value,
) -> Result<(StatusCode, Value), ApiError> {
    let answer = state
        .forward_agent_json(Some(caller), Method::POST, path, Some(asked.clone()))
        .await;
    audit(state, caller.username(), action, asked, answer.is_ok()).await;
    Ok((StatusCode::OK, answer?))
}

/// Whether a block of `address` holds for `ip` too: the same address, or one IPv6 /64.
fn same_visitor(address: &str, ip: &str) -> bool {
    let key = |raw: &str| match raw.trim_end_matches("/64").trim().parse().ok()? {
        std::net::IpAddr::V6(v6) => Some(match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64).into(),
        }),
        v4 => Some(v4),
    };
    key(address).is_some_and(|a| key(ip) == Some(a))
}

fn shuts_you_out(ip: &str) -> ApiError {
    let mut err = ApiError::unchanged(
        ErrorCode::Validation,
        format!("this change would shut {ip}, the address you work from, out of this panel"),
    );
    err.detail
        .insert("reason".to_owned(), json!("shuts_you_out"));
    err
}

struct Change {
    action: &'static str,
    next: FirewallState,
    rule_id: Option<String>,
}

/// Whether the change would refuse the address it is asked from at the administration panel. The
/// confirm window would bring the old rules back, but the operator would have lost the page.
async fn keeps_the_operator(
    state: &AppState,
    caller: &CallerContext,
    ip: Option<&str>,
    next: &StoredFirewallState,
) -> Result<(), ApiError> {
    let Some(ip) = ip.filter(|ip| {
        ip.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| !ip.to_canonical().is_loopback())
    }) else {
        return Ok(());
    };
    let answer = state
        .agent
        .call_json(
            Method::POST,
            "/host/firewall/test",
            Some(caller.principal_id()),
            Some(json!({ "address": ip, "firewall": next })),
        )
        .await
        .map_err(xp)?;
    let Some(last) = answer["steps"].as_array().and_then(|s| s.last()) else {
        return Ok(());
    };
    if last["passed"] != false {
        return Ok(());
    }
    let mut err = shuts_you_out(ip);
    err.detail.insert("step".to_owned(), last.clone());
    Err(err)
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
    let actor = caller.username().to_owned();
    let session_ip = client_ip.unwrap_or("unknown").to_owned();
    let actor_c = actor.clone();
    let principal_id = caller.principal_id().to_owned();
    let owner = confirmation_owner(caller)?;
    let binding = owner.clone();
    let recovery = state.clone();
    let next = validate_next(&state.store, &next_of(&change.next))?;
    keeps_the_operator(state, caller, client_ip, &next).await?;
    let (before, record) = blocking(move || {
        let current = load(&store)?;
        check_revision(&firewall_revision(&current), expected.as_deref())?;
        // Until the new file is durable, either unconfirmed revision can be on disk.
        let (previous, replacing_revision) = if let Some(open) = pending(&store)? {
            check_revision(&firewall_revision(&current), Some(&open.applied_revision))?;
            (open.previous, Some(open.applied_revision))
        } else {
            (current.clone(), None)
        };
        let record = FirewallPendingChange {
            id: Uuid::new_v4().to_string(),
            deadline: now_iso_utc(),
            actor: actor_c,
            principal_id,
            confirmation_owner: binding,
            session_ip,
            replacing_revision,
            applied_revision: firewall_revision(&firewall_policy(next.clone())),
            previous,
            previous_flood: None,
        };
        write_pending(&store, &record)?;
        if let Err(err) = store.save_firewall_state(&next, &MutationOptions::default()) {
            schedule_revert(&recovery, record.id.clone(), &record.deadline);
            return Err(xp(err));
        }
        Ok((current, record))
    })
    .await?;
    let active = apply_pending(state, caller, record, change.action).await?;
    let id = active.id;
    let deadline = active.deadline;
    let store = state.store.clone();
    let ip = client_ip.map(str::to_owned);
    let (mut out, after) =
        blocking(move || Ok((view(&store, &owner, ip.as_deref())?, load(&store)?.rules))).await?;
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

/// Firewall, staged rules, exports and traffic protection share the same recovery barrier.
pub(crate) async fn read(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    op: &str,
) -> Result<Value, ApiError> {
    let _guard = FIREWALL_LOCK.lock().await;
    expire(state).await?;
    // What the host runs beside what is saved; `null` when the host did not answer.
    let observation = match op {
        "export" | "staged" => None,
        _ => Some(
            state
                .forward_agent_json(Some(caller), Method::GET, "/host/firewall/status", None)
                .await
                .unwrap_or(Value::Null),
        ),
    };
    let store = state.store.clone();
    let op = op.to_owned();
    let owner = confirmation_owner(caller)?;
    let db = state.db.clone();
    let mut out = blocking(move || match op.as_str() {
        "flood" => flood_view(&store, Some(&owner), None, db.as_deref()),
        "export" => Ok(export_bundle(&load(&store)?)),
        "staged" => Ok(json!({ "staged": view(&store, &owner, client_ip.as_deref())?["staged"] })),
        _ => view(&store, &owner, client_ip.as_deref()),
    })
    .await?;
    if let Some(observation) = observation {
        out["observation"] = observation;
    }
    Ok(out)
}

/// Serialize each mutation through host application, audit and recovery scheduling.
pub(crate) async fn mutate(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    op: &str,
    params: Value,
) -> Result<(StatusCode, Value), ApiError> {
    // A disconnected HTTP client must not cancel an in-flight save or disarm its timer.
    let guard = FIREWALL_LOCK.lock().await;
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
    let owner = confirmation_owner(caller)?;
    let flood = matches!(op, "flood.update" | "flood.reset");
    // Who is blocked for a while belongs to no saved change, so it waits for none.
    if !matches!(op, "confirm" | "block" | "unblock")
        && let Some(open) = pending(&state.store)?
        && (flood || open.previous_flood.is_some() || open.confirmation_owner != owner)
    {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "confirm the pending firewall change or wait for recovery before changing traffic protection",
        ));
    }
    if flood {
        return Ok((
            StatusCode::OK,
            flood_change(state, caller, ip, &body, op == "flood.reset").await?,
        ));
    }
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
            let binding = owner.clone();
            let confirmed = blocking(move || {
                let Some(record) =
                    pending(&store)?.filter(|p| p.id == id_c && !deadline_passed(&p.deadline))
                else {
                    return Ok(None);
                };
                if record.principal_id.is_empty() || record.confirmation_owner != binding {
                    return Err(owner_error());
                }
                let revision = if record.previous_flood.is_some() {
                    flood_revision(&flood_policy(&store)?)
                } else {
                    firewall_revision(&load(&store)?)
                };
                check_revision(&revision, Some(&record.applied_revision))?;
                store.server_settings().remove(PENDING_REL).map_err(xp)?;
                Ok(Some(kind(&record)))
            })
            .await?;
            let Some(change_kind) = confirmed else {
                return Err(ApiError::unchanged(
                    ErrorCode::NotFound,
                    "no pending firewall change has this id; it was confirmed, reverted or replaced",
                ));
            };
            audit(
                state,
                caller.username(),
                "firewall.change.confirmed",
                json!({ "id": id, "kind": change_kind }),
                true,
            )
            .await;
            let mut out = view(&state.store, &owner, ip)?;
            out["confirmed"] = json!(true);
            ok(out)
        }
        "policy" => {
            reject_unknown(&body, &["enabled", "blockPing", "expectedRevision"])?;
            // What the body leaves out stays as it is.
            let flag = |field: &str, kept: bool| match body.get(field) {
                None => Ok(kept),
                Some(value) => value
                    .as_bool()
                    .ok_or_else(|| invalid("enabled and blockPing must be booleans")),
            };
            let enabled = flag("enabled", current.enabled)?;
            let block_ping = flag("blockPing", current.block_ping)?;
            let change = Change {
                action: "firewall.policy.updated",
                next: FirewallState {
                    enabled,
                    block_ping,
                    ..current
                },
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "doors.update" => {
            reject_unknown(&body, &["mode", "sources", "expectedRevision"])?;
            let id = params["id"].as_str().unwrap_or_default().to_owned();
            let door: FirewallDoor = serde_json::from_value(json!({
                "mode": body["mode"], "sources": body.get("sources").unwrap_or(&json!([])),
            }))
            .map_err(|_| invalid("a door needs a mode, open, chosen or closed, and its sources"))?;
            let mut next = current;
            next.doors.insert(id, door);
            let change = Change {
                action: "firewall.doors.updated",
                next,
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "countries.update" | "countries.clear" => {
            reject_unknown(&body, &["mode", "scope", "codes", "expectedRevision"])?;
            let countries: Option<CountryPolicy> = if op == "countries.clear" {
                None
            } else {
                let policy = json!({
                    "mode": body["mode"], "scope": body["scope"], "codes": body["codes"],
                });
                Some(serde_json::from_value(policy).map_err(|_| {
                    invalid("countries need a mode, block or allow, a scope, sign-in or sites, and codes")
                })?)
            };
            let change = Change {
                action: "firewall.countries.updated",
                next: FirewallState {
                    countries,
                    ..current
                },
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "trusted" => {
            reject_unknown(&body, &["addresses", "expectedRevision"])?;
            let trusted: Vec<String> = serde_json::from_value(body["addresses"].clone())
                .map_err(|_| invalid("addresses must be a list of addresses and networks"))?;
            let change = Change {
                action: "firewall.trusted.updated",
                next: FirewallState { trusted, ..current },
                rule_id: None,
            };
            ok(apply(state, caller, ip, expected_revision(&body, false)?, change).await?)
        }
        "attack.start" => {
            reject_unknown(&body, &["minutes", "checkVisitors", "openSites"])?;
            let minutes = match body.get("minutes") {
                None | Some(Value::Null) => 60,
                Some(v) => v
                    .as_i64()
                    .filter(|m| (5..=ATTACK_MAX_MINUTES).contains(m))
                    .ok_or_else(|| invalid(format!("minutes must be 5 to {ATTACK_MAX_MINUTES}")))?,
            };
            let check_visitors = match body.get("checkVisitors") {
                None | Some(Value::Null) => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("checkVisitors must be a boolean"))?,
            };
            let open_sites = match body.get("openSites") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|_| invalid("openSites must be a list of site names"))?,
            };
            let started_ms = now_ms();
            let mode = AttackMode {
                started_ms,
                until_ms: started_ms + minutes * 60_000,
                actor: caller.username().to_owned(),
                check_visitors,
                secret: hex::encode(rand::random::<[u8; 32]>()),
                open_sites,
            };
            state.store.save_attack_mode(&mode).map_err(xp)?;
            let detail = attack_view(&mode);
            if let Err(err) = attack_changed(state, caller, "firewall.attack.started", detail).await
            {
                // Nothing runs that the server did not take: the usual limits stay.
                state.store.end_attack_mode().map_err(xp)?;
                apply_on_host(state, caller.principal_id()).await.ok();
                return Err(err);
            }
            ok(flood_view(&state.store, Some(&owner), None, None)?)
        }
        "block" => {
            reject_unknown(&body, &["addresses", "hours"])?;
            let addresses: Vec<String> = serde_json::from_value(body["addresses"].clone())
                .map_err(|_| invalid("addresses must be a list of IP addresses"))?;
            // A command or a token works from no page to lose.
            if let Some(ip) = ip.filter(|_| caller.session_id.is_some())
                && addresses.iter().any(|a| same_visitor(a, ip))
            {
                return Err(shuts_you_out(ip));
            }
            let asked = json!({
                "addresses": addresses, "hours": body.get("hours").unwrap_or(&json!(24)),
            });
            let path = "/host/firewall/bans";
            on_blocks(state, caller, path, "firewall.address.blocked", asked).await
        }
        "unblock" => {
            let path = "/host/firewall/bans/unban";
            on_blocks(state, caller, path, "firewall.address.unblocked", body).await
        }
        "attack.stop" => {
            reject_unknown(&body, &[])?;
            state.store.end_attack_mode().map_err(xp)?;
            attack_changed(state, caller, "firewall.attack.ended", json!({})).await?;
            ok(flood_view(&state.store, Some(&owner), None, None)?)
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
            let mut rules = current.rules.clone();
            rules.insert(pos, rule);
            let change = Change {
                action: "firewall.rule.created",
                next: FirewallState { rules, ..current },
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
                next: FirewallState { rules, ..current },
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
            let mut rules = current.rules.clone();
            let rule = rules.remove(from);
            rules.insert(to, rule);
            let change = Change {
                action: "firewall.rule.moved",
                next: FirewallState { rules, ..current },
                rule_id: Some(id.to_owned()),
            };
            ok(apply(state, caller, ip, expected_revision(&body, true)?, change).await?)
        }
        "rules.order" => {
            reject_unknown(&body, &["ids", "expectedRevision"])?;
            let ids: Vec<String> = serde_json::from_value(body["ids"].clone())
                .map_err(|_| invalid("ids must be a list of rule ids"))?;
            let mut left = current.rules.clone();
            let mut rules = Vec::with_capacity(left.len());
            for id in &ids {
                let at = left.iter().position(|r| &r.id == id);
                rules
                    .push(left.remove(at.ok_or_else(|| invalid("ids must name every rule once"))?));
            }
            if !left.is_empty() {
                return Err(invalid("ids must name every rule once"));
            }
            let change = Change {
                action: "firewall.rules.ordered",
                next: FirewallState { rules, ..current },
                rule_id: None,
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
            let rules = current
                .rules
                .iter()
                .filter(|r| r.id != id)
                .cloned()
                .collect();
            let change = Change {
                action: "firewall.rule.deleted",
                next: FirewallState { rules, ..current },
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
                let next = FirewallState {
                    rules: rules.clone(),
                    prefix_lists: lists,
                    ..current.clone()
                };
                let errors: Vec<String> = validate_next(&state.store, &next_of(&next))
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
                next: FirewallState {
                    rules,
                    prefix_lists: lists,
                    ..current
                },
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
                next: FirewallState {
                    rules,
                    prefix_lists: lists,
                    ..current
                },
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
            let mut next = current;
            next.rules.retain(|r| r.list.as_deref() != Some(name));
            next.prefix_lists.retain(|l| l.name != name);
            let change = Change {
                action: "firewall.prefix_list.deleted",
                next,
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
            let next = FirewallState {
                rules,
                prefix_lists: lists,
                ..current
            };
            let valid = validate_next(&state.store, &next_of(&next))?;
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
            ok(view(&state.store, &owner, ip)?)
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
            ok(view(&state.store, &owner, ip)?)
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
                next: FirewallState {
                    rules: draft.rules,
                    prefix_lists: draft.prefix_lists,
                    ..current
                },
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
