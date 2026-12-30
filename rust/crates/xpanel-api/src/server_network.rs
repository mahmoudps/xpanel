//! WHM network and server settings: the panel TLS policy, remote service IPs, the server profile
//! with its DNS and FTP selection, the panel job schedule and trusted proxies. Each is one
//! revision-bound file in the server scope. A host change is saved, applied by the agent (one
//! generation, its config tests and their rollback) and the saved file is restored when the host
//! refused it, so the saved setting is always the one running.

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::server_roles::{
    ServerRoleState, effective_roles, profile_roles, role_changes, validate_server_roles,
};
use xpanel_os::validate::{
    RemoteServiceIps, cidr_contains, parse_cidr, parse_ip, validate_remote_service_ips,
};
use xpanel_os::web::{
    PanelTlsPolicy, TrustedProxyPolicy, parse_trusted_proxy_policy, validate_panel_tls_policy,
};
use xpanel_state::MutationOptions;
use xpanel_state::backup_cron::BackupCron;
use xpanel_state::types::{IpOwnerKind, IpRole, ServerIpEntry};
use xpanel_state::update_policy;
use xpanel_state::validate::panel_config_revision;
use xpanel_state::validate::{validate_ip_pool, validate_server_ip_entry};
use xpanel_state::{StateStore, now_iso_utc};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const PANEL_TLS: &str = "panel-tls.json";
const REMOTE_IPS: &str = "remote-service-ips.json";
const ROLES: &str = "service-roles.json";
pub(crate) const MAINTENANCE: &str = update_policy::SCHEDULE_FILE;
const TRUSTED: &str = "trusted-proxies.json";
/// The applied trusted-proxy policy the generation renders; the saved one is a draft until then.
const TRUSTED_ACTIVE: &str = "trusted-proxies-active.json";
const BACKUP_SCHEDULE: &str = xpanel_state::paths::BACKUP_SCHEDULE_FILE;
/// Roles whose daemons the generation starts and stops; the others are saved for the profile.
const HOST_SWITCHED_ROLES: [&str; 2] = ["dns", "ftp"];

/// One settings change at a time in this process: save, apply and restore never interleave.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn xp(err: XpanelError) -> ApiError {
    ApiError::from_xpanel(err)
}

fn invalid(msg: impl Into<String>) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, msg)
}

fn revision(namespace: &str, raw: Option<&Value>) -> String {
    panel_config_revision(namespace, raw.unwrap_or(&Value::Null))
}

/// The body names exactly `required`, plus any of `optional`.
fn exact_keys(body: &Value, required: &[&str], optional: &[&str]) -> Result<(), ApiError> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object body is required"))?;
    let known = |k: &str| required.contains(&k) || optional.contains(&k);
    if obj.keys().any(|k| !known(k)) || required.iter().any(|k| !obj.contains_key(*k)) {
        let mut all = required.to_vec();
        all.extend_from_slice(optional);
        return Err(invalid(format!("accepted fields: {}", all.join(", "))));
    }
    Ok(())
}

fn expected_revision(body: &Value) -> Result<String, ApiError> {
    body.get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| invalid("the exact observed revision is required"))
}

fn stale(what: &str) -> ApiError {
    ApiError::unchanged(
        ErrorCode::Conflict,
        format!("the {what} changed since it was loaded; reload and try again"),
    )
}

/// A saved file that fails its validator is refused, never replaced by defaults.
fn read_saved<T: serde::de::DeserializeOwned>(
    store: &StateStore,
    rel: &str,
    check: impl Fn(&T) -> xpanel_core::Result<T>,
) -> xpanel_core::Result<(Option<Value>, Option<T>)> {
    let Some(raw) = store.server_settings().read_value_if_exists(rel)? else {
        return Ok((None, None));
    };
    let parsed = serde_json::from_value::<T>(raw.clone())
        .ok()
        .and_then(|v| check(&v).ok())
        .ok_or_else(|| {
            let mut e = XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the saved setting is invalid; restore it before changing it",
            );
            e.detail
                .insert("reason".to_owned(), json!("server_setting_invalid"));
            e
        })?;
    Ok((Some(raw), Some(parsed)))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "settings worker failed"))?
}

