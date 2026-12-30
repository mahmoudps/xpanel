//! The billing connection: a call signed with the connection's token asks for an account change,
//! and each action runs the panel's own account operation as root. An action answers `ok` only
//! after that operation did.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, Method, header};
use serde_json::{Map, Value, json};
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode, Limit};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::audit::{AuditQuery, DurableAuditEntry, list_audit};
use xpanel_db::repos::principals::find_principal_by_username;
use xpanel_state::validate::{effective_plan, validate_domain_name};
use xpanel_state::{MutationOptions, Plan};

use crate::auth::verify_password_argon2id;
use crate::csrf::constant_time_eq;
use crate::measured_usage;
use crate::routes::{ApiError, xwhm};
use crate::session::{cidr_contains, sha256_hex};
use crate::{AppState, audit_error};

pub(crate) const ACTOR: &str = "whmcs";
/// Where the record of a termination names what it could not remove from the server.
const LEFT: &str = "leftOnServer";

/// Each action WHMCS sends with the audit name it is recorded under.
const ACTIONS: &[(&str, &str)] = &[
    ("TestConnection", "whmcs.provision.test"),
    ("CreateAccount", "whmcs.provision.create"),
    ("SuspendAccount", "whmcs.provision.suspend"),
    ("UnsuspendAccount", "whmcs.provision.unsuspend"),
    ("TerminateAccount", "whmcs.provision.terminate"),
    ("ChangePackage", "whmcs.provision.change_package"),
    ("ChangePassword", "whmcs.provision.change_password"),
    ("SignIn", "whmcs.provision.sign_in"),
    ("ListAccounts", "whmcs.provision.list"),
    ("ListPackages", "whmcs.provision.packages"),
];

/// The module of WHMCS, by the paths it has below the folder of WHMCS.
const MODULE: &[(&str, &str)] = &[
    (
        "modules/servers/xpanel/xpanel.php",
        include_str!("../../../../modules/servers/xpanel/xpanel.php"),
    ),
    (
        "modules/servers/xpanel/lib/Client.php",
        include_str!("../../../../modules/servers/xpanel/lib/Client.php"),
    ),
    (
        "modules/servers/xpanel/lang/english.php",
        include_str!("../../../../modules/servers/xpanel/lang/english.php"),
    ),
    (
        "modules/servers/xpanel/lang/arabic.php",
        include_str!("../../../../modules/servers/xpanel/lang/arabic.php"),
    ),
    (
        "modules/servers/xpanel/templates/clientarea.tpl",
        include_str!("../../../../modules/servers/xpanel/templates/clientarea.tpl"),
    ),
    (
        "modules/servers/xpanel/move-services.php",
        include_str!("../../../../modules/servers/xpanel/move-services.php"),
    ),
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

/// The module as an archive that is unpacked in the folder of WHMCS.
pub(crate) fn module_archive() -> std::io::Result<Vec<u8>> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    let mut archive = tar::Builder::new(gzip);
    for (path, text) in MODULE {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        archive.append_data(&mut header, path, text.as_bytes())?;
    }
    archive.into_inner()?.finish()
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
    let (state, settings) = (state.clone(), stored["settings"].clone());
    // WHMCS may stop waiting. An action that has begun is finished and recorded all the same.
    tokio::spawn(
        // The listener names the panel for the call alone: a sign-in link needs its address.
        crate::LISTENER_ENTRY_POINT.scope(EntryPoint::Xwhm, async move {
            answer(&state, &payload, &settings, ip).await
        }),
    )
    .await
    .map_err(|_| refuse(ErrorCode::ServiceUnavailable, "the WHMCS call failed"))?
}

