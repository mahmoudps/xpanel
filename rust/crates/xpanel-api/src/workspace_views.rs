//! Canonical workspace JSON builders aligning `xpanel-api` store reads with UI contracts.

pub(crate) mod performance;

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};
use uuid::Uuid;
use xpanel_core::{ErrorCode, Principal, XpanelError};
use xpanel_state::backup_target;
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{
    BackupDestination, BackupSchedule, MutationOptions, ServerIpEntry, StateStore,
    StoredCertificate, now_iso_utc,
};

use crate::CallerContext;

fn scope_key(reseller_id: Option<&str>) -> &str {
    reseller_id.unwrap_or("root")
}

/// The support contact saved in Branding.
pub(crate) fn support_contact(store: &StateStore) -> xpanel_core::Result<Value> {
    let saved = store.get_panel_branding()?.branding.unwrap_or_default();
    let filled = |s: String| (!s.trim().is_empty()).then_some(s);
    let (url, email) = (filled(saved.support_url), filled(saved.support_email));
    Ok(if url.is_some() || email.is_some() {
        json!({ "state": "configured", "url": url, "email": email })
    } else {
        json!({ "state": "not-configured" })
    })
}

/// Canonical payload for `GET /api/accounts/preflight` (`PreflightResult`).
pub(crate) fn build_accounts_preflight(
    store: &StateStore,
    caller: Option<&CallerContext>,
    q: &BTreeMap<String, String>,
) -> xpanel_core::Result<Value> {
    let plans = store.list_plans(None)?;
    let ips = store.get_ip_pool()?;
    let raw_user = q
        .get("username")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_domain = q
        .get("primaryDomain")
        .or_else(|| q.get("domain"))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let plan_id = q.get("planId").map(|s| s.trim()).unwrap_or("");

    // `store` still holds the accounts in the Trash: their names stay reserved.
    let user_holder = match raw_user.as_str() {
        "" => None,
        name => store.get_account(name)?,
    };
    let domain_holder = match raw_domain.as_str() {
        "" => None,
        name => match store.get_domain(name)? {
            Some(domain) => store.get_account_by_id(&domain.account_id)?,
            None => None,
        },
    };
    let username_taken = user_holder.is_some();
    // A free name may still stand beside a name of another account or of the server.
    let domain_clash = if raw_domain.is_empty() || domain_holder.is_some() {
        None
    } else {
        let opts = MutationOptions {
            by_administrator: caller.is_some_and(CallerContext::is_root),
            ..MutationOptions::default()
        };
        match store.assert_names_free(&store.list_domains(None)?, None, &[&raw_domain], &opts) {
            Err(e) if e.code == ErrorCode::Conflict => Some(e.message),
            found => found.map(|()| None)?,
        }
    };
    let domain_taken = domain_holder.is_some() || domain_clash.is_some();
    let trashed = |holder: &Option<xpanel_state::StoredAccount>| {
        holder.as_ref().is_some_and(|a| a.trash.is_some())
    };

    let (user_status, user_reason) = if raw_user.is_empty() {
        ("empty", Value::Null)
    } else if !raw_user
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        ("invalid", json!("Username contains unsupported characters"))
    } else if trashed(&user_holder) {
        (
            "taken",
            json!("An account with this username is in the Trash"),
        )
    } else if username_taken {
        ("taken", json!("Username already exists"))
    } else {
        ("available", Value::Null)
    };

    let (domain_status, domain_reason) = if raw_domain.is_empty() {
        ("empty", Value::Null)
    } else if !raw_domain.contains('.') {
        ("invalid", json!("Domain name must include a dot"))
    } else if trashed(&domain_holder) {
        (
            "taken",
            json!("This domain belongs to an account in the Trash"),
        )
    } else if let Some(clash) = domain_clash {
        ("taken", json!(clash))
    } else if domain_taken {
        ("taken", json!("Domain already exists"))
    } else {
        ("available", Value::Null)
    };

    // The new account's owner: the reseller root names, or the reseller asking; root owns the rest.
    let owner_id = q
        .get("ownerId")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            caller
                .filter(|c| matches!(c.principal, Principal::Reseller { .. }))
                .map(|c| c.principal_id().to_owned())
        });
    let owner = match owner_id.as_deref() {
        Some(id) => store.get_reseller(id)?,
        None => None,
    };
    let owner_username = owner.as_ref().map(|r| r.username.clone()).or_else(|| {
        caller.map(|c| match &c.principal {
            Principal::Root { username, .. }
            | Principal::Reseller { username, .. }
            | Principal::User { username, .. } => username.clone(),
        })
    });

    let selected_plan = plans.iter().find(|p| p.id == plan_id);
    let (capacity, capacity_reason, accounts_after) = match (selected_plan, owner_id.as_deref()) {
        (None, _) => ("unavailable", json!("Choose a hosting plan"), Value::Null),
        (Some(plan), Some(id)) => match caller
            .map_or(Ok(()), |caller| {
                crate::reseller_limits::assert_limited(
                    store,
                    caller,
                    None,
                    (&plan.resources, &plan.caps),
                )
            })
            .and_then(|()| store.reseller_room(id, plan))
        {
            Ok(usage) => ("fits", Value::Null, json!(usage.accounts + 1)),
            Err(e) if matches!(e.code, ErrorCode::LimitExceeded | ErrorCode::Forbidden) => {
                let after = store.reseller_usage(id).map(|u| u.accounts + 1).ok();
                ("exceeds", json!(e.message), json!(after))
            }
            Err(e) => return Err(e),
        },
        (Some(_), None) => {
            let owned = store
                .live()
                .list_stored_accounts(None)?
                .iter()
                .filter(|a| a.owner_id.is_none())
                .count();
            ("fits", Value::Null, json!(owned + 1))
        }
    };
    let user_val = if raw_user.is_empty() {
        Value::Null
    } else {
        json!(raw_user)
    };

    Ok(json!({
        "ok": !username_taken && !domain_taken,
        "usernameAvailable": !username_taken,
        "domainAvailable": !domain_taken,
        "plans": plans,
        "ips": ips,
        "checkedAt": now_iso_utc(),
        "username": {
            "status": user_status,
            "value": raw_user,
            "reason": user_reason,
        },
        "primaryDomain": {
            "status": domain_status,
            "value": raw_domain,
            "reason": domain_reason,
        },
        "capacity": {
            "status": capacity,
            "ownerUsername": owner_username,
            "accountsAfter": accounts_after,
            "reason": capacity_reason,
        },
        "preview": {
            "linuxUser": user_val,
            // Account creation puts the home under /home unless the request names another base.
            "home": if raw_user.is_empty() { Value::Null } else { json!(format!("/home/{raw_user}")) },
            "dnsZone": if raw_domain.is_empty() { Value::Null } else { json!(raw_domain) },
            "mailDomain": if raw_domain.is_empty() { Value::Null } else { json!(raw_domain) },
        },
    }))
}

fn web_templates_rel(reseller_id: Option<&str>) -> xpanel_core::Result<String> {
    let scope = scope_key(reseller_id);
    if scope.is_empty()
        || !scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "invalid template scope",
        ));
    }
    Ok(format!("accounts/web-templates/{scope}.json"))
}

fn web_templates_view(raw: &Value, scope: &str) -> Value {
    let page = |kind: &str| {
        let shipped = xpanel_os::web::shipped_account_page(if kind == "default" {
            xpanel_os::web::AccountPageKind::Default
        } else {
            xpanel_os::web::AccountPageKind::Suspended
        });
        let saved = raw.get(kind);
        json!({
            "state": if saved.is_some() { "custom" } else { "shipped" },
            "html": saved.and_then(|v| v.get("html")).and_then(Value::as_str).unwrap_or(&shipped),
            "updatedAt": saved.and_then(|v| v.get("updatedAt")).cloned().unwrap_or(Value::Null),
            "shipped": shipped,
        })
    };
    json!({
        "scope": scope,
        "revision": panel_config_revision("web-templates", raw),
        "variables": ["%contact%"],
        "pages": { "default": page("default"), "suspended": page("suspended") },
    })
}

/// Canonical payload for `GET /api/accounts/web-templates` (`WebTemplatesView`).
pub(crate) fn build_accounts_web_templates(
    store: &StateStore,
    reseller_id: Option<&str>,
) -> xpanel_core::Result<Value> {
    let raw = store
        .server_settings()
        .read_or_default(&web_templates_rel(reseller_id)?, Value::Null)?;
    Ok(web_templates_view(&raw, scope_key(reseller_id)))
}

