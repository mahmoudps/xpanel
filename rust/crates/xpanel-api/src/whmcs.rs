//! The billing connection: a call signed with the connection's token asks for an account change,
//! and each action runs the panel's own account operation as root. An action answers `ok` only
//! after that operation did.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, header};
use serde_json::{Map, Value, json};
use xpanel_core::{AuditOutcome, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::audit::{AuditQuery, list_audit};
use xpanel_state::{MutationOptions, validate::validate_domain_name};

use crate::csrf::constant_time_eq;
use crate::routes::{ApiError, xwhm};
use crate::session::{cidr_contains, sha256_hex};
use crate::{AppState, audit_error};

const ACTOR: &str = "whmcs";

/// Each action WHMCS sends with the audit name it is recorded under.
const ACTIONS: &[(&str, &str)] = &[
    ("TestConnection", "whmcs.provision.test"),
    ("CreateAccount", "whmcs.provision.create"),
    ("SuspendAccount", "whmcs.provision.suspend"),
    ("UnsuspendAccount", "whmcs.provision.unsuspend"),
    ("TerminateAccount", "whmcs.provision.terminate"),
    ("ChangePackage", "whmcs.provision.change_package"),
    ("ChangePassword", "whmcs.provision.change_password"),
];

fn refuse(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError::unchanged(code, message)
}

fn text<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload[key]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn required<'a>(payload: &'a Value, key: &str) -> Result<&'a str, ApiError> {
    text(payload, key).ok_or_else(|| refuse(ErrorCode::Validation, format!("{key} is required")))
}

/// What the connection answers to, for the one who writes the calls.
pub(crate) fn description() -> Value {
    json!({
        "name": "xpanel",
        "moduleType": "servers",
        "endpoints": { "provision": "/api/integrations/whmcs/provision" },
        "capabilities": ACTIONS.iter().map(|(action, _)| action).collect::<Vec<_>>(),
        "parameters": {
            "CreateAccount": ["username", "domain", "package", "password", "email"],
            "SuspendAccount": ["username", "reason"],
            "UnsuspendAccount": ["username"],
            "TerminateAccount": ["username"],
            "ChangePackage": ["username", "package"],
            "ChangePassword": ["username", "password"],
        },
    })
}

/// The saved form of the allowed addresses: each an address or a network.
pub(crate) fn allowed_addresses(sent: &Value) -> xpanel_core::Result<Value> {
    let list: Vec<String> = serde_json::from_value(sent.clone()).map_err(|_| {
        xpanel_core::XpanelError::new(
            ErrorCode::Validation,
            "allowedAddresses must be a list of addresses",
        )
    })?;
    list.iter()
        .map(|entry| xpanel_state::validate::assert_cidr(entry.trim(), "an allowed address"))
        .collect::<xpanel_core::Result<Vec<_>>>()
        .map(|list| json!(list))
}