async fn answer(
    state: &AppState,
    payload: &Value,
    settings: &Value,
    ip: Option<String>,
) -> Result<Value, ApiError> {
    let action = text(payload, "action").unwrap_or("");
    let username = text(payload, "username").unwrap_or("").to_owned();
    let known = ACTIONS.iter().find(|(name, _)| *name == action);
    let (audited, mut result) = match admitted(settings, ip.as_deref()) {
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
                carry_out(state, name, &username, payload, settings, ip.clone()).await,
            ),
        },
    };
    let mut detail = BTreeMap::from([("whmcsAction".to_owned(), json!(action))]);
    let outcome = match &mut result {
        Ok(_) => AuditOutcome::Ok,
        Err(e) => {
            if let Some(left) = e.detail.remove(LEFT) {
                detail.insert(LEFT.to_owned(), left);
            }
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
    let mut reply = result?;
    for (key, value) in [
        ("ok", json!(true)),
        ("action", json!(action)),
        ("username", json!(username)),
    ] {
        reply.insert(key.to_owned(), value);
    }
    Ok(Value::Object(reply))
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
    ip: Option<String>,
) -> Result<Map<String, Value>, ApiError> {
    let done = Map::new;
    match action {
        "TestConnection" => return Ok(done()),
        "ListPackages" => {
            let plans = state
                .store
                .list_plans(None)
                .map_err(ApiError::from_xpanel)?;
            let names = plans.into_iter().map(|p| p.name).collect();
            return Ok(Map::from_iter([("packages".to_owned(), names)]));
        }
        "ListAccounts" => return list_accounts(state).await,
        _ => {}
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
    let account = state
        .store
        .get_account(username)
        .map_err(ApiError::from_xpanel)?;
    if action == "CreateAccount" {
        // The customer chose the domain, so the names an administrator may take are not open to it.
        let domain = validate_domain_name(required(payload, "domain")?)?;
        let password = required(payload, "password")?;
        let plan_id = plan(state, payload, settings)?;
        if let Some(account) = account
            && account.trash.is_none()
            && account.primary_domain == domain
            && account.plan_id == plan_id
            && opens_with(state, username, password).await?
        {
            // The same order again, because its first answer did not arrive.
            return Ok(done());
        }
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
            ("password".to_owned(), json!(password)),
            ("planId".to_owned(), json!(plan_id)),
        ]);
        if let Some(email) = text(payload, "email") {
            account.insert("contactEmail".to_owned(), json!(email));
        }
        xwhm::create_account(state.clone(), caller, account, None).await?;
        return Ok(done());
    }
    let Some(account) = account else {
        if action == "TerminateAccount" && finish_termination(state, username).await? {
            return Ok(done());
        }
        return Err(refuse(ErrorCode::NotFound, "account not found"));
    };
    // WHMCS keeps the username of an order that was refused, and it may be another customer's.
    let domain = required(payload, "domain")?;
    let own = state.store.list_domains(Some(&account.id));
    let own = own.map_err(ApiError::from_xpanel)?;
    if !own.iter().any(|d| d.name.eq_ignore_ascii_case(domain)) {
        return Err(refuse(
            ErrorCode::Conflict,
            "the account of this username does not have the domain of the service; correct the username or the domain of the service in WHMCS",
        ));
    }
    if account.trash.is_some() {
        return Err(refuse(
            ErrorCode::Conflict,
            "the account is in the trash of the server",
        ));
    }
    let change = async |op: &str, body: Value| {
        let params = json!({ "caller": caller, "accountId": account.id, "body": body });
        state.store_mutate(&caller, op, params).await
    };
    match action {
        "TerminateAccount" => {
            let target = xpanel_core::Account::from(&account);
            let left = xwhm::left_on_host(state, &target)?;
            if let Err(mut e) = xwhm::terminate_account(state, &caller, &target).await {
                e.detail.insert(LEFT.to_owned(), left);
                return Err(e);
            }
        }
        "SuspendAccount" => {
            let reason = text(payload, "reason");
            let body = reason.map_or_else(|| json!({}), |r| json!({ "reason": r }));
            change("accounts.suspend", body).await?;
        }
        "UnsuspendAccount" => {
            if account.suspend_locked == Some(true) {
                return Err(refuse(
                    ErrorCode::Forbidden,
                    "the administrator locked this suspension; only the server administrator can change it",
                ));
            }
            change("accounts.unsuspend", json!({})).await?;
        }
        "ChangePackage" => {
            let plan_id = plan(state, payload, settings)?;
            change("accounts.update", json!({ "planId": plan_id })).await?;
            // A limit of the account's own, as a moved account may have, would hide the package's.
            if let Some(own) = &account.limits {
                let none = |keys: Option<&BTreeMap<String, _>>| {
                    let keys = keys.into_iter().flat_map(BTreeMap::keys);
                    keys.map(|key| (key.clone(), Value::Null))
                        .collect::<Value>()
                };
                let body = json!({ "resources": none(own.resources.as_ref()), "caps": none(own.caps.as_ref()) });
                change("accounts.limits", body).await?;
            }
        }
        "SignIn" => {
            let target = xpanel_core::Account::from(&account);
            let grant = crate::handoff::issue_owner_handoff(
                state,
                target,
                caller.principal_id(),
                ACTOR,
                ip,
            )
            .await?;
            // The browser keeps what stands after the `#` to itself: no log and no other site sees it.
            let url = format!("{}/login/open#{}", grant.origin, grant.token);
            return Ok(Map::from_iter([
                ("url".to_owned(), json!(url)),
                ("expiresAt".to_owned(), json!(grant.expires_at)),
            ]));
        }
        _ => {
            let body = json!({ "password": required(payload, "password")? });
            change("accounts.password", body).await?;
        }
    }
    Ok(done())
}

/// Whether the account's owner signs in with this password.
async fn opens_with(state: &AppState, username: &str, password: &str) -> Result<bool, ApiError> {
    let (db, name) = (state.require_db()?, username.to_owned());
    let owner = tokio::task::spawn_blocking(move || find_principal_by_username(&db, &name))
        .await
        .map_err(|_| refuse(ErrorCode::ServiceUnavailable, "owner lookup failed"))?
        .map_err(ApiError::from_xpanel)?;
    match owner {
        Some(owner) => verify_password_argon2id(password, &owner.password_hash).await,
        None => Ok(false),
    }
}