/// Saves one page of the caller's scope (`html`), or restores the shipped one (`None`),
/// against the read revision; the agent publishes the pages in the next generation.
pub(crate) fn change_accounts_web_template(
    store: &StateStore,
    reseller_id: Option<&str>,
    kind: &str,
    html: Option<&str>,
    expected: &str,
    actor: &str,
) -> xpanel_core::Result<Value> {
    if !matches!(kind, "default" | "suspended") {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "unknown web template",
        ));
    }
    if let Some(h) = html
        && (h.trim().is_empty()
            || h.len() > xpanel_os::web::ACCOUNT_PAGE_MAX_BYTES
            || h.chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')))
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "a page is 1 byte to 64 KiB of text",
        ));
    }
    let rel = web_templates_rel(reseller_id)?;
    let raw = store.server_settings().read_or_default(&rel, Value::Null)?;
    if panel_config_revision("web-templates", &raw) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the templates changed since they were read; reload before saving",
        ));
    }
    let mut next = raw.as_object().cloned().unwrap_or_default();
    match html {
        Some(h) => {
            next.insert(
                kind.to_owned(),
                json!({ "html": h, "updatedAt": xpanel_state::now_iso_utc(), "updatedBy": actor }),
            );
        }
        None => {
            next.remove(kind);
        }
    }
    let next = Value::Object(next);
    store.server_settings().write_json(&rel, &next)?;
    Ok(web_templates_view(&next, scope_key(reseller_id)))
}

/// One certificate as the certificate pages list it.
pub(crate) fn certificate_row(
    c: &StoredCertificate,
    username: Option<&str>,
    assigned_domains: &[&str],
) -> Value {
    json!({
        "id": c.id,
        "accountId": c.account_id,
        "username": username,
        "names": c.names,
        "source": c.source,
        "challenge": c.challenge,
        "notBefore": c.not_before,
        "notAfter": c.not_after,
        "autoRenew": c.auto_renew,
        "fingerprintSha256": c.fingerprint_sha256,
        "renewedAt": c.renewed_at,
        "assignedDomains": assigned_domains,
    })
}

/// Canonical payload for `certificate_workspace.get` & `certificates.list` (`CertWorkspaceResponse`).
pub(crate) fn build_certificate_workspace(
    store: &StateStore,
    caller: Option<&CallerContext>,
    aid_param: Option<&str>,
    path: &str,
) -> xpanel_core::Result<Value> {
    let all_accounts = store.list_stored_accounts(None)?;
    let all_domains = store.list_domains(None)?;
    let all_certs = store.list_certificates(None)?;

    let (accounts, domains, certs): (Vec<_>, Vec<_>, Vec<_>) = if let Some(aid) = aid_param {
        (
            all_accounts.into_iter().filter(|a| a.id == aid).collect(),
            all_domains
                .into_iter()
                .filter(|d| d.account_id == aid)
                .collect(),
            all_certs
                .into_iter()
                .filter(|c| c.account_id.as_deref() == Some(aid))
                .collect(),
        )
    } else {
        match caller.map(|c| &c.principal) {
            Some(Principal::Root { .. }) => (all_accounts, all_domains, all_certs),
            Some(Principal::Reseller { id: rid, .. }) => {
                let owned: Vec<_> = all_accounts
                    .into_iter()
                    .filter(|a| a.owner_id.as_deref() == Some(rid.as_str()))
                    .collect();
                let owned_ids: HashSet<String> = owned.iter().map(|a| a.id.clone()).collect();
                let doms = all_domains
                    .into_iter()
                    .filter(|d| owned_ids.contains(&d.account_id))
                    .collect();
                let cts = all_certs
                    .into_iter()
                    .filter(|c| {
                        c.account_id
                            .as_deref()
                            .is_some_and(|a| owned_ids.contains(a))
                    })
                    .collect();
                (owned, doms, cts)
            }
            _ => {
                return Err(XpanelError::new(
                    ErrorCode::Forbidden,
                    "administrator access is required",
                ));
            }
        }
    };

    let user_map: HashMap<&str, &str> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();
    let autossl = build_autossl_scheduler(store)?;
    let rev = store.authority()?.revision;

    let account_rows: Vec<Value> = accounts
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "username": a.username,
                "status": format!("{:?}", a.status).to_ascii_lowercase(),
            })
        })
        .collect();
    let domain_rows: Vec<Value> = domains
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "accountId": d.account_id,
                "name": d.name,
                "certificateId": d.certificate_id,
            })
        })
        .collect();
    let cert_rows: Vec<Value> = certs
        .iter()
        .map(|c| {
            let assigned: Vec<&str> = domains
                .iter()
                .filter(|d| d.certificate_id.as_deref() == Some(c.id.as_str()))
                .map(|d| d.name.as_str())
                .collect();
            let username = c
                .account_id
                .as_deref()
                .and_then(|aid| user_map.get(aid).copied());
            certificate_row(c, username, &assigned)
        })
        .collect();

    Ok(json!({
        "revision": rev,
        "accounts": account_rows,
        "domains": domain_rows,
        "certificates": cert_rows,
        "capabilities": {
            "issue": true,
            "renew": true,
            "install": true,
            "remove": true,
        },
        "renewalScheduler": autossl,
        "path": path,
    }))
}

/// AutoSSL scheduler status for the dashboards and the certificate workspace, from the policy
/// and run record the agent keeps. The policy itself (excluded accounts) stays root-only.
pub(crate) fn build_autossl_scheduler(store: &StateStore) -> xpanel_core::Result<Value> {
    use xpanel_state::autossl::{
        AUTOSSL_POLICY_FILE, AUTOSSL_RUN_FILE, autossl_default_policy, autossl_status,
    };
    let policy = store
        .server_settings()
        .read_or_default(AUTOSSL_POLICY_FILE, autossl_default_policy())?;
    let last: Option<Value> = store
        .server_settings()
        .read_or_default(AUTOSSL_RUN_FILE, None)?;
    Ok(autossl_status(&policy, last.as_ref()).0)
}

const MAIL_ROUTING_MAX_DOMAINS: usize = 2000;