async fn audit(state: &AppState, caller: &CallerContext, action: &str, detail: Value) {
    let detail = detail
        .as_object()
        .map(|m| m.clone().into_iter().collect())
        .unwrap_or_default();
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: format!("server:{}", action.split('.').nth(1).unwrap_or("settings")),
                detail,
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

/// Writes `next` at `rel` when `expected` is its revision under `namespace`, applies the
/// generation and restores the previous file when the host refused it. Answers the new revision.
async fn save_and_apply(
    state: &AppState,
    caller: &CallerContext,
    rel: &'static str,
    namespace: &'static str,
    expected: String,
    next: Value,
    what: &'static str,
) -> Result<String, ApiError> {
    let store = state.store.clone();
    let saved = next.clone();
    let previous = blocking(move || {
        let raw = store
            .server_settings()
            .read_value_if_exists(rel)
            .map_err(xp)?;
        if revision(namespace, raw.as_ref()) != expected {
            return Err(stale(what));
        }
        store
            .server_settings()
            .write_json(rel, &saved)
            .map_err(xp)?;
        Ok(raw)
    })
    .await?;
    if let Err(mut err) = state
        .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
        .await
    {
        let store = state.store.clone();
        let restored = blocking(move || {
            match &previous {
                Some(v) => store.server_settings().write_json(rel, v),
                None => store.server_settings().remove(rel),
            }
            .map_err(xp)
        })
        .await
        .is_ok();
        err.message = format!(
            "The server refused this change; the previous setting stays saved and running: {}",
            err.message
        );
        err.detail
            .insert("stateChanged".to_owned(), json!(!restored));
        err.detail.insert("rolledBack".to_owned(), json!(restored));
        return Err(err);
    }
    Ok(revision(namespace, Some(&next)))
}

// ---- cPanel Web Services Configuration (panel TLS) -----------------------------------------

/// `GET /api/server/panel-tls`: `{ revision, saved, policy }`.
pub(crate) fn panel_tls_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let (raw, policy) = read_saved(store, PANEL_TLS, validate_panel_tls_policy)?;
    Ok(json!({
        "revision": revision("panel-tls", raw.as_ref()),
        "saved": raw.is_some(),
        "policy": policy.unwrap_or_default(),
    }))
}

async fn panel_tls_put(
    state: &AppState,
    caller: &CallerContext,
    body: &Value,
) -> Result<Value, ApiError> {
    exact_keys(body, &["protocols", "ciphers", "expectedRevision"], &[])?;
    let policy: PanelTlsPolicy = serde_json::from_value(json!({
        "protocols": body["protocols"],
        "ciphers": body["ciphers"],
    }))
    .map_err(|_| invalid("protocols must be a list and ciphers a string"))?;
    let policy = validate_panel_tls_policy(&policy).map_err(xp)?;
    let revision = save_and_apply(
        state,
        caller,
        PANEL_TLS,
        "panel-tls",
        expected_revision(body)?,
        json!(policy),
        "panel TLS policy",
    )
    .await?;
    audit(
        state,
        caller,
        "server.panel_tls.saved",
        json!({ "protocols": policy.protocols }),
    )
    .await;
    Ok(json!({ "revision": revision, "saved": true, "policy": policy }))
}

// ---- Remote Service IPs ----------------------------------------------------------------------

/// `GET /api/server/remote-service-ips`: `{ lists: { smtp, nameservers } }`.
pub(crate) fn remote_ips_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let (_, lists) = read_saved(store, REMOTE_IPS, validate_remote_service_ips)?;
    Ok(json!({ "lists": lists.unwrap_or_default() }))
}

async fn remote_ips_put(
    state: &AppState,
    caller: &CallerContext,
    body: &Value,
) -> Result<Value, ApiError> {
    exact_keys(body, &["smtp", "nameservers"], &[])?;
    let lists: RemoteServiceIps = serde_json::from_value(body.clone())
        .map_err(|_| invalid("smtp and nameservers must be lists of addresses"))?;
    let lists = validate_remote_service_ips(&lists).map_err(xp)?;
    let store = state.store.clone();
    let current = blocking(move || {
        Ok(revision(
            "remote-service-ips",
            store
                .server_settings()
                .read_value_if_exists(REMOTE_IPS)
                .map_err(xp)?
                .as_ref(),
        ))
    })
    .await?;
    save_and_apply(
        state,
        caller,
        REMOTE_IPS,
        "remote-service-ips",
        current,
        json!(lists),
        "remote service IPs",
    )
    .await?;
    audit(
        state,
        caller,
        "server.remote_service_ips.saved",
        json!({ "smtp": lists.smtp.len(), "nameservers": lists.nameservers.len() }),
    )
    .await;
    let dns = transfer_state(state, caller, &lists.nameservers).await;
    Ok(json!({ "lists": lists, "reconcile": { "status": "applied" }, "dns": dns }))
}

/// Whether the running PowerDNS lets the saved nameservers transfer zones, as the host read it.
async fn transfer_state(state: &AppState, caller: &CallerContext, nameservers: &[String]) -> Value {
    if nameservers.is_empty() {
        return json!({ "state": "applied" });
    }
    let observed = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            "/host/security-tools/dns-cluster",
            None,
        )
        .await
        .unwrap_or_default();
    let admitted = |n: &String| {
        observed["observation"]["nameservers"]
            .as_array()
            .is_some_and(|l| {
                l.iter()
                    .any(|r| r["network"] == json!(n) && r["transferAllowed"] == json!(true))
            })
    };
    if nameservers.iter().all(admitted) {
        return json!({ "state": "applied" });
    }
    json!({
        "state": "unavailable",
        "reason": "zone_transfers_not_running",
        "message": "the nameservers are saved, but the running PowerDNS does not let them transfer zones",
    })
}