/// Whether the last thing this connection did to the name was to terminate its account: the same
/// call again, because its first answer did not arrive. What that call could not remove from the
/// server is removed now.
async fn finish_termination(state: &AppState, username: &str) -> Result<bool, ApiError> {
    let query = AuditQuery {
        actor: Some(ACTOR.to_owned()),
        target: Some(username.to_owned()),
        limit: Some(50),
        ..AuditQuery::default()
    };
    let calls = calls(state, query).await?;
    let last = calls
        .into_iter()
        .find(|c| c.outcome == AuditOutcome::Ok || c.detail.contains_key(LEFT));
    let Some(last) = last.filter(|c| c.action == "whmcs.provision.terminate") else {
        return Ok(false);
    };
    if let Some(left) = last.detail.get(LEFT) {
        let left = still_left(state, left.clone())?;
        if let Err(mut e) = xwhm::clean_up_host(state, username, left.clone()).await {
            e.detail.insert(LEFT.to_owned(), left);
            return Err(e);
        }
    }
    Ok(true)
}

/// `left` without what belongs to another account by now.
fn still_left(state: &AppState, mut left: Value) -> Result<Value, ApiError> {
    let store = &state.store;
    let domains = store.list_domains(None).map_err(ApiError::from_xpanel)?;
    let databases = store.list_databases(None).map_err(ApiError::from_xpanel)?;
    let users = store
        .list_database_users(None)
        .map_err(ApiError::from_xpanel)?;
    let taken: [(&str, Vec<&str>); 3] = [
        ("domains", domains.iter().map(|d| d.name.as_str()).collect()),
        (
            "databases",
            databases.iter().map(|d| d.name.as_str()).collect(),
        ),
        ("dbUsers", users.iter().map(|u| u.name.as_str()).collect()),
    ];
    for (key, taken) in taken {
        if let Some(listed) = left[key].as_array_mut() {
            listed.retain(|name| !name.as_str().is_some_and(|name| taken.contains(&name)));
        }
    }
    let accounts = store.list_stored_accounts(None);
    let accounts = accounts.map_err(ApiError::from_xpanel)?;
    if accounts
        .iter()
        .any(|account| left["uid"] == json!(account.uid))
    {
        left["uid"] = json!(0);
    }
    Ok(left)
}

/// Every account with what it may use and what was measured. A value nobody measured is `null`,
/// never zero, and a limit that is off is `null` too.
async fn list_accounts(state: &AppState) -> Result<Map<String, Value>, ApiError> {
    let caller = None;
    let (quota, traffic) = tokio::join!(
        state.forward_agent_json(caller, Method::GET, measured_usage::QUOTA_PATH, None),
        state.forward_agent_json(caller, Method::GET, measured_usage::BANDWIDTH_PATH, None),
    );
    let accounts = state.store.live().list_stored_accounts(None);
    let accounts = accounts.map_err(ApiError::from_xpanel)?;
    let plans = state
        .store
        .list_plans(None)
        .map_err(ApiError::from_xpanel)?;
    let plans: BTreeMap<&str, &Plan> = plans.iter().map(|p| (p.id.as_str(), p)).collect();
    let names: Vec<_> = accounts
        .iter()
        .map(|a| (a.id.clone(), a.username.clone()))
        .collect();
    let used = measured_usage::per_account(
        &names,
        measured_usage::read_quota(quota.as_ref().ok()).as_ref(),
        measured_usage::read_traffic(traffic.as_ref().ok()).as_ref(),
    );
    let limit = |limit: Limit| match limit {
        Limit::Bounded(mb) => json!(mb),
        Limit::Unlimited => Value::Null,
    };
    let rows = accounts.iter().map(|account| {
        let plan = plans.get(account.plan_id.as_str());
        let may = plan.map(|plan| effective_plan(plan, account).resources);
        json!({
            "username": account.username,
            "domain": account.primary_domain,
            "email": account.contact_email,
            "package": plan.map(|p| &p.name),
            "ip": account.ipv4,
            "createdAt": account.created_at,
            "status": account.status,
            "suspendReason": account.suspend_reason,
            "diskBytes": used[&account.id]["disk"]["bytes"],
            "diskLimitMb": may.as_ref().map(|r| limit(r.disk_mb)),
            "trafficBytes": used[&account.id]["traffic"]["bytes"],
            "trafficLimitMb": may.as_ref().map(|r| limit(r.bandwidth_mb_month)),
        })
    });
    Ok(Map::from_iter([("accounts".to_owned(), rows.collect())]))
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

async fn calls(state: &AppState, query: AuditQuery) -> Result<Vec<DurableAuditEntry>, ApiError> {
    let db = state.require_db()?;
    tokio::task::spawn_blocking(move || list_audit(&db, &query))
        .await
        .map_err(|_| refuse(ErrorCode::ServiceUnavailable, "audit worker failed"))?
        .map_err(ApiError::from_xpanel)
}

/// The latest calls of the connection, from the audit log.
pub(crate) async fn activity(state: &AppState) -> Result<Value, ApiError> {
    let query = AuditQuery {
        actor: Some(ACTOR.to_owned()),
        limit: Some(200),
        ..AuditQuery::default()
    };
    let entries: Vec<Value> = calls(state, query)
        .await?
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