/// The hosted domains of `GET /api/server/mail-server/routing`: mailboxes of active accounts,
/// the zone that holds each domain, its saved MX records and the saved routing mode.
pub(crate) fn build_mail_routing_domains(store: &StateStore) -> xpanel_core::Result<Value> {
    let accounts = store.list_stored_accounts(None)?;
    let active: HashMap<&str, &str> = accounts
        .iter()
        .filter(|a| a.status != xpanel_core::AccountStatus::Terminating)
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();
    let owners: HashMap<&str, &str> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();
    let mut mailboxes: HashMap<String, usize> = HashMap::new();
    for u in store.list_stored_service_users(None)? {
        if u.services.email && active.contains_key(u.account_id.as_str()) {
            *mailboxes.entry(u.domain_id).or_default() += 1;
        }
    }
    let mut zones = store.list_zones(None)?;
    // The most specific zone holds the domain.
    zones.sort_by_key(|z| std::cmp::Reverse(z.name.len()));
    let modes: HashMap<String, String> = crate::mail_policy::stored(store, "routing")?
        .and_then(|v| v["policy"]["domains"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|r| {
            Some((
                r["domain"].as_str()?.to_owned(),
                r["mode"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let mut domains = store.list_domains(None)?;
    domains.sort_by(|a, b| a.name.cmp(&b.name));
    let truncated = domains.len() > MAIL_ROUTING_MAX_DOMAINS;
    let rows: Vec<Value> = domains
        .iter()
        .take(MAIL_ROUTING_MAX_DOMAINS)
        .map(|d| {
            use crate::account_mailx::{bare, relative_to};
            let name = bare(&d.name);
            let found = zones
                .iter()
                .find_map(|z| relative_to(&name, &z.name).map(|owner| (z, owner)));
            let zone = found.as_ref().map(|(z, _)| *z);
            let mx: Vec<Value> = found
                .map(|(z, owner)| {
                    z.records
                        .iter()
                        .filter(|r| {
                            r.r#type == xpanel_state::DnsRecordType::Mx && bare(&r.name) == owner
                        })
                        .take(20)
                        .map(|r| {
                            json!({
                                "priority": r.priority.unwrap_or(0),
                                "host": bare(&r.content).chars().take(255).collect::<String>(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let count = mailboxes.get(&d.id).copied().unwrap_or(0);
            let state = if count == 0 {
                "no-mailboxes"
            } else if zone.is_none() {
                "zone-missing"
            } else if mx.is_empty() {
                "mx-missing"
            } else {
                "mx-saved"
            };
            json!({
                "domain": d.name,
                "account": owners.get(d.account_id.as_str()).copied().unwrap_or(""),
                "mailboxes": count,
                "zone": zone.is_some(),
                "mx": mx,
                "state": state,
                "mode": modes.get(&name).map_or("local", String::as_str),
            })
        })
        .collect();
    Ok(json!({ "domains": rows, "truncated": truncated }))
}

/// Canonical payload for `GET /api/server/nginx-proxy` & `/api/server/nginx-proxy/domains/{domain}`.
pub(crate) fn build_server_nginx_proxy(store: &StateStore) -> xpanel_core::Result<Value> {
    let domains = store.list_domains(None)?;
    let accounts = store.list_stored_accounts(None)?;
    let acct_map: HashMap<&str, &str> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();
    let mut account_rows = Vec::with_capacity(accounts.len());
    for a in &accounts {
        account_rows.push(json!({
            "id": a.id,
            "username": a.username,
            "primaryDomain": a.primary_domain,
            "rules": crate::nginx_proxy::account_rule_count(store, &a.username)?,
            "cache": crate::edge_cache::row(store, &a.id)?,
        }));
    }
    let domain_rows: Vec<Value> = domains
        .iter()
        .filter(|d| d.kind != xpanel_core::DomainKind::Alias)
        .filter_map(|d| {
            acct_map
                .get(d.account_id.as_str())
                .map(|u| json!({ "name": d.name, "account": u }))
        })
        .collect();
    Ok(json!({
        "accounts": account_rows,
        "domains": domain_rows,
    }))
}

/// Canonical payload for `GET /api/server/security/access-summary` (`AccessSummaryPayload`).
pub(crate) fn build_security_access_summary(store: &StateStore) -> xpanel_core::Result<Value> {
    let gate = store.get_panel_gate()?;
    let access = store.get_sec_panel_access()?;
    Ok(json!({
        "state": "read",
        "entrancePath": gate.policy.entrance.as_ref().map(|e| e.path.clone()),
        "entranceListeners": gate.policy.entrance.as_ref().map(|e| e.listeners.clone()).unwrap_or_default(),
        "listeners": {
            "xpanel": access.policy.listeners.xpanel.len(),
            "xwhm": access.policy.listeners.xwhm.len(),
            "xmail": access.policy.listeners.xmail.len(),
        },
    }))
}

/// Canonical payload for `GET /api/server/panel-access` (`PanelAccessResponse`).
pub(crate) fn build_panel_access(store: &StateStore) -> xpanel_core::Result<Value> {
    let rec = store.get_panel_gate()?;
    let state =
        if rec.version > 0 || rec.policy.entrance.is_some() || rec.policy.basic_auth.is_some() {
            "saved"
        } else {
            "default"
        };
    let gate_json = json!({
        "entrance": rec.policy.entrance,
        "response": rec.policy.response,
        "basicAuth": rec.policy.basic_auth.as_ref().map(|ba| json!({
            "username": ba.username,
            "listeners": ba.listeners,
        })),
        "stopped": rec.policy.stopped,
    });
    let rev = panel_config_revision("panel-gate", &gate_json);
    let temp = store.get_panel_temporary_logins()?;
    let now_iso = now_iso_utc();
    let temporary_logins: Vec<Value> = temp
        .logins
        .into_iter()
        .map(|l| {
            let st = if l.revoked_at.is_some() {
                "revoked"
            } else if l.used_at.is_some() {
                "used"
            } else if l.expires_at <= now_iso {
                "expired"
            } else {
                "active"
            };
            json!({
                "id": l.id,
                "note": l.note,
                "issuer": l.issuer,
                "createdAt": l.created_at,
                "expiresAt": l.expires_at,
                "usedAt": l.used_at,
                "revokedAt": l.revoked_at,
                "state": st,
            })
        })
        .collect();
    Ok(json!({
        "state": state,
        "gate": gate_json,
        "revision": rev,
        "temporaryLogins": temporary_logins,
    }))
}

/// One backup run as the panel answers it. The agent counts the accounts of a run it lists, since
/// it names only the first that failed; a run read by its id has them all.
pub(crate) fn backup_run_wire(run: &Value) -> Value {
    let rows = run["accounts"].as_array().map_or(&[][..], Vec::as_slice);
    let failed = rows.iter().filter(|r| r["outcome"] != "created").count();
    json!({
        "accountCount": run["accountCount"].as_u64().unwrap_or(rows.len() as u64),
        "failedCount": run["failedCount"].as_u64().unwrap_or(failed as u64),
        "id": run.get("id"),
        "trigger": run.get("trigger").and_then(Value::as_str).unwrap_or("manual"),
        "startedAt": run.get("startedAt"),
        "finishedAt": run.get("finishedAt"),
        "state": run.get("state"),
        "accounts": run.get("accounts").cloned().unwrap_or_else(|| json!([])),
        "control": run["control"],
        "retention": run.get("retention").cloned().unwrap_or_else(|| json!([])),
    })
}

/// The agent's backup run view (`GET /backups/runs`) in the shape the backups page reads.
fn backup_runs_wire(observed: &Value) -> Value {
    let runs: Vec<Value> = observed
        .get("runs")
        .and_then(Value::as_array)
        .map(|runs| runs.iter().map(backup_run_wire).collect())
        .unwrap_or_default();
    json!({
        "revision": observed.get("revision"),
        "lastScheduledAt": observed.get("lastScheduledAt"),
        "runs": runs,
    })
}

/// Whether the agent reported its scheduler running, and why not when it did not.
fn scheduler_state(observed: Option<&Value>) -> (bool, Option<&'static str>) {
    match observed {
        Some(v) if v.pointer("/scheduler/state").and_then(Value::as_str) == Some("running") => {
            (true, None)
        }
        Some(_) => (
            false,
            Some("The host agent did not report its backup scheduler running"),
        ),
        None => (
            false,
            Some("The host agent did not answer; the backup scheduler state is unknown"),
        ),
    }
}

/// Usernames of the schedule's selected account ids; `"all"` when none is selected.
fn selected_usernames(store: &StateStore, ids: &[String]) -> xpanel_core::Result<Value> {
    if ids.is_empty() {
        return Ok(json!("all"));
    }
    Ok(json!(
        store
            .list_stored_accounts(None)?
            .into_iter()
            .filter(|a| ids.contains(&a.id))
            .map(|a| a.username)
            .collect::<Vec<_>>()
    ))
}

/// Bind an operator's preview to the resolved account identities as well as the schedule.
/// A saved selection of "all" can change scope without a settings edit.
pub(crate) fn backup_run_scope(workspace: &Value) -> String {
    panel_config_revision(
        "backup-run",
        &json!([workspace["schedule"], workspace["accounts"]]),
    )
}

fn backups_workspace_revision(
    destinations: &[BackupDestination],
    schedule: &BackupSchedule,
) -> String {
    panel_config_revision(
        "backups-workspace",
        &json!({ "d": destinations, "s": &schedule.updated_at }),
    )
}

fn destination_proof(
    store: &StateStore,
    id: &str,
) -> xpanel_core::Result<Option<backup_target::DestinationProof>> {
    // A proof the agent wrote in another shape is no proof.
    Ok(store
        .server_settings()
        .read_value_if_exists(&format!("{}/{id}.json", backup_target::PROOF_DIR))?
        .and_then(|v| serde_json::from_value(v).ok()))
}

/// One destination as the panel shows it; `active` means archives are sent to it.
fn destination_row(store: &StateStore, d: &BackupDestination) -> xpanel_core::Result<Value> {
    let proof = destination_proof(store, &d.id)?;
    let state = if backup_target::transport(d).is_err() {
        "unavailable"
    } else if !backup_target::proof_current(d, proof.as_ref()) {
        "unverified"
    } else if d.enabled {
        "active"
    } else {
        "verified"
    };
    let bucket = matches!(d.protocol.as_str(), "s3" | "backblaze" | "azure" | "google");
    Ok(json!({
        "id": d.id,
        "name": d.name,
        "kind": d.protocol,
        "endpoint": d.host,
        "bucket": if bucket { json!(d.bucket_or_path) } else { Value::Null },
        "region": d.region,
        "pathPrefix": d.path_prefix,
        "username": d.username,
        "retentionDays": d.retention_days,
        "enabled": d.enabled,
        "credentialRef": d.credential_ref,
        "state": state,
        "effectiveActive": state == "active",
        "targetDigest": backup_target::target_digest(d),
        "encrypted": proof.as_ref().is_some_and(|p| p.recovery_key.is_some()),
        "hostKeys": proof.map(|p| p.host_keys).unwrap_or_default(),
        "createdAt": d.created_at,
    }))
}

fn check_workspace_revision(store: &StateStore, body: &Value) -> xpanel_core::Result<()> {
    let destinations = store.server_settings().list_backup_destinations()?;
    let schedule = store.server_settings().get_backup_schedule()?;
    if body.get("expectedRevision").and_then(Value::as_str)
        != Some(backups_workspace_revision(&destinations, &schedule).as_str())
    {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "backup settings changed; read them again",
        ));
    }
    Ok(())
}

/// Creates (`id` None) or edits a destination from `{name, kind, endpoint, bucket, region,
/// pathPrefix, username, retentionDays, credentialRef}`; the target must be one a transfer can
/// use. An edit of the target leaves the destination unverified until it is tested again.
pub(crate) fn save_backup_destination(
    store: &StateStore,
    id: Option<&str>,
    body: &Value,
) -> xpanel_core::Result<Value> {
    let invalid = |m: &str| XpanelError::new(ErrorCode::Validation, m);
    let text = |k: &str| -> Option<String> {
        body.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let existing = match id {
        Some(id) => Some(saved_backup_destination(store, id)?),
        None => None,
    };
    let name = text("name")
        .filter(|n| n.chars().count() <= 120 && !n.chars().any(char::is_control))
        .ok_or_else(|| invalid("the destination name must be 1 to 120 printable characters"))?;
    let kind = text("kind").unwrap_or_default();
    if !backup_target::TRANSFER_KINDS.contains(&kind.as_str()) {
        return Err(invalid(
            "the destination kind must be s3, backblaze, azure, google, rest, sftp, rsync, ftp or local",
        ));
    }
    let retention_days = body
        .get("retentionDays")
        .and_then(Value::as_u64)
        .filter(|d| (1..=3650).contains(d))
        .ok_or_else(|| invalid("retentionDays must be 1 to 3650"))? as u32;
    let now = now_iso_utc();
    let dest = BackupDestination {
        id: existing
            .as_ref()
            .map_or_else(|| Uuid::new_v4().to_string(), |e| e.id.clone()),
        name,
        protocol: kind,
        host: text("endpoint").unwrap_or_default(),
        bucket_or_path: text("bucket").unwrap_or_default(),
        enabled: existing.as_ref().is_some_and(|e| e.enabled),
        retention_days,
        updated_at: now.clone(),
        region: text("region"),
        path_prefix: text("pathPrefix").unwrap_or_default(),
        username: text("username"),
        credential_ref: text("credentialRef"),
        created_at: existing.map_or(now, |e| e.created_at),
    };
    backup_target::transport(&dest).map_err(invalid)?;
    store.server_settings().save_backup_destination(&dest)?;
    Ok(json!({ "destination": destination_row(store, &dest)? }))
}

fn saved_backup_destination(
    store: &StateStore,
    id: &str,
) -> xpanel_core::Result<BackupDestination> {
    store
        .server_settings()
        .get_backup_destination(id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "destination not found"))
}

/// Removes a destination with its proof, and from the schedule that sends archives to it.
pub(crate) fn delete_backup_destination(store: &StateStore, id: &str) -> xpanel_core::Result<()> {
    saved_backup_destination(store, id)?;
    let settings = store.server_settings();
    let mut schedule = settings.get_backup_schedule()?;
    if schedule.destination_ids.iter().any(|d| d == id) {
        schedule.destination_ids.retain(|d| d != id);
        schedule.updated_at = now_iso_utc();
        settings.save_backup_schedule(&schedule)?;
    }
    settings.delete_backup_destination(id)?;
    settings.remove(&format!("{}/{id}.json", backup_target::PROOF_DIR))
}

/// The `/api/backups/workspace/destinations[/{id}[/activate|revoke]]` changes.
pub(crate) fn mutate_backup_destination(
    store: &StateStore,
    method: &str,
    path: &str,
    body: &Value,
) -> xpanel_core::Result<Value> {
    check_workspace_revision(store, body)?;
    let parts: Vec<&str> = path.split('/').collect();
    match (method, parts.as_slice()) {
        ("POST", ["destinations"]) => save_backup_destination(store, None, body),
        ("PATCH", ["destinations", id]) => save_backup_destination(store, Some(id), body),
        ("DELETE", ["destinations", id]) => {
            delete_backup_destination(store, id)?;
            Ok(json!({ "deletedId": id }))
        }
        ("POST", ["destinations", id, action @ ("activate" | "revoke")]) => {
            let mut dest = saved_backup_destination(store, id)?;
            let activate = *action == "activate";
            if activate {
                let proof = destination_proof(store, id)?;
                let missing = if !backup_target::proof_current(&dest, proof.as_ref()) {
                    Some("test the destination before activating it")
                } else if proof.is_none_or(|p| p.recovery_key.is_none()) {
                    Some("test the destination again with the recovery key before activating it")
                } else {
                    None
                };
                if let Some(missing) = missing {
                    return Err(XpanelError::with_detail(
                        ErrorCode::PreconditionFailed,
                        missing,
                        [("stateChanged".to_owned(), json!(false))].into(),
                    ));
                }
            }
            dest.enabled = activate;
            dest.updated_at = now_iso_utc();
            store.server_settings().save_backup_destination(&dest)?;
            let row = destination_row(store, &dest)?;
            Ok(json!({ "outcome": row["state"], "destination": row }))
        }
        _ => Err(XpanelError::new(
            ErrorCode::NotFound,
            "backup workspace path not found",
        )),
    }
}

fn backup_schedule_wire(
    store: &StateStore,
    schedule: &BackupSchedule,
) -> xpanel_core::Result<Value> {
    Ok(json!({
        "enabled": schedule.enabled,
        "frequency": schedule.frequency,
        "kind": schedule.kind,
        "strictRetention": schedule.strict_retention,
        "cron": schedule.cron,
        "retentionCount": schedule.retention_count,
        "localCount": schedule.local_count,
        "retentionWeekly": schedule.retention_weekly,
        "retentionMonthly": schedule.retention_monthly,
        "compress": schedule.compress,
        "includeDatabases": schedule.include_databases,
        "includeMail": schedule.include_mail,
        "includeDns": schedule.include_dns,
        "includeControl": schedule.include_control,
        "selectedAccounts": selected_usernames(store, &schedule.selected_account_ids)?,
        "destinationIds": schedule.destination_ids,
        "updatedAt": schedule.updated_at,
    }))
}

/// The save request for `next`, with this server's own destinations and accounts.
pub(crate) fn backup_schedule_body(store: &StateStore, next: &Value) -> xpanel_core::Result<Value> {
    let current = store.server_settings().get_backup_schedule()?;
    let destinations = store.server_settings().list_backup_destinations()?;
    let mut body = next.clone();
    body["expectedRevision"] = json!(backups_workspace_revision(&destinations, &current));
    body["destinationIds"] = json!(current.destination_ids);
    body["selectedAccounts"] = backup_schedule_wire(store, &current)?["selectedAccounts"].clone();
    Ok(body)
}

/// `PUT /api/backups/workspace/schedule`: saves the schedule the agent's scheduler runs.
pub(crate) fn save_backup_schedule(store: &StateStore, body: &Value) -> xpanel_core::Result<Value> {
    let invalid = |m: &str| XpanelError::new(ErrorCode::Validation, m);
    let current = store.server_settings().get_backup_schedule()?;
    let destinations = store.server_settings().list_backup_destinations()?;
    if body.get("expectedRevision").and_then(Value::as_str)
        != Some(backups_workspace_revision(&destinations, &current).as_str())
    {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "The backup settings changed since they were loaded; reload and try again",
        ));
    }
    let frequency = body.get("frequency").and_then(Value::as_str).unwrap_or("");
    if !matches!(frequency, "hourly" | "daily" | "weekly" | "monthly") {
        return Err(invalid(
            "frequency must be hourly, daily, weekly or monthly",
        ));
    }
    let kind = match body.get("kind") {
        None | Some(Value::Null) => "compressed",
        Some(Value::String(k)) if ["compressed", "uncompressed"].contains(&k.as_str()) => {
            k.as_str()
        }
        Some(_) => {
            return Err(invalid("kind must be compressed or uncompressed"));
        }
    };
    let cron = match body.get("cron") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) if c.trim().is_empty() => None,
        Some(Value::String(c)) => {
            let c = c.split_whitespace().collect::<Vec<_>>().join(" ");
            xpanel_state::backup_cron::BackupCron::parse(&c).ok_or_else(|| {
                invalid("cron must be five UTC fields (minute hour day month weekday)")
            })?;
            Some(c)
        }
        Some(_) => return Err(invalid("cron must be a string")),
    };
    let retention_count = body
        .get("retentionCount")
        .and_then(Value::as_u64)
        .filter(|n| (1..=3650).contains(n))
        .ok_or_else(|| invalid("retentionCount must be 1 to 3650"))?;
    let count = |k: &str, max: u64| -> xpanel_core::Result<u32> {
        match body.get(k) {
            None | Some(Value::Null) => Ok(0),
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= max)
                .map(|n| n as u32)
                .ok_or_else(|| invalid(&format!("{k} must be 0 to {max}"))),
        }
    };
    let retention_weekly = count("retentionWeekly", 520)?;
    let retention_monthly = count("retentionMonthly", 240)?;
    let local_count = count("localCount", 3650)?;
    let compress = match body.get("compress") {
        None | Some(Value::Null) => "gzip",
        Some(Value::String(c)) if c == "gzip" || c == "zstd" => c.as_str(),
        Some(_) => return Err(invalid("compress must be gzip or zstd")),
    };
    let destination_ids: Vec<String> = match body.get("destinationIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|_| invalid("destinationIds must be a list of ids"))?,
    };
    for id in &destination_ids {
        let dest = destinations
            .iter()
            .find(|d| &d.id == id)
            .ok_or_else(|| invalid("destinationIds names an unknown destination"))?;
        if !dest.enabled
            || !backup_target::proof_current(dest, destination_proof(store, id)?.as_ref())
        {
            return Err(invalid(
                "only tested and activated destinations can receive scheduled archives",
            ));
        }
    }
    let accounts = store.list_stored_accounts(None)?;
    let selected_account_ids = match body.get("selectedAccounts") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(all)) if all == "all" => Vec::new(),
        Some(Value::Array(names)) => {
            let mut ids = Vec::new();
            for n in names {
                let found = n
                    .as_str()
                    .and_then(|n| accounts.iter().find(|a| a.username == n))
                    .ok_or_else(|| invalid("selectedAccounts names an unknown account"))?;
                ids.push(found.id.clone());
            }
            if ids.is_empty() {
                return Err(invalid("select at least one account, or all"));
            }
            // The page does not list a selected account that is in the Trash; it stays selected
            // for the day it is restored.
            for a in accounts.iter().filter(|a| a.trash.is_some()) {
                if current.selected_account_ids.contains(&a.id) && !ids.contains(&a.id) {
                    ids.push(a.id.clone());
                }
            }
            ids
        }
        Some(_) => {
            return Err(invalid(
                "selectedAccounts must be \"all\" or a list of usernames",
            ));
        }
    };
    let flag = |k: &str, default: bool| body.get(k).and_then(Value::as_bool).unwrap_or(default);
    let schedule = BackupSchedule {
        enabled: flag("enabled", false),
        frequency: frequency.to_owned(),
        kind: kind.to_owned(),
        strict_retention: flag("strictRetention", false),
        cron,
        retention_count: retention_count as u32,
        local_count,
        retention_weekly,
        retention_monthly,
        compress: compress.to_owned(),
        selected_account_ids,
        destination_ids,
        include_databases: flag("includeDatabases", true),
        include_mail: flag("includeMail", true),
        include_dns: flag("includeDns", true),
        include_control: flag("includeControl", true),
        updated_at: now_iso_utc(),
    };
    store.server_settings().save_backup_schedule(&schedule)?;
    backup_schedule_view(&store.live())
}

/// `GET /api/backups/schedule`: the schedule under the names a save takes, and its revision.
pub(crate) fn backup_schedule_view(store: &StateStore) -> xpanel_core::Result<Value> {
    let schedule = store.server_settings().get_backup_schedule()?;
    let destinations = store.server_settings().list_backup_destinations()?;
    Ok(json!({
        "schedule": backup_schedule_wire(store, &schedule)?,
        "revision": backups_workspace_revision(&destinations, &schedule),
    }))
}

/// Canonical payload for `backups.workspace.get` & `backups.workspace.dispatch`. `observed` is
/// the agent's run view, or `None` when the agent did not answer.
pub(crate) fn build_backups_workspace(
    store: &StateStore,
    path: Option<&str>,
    observed: Option<&Value>,
    profiles: &[Value],
) -> xpanel_core::Result<Value> {
    let destinations = store.server_settings().list_backup_destinations()?;
    let schedule = store.server_settings().get_backup_schedule()?;
    // The archives on disk as the agent listed them; none when the agent did not answer.
    let snapshots: Vec<Value> = observed
        .and_then(|o| o.get("archives"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let accounts: Vec<Value> = store
        .list_stored_accounts(None)?
        .into_iter()
        .map(|a| {
            json!({
                "id": a.id,
                "username": a.username,
                "primaryDomain": a.primary_domain,
                "status": format!("{:?}", a.status).to_ascii_lowercase(),
            })
        })
        .collect();
    let dest_rows = destinations
        .iter()
        .map(|d| destination_row(store, d))
        .collect::<xpanel_core::Result<Vec<Value>>>()?;
    let rev = backups_workspace_revision(&destinations, &schedule);

    if let Some(sub) = path {
        return match sub {
            "destinations" => Ok(json!({ "destinations": destinations })),
            "schedule" => Ok(json!({ "schedule": schedule })),
            "snapshots" => Ok(json!({ "snapshots": snapshots })),
            "runs" => observed.map(backup_runs_wire).ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "The host agent did not answer; backup runs are unknown",
                )
            }),
            "destination-lifecycle" => Ok(json!({
                "revision": rev,
                "destinations": dest_rows,
                "capabilities": {
                    "canTest": !profiles.is_empty(),
                    "profiles": profiles,
                },
            })),
            "credentials" => Ok(json!({ "profiles": profiles })),
            _ => Err(XpanelError::new(
                ErrorCode::NotFound,
                "backup workspace path not found",
            )),
        };
    }

    let schedule_wire = backup_schedule_wire(store, &schedule)?;
    let dest_items: Vec<Value> = destinations
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.protocol, "enabled": d.enabled }))
        .collect();
    let restore_points: Vec<Value> = snapshots
        .iter()
        .map(|s| {
            json!({
                "username": s["username"],
                "file": s["file"],
                "bytes": s["bytes"],
                "kind": s["kind"],
                "base": s["base"],
                "problem": s["problem"],
                "createdAt": crate::routes::xwhm::archive_created_at(s["file"].as_str().unwrap_or("")),
            })
        })
        .collect();
    let (scheduler_verified, scheduler_reason) = scheduler_state(observed);
    Ok(json!({
        "destinations": dest_items,
        "schedule": schedule_wire,
        "snapshots": snapshots,
        "revision": rev,
        "accounts": accounts,
        "restorePoints": restore_points,
        "application": {
            "status": "read",
            "nativeApplied": false,
            "schedulerVerified": scheduler_verified,
            "schedulerReason": scheduler_reason,
        },
    }))
}