// ---- Server Profile, DNS and FTP server selection ------------------------------------------

fn roles_of(store: &StateStore) -> xpanel_core::Result<(Option<Value>, ServerRoleState)> {
    let (raw, roles) = read_saved(store, ROLES, validate_server_roles)?;
    Ok((raw, roles.unwrap_or_default()))
}

fn profiles() -> Value {
    let mut out = serde_json::Map::new();
    for id in ["full", "dns-only", "mail-only", "database"] {
        if let Some((enabled, optional)) = profile_roles(id) {
            out.insert(
                id.to_owned(),
                json!({ "enabled": enabled, "optional": optional }),
            );
        }
    }
    Value::Object(out)
}

/// `GET /api/server/role-profile` and `/api/server/service-selection`.
pub(crate) fn roles_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let (raw, roles) = roles_of(store)?;
    Ok(json!({
        "revision": revision("server-roles", raw.as_ref()),
        "state": roles,
        "effective": effective_roles(&roles),
        "profiles": profiles(),
    }))
}

fn changes_json(changes: &[(&str, &str)]) -> Value {
    changes
        .iter()
        .map(|(role, change)| json!({ "role": role, "change": change }))
        .collect()
}

/// Accounts keep sites, mail and databases: a role they use is not stopped under them.
fn assert_roles_free(store: &StateStore, changes: &[(&str, &str)]) -> Result<(), ApiError> {
    let blocked: Vec<&str> = changes
        .iter()
        .filter(|(r, c)| *c == "disable" && matches!(*r, "web" | "mail" | "mysql"))
        .map(|(r, _)| *r)
        .collect();
    let accounts = store.list_stored_accounts(None).map_err(xp)?;
    if !blocked.is_empty() && !accounts.is_empty() {
        let mut err = ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            if accounts.iter().all(|a| a.trash.is_some()) {
                "accounts in the Trash use these roles; delete them permanently first"
            } else {
                "hosted accounts use these roles; move or remove them first"
            },
        );
        err.detail.insert("reason".to_owned(), json!("role_in_use"));
        err.detail.insert("roles".to_owned(), json!(blocked));
        return Err(err);
    }
    Ok(())
}

fn next_roles(
    current: &ServerRoleState,
    body: &Value,
    selection: bool,
) -> Result<ServerRoleState, ApiError> {
    let text = |k: &str| {
        body.get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("{k} must be a string")))
    };
    let next = if selection {
        ServerRoleState {
            dns_server: text("dnsServer")?,
            ftp_server: text("ftpServer")?,
            ..current.clone()
        }
    } else {
        ServerRoleState {
            profile: text("profile")?,
            optional: serde_json::from_value(body["optional"].clone())
                .map_err(|_| invalid("optional must be a list of roles"))?,
            ..current.clone()
        }
    };
    validate_server_roles(&next).map_err(xp)
}

/// `POST /api/server/role-profile/review`: the role changes a profile would make.
pub(crate) fn roles_review(store: &StateStore, body: &Value) -> Result<Value, ApiError> {
    exact_keys(body, &["profile", "optional"], &[])?;
    let (raw, current) = roles_of(store).map_err(xp)?;
    let next = next_roles(&current, body, false)?;
    let changes = role_changes(&current, &next);
    // Reviewing the saved selection is a valid question with an empty answer, not a bad request.
    let no_changes = changes.is_empty() && current == next;
    if !no_changes {
        assert_roles_free(store, &changes)?;
    }
    Ok(json!({
        "revision": revision("server-roles", raw.as_ref()),
        "changes": changes_json(&changes),
        "effective": effective_roles(&next),
        "noChanges": no_changes,
    }))
}