/// Checks the call and carries it out.
pub(crate) async fn provision(
    state: &AppState,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Value, ApiError> {
    let stored = state
        .read_state_json("server/panel/whmcs.json")
        .await?
        .unwrap_or_default();
    let sent = headers
        .get("x-xpanel-whmcs-token")
        .or_else(|| headers.get(header::AUTHORIZATION))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let token = sent
        .strip_prefix("Bearer ")
        .or_else(|| sent.strip_prefix("bearer "))
        .unwrap_or(sent);
    let expected = stored["tokenHash"].as_str().unwrap_or("");
    if expected.is_empty()
        || token.is_empty()
        || !constant_time_eq(sha256_hex(token).as_bytes(), expected.as_bytes())
    {
        return Err(refuse(
            ErrorCode::Unauthenticated,
            "invalid WHMCS integration token",
        ));
    }
    let payload: Value = serde_json::from_slice(body)
        .map_err(|_| refuse(ErrorCode::Validation, "WHMCS payload must be valid JSON"))?;
    let ip = state.extract_client_ip(headers);
    let action = text(&payload, "action").unwrap_or("");
    let username = text(&payload, "username").unwrap_or("").to_owned();
    let settings = &stored["settings"];
    let known = ACTIONS.iter().find(|(name, _)| *name == action);
    let (audited, result) = match admitted(settings, ip.as_deref()) {
        Err(refused) => ("whmcs.provision.refused", Err(refused)),
        Ok(()) => match known {
            None => (
                "whmcs.provision.refused",
                Err(refuse(
                    ErrorCode::Validation,
                    "this WHMCS action is not available",
                )),
            ),
            Some((name, audited)) => (
                *audited,
                carry_out(state, name, &username, &payload, settings).await,
            ),
        },
    };
    let mut detail = BTreeMap::from([("whmcsAction".to_owned(), json!(action))]);
    let outcome = match &result {
        Ok(()) => AuditOutcome::Ok,
        Err(e) => {
            detail.insert("error".to_owned(), audit_error(e));
            AuditOutcome::Failed
        }
    };
    let entry = NewAuditEntry {
        actor: ACTOR.to_owned(),
        action: audited.to_owned(),
        target: if username.is_empty() {
            ACTOR.to_owned()
        } else {
            username.clone()
        },
        detail,
        outcome,
        principal_id: None,
        ip,
    };
    if let Err(e) = state.emit_audit(entry, None).await {
        tracing::error!(error = %e.message, "a WHMCS call could not be recorded");
    }
    result.map(|()| json!({ "ok": true, "action": action, "username": username }))
}

/// Whether the connection is on and answers this address; an empty list answers every address.
fn admitted(settings: &Value, ip: Option<&str>) -> Result<(), ApiError> {
    if settings["enabled"] != true {
        return Err(refuse(
            ErrorCode::Forbidden,
            "the WHMCS connection is switched off",
        ));
    }
    let listed = match &settings["allowedAddresses"] {
        Value::Null => return Ok(()),
        Value::Array(list) if list.is_empty() => return Ok(()),
        Value::Array(list) => list,
        _ => &Vec::new(),
    };
    let ip = ip.and_then(|ip| ip.parse().ok());
    if ip.is_some_and(|ip| {
        let mut entries = listed.iter().filter_map(Value::as_str);
        entries.any(|entry| cidr_contains(entry, ip))
    }) {
        return Ok(());
    }
    Err(refuse(
        ErrorCode::Forbidden,
        "this address may not use the WHMCS connection",
    ))
}

async fn carry_out(
    state: &AppState,
    action: &str,
    username: &str,
    payload: &Value,
    settings: &Value,
) -> Result<(), ApiError> {
    if action == "TestConnection" {
        return Ok(());
    }
    required(payload, "username")?;
    let caller = crate::token_access::root_caller(state, "root")
        .await
        .ok_or_else(|| {
            refuse(
                ErrorCode::ServiceUnavailable,
                "the root principal is unavailable",
            )
        })?;
    if action == "CreateAccount" {
        // The customer chose the domain, so the names an administrator may take are not open to it.
        let domain = validate_domain_name(required(payload, "domain")?)?;
        state
            .store
            .list_domains(None)
            .and_then(|sites| {
                let opts = MutationOptions::default();
                state
                    .store
                    .assert_names_free(&sites, None, &[&domain], &opts)
            })
            .map_err(ApiError::from_xpanel)?;
        let mut account = Map::from_iter([
            ("username".to_owned(), json!(username)),
            ("primaryDomain".to_owned(), json!(domain)),
            ("password".to_owned(), json!(required(payload, "password")?)),
            ("planId".to_owned(), json!(plan(state, payload, settings)?)),
        ]);
        if let Some(email) = text(payload, "email") {
            account.insert("contactEmail".to_owned(), json!(email));
        }
        xwhm::create_account(state.clone(), caller, account, None).await?;
        return Ok(());
    }
    let account = state
        .store
        .get_account(username)
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| refuse(ErrorCode::NotFound, "account not found"))?;
    let (op, change) = match action {
        "TerminateAccount" => {
            let target = xpanel_core::Account::from(&account);
            xwhm::terminate_account(state, &caller, &target).await?;
            return Ok(());
        }
        "SuspendAccount" => (
            "accounts.suspend",
            text(payload, "reason").map_or_else(|| json!({}), |r| json!({ "reason": r })),
        ),
        "UnsuspendAccount" => ("accounts.unsuspend", json!({})),
        "ChangePackage" => (
            "accounts.update",
            json!({ "planId": plan(state, payload, settings)? }),
        ),
        _ => (
            "accounts.password",
            json!({ "password": required(payload, "password")? }),
        ),
    };
    let params = json!({ "caller": caller, "accountId": account.id, "body": change });
    state.store_mutate(&caller, op, params).await?;
    Ok(())
}

/// The hosting plan of a WHMCS package: the one the settings map it to, else the one of its name.
fn plan(state: &AppState, payload: &Value, settings: &Value) -> Result<String, ApiError> {
    let package = required(payload, "package")?;
    let wanted = settings["planMap"][package].as_str().unwrap_or(package);
    state
        .store
        .list_plans(None)
        .map_err(ApiError::from_xpanel)?
        .into_iter()
        .find(|p| p.id == wanted || p.name.eq_ignore_ascii_case(wanted))
        .map(|p| p.id)
        .ok_or_else(|| {
            refuse(
                ErrorCode::Validation,
                format!("no hosting plan for the WHMCS package {package}; map it in the settings"),
            )
        })
}

/// The latest calls of the connection, from the audit log.
pub(crate) async fn activity(state: &AppState) -> Result<Value, ApiError> {
    let db = state.require_db()?;
    let query = AuditQuery {
        actor: Some(ACTOR.to_owned()),
        limit: Some(200),
        ..AuditQuery::default()
    };
    let calls = tokio::task::spawn_blocking(move || list_audit(&db, &query))
        .await
        .map_err(|_| refuse(ErrorCode::ServiceUnavailable, "audit worker failed"))?
        .map_err(ApiError::from_xpanel)?;
    let entries: Vec<Value> = calls
        .into_iter()
        .filter(|c| c.action.starts_with("whmcs.provision."))
        .map(|c| {
            json!({
                "at": c.at,
                "action": c.detail.get("whmcsAction"),
                "username": c.target,
                "result": c.outcome,
                "reason": c.detail.get("error").map(|e| &e["message"]),
                "ip": c.ip,
            })
        })
        .collect();
    Ok(json!({ "entries": entries }))
}