/// Canonical payload for `GET /api/transfers/sessions` & `/api/transfers/credentials` & `convert-addon`.
pub(crate) fn build_transfers_sessions(store: &StateStore) -> xpanel_core::Result<Value> {
    Ok(json!({
        "sessions": crate::transfer_sessions::list(store)?,
        "cpanelImports": crate::cpanel_imports::list(store)?,
        "capabilities": crate::transfer_sessions::capabilities(),
    }))
}

pub(crate) const TRANSFER_CREDENTIAL_LIMIT: usize = 50;

/// Saved source credentials without their sealed tokens: a token never leaves the server, the
/// fingerprint lets an operator match it.
pub(crate) fn build_transfers_credentials(store: &StateStore) -> xpanel_core::Result<Value> {
    let doc = store
        .server_settings()
        .read_or_default("transfers/credentials.json", json!({ "credentials": [] }))?;
    let creds: Vec<Value> = doc
        .get("credentials")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| {
            json!({
                "id": c.get("id"),
                "label": c.get("label"),
                "kind": c.get("kind"),
                "nodeId": c.get("nodeId"),
                "expiresAt": c.get("expiresAt"),
                "fingerprint": c.get("fingerprint"),
                "createdAt": c.get("createdAt"),
                "createdBy": c.get("createdBy"),
            })
        })
        .collect();
    let rev = panel_config_revision("transfer-credentials", &json!(creds));
    Ok(json!({ "revision": rev, "credentials": creds, "limit": TRANSFER_CREDENTIAL_LIMIT }))
}