async fn roles_put(
    state: &AppState,
    caller: &CallerContext,
    body: &Value,
    selection: bool,
) -> Result<Value, ApiError> {
    if selection {
        exact_keys(body, &["dnsServer", "ftpServer", "expectedRevision"], &[])?;
    } else {
        exact_keys(body, &["profile", "optional", "expectedRevision"], &[])?;
    }
    let expected = expected_revision(body)?;
    let store = state.store.clone();
    let body_c = body.clone();
    let next = blocking(move || {
        let (_, current) = roles_of(&store).map_err(xp)?;
        let next = next_roles(&current, &body_c, selection)?;
        let changes = role_changes(&current, &next);
        if changes.is_empty() && current == next {
            let mut err = invalid("this is the current configuration");
            err.detail.insert("reason".to_owned(), json!("NO_CHANGES"));
            return Err(err);
        }
        assert_roles_free(&store, &changes)?;
        Ok((current, next))
    })
    .await?;
    let (current, next) = next;
    let revision = save_and_apply(
        state,
        caller,
        ROLES,
        "server-roles",
        expected,
        json!(next),
        "server profile",
    )
    .await?;
    let changes = role_changes(&current, &next);
    audit(
        state,
        caller,
        "server.roles.saved",
        json!({ "profile": next.profile, "changes": changes_json(&changes) }),
    )
    .await;
    let (applied, saved_only): (Vec<_>, Vec<_>) = changes
        .iter()
        .partition(|(role, _)| HOST_SWITCHED_ROLES.contains(role));
    Ok(json!({
        "revision": revision,
        "state": next,
        "effective": effective_roles(&next),
        "profiles": profiles(),
        "changes": changes_json(&changes),
        "applied": changes_json(&applied.into_iter().copied().collect::<Vec<_>>()),
        // Their daemons are switched from Service Manager; the profile records the intent.
        "savedOnly": changes_json(&saved_only.into_iter().copied().collect::<Vec<_>>()),
    }))
}

// ---- Configure cPanel Cron Jobs (panel job schedule) ---------------------------------------

/// The saved panel job schedule: exactly a valid updater time.
pub(crate) fn is_valid_maintenance_file(raw: &Value) -> bool {
    raw.as_object().is_some_and(|o| o.len() == 1)
        && raw["updater"]
            .as_str()
            .is_some_and(|u| validate_schedule(u).is_ok())
}

/// Five cron fields; cPanel documents weekdays 0 to 6 and refuses 7.
fn validate_schedule(raw: &str) -> Result<String, ApiError> {
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let weekday_seven = text.split(' ').nth(4).is_some_and(|w| {
        w.split(',').any(|item| {
            item.split('/')
                .next()
                .unwrap_or("")
                .split('-')
                .any(|p| p == "7")
        })
    });
    if BackupCron::parse(&text).is_none() || weekday_seven {
        let mut err = invalid(
            "a schedule is five cron fields: minute 0-59, hour 0-23, day 1-31, month 1-12, weekday 0-6",
        );
        err.detail
            .insert("reason".to_owned(), json!("schedule_invalid"));
        return Err(err);
    }
    Ok(text)
}

/// cPanel warns when a nightly job would run more than once per day.
fn more_than_daily(cron: &str) -> bool {
    let mut f = cron.split_whitespace();
    let digits =
        |s: Option<&str>| s.is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
    !(digits(f.next()) && digits(f.next()))
}

fn maintenance_payload(rev: String, updater: &str, backup: Option<&str>) -> Value {
    json!({
        "revision": rev,
        "updater": updater,
        "backup": backup,
        "moreThanDaily": {
            "updater": more_than_daily(updater),
            "backup": backup.is_some_and(more_than_daily),
        },
    })
}

/// `GET /api/server/maintenance-schedule`: `{ revision, updater, backup, moreThanDaily }`.
pub(crate) fn maintenance_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw = store.server_settings().read_value_if_exists(MAINTENANCE)?;
    let updater = raw
        .as_ref()
        .and_then(|v| v.get("updater"))
        .and_then(Value::as_str)
        .unwrap_or(update_policy::DEFAULT_SCHEDULE)
        .to_owned();
    let backup = store
        .server_settings()
        .read_value_if_exists(BACKUP_SCHEDULE)?
        .and_then(|v| v.get("cron").and_then(Value::as_str).map(str::to_owned));
    Ok(maintenance_payload(
        revision("maintenance-schedule", raw.as_ref()),
        &updater,
        backup.as_deref(),
    ))
}

/// Saves the updater time and, when given, the cron of the saved backup schedule; neither is a
/// host file, so nothing is applied.
fn maintenance_put(store: &StateStore, body: &Value) -> Result<Value, ApiError> {
    exact_keys(body, &["updater", "expectedRevision"], &["backup"])?;
    let expected = expected_revision(body)?;
    let updater = validate_schedule(
        body["updater"]
            .as_str()
            .ok_or_else(|| invalid("updater must be a string"))?,
    )?;
    let backup = match body.get("backup") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) => Some(validate_schedule(c)?),
        Some(_) => return Err(invalid("backup must be a schedule or null")),
    };
    let raw = store
        .server_settings()
        .read_value_if_exists(MAINTENANCE)
        .map_err(xp)?;
    if revision("maintenance-schedule", raw.as_ref()) != expected {
        return Err(stale("panel job schedule"));
    }
    if let Some(cron) = &backup {
        if store
            .server_settings()
            .read_value_if_exists(BACKUP_SCHEDULE)
            .map_err(xp)?
            .is_none()
        {
            let mut err = ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "save a backup configuration first; its schedule is edited here once it exists",
            );
            err.detail
                .insert("reason".to_owned(), json!("backup_schedule_not_saved"));
            return Err(err);
        }
        let mut schedule = store.server_settings().get_backup_schedule().map_err(xp)?;
        schedule.cron = Some(cron.clone());
        store
            .server_settings()
            .save_backup_schedule(&schedule)
            .map_err(xp)?;
    }
    let next = json!({ "updater": updater });
    store
        .server_settings()
        .write_json(MAINTENANCE, &next)
        .map_err(xp)?;
    maintenance_view(store).map_err(xp).map(|mut v| {
        v["revision"] = json!(revision("maintenance-schedule", Some(&next)));
        v
    })
}

// ---- Trusted proxies -------------------------------------------------------------------------

fn trusted_saved(
    store: &StateStore,
) -> xpanel_core::Result<(Option<Value>, Option<TrustedProxyPolicy>)> {
    let Some(raw) = store.server_settings().read_value_if_exists(TRUSTED)? else {
        return Ok((None, None));
    };
    let policy = raw
        .get("policy")
        .cloned()
        .and_then(|p| serde_json::from_value::<TrustedProxyPolicy>(p).ok())
        .and_then(|p| parse_trusted_proxy_policy(&p, &[]).ok())
        .filter(|_| raw.get("version").and_then(Value::as_u64) == Some(1));
    Ok((Some(raw), policy))
}

/// The host's report of the real-IP rules nginx loaded; unavailable without the agent.
async fn trusted_observation(state: &AppState, caller: &CallerContext) -> Value {
    match state
        .forward_agent_json(Some(caller), Method::GET, "/host/trusted-proxies", None)
        .await
    {
        Ok(v) if v.get("state").and_then(Value::as_str) == Some("read") => v,
        Ok(v) => json!({
            "state": "unavailable",
            "active": Value::Null,
            "activation": "unavailable",
            "reason": v.get("reason").cloned().unwrap_or(json!("host_unverified")),
        }),
        Err(_) => json!({
            "state": "unavailable",
            "active": Value::Null,
            "activation": "unavailable",
            "reason": "host_agent_unavailable",
        }),
    }
}

/// `GET /api/server/trusted-proxies`.
pub(crate) async fn trusted_view(
    state: &AppState,
    caller: &CallerContext,
) -> Result<Value, ApiError> {
    let store = state.store.clone();
    let (raw, policy, active) = blocking(move || {
        let (raw, policy) = trusted_saved(&store).map_err(xp)?;
        let active = store
            .server_settings()
            .read_value_if_exists(TRUSTED_ACTIVE)
            .map_err(xp)?;
        Ok((raw, policy, active))
    })
    .await?;
    let saved_revision = revision("trusted-proxies", raw.as_ref());
    let applied = active
        .as_ref()
        .and_then(|a| a.get("savedRevision"))
        .and_then(Value::as_str)
        == Some(saved_revision.as_str());
    Ok(json!({
        "state": match (&raw, &policy) {
            (None, _) => "default",
            (Some(_), Some(_)) => "saved",
            (Some(_), None) => "invalid",
        },
        "policy": if raw.is_none() { json!(TrustedProxyPolicy::default()) } else { json!(policy) },
        "updatedAt": raw.as_ref().and_then(|r| r.get("updatedAt")).cloned().unwrap_or(Value::Null),
        "revision": saved_revision,
        "observation": trusted_observation(state, caller).await,
        "application": if applied { "applied" } else { "saved_only" },
    }))
}

/// Whether nginx takes the visitor's address from the server at `ip`: `None` when the host did not
/// say which rules it loaded.
pub(crate) async fn trusts(state: &AppState, caller: &CallerContext, ip: &str) -> Option<bool> {
    let view = trusted_view(state, caller).await.ok()?;
    if view["observation"]["state"] != "read" {
        return None;
    }
    let ip = ip.parse().ok()?;
    let saved = view["policy"]["cidrs"].as_array().into_iter().flatten();
    Some(
        view["application"] == "applied"
            && saved
                .filter_map(Value::as_str)
                .any(|cidr| crate::session::cidr_contains(cidr, ip)),
    )
}

/// The current management client may never become a trusted proxy: its own requests would
/// then be attributed to whatever address it claims.
fn assert_client_outside(
    policy: &TrustedProxyPolicy,
    client_ip: Option<&str>,
) -> Result<(), ApiError> {
    if policy.cidrs.is_empty() {
        return Ok(());
    }
    let client = client_ip.and_then(parse_ip).ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the actual management client address could not be verified",
        )
    })?;
    if policy
        .cidrs
        .iter()
        .filter_map(|c| parse_cidr(c))
        .any(|c| cidr_contains(c, client))
    {
        return Err(invalid(
            "the actual management client cannot become a trusted proxy",
        ));
    }
    Ok(())
}