/// Canonical payload for `GET /api/server/file-sharing` (`NfsWorkspaceResponse`).
pub(crate) fn build_server_file_sharing(store: &StateStore) -> xpanel_core::Result<Value> {
    let read = |rel: &str| -> xpanel_core::Result<(Value, bool)> {
        let raw = store
            .server_settings()
            .read_or_default(rel, json!({ "shares": [] }))?;
        Ok(match xpanel_os::nfs::parse_share_config(&raw) {
            Ok(config) => (serde_json::to_value(config).unwrap_or(Value::Null), false),
            Err(_) => (json!({ "shares": [] }), true),
        })
    };
    let (saved, invalid) = read("file-sharing/shares.json")?;
    let (active, _) = read("file-sharing/applied.json")?;
    Ok(json!({
        "config": saved,
        "savedRevision": panel_config_revision("file-sharing", &saved),
        "activeRevision": panel_config_revision("file-sharing", &active),
        "invalid": invalid,
        "observed": {
            "state": "unavailable",
            "managedPresent": false,
            "shares": [],
            "foreignExports": [],
            "reason": "nfs_observation_unverified",
        },
    }))
}

/// Canonical payload for `GET /api/server/ips/overview` (`ServerIpsOverviewResponse`).
pub(crate) fn build_server_ips_overview(store: &StateStore) -> xpanel_core::Result<Value> {
    let ip_pool = store.get_ip_pool()?;
    let ipv6_ranges = store.get_ipv6_ranges()?;
    let acl_lists: Vec<Value> = store
        .list_reseller_acl_lists()?
        .into_iter()
        .map(|acl| {
            json!({
                "name": acl.name,
                "permissions": acl.acl,
            })
        })
        .collect();
    let mail_ip = store.get_mail_ip_config()?;
    let srv = store.get_server_settings()?;
    Ok(json!({
        "ipPool": ip_pool,
        "ipv6Ranges": ipv6_ranges,
        "aclLists": acl_lists,
        "remoteServiceIps": {
            "smtp": mail_ip.map(|m| m.domain_overrides.into_iter().filter_map(|o| o.ipv4).collect::<Vec<_>>()).unwrap_or_default(),
            "nameservers": srv.map(|s| s.settings.nameservers).unwrap_or_default(),
        },
    }))
}