async fn trusted_put(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<&str>,
    body: &Value,
) -> Result<Value, ApiError> {
    exact_keys(body, &["policy", "expectedRevision"], &[])?;
    let expected = expected_revision(body)?;
    let requested: TrustedProxyPolicy = serde_json::from_value(body["policy"].clone())
        .map_err(|_| invalid("policy must be { cidrs, header }"))?;
    let locals: Vec<String> = if requested.cidrs.is_empty() {
        Vec::new()
    } else {
        let host = state
            .forward_agent_json(Some(caller), Method::GET, "/host/addresses", None)
            .await
            .map_err(|_| {
                ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "local interface safety inventory is unavailable",
                )
            })?;
        serde_json::from_value(host["addresses"].clone()).unwrap_or_default()
    };
    if !requested.cidrs.is_empty() && locals.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "local interface safety inventory is unavailable",
        ));
    }
    let policy = parse_trusted_proxy_policy(&requested, &locals).map_err(xp)?;
    assert_client_outside(&policy, client_ip)?;
    let store = state.store.clone();
    let record = json!({ "version": 1, "policy": policy, "updatedAt": now_iso_utc() });
    blocking(move || {
        let raw = store
            .server_settings()
            .read_value_if_exists(TRUSTED)
            .map_err(xp)?;
        if revision("trusted-proxies", raw.as_ref()) != expected {
            return Err(stale("trusted proxy policy"));
        }
        store
            .server_settings()
            .write_json_with_mode(TRUSTED, &record, 0o640)
            .map_err(xp)
    })
    .await?;
    audit(
        state,
        caller,
        "server.trusted_proxies.saved",
        json!({ "cidrs": policy.cidrs.len(), "application": "saved_only" }),
    )
    .await;
    trusted_view(state, caller).await
}

async fn trusted_apply(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<&str>,
    body: &Value,
) -> Result<Value, ApiError> {
    exact_keys(body, &["expectedRevision", "expectedActiveRevision"], &[])?;
    let expected = expected_revision(body)?;
    let expected_active = body["expectedActiveRevision"]
        .as_str()
        .ok_or_else(|| invalid("the exact observed active revision is required"))?
        .to_owned();
    let store = state.store.clone();
    let (raw, policy) = blocking(move || trusted_saved(&store).map_err(xp)).await?;
    let policy = policy.ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "a valid saved proxy policy is required",
        )
    })?;
    let saved_revision = revision("trusted-proxies", raw.as_ref());
    if saved_revision != expected {
        return Err(stale("trusted proxy policy"));
    }
    let observed = trusted_observation(state, caller).await;
    let active_revision = observed["active"]["revision"].as_str().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the host's active proxy configuration could not be read",
        )
    })?;
    if active_revision != expected_active {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "active proxy configuration changed; reload before applying",
        ));
    }
    assert_client_outside(&policy, client_ip)?;
    let active = json!({
        "version": 1,
        "policy": policy,
        "savedRevision": saved_revision,
        "appliedAt": now_iso_utc(),
    });
    let store = state.store.clone();
    let current = blocking(move || {
        Ok(revision(
            "trusted-proxies-active",
            store
                .server_settings()
                .read_value_if_exists(TRUSTED_ACTIVE)
                .map_err(xp)?
                .as_ref(),
        ))
    })
    .await?;
    save_and_apply(
        state,
        caller,
        TRUSTED_ACTIVE,
        "trusted-proxies-active",
        current,
        active,
        "active proxy policy",
    )
    .await?;
    let after = trusted_observation(state, caller).await;
    if after["active"]["policy"] != json!(policy) {
        let mut err = ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the host did not report the applied proxy policy; review the web server",
        );
        err.detail.insert("stateChanged".to_owned(), json!(true));
        err.detail
            .insert("verificationRequired".to_owned(), json!(true));
        return Err(err);
    }
    audit(
        state,
        caller,
        "server.trusted_proxies.applied",
        json!({ "cidrs": policy.cidrs.len() }),
    )
    .await;
    Ok(json!({
        "active": after["active"],
        "savedRevision": saved_revision,
        "stateChanged": true,
        "verificationRequired": false,
    }))
}

// ---- Rebuild the IP pool -------------------------------------------------------------------------

/// Loopback, link-local, unspecified and multicast addresses never serve sites.
fn hosting_address(raw: &str) -> bool {
    match raw.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            !(v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_multicast())
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            !(v6.is_loopback()
                || v6.is_unicast_link_local()
                || v6.is_unspecified()
                || v6.is_multicast())
        }
        Err(_) => false,
    }
}