/// The pool entries a reseller may see: its own and delegated addresses, its shared address, the
/// server's primary shared address its accounts default to, and the addresses of its accounts.
pub(crate) fn reseller_ip_pool(
    store: &StateStore,
    reseller_id: &str,
) -> xpanel_core::Result<Vec<ServerIpEntry>> {
    let canonical = |raw: &str| {
        xpanel_state::account_moves::canonical_ip(raw)
            .map(|(a, _)| a)
            .unwrap_or_default()
    };
    let reseller = store
        .get_reseller(reseller_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::Forbidden, "reseller context is unavailable"))?;
    let own: HashSet<String> = reseller
        .delegated_ips
        .iter()
        .chain(&reseller.shared_ip)
        .map(|a| canonical(a))
        .filter(|a| !a.is_empty())
        .collect();
    let accounts: HashSet<String> = store
        .list_stored_accounts(None)?
        .into_iter()
        .filter(|a| a.owner_id.as_deref() == Some(reseller_id))
        .map(|a| a.id)
        .collect();
    Ok(store
        .get_ip_pool()?
        .into_iter()
        .filter(|e| match e.owner_kind {
            xpanel_state::IpOwnerKind::Reseller => e.owner_id.as_deref() == Some(reseller_id),
            xpanel_state::IpOwnerKind::Account => {
                e.owner_id.as_ref().is_some_and(|id| accounts.contains(id))
            }
            xpanel_state::IpOwnerKind::Root => {
                own.contains(&canonical(&e.address))
                    || (e.role == xpanel_state::IpRole::Shared && e.is_primary)
            }
        })
        .collect())
}

/// Canonical payload for `GET /api/ips/usage` (`{ ips: IpUsageRow[] }`).
/// Where the host holds an address: on the interface the pool names, on another, or nowhere.
/// `interfaces` is the host's `ip addr` reading, `None` when it could not be read.
fn ip_binding(ip: &ServerIpEntry, interfaces: Option<&[Value]>) -> &'static str {
    let Some(interfaces) = interfaces else {
        return "unverified";
    };
    let held_on = |name: Option<&str>| {
        interfaces.iter().any(|i| {
            i["address"].as_str() == Some(ip.address.as_str())
                && name.is_none_or(|n| i["interfaceName"].as_str() == Some(n))
        })
    };
    if held_on(Some(&ip.interface_name)) {
        "configured"
    } else if held_on(None) {
        "other-interface"
    } else {
        "missing"
    }
}

pub(crate) fn build_ips_usage(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let interfaces = params["interfaces"].as_array().map(Vec::as_slice);
    let ips: Vec<ServerIpEntry> = store.get_ip_pool()?;
    let (trashed, accounts): (Vec<_>, Vec<_>) = store
        .list_stored_accounts(None)?
        .into_iter()
        .partition(|a| a.trash.is_some());
    let domains = store.live().list_domains(None)?;
    let rows: Vec<Value> = ips
        .into_iter()
        .map(|ip| {
            let uses = |a: &&xpanel_state::StoredAccount| {
                a.ipv4 == ip.address || a.ipv6.as_deref() == Some(ip.address.as_str())
            };
            let named = |list: &[xpanel_state::StoredAccount]| -> Vec<Value> {
                list.iter()
                    .filter(uses)
                    .map(|a| json!({ "username": a.username }))
                    .collect()
            };
            let matching_domains: Vec<Value> = accounts
                .iter()
                .filter(uses)
                .flat_map(|a| domains.iter().filter(move |d| d.account_id == a.id))
                .map(|d| json!({ "name": d.name }))
                .collect();
            json!({
                "id": ip.id,
                "address": ip.address,
                "version": ip.version,
                "role": ip.role,
                "isPrimary": ip.is_primary,
                "reserved": ip.reserved.unwrap_or(false),
                "binding": ip_binding(&ip, interfaces),
                "accounts": named(&accounts),
                // They still hold the address, and get it back when they are restored.
                "trashedAccounts": named(&trashed),
                "domains": matching_domains,
            })
        })
        .collect();
    Ok(json!({ "ips": rows }))
}

/// Canonical payload for `/api/server/panel/developer*` & `/api/account/developer*`.
pub(crate) fn build_developer_surface(surface: &str) -> xpanel_core::Result<Value> {
    let command = if surface == "xwhm" {
        "xwhmapi"
    } else {
        "xuapi"
    };
    let functions = crate::api_shell::functions(if surface == "xwhm" {
        xpanel_cli::functions::CliApiCommand::Xwhmapi
    } else {
        xpanel_cli::functions::CliApiCommand::Xuapi
    });
    Ok(json!({
        "surface": surface,
        "command": command,
        "available": true,
        "writes": false,
        "rawResponses": true,
        "functions": functions,
        "operations": crate::api_shell::read_descriptors(if surface == "xwhm" {
            crate::api_shell::DeveloperSurface::Administrator
        } else {
            crate::api_shell::DeveloperSurface::Account
        }),
    }))
}

/// Canonical payload for `GET /api/account/web-disk` (`WebDiskView`).
pub(crate) fn build_account_web_disk(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    // The listener answers only the names a certificate covers, as it does for calendars.
    let (served, unsecured) = dav_served_names(store, aid)?;
    let addresses: Vec<Value> = served
        .iter()
        .map(|d| json!({ "domain": d, "url": format!("https://{d}:2078") }))
        .collect();
    let mut logins = vec![json!({
        "kind": "main",
        "id": Value::Null,
        "login": acc.username,
        "directory": acc.home,
        "access": "read-write",
        "otherServices": [],
    })];
    for u in store.list_service_users(Some(aid))? {
        if u.services.webdisk {
            let mut others = Vec::new();
            if u.services.email {
                others.push("email");
            }
            if u.services.ftp {
                others.push("ftp");
            }
            logins.push(json!({
                "kind": "user",
                "id": u.id,
                "login": u.login,
                "directory": u.ftp_dir,
                "access": if u.webdisk_read_only.unwrap_or(false) { "read-only" } else { "read-write" },
                "otherServices": others,
            }));
        }
    }
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "port": 2078,
        "addresses": addresses,
        "unsecuredDomains": unsecured,
        "logins": logins,
        "authentication": "basic-over-tls",
    }))
}

/// The CalDAV/CardDAV listener the edge renders for each served account domain.
const CALDAV_PORT: u16 = 2080;
const DAV_PROFILE_PATH: &str = "/api/account/calendars-contacts/connection/apple.mobileconfig";

/// The account's active domains with a covering certificate (served by the DAV listener) and those
/// without one, as the compiler groups them; both sorted.
fn dav_served_names(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<(Vec<String>, Vec<String>)> {
    let certs: Vec<_> = store
        .list_certificates(None)?
        .into_iter()
        .filter(|c| c.account_id.as_deref().is_none_or(|a| a == aid))
        .collect();
    let covers = |names: &[String], host: &str| {
        names.iter().any(|p| {
            let p = p.to_ascii_lowercase();
            p == host
                || p.strip_prefix("*.").is_some_and(|rest| {
                    host.split_once('.')
                        .is_some_and(|(l, r)| !l.is_empty() && r == rest)
                })
        })
    };
    let (mut served, mut unsecured) = (Vec::new(), Vec::new());
    for d in store.list_domains(Some(aid))? {
        if d.account_id != aid || d.suspended {
            continue;
        }
        let host = d.name.to_ascii_lowercase();
        if certs.iter().any(|c| covers(&c.names, &host)) {
            served.push(d.name);
        } else {
            unsecured.push(d.name);
        }
    }
    served.sort();
    unsecured.sort();
    Ok((served, unsecured))
}

/// One login's collection URLs on the first served name of its own domain, else of the account.
fn dav_principal(kind: &str, login: &str, key: &str, served: &[String]) -> Value {
    let own = login.split_once('@').map(|(_, d)| d);
    let Some(domain) = own
        .filter(|d| served.iter().any(|s| s == d))
        .or_else(|| served.first().map(String::as_str))
    else {
        return json!({ "kind": kind, "login": login, "server": Value::Null, "principal": Value::Null,
            "calendar": Value::Null, "addressBook": Value::Null, "profile": Value::Null });
    };
    let server = format!("https://{domain}:{CALDAV_PORT}/");
    let principal = format!("{server}{key}/");
    json!({
        "kind": kind,
        "login": login,
        "server": server,
        "principal": principal,
        "calendar": format!("{principal}calendar/"),
        "addressBook": format!("{principal}addressbook/"),
        "profile": format!("{DAV_PROFILE_PATH}?principal={key}"),
    })
}

/// Canonical payload for `GET /api/account/calendars-contacts/connection` (`DavConfigView`), read
/// from saved state: the served names, the logins and their collection URLs.
pub(crate) fn build_dav_connection_info(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let (served, unsecured) = dav_served_names(store, aid)?;
    let mut principals = vec![dav_principal("main", &acc.username, "main", &served)];
    let mut users: Vec<_> = store
        .list_service_users(Some(aid))?
        .into_iter()
        .filter(|u| u.services.email)
        .collect();
    users.sort_by(|a, b| a.login.cmp(&b.login));
    for u in users {
        principals.push(dav_principal(
            "mailbox",
            &u.login.to_ascii_lowercase(),
            &u.id,
            &served,
        ));
    }
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "port": CALDAV_PORT,
        "addresses": served
            .iter()
            .map(|d| json!({ "domain": d, "url": format!("https://{d}:{CALDAV_PORT}/") }))
            .collect::<Vec<_>>(),
        "unsecuredDomains": unsecured,
        "principals": principals,
        "authentication": "basic-over-tls",
        "discovery": "srv-and-well-known",
    }))
}

/// Canonical payload for `GET /api/account/database-remote-access` (`RemoteDbAccessResponse`).
pub(crate) fn build_db_remote_access(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let entries = acc.database_remote_access.unwrap_or_default();
    let users = store.list_database_users(Some(aid))?.len();
    let databases = store.list_databases(Some(aid))?.len();
    let rev = db_remote_access_revision(aid, &entries);
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "revision": rev,
        "entries": entries,
        "limit": xpanel_state::validate::DATABASE_REMOTE_ACCESS_LIMIT,
        "users": users,
        "databases": databases,
        "capability": { "canChange": true, "reason": "qualified" },
        "application": { "status": "read", "nativeQualified": true },
    }))
}

pub(crate) fn db_remote_access_revision(
    aid: &str,
    entries: &[xpanel_state::DatabaseRemoteAccessEntry],
) -> String {
    panel_config_revision(&format!("db-remote-{aid}"), &json!({ "e": entries }))
}

/// Canonical payload for `GET /api/account/sec/waf` (`AccountWafView`).
/// The account's switches for each domain: ModSecurity, on unless the account turned it off, and
/// whether AI crawlers are kept out, as the server does unless the account chose. The
/// revision covers the whole switch file, so a save checks it like every other security record.
pub(crate) fn build_account_waf(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let sites = store.get_sec_waf_sites()?;
    let revision = sites
        .as_ref()
        .map(|r| {
            panel_config_revision(
                "sec-waf-sites",
                &serde_json::to_value(&r.policy).unwrap_or(Value::Null),
            )
        })
        .unwrap_or_else(|| panel_config_revision("sec-waf-sites", &Value::Null));
    let choices = sites.map(|r| r.policy).unwrap_or_default();
    let mut names: Vec<String> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| d.name)
        .collect();
    names.sort();
    let domains: Vec<Value> = names
        .into_iter()
        .map(|name| {
            json!({
                "domain": name,
                "modsecurity": choices.of(&name, aid).is_none_or(|s| s.modsecurity),
                "blockAiCrawlers": choices.blocks_ai_crawlers(&name, aid),
            })
        })
        .collect();
    let server_view = store.get_sec_waf()?.map(|rec| {
        json!({
            "requestsPerSecond": rec.policy.requests_per_second,
            "burst": rec.policy.burst,
            "deniedResponse": rec.policy.denied_response,
            "modsecurity": rec.policy.modsecurity,
            "lists": {
                "addresses": rec.policy.deny_ips.len(),
                "paths": rec.policy.deny_paths.len(),
                "userAgents": rec.policy.deny_user_agents.len(),
            },
        })
    });
    Ok(json!({
        "server": server_view,
        "clientMaxBodyMb": crate::server_settings::largest_upload_mb(store)?,
        "revision": revision,
        "domains": domains,
        "aiCrawlers": xpanel_os::ai_crawlers::listed(),
    }))
}

/// Canonical payload for `GET /api/account/cron` (`CronWorkspaceResponse`).
pub(crate) fn build_account_cron(
    store: &StateStore,
    aid_param: Option<&str>,
) -> xpanel_core::Result<Value> {
    let raw_jobs = store.list_cron_jobs(aid_param)?;
    let jobs: Vec<Value> = raw_jobs
        .iter()
        .map(|j| {
            let on_calendar = xpanel_core::cron::cron_to_on_calendar(&j.schedule).ok();
            json!({
                "id": j.id,
                "schedule": j.schedule,
                "command": j.command,
                "comment": j.comment,
                "enabled": j.enabled,
                "maxRuntimeSec": j.max_runtime_sec,
                "onCalendar": on_calendar.iter().collect::<Vec<_>>(),
                "scheduleSupported": on_calendar.is_some(),
            })
        })
        .collect();
    let used = jobs.len();
    let (acc_id, username, home) = if let Some(aid) = aid_param
        && let Some(acc) = store.get_account_by_id(aid)?
    {
        (acc.id, acc.username, acc.home)
    } else {
        (
            aid_param.unwrap_or("global").to_owned(),
            "global".to_owned(),
            "/home".to_owned(),
        )
    };
    let rev = panel_config_revision(&format!("cron-{acc_id}"), &json!(&raw_jobs));
    Ok(json!({
        "context": {
            "accountId": acc_id,
            "username": username,
            "home": home,
        },
        "revision": rev,
        "jobs": jobs,
        "capacity": {
            "maxJobs": 20,
            "used": used,
            "maxRuntimeSec": 300,
        },
        "capabilities": {
            "runNow": true,
            "observation": false,
            // Cron output goes through the local sendmail; a server without mail has none.
            "outputEmail": std::path::Path::new("/usr/sbin/sendmail").exists(),
            "unitPreview": true,
        },
    }))
}

/// The calendar fields of an instant in the host's local time, the zone the cron timers'
/// `OnCalendar=` expressions (which name no zone) are read in.
fn host_calendar_fields(secs: i64) -> xpanel_core::cron::CalendarFields {
    let t: libc::time_t = secs;
    // SAFETY: localtime_r writes only into the zeroed `tm` it is given and reads `t`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_wday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
    )
}