/// Gives a new server its primary shared IPv4, the address it sends from by default, when the pool
/// has none: accounts take it as their address. A pool that has one is left as the owner set it.
pub(crate) async fn ensure_primary_ipv4(
    state: &AppState,
    caller: &CallerContext,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    let pool = blocking(move || store.get_ip_pool().map_err(xp)).await?;
    if pool.iter().any(|e| e.version == 4 && e.is_primary) {
        return Ok(());
    }
    let host = state
        .forward_agent_json(Some(caller), Method::GET, "/host/addresses", None)
        .await?;
    let Some(address) = primary_ipv4_candidate(&host) else {
        return Ok(());
    };
    let interface = host["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["address"].as_str() == Some(address.as_str()));
    let entry = ServerIpEntry {
        id: uuid::Uuid::new_v4().to_string(),
        address: address.clone(),
        version: 4,
        prefix_length: interface
            .and_then(|i| i["prefixLength"].as_u64())
            .unwrap_or(32)
            .min(32) as u8,
        interface_name: interface
            .and_then(|i| i["interfaceName"].as_str())
            .unwrap_or_default()
            .to_owned(),
        role: IpRole::Shared,
        owner_kind: IpOwnerKind::Root,
        owner_id: None,
        ptr_hostname: None,
        is_primary: true,
        notes: "Primary shared IPv4: the server's default-route address".to_owned(),
        reserved: None,
        public_address: None,
        releasing: None,
    };
    if !hosting_address(&address) || validate_server_ip_entry(&entry).is_err() {
        return Ok(());
    }
    let store = state.store.clone();
    let saved = blocking(move || {
        let mut pool = store.get_ip_pool().map_err(xp)?;
        if pool.iter().any(|e| e.version == 4 && e.is_primary) {
            return Ok(false);
        }
        // An address already listed becomes the primary shared one; otherwise it is added.
        match pool.iter_mut().find(|e| e.address == entry.address) {
            Some(e) => {
                e.is_primary = true;
                e.role = IpRole::Shared;
            }
            None => pool.push(entry),
        }
        validate_ip_pool(&pool).map_err(xp)?;
        store
            .save_ip_pool(&pool, &MutationOptions::default())
            .map_err(xp)?;
        Ok(true)
    })
    .await?;
    if saved {
        state
            .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
            .await?;
        audit(
            state,
            caller,
            "ips.primary_set",
            json!({ "address": address }),
        )
        .await;
    }
    Ok(())
}

/// The default-route IPv4, unless it is private while the host also holds a public IPv4: then the
/// public one, since sites published on a private address are unreachable (outbound NAT through a
/// gateway makes the default route private on such hosts). A host without a way out, as in a closed
/// network or while its own is down, has the one IPv4 it holds.
fn primary_ipv4_candidate(host: &Value) -> Option<String> {
    let private = xpanel_state::account_moves::is_private_address;
    let default = host["defaultIpv4"].as_str();
    if let Some(address) = default.filter(|a| !private(a)) {
        return Some(address.to_owned());
    }
    let held: Vec<&str> = (host["interfaces"].as_array().into_iter().flatten())
        .filter_map(|i| i["address"].as_str())
        .filter(|a| !a.contains(':') && hosting_address(a))
        .collect();
    let public = held.iter().copied().find(|a| !private(a));
    let only = (held.len() == 1).then(|| held[0]);
    public.or(default).or(only).map(str::to_owned)
}

/// `POST /api/ips/rebuild`: every hosting address bound to an interface and missing from the
/// pool joins it as a free root-owned dedicated address.
async fn rebuild_ip_pool(state: &AppState, caller: &CallerContext) -> Result<Value, ApiError> {
    let host = state
        .forward_agent_json(Some(caller), Method::GET, "/host/addresses", None)
        .await?;
    let observed = host["interfaces"].as_array().cloned().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::EngineUnavailable,
            "the host did not report its interface addresses",
        )
    })?;
    let store = state.store.clone();
    let added = blocking(move || {
        let mut pool = store.get_ip_pool().map_err(xp)?;
        let mut added = Vec::new();
        for item in observed.iter().take(4096) {
            let entry = ServerIpEntry {
                id: uuid::Uuid::new_v4().to_string(),
                address: item["address"].as_str().unwrap_or_default().to_owned(),
                version: if item["address"].as_str().unwrap_or_default().contains(':') {
                    6
                } else {
                    4
                },
                prefix_length: item["prefixLength"].as_u64().unwrap_or(0).min(128) as u8,
                interface_name: item["interfaceName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                role: IpRole::Dedicated,
                owner_kind: IpOwnerKind::Root,
                owner_id: None,
                ptr_hostname: None,
                is_primary: false,
                notes: String::new(),
                reserved: None,
                public_address: None,
                releasing: None,
            };
            let Ok(entry) = validate_server_ip_entry(&entry) else {
                continue;
            };
            if !hosting_address(&entry.address) {
                continue;
            }
            if validate_ip_pool(std::slice::from_ref(&entry)).is_err()
                || pool.iter().any(|e| e.address == entry.address)
            {
                continue;
            }
            pool.push(entry.clone());
            added.push(entry);
        }
        if !added.is_empty() {
            store
                .save_ip_pool(&pool, &MutationOptions::default())
                .map_err(xp)?;
        }
        Ok(added)
    })
    .await?;
    if !added.is_empty() {
        state
            .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
            .await?;
    }
    audit(
        state,
        caller,
        "ips.pool_rebuilt",
        json!({ "added": added.iter().map(|e| e.address.clone()).collect::<Vec<_>>() }),
    )
    .await;
    Ok(
        json!({ "added": added, "reconcile": { "status": if added.is_empty() { "unchanged" } else { "applied" } } }),
    )
}