/// The host's time zone name: the zoneinfo entry /etc/localtime points to, else UTC.
fn host_time_zone() -> String {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| {
            let s = p.to_string_lossy().into_owned();
            s.split_once("zoneinfo/").map(|(_, z)| z.to_owned())
        })
        .unwrap_or_else(|| "UTC".to_owned())
}

/// Canonical payload for `POST /api/account/cron/preview`: the timer calendar a schedule renders
/// and its next starts, computed in the host's zone as the timer runs them.
pub(crate) fn cron_preview(body: &Value) -> xpanel_core::Result<Value> {
    let invalid = |msg: &str| XpanelError::new(ErrorCode::Validation, msg);
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("request body must be a JSON object"))?;
    if let Some(k) = obj
        .keys()
        .find(|k| !["schedule", "count"].contains(&k.as_str()))
    {
        return Err(invalid(&format!("unsupported field: {k}")));
    }
    let count = match obj.get("count") {
        None => 5,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=10).contains(n))
            .ok_or_else(|| invalid("count must be a whole number from 1 to 10"))?,
    };
    let schedule = obj
        .get("schedule")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if schedule.len() > 128 {
        return Err(invalid(
            "schedule must be a bounded 5-field cron expression",
        ));
    }
    let fields = xpanel_core::cron::parse_cron_schedule(schedule)?;
    let on_calendar = xpanel_core::cron::cron_to_on_calendar(schedule)?;
    let expanded = [
        fields.minute,
        fields.hour,
        fields.dom,
        fields.month,
        fields.dow,
    ]
    .join(" ");
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let runs =
        xpanel_core::cron::cron_next_runs(schedule, now, count as usize, host_calendar_fields)?;
    Ok(json!({
        "schedule": schedule,
        "expandedSchedule": expanded,
        "onCalendar": [on_calendar],
        "nextRuns": runs.into_iter().map(|t| crate::session::format_ms_iso(t * 1000)).collect::<Vec<_>>(),
        "timezone": host_time_zone(),
        "stateChanged": false,
    }))
}

/// Canonical payload for `GET /api/server/default-site` (`DefaultSiteConfigResponse`).
pub(crate) fn build_server_default_site(store: &StateStore) -> xpanel_core::Result<Value> {
    let srv = store.get_server_settings()?;
    let default_site = srv.and_then(|s| s.settings.default_site);
    let policy = match default_site.as_ref() {
        Some(ds) => serde_json::to_value(ds).unwrap_or_else(|_| json!({})),
        None => json!({
            "response": "reject",
            "redirectTo": Value::Null,
            "site": Value::Null,
            "refuseHttps": false,
        }),
    };
    let rev = panel_config_revision("default-site", &policy);
    Ok(json!({
        "configuration": {
            "policy": {
                "response": policy.get("response").cloned().unwrap_or_else(|| json!("reject")),
                "redirectTo": policy.get("redirectTo").cloned().unwrap_or(Value::Null),
                "site": policy.get("site").cloned().unwrap_or(Value::Null),
                "refuseHttps": policy.get("refuseHttps").and_then(Value::as_bool).unwrap_or(false),
            },
            "revision": rev,
        },
        "actions": { "save": true },
        "defaultSite": default_site,
    }))
}

/// Canonical payload for `GET /api/server/ssh` (`SshWorkspaceData`).
pub(crate) fn build_server_ssh(store: &StateStore) -> xpanel_core::Result<Value> {
    let srv = store.get_server_settings()?.map(|s| s.settings);
    let keys_doc = store
        .server_settings()
        .read_or_default("ssh-keys.json", json!({ "keys": [] }))?;
    // Before setup saves server.json the page shows the defaults; a save waits for setup.
    let settings =
        crate::server_ssh::settings_view(srv.as_ref().unwrap_or(&crate::default_server_settings()));
    Ok(json!({
        "settings": settings,
        "alarmChannels": crate::server_ssh::alarm_channels(store)?,
        "host": Value::Null,
        "ssh": srv.and_then(|s| s.ssh),
        "keys": keys_doc.get("keys").cloned().unwrap_or_else(|| json!([])),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_found_on_its_interface_another_or_none() {
        let ip: ServerIpEntry = serde_json::from_value(json!({
            "id": "a", "address": "192.0.2.10", "version": 4, "prefixLength": 24,
            "interfaceName": "eth0", "role": "shared", "ownerKind": "root", "ownerId": null,
            "ptrHostname": null, "isPrimary": true, "notes": "",
        }))
        .unwrap();
        let host = |iface: &str, address: &str| {
            vec![json!({ "address": address, "prefixLength": 24, "interfaceName": iface })]
        };
        assert_eq!(
            ip_binding(&ip, Some(&host("eth0", "192.0.2.10"))),
            "configured"
        );
        assert_eq!(
            ip_binding(&ip, Some(&host("eth1", "192.0.2.10"))),
            "other-interface"
        );
        assert_eq!(
            ip_binding(&ip, Some(&host("eth0", "192.0.2.11"))),
            "missing"
        );
        assert_eq!(ip_binding(&ip, None), "unverified");
    }

    #[test]
    fn a_schedule_is_validated_and_stored_as_sent() {
        let dir = std::env::temp_dir().join(format!("xpanel-schedule-{}", Uuid::new_v4()));
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.clone(),
            state_gid: None,
        });
        let revision = |store: &StateStore| {
            let s = store.server_settings();
            backups_workspace_revision(
                &s.list_backup_destinations().unwrap(),
                &s.get_backup_schedule().unwrap(),
            )
        };
        let body = |extra: Value| {
            let mut b = json!({
                "expectedRevision": revision(&store), "frequency": "daily", "retentionCount": 7,
            });
            b.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            b
        };
        for bad in [
            json!({ "kind": "tarball" }),
            json!({ "kind": 1 }),
            json!({ "kind": "incremental" }),
            json!({ "localCount": 3651 }),
        ] {
            let err = save_backup_schedule(&store, &body(bad.clone())).unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation, "{bad}");
        }
        let saved = save_backup_schedule(
            &store,
            &body(json!({ "localCount": 2, "strictRetention": true })),
        )
        .unwrap();
        assert_eq!(saved["schedule"]["localCount"], json!(2));
        assert_eq!(saved["schedule"]["strictRetention"], json!(true));
        let file = store.server_settings().get_backup_schedule().unwrap();
        assert_eq!(
            (file.kind.as_str(), file.local_count, file.strict_retention),
            ("compressed", 2, true)
        );
        let saved = save_backup_schedule(&store, &body(json!({ "kind": "uncompressed" }))).unwrap();
        assert_eq!(saved["schedule"]["kind"], json!("uncompressed"));
        // Left out, a schedule makes whole archives and prunes only after a good run.
        let saved = save_backup_schedule(&store, &body(json!({}))).unwrap();
        assert_eq!(saved["schedule"]["kind"], json!("compressed"));
        assert_eq!(saved["schedule"]["strictRetention"], json!(false));
        // What a read answers is what a save takes.
        let read = backup_schedule_view(&store).unwrap();
        assert_eq!(read, saved);
        let again = save_backup_schedule(&store, &body(read["schedule"].clone())).unwrap();
        let mut same = read["schedule"].clone();
        same["updatedAt"] = again["schedule"]["updatedAt"].clone();
        assert_eq!(again["schedule"], same);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removed_destination_leaves_the_schedule_too() {
        let dir = std::env::temp_dir().join(format!("xpanel-destination-{}", Uuid::new_v4()));
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.clone(),
            state_gid: None,
        });
        let [gone, kept] = ["one", "two"].map(|name| {
            let body = json!({
                "name": name, "kind": "local", "pathPrefix": format!("/srv/{name}"),
                "retentionDays": 30, "credentialRef": "local-disk",
            });
            let saved = save_backup_destination(&store, None, &body).unwrap();
            saved["destination"]["id"].as_str().unwrap().to_owned()
        });
        let settings = store.server_settings();
        let mut schedule = settings.get_backup_schedule().unwrap();
        schedule.destination_ids = vec![gone.clone(), kept.clone()];
        settings.save_backup_schedule(&schedule).unwrap();
        delete_backup_destination(&store, &gone).unwrap();
        let left = settings.get_backup_schedule().unwrap().destination_ids;
        assert_eq!(left, [kept]);
        let again = delete_backup_destination(&store, &gone).unwrap_err();
        assert_eq!(again.code, ErrorCode::NotFound);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