// ---- Dispatch ---------------------------------------------------------------------------------

/// `POST /api/server/role-profile/review`.
pub(crate) async fn review(state: &AppState, body: Value) -> Result<Value, ApiError> {
    let store = state.store.clone();
    blocking(move || roles_review(&store, &body)).await
}

/// Every mutation of this workspace; `client_ip` is the request's own socket-derived address.
pub(crate) async fn mutate(
    state: &AppState,
    caller: &CallerContext,
    op: &str,
    body: Value,
    client_ip: Option<&str>,
) -> Result<Value, ApiError> {
    let _guard = LOCK.lock().await;
    match op {
        "server.ops.panel_tls.put" => panel_tls_put(state, caller, &body).await,
        "server.remote_service_ips.put" => remote_ips_put(state, caller, &body).await,
        "server.ops.role_profile.put" => roles_put(state, caller, &body, false).await,
        "server.ops.service_selection.put" => roles_put(state, caller, &body, true).await,
        "server.ops.maintenance_schedule.put" => {
            let store = state.store.clone();
            let out = blocking(move || maintenance_put(&store, &body)).await?;
            audit(
                state,
                caller,
                "server.maintenance_schedule.saved",
                json!({ "updater": out["updater"], "backup": out["backup"] }),
            )
            .await;
            Ok(out)
        }
        "server.trusted_proxies.put" => trusted_put(state, caller, client_ip, &body).await,
        "server.trusted_proxies.apply" => trusted_apply(state, caller, client_ip, &body).await,
        "ips.rebuild" => rebuild_ip_pool(state, caller).await,
        other => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("unsupported settings operation: {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_private_default_route_yields_to_a_public_ipv4_on_the_host() {
        use serde_json::json;
        let host = |default: &str, addresses: &[&str]| {
            json!({
                "defaultIpv4": default,
                "interfaces": addresses.iter().map(|a| json!({ "address": a, "interfaceName": "eth0" })).collect::<Vec<_>>(),
            })
        };
        let pick = |h: serde_json::Value| super::primary_ipv4_candidate(&h);
        assert_eq!(
            pick(host(
                "10.30.193.2",
                &["127.0.0.1", "10.30.193.2", "198.51.100.9"]
            ))
            .as_deref(),
            Some("198.51.100.9")
        );
        assert_eq!(
            pick(host("203.0.113.5", &["203.0.113.5", "198.51.100.9"])).as_deref(),
            Some("203.0.113.5")
        );
        // Only private addresses: true 1:1 NAT keeps the local one; its public mapping is set by hand.
        assert_eq!(
            pick(host("10.0.0.5", &["10.0.0.5", "2001:db8::5"])).as_deref(),
            Some("10.0.0.5")
        );
        assert_eq!(pick(json!({ "interfaces": [] })), None);
        // Without a way out the one address the host holds is no guess, and one of several is.
        let closed = |addresses: &[&str]| {
            let mut host = host("", addresses);
            host["defaultIpv4"] = json!(null);
            pick(host)
        };
        let only = closed(&["127.0.0.1", "10.0.0.5", "2001:db8::5"]);
        assert_eq!(only.as_deref(), Some("10.0.0.5"));
        let public = closed(&["10.0.0.5", "203.0.113.5"]);
        assert_eq!(public.as_deref(), Some("203.0.113.5"));
        assert_eq!(closed(&["10.0.0.5", "10.88.0.1"]), None);
    }

    use super::*;

    #[test]
    fn schedules_refuse_weekday_seven_and_flag_frequent_runs() {
        assert_eq!(validate_schedule(" 30  3 * * *").unwrap(), "30 3 * * *");
        assert!(validate_schedule("0 0 * * 7").is_err());
        assert!(validate_schedule("0 0 * * 1-7").is_err());
        assert!(validate_schedule("0 0 * *").is_err());
        assert!(validate_schedule("0 0 * * 0-6").is_ok());
        assert!(!more_than_daily("30 3 * * *"));
        assert!(more_than_daily("*/15 3 * * *"));
        assert!(more_than_daily("0 */6 * * *"));
    }

    #[test]
    fn only_hosting_addresses_join_the_pool() {
        assert!(hosting_address("198.51.100.20") && hosting_address("2001:db8::20"));
        for raw in [
            "127.0.0.1",
            "169.254.1.1",
            "fe80::1",
            "::1",
            "0.0.0.0",
            "ff02::1",
            "x",
        ] {
            assert!(!hosting_address(raw), "{raw}");
        }
    }
}
