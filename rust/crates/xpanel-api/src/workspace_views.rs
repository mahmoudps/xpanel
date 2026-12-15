//! Canonical workspace JSON builders aligning `xpanel-api` store reads with UI contracts.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Limit, Principal, XpanelError};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{Domain, ServerIpEntry, StateStore, StoredAccount, now_iso_utc};

use crate::CallerContext;

fn limit_to_json(limit: Limit) -> Value {
    match limit {
        Limit::Unlimited => json!("unlimited"),
        Limit::Bounded(n) => json!(n),
    }
}

fn scope_key(reseller_id: Option<&str>) -> &str {
    reseller_id.unwrap_or("root")
}

/// Canonical payload for `GET /api/server/support` (`SupportSummaryPayload`).
pub(crate) fn build_server_support(store: &StateStore) -> xpanel_core::Result<Value> {
    let saved = store
        .extended()
        .read_or_default("server/support.json", json!({}))?;
    let tickets = saved.get("tickets").cloned().unwrap_or_else(|| json!([]));
    let contact = saved
        .get("contact")
        .cloned()
        .unwrap_or_else(|| json!({ "state": "not-configured" }));
    let os_release = read_os_release_fields();
    let release_state = if os_release.0.is_some() {
        "read"
    } else {
        "unavailable"
    };
    Ok(json!({
        "summary": {
            "observedAt": now_iso_utc(),
            "host": "unavailable",
            "versions": {
                "panel": {
                    "state": "read",
                    "version": env!("CARGO_PKG_VERSION"),
                    "releasePath": Value::Null,
                },
                "node": "none (pure-rust)",
            },
            "os": {
                "profile": {
                    "id": os_release.0.as_deref().unwrap_or("linux"),
                    "versionId": os_release.1.as_deref().unwrap_or(""),
                    "family": "debian",
                },
                "release": {
                    "state": release_state,
                    "id": os_release.0,
                    "versionId": os_release.1,
                    "prettyName": os_release.2,
                },
            },
            "uptime": { "state": "unavailable", "seconds": Value::Null },
            "services": { "state": "unavailable", "items": [] },
            "generation": {
                "state": "none",
                "id": Value::Null,
                "status": Value::Null,
                "createdAt": Value::Null,
                "testedAt": Value::Null,
                "activatedAt": Value::Null,
                "checksum": Value::Null,
            },
            "drift": {
                "state": "none",
                "generationId": Value::Null,
                "manifestMissing": Value::Null,
                "count": Value::Null,
                "byReason": {},
            },
            "failedJobs": { "state": "read", "items": [] },
        },
        "manifest": {
            "id": "support-bundle",
            "schemaVersion": 1,
            "format": "tar.gz",
            "sections": [
                { "id": "versions", "text": "Panel runtime and OS metadata" },
                { "id": "services", "text": "System service health summary" },
                { "id": "generations", "text": "Latest desired-state generation" },
            ],
            "excluded": [
                { "id": "secrets", "text": "Tokens, private keys, password hashes" },
            ],
        },
        "contact": contact,
        "tickets": tickets,
    }))
}

fn read_os_release_fields() -> (Option<String>, Option<String>, Option<String>) {
    let Ok(raw) = std::fs::read_to_string("/etc/os-release") else {
        return (None, None, None);
    };
    let mut id = None;
    let mut version_id = None;
    let mut pretty = None;
    for line in raw.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let clean = v.trim().trim_matches('"').to_owned();
        match k.trim() {
            "ID" => id = Some(clean),
            "VERSION_ID" => version_id = Some(clean),
            "PRETTY_NAME" => pretty = Some(clean),
            _ => {}
        }
    }
    (id, version_id, pretty)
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

    let username_taken = !raw_user.is_empty() && store.get_account(&raw_user)?.is_some();
    let domain_taken = !raw_domain.is_empty() && store.get_domain(&raw_domain)?.is_some();

    let (user_status, user_reason) = if raw_user.is_empty() {
        ("empty", Value::Null)
    } else if !raw_user
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        ("invalid", json!("Username contains unsupported characters"))
    } else if username_taken {
        ("taken", json!("Username already exists"))
    } else {
        ("available", Value::Null)
    };

    let (domain_status, domain_reason) = if raw_domain.is_empty() {
        ("empty", Value::Null)
    } else if !raw_domain.contains('.') {
        ("invalid", json!("Domain name must include a dot"))
    } else if domain_taken {
        ("taken", json!("Domain already exists"))
    } else {
        ("available", Value::Null)
    };

    let owner_username = q
        .get("ownerId")
        .and_then(|oid| store.get_reseller(oid).ok().flatten().map(|r| r.username))
        .or_else(|| {
            caller.map(|c| match &c.principal {
                Principal::Root { username, .. }
                | Principal::Reseller { username, .. }
                | Principal::User { username, .. } => username.clone(),
            })
        });

    let selected_plan = plans.iter().find(|p| p.id == plan_id);
    let summary = selected_plan
        .map(|p| format!("Plan {}", p.name))
        .unwrap_or_default();
    let linux_user = if raw_user.is_empty() {
        Value::Null
    } else {
        json!(raw_user)
    };
    let domain_val = if raw_domain.is_empty() {
        Value::Null
    } else {
        json!(raw_domain)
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
            "status": "fits",
            "ownerUsername": owner_username,
            "accountsAfter": Value::Null,
            "assignedDiskMbAfter": selected_plan.map(|p| limit_to_json(p.resources.disk_mb)).unwrap_or(Value::Null),
            "limitsSummary": summary,
            "reason": Value::Null,
        },
        "preview": {
            "linuxUser": linux_user,
            "home": if raw_user.is_empty() { Value::Null } else { json!(format!("/home/{raw_user}")) },
            "apacheVhost": if raw_domain.is_empty() { Value::Null } else { json!(format!("/etc/apache2/sites-available/{raw_domain}.conf")) },
            "nginxServer": if raw_domain.is_empty() { Value::Null } else { json!(format!("/etc/nginx/sites-available/{raw_domain}.conf")) },
            "phpPool": if raw_user.is_empty() { Value::Null } else { json!(format!("/etc/php/8.3/fpm/pool.d/{raw_user}.conf")) },
            "dnsZone": domain_val,
            "mailDomain": domain_val,
        },
    }))
}

/// Canonical payload for `GET /api/server/account-templates` (`AccountTemplatesView`).
pub(crate) fn build_server_account_templates(store: &StateStore) -> xpanel_core::Result<Value> {
    let rel = "server/account-templates.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let doc = store
        .extended()
        .read_or_default(rel, json!({ "templates": [] }))?;
    let templates = doc.get("templates").cloned().unwrap_or_else(|| json!([]));
    let plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    let rev = panel_config_revision("account-templates", &templates);
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "revision": rev,
        "templates": templates,
        "plans": plans,
        "placeholders": ["{{domain}}", "{{username}}", "{{email}}"],
    }))
}

/// Canonical payload for `GET /api/accounts/web-templates` (`WebTemplatesView`).
pub(crate) fn build_accounts_web_templates(
    store: &StateStore,
    reseller_id: Option<&str>,
) -> xpanel_core::Result<Value> {
    let scope = scope_key(reseller_id);
    let rel = format!("accounts/web-templates/{scope}.json");
    let doc = store
        .extended()
        .read_or_default(&rel, json!({ "templates": {} }))?;
    let templates = doc.get("templates").and_then(Value::as_object);
    let shipped_default =
        "<!doctype html><html><body><h1>{{domain}}</h1><p>Site ready.</p></body></html>";
    let shipped_suspended =
        "<!doctype html><html><body><h1>{{domain}}</h1><p>Account suspended.</p></body></html>";
    let build_page = |kind: &str, shipped: &str| {
        let entry = templates.and_then(|m| m.get(kind));
        let html = entry
            .and_then(|v| v.get("html"))
            .and_then(Value::as_str)
            .unwrap_or(shipped);
        let updated_at = entry
            .and_then(|v| v.get("updatedAt"))
            .cloned()
            .unwrap_or(Value::Null);
        let state = if entry.is_some() { "custom" } else { "shipped" };
        json!({
            "state": state,
            "html": html,
            "updatedAt": updated_at,
            "shipped": shipped,
        })
    };
    let pages = json!({
        "default": build_page("default", shipped_default),
        "suspended": build_page("suspended", shipped_suspended),
    });
    let rev = panel_config_revision("web-templates", &pages);
    Ok(json!({
        "scope": scope,
        "revision": rev,
        "variables": ["{{domain}}", "{{username}}", "{{email}}"],
        "pages": pages,
    }))
}

/// Canonical payload for `GET /api/accounts/skeleton` (`SkeletonView`).
pub(crate) fn build_accounts_skeleton(
    store: &StateStore,
    reseller_id: Option<&str>,
) -> xpanel_core::Result<Value> {
    let scope = scope_key(reseller_id);
    let rel = format!("accounts/skeletons/{scope}.json");
    let doc = store
        .extended()
        .read_or_default(&rel, json!({ "files": [] }))?;
    let files = doc.get("files").cloned().unwrap_or_else(|| json!([]));
    let rev = panel_config_revision("skeleton", &files);
    Ok(json!({
        "scope": scope,
        "revision": rev,
        "files": files,
    }))
}

/// Canonical payload for `GET /api/server/account-enhancements` & `/api/accounts/enhancements`.
pub(crate) fn build_account_enhancements(
    store: &StateStore,
    reseller_id: Option<&str>,
) -> xpanel_core::Result<Value> {
    let rel = "plans/enhancements.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let raw = store.extended().read_or_default(rel, json!({}))?;
    let document = if raw.get("document").is_some() {
        raw.get("document").cloned().unwrap_or_else(|| json!({}))
    } else {
        json!({
            "definitions": raw.get("definitions").cloned().unwrap_or_else(|| json!([])),
            "planAssignments": raw.get("planAssignments").cloned().unwrap_or_else(|| json!({})),
            "accountAssignments": raw.get("accountAssignments").cloned().unwrap_or_else(|| json!({})),
            "resellerLimits": raw.get("resellerLimits").cloned().unwrap_or_else(|| json!({})),
        })
    };
    let rev = panel_config_revision("enhancements", &document);

    if let Some(rid) = reseller_id {
        let owned_accounts: Vec<Value> = store
            .list_stored_accounts(None)?
            .into_iter()
            .filter(|a| a.owner_id.as_deref() == Some(rid))
            .map(|a| {
                let vals = document
                    .get("accountAssignments")
                    .and_then(|m| m.get(&a.id))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                json!({
                    "id": a.id,
                    "username": a.username,
                    "values": vals,
                })
            })
            .collect();
        let limits = document
            .get("resellerLimits")
            .and_then(|m| m.get(rid))
            .cloned()
            .unwrap_or(Value::Null);
        return Ok(json!({
            "revision": rev,
            "definitions": document.get("definitions").cloned().unwrap_or_else(|| json!([])),
            "limits": limits,
            "usage": {},
            "accounts": owned_accounts,
        }));
    }

    let plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    let accounts: Vec<Value> = store
        .list_stored_accounts(None)?
        .into_iter()
        .map(|a| json!({ "id": a.id, "username": a.username, "ownerId": a.owner_id }))
        .collect();
    let resellers: Vec<Value> = store
        .list_resellers()?
        .into_iter()
        .map(|r| json!({ "id": r.id, "username": r.username }))
        .collect();

    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "revision": rev,
        "document": document,
        "directory": {
            "plans": plans,
            "accounts": accounts,
            "resellers": resellers,
        },
    }))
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
    let extra = store
        .extended()
        .read_or_default("tls/workspace.json", json!({}))?;
    let autossl = store
        .extended()
        .read_or_default("tls/autossl-scheduler.json", json!({}))?;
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
            json!({
                "id": c.id,
                "accountId": c.account_id,
                "username": c.account_id.as_deref().and_then(|aid| user_map.get(aid).copied()),
                "names": c.names,
                "source": c.source,
                "challenge": c.challenge,
                "notBefore": Value::Null,
                "notAfter": c.not_after,
                "autoRenew": c.auto_renew,
                "fingerprintSha256": Value::Null,
                "renewedAt": Value::Null,
                "assignedDomains": assigned,
            })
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
        "renewalScheduler": {
            "state": if autossl.get("enabled").and_then(Value::as_bool).unwrap_or(true) { "unavailable" } else { "disabled" },
            "enabled": autossl.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            "nextRunAt": Value::Null,
            "lastRunAt": autossl.get("lastRunAt").cloned().unwrap_or(Value::Null),
            "reason": Value::Null,
            "renewDays": autossl.get("renewDays").cloned().unwrap_or_else(|| json!(30)),
        },
        "path": path,
        "settings": extra,
    }))
}

/// Canonical payload for `GET /api/server/sec/autossl` (`AutoSslResponse`).
pub(crate) fn build_autossl_scheduler(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw = store
        .extended()
        .read_or_default("tls/autossl-scheduler.json", json!({}))?;
    let policy = json!({
        "enabled": raw.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "renewDays": raw.get("renewDays").and_then(Value::as_u64).unwrap_or(30),
        "replaceInvalid": raw.get("replaceInvalid").and_then(Value::as_bool).unwrap_or(false),
        "adminNotify": raw.get("adminNotify").and_then(Value::as_str).unwrap_or("problems"),
        "userNotify": raw.get("userNotify").and_then(Value::as_str).unwrap_or("failures"),
        "excludedAccounts": raw.get("excludedAccounts").cloned().unwrap_or_else(|| json!([])),
        "excludedDomains": raw.get("excludedDomains").cloned().unwrap_or_else(|| json!([])),
    });
    let rev = panel_config_revision("autossl", &policy);
    Ok(json!({
        "revision": rev,
        "policy": policy,
        "scheduler": {
            "state": "unavailable",
            "nextRunAt": Value::Null,
            "lastRunAt": raw.get("lastRunAt").cloned().unwrap_or(Value::Null),
            "reason": Value::Null,
            "renewDays": policy["renewDays"],
        },
        "queue": raw.get("queue").cloned().unwrap_or_else(|| json!([])),
        "log": raw.get("log").cloned().unwrap_or_else(|| json!([])),
    }))
}

/// Canonical payload for `GET /api/server/mail-server/{page}`.
pub(crate) fn build_mail_server_page(store: &StateStore, page: &str) -> xpanel_core::Result<Value> {
    match page {
        "routing" => {
            let accounts = store.list_stored_accounts(None)?;
            let acct_map: HashMap<&str, &str> = accounts
                .iter()
                .map(|a| (a.id.as_str(), a.username.as_str()))
                .collect();
            let domains = store.list_domains(None)?;
            let zones: HashSet<String> = store
                .list_zones(None)?
                .into_iter()
                .map(|z| z.name)
                .collect();
            let rows: Vec<Value> = domains
                .into_iter()
                .map(|d| {
                    let has_zone = zones.contains(&d.name);
                    let mailboxes = store
                        .list_service_users(Some(&d.account_id))
                        .map(|u| u.into_iter().filter(|s| s.services.email).count())
                        .unwrap_or(0);
                    let state = if !has_zone {
                        "zone-missing"
                    } else if mailboxes == 0 {
                        "no-mailboxes"
                    } else {
                        "mx-saved"
                    };
                    json!({
                        "domain": d.name,
                        "account": acct_map.get(d.account_id.as_str()).copied().unwrap_or("unknown"),
                        "mailboxes": mailboxes,
                        "zone": has_zone,
                        "mx": [],
                        "state": state,
                        "mode": "local",
                    })
                })
                .collect();
            Ok(json!({ "domains": rows, "truncated": false }))
        }
        "outbound" => Ok(json!({
            "host": "unavailable",
            "observedAt": now_iso_utc(),
            "settings": [],
        })),
        "server" => Ok(json!({
            "host": "unavailable",
            "observedAt": now_iso_utc(),
            "sources": {
                "postfix": "/etc/postfix/main.cf",
                "master": "/etc/postfix/master.cf",
                "dovecot": "/etc/dovecot/dovecot.conf",
                "desired": "desired-state",
            },
            "settings": [],
            "services": [],
        })),
        _ => Ok(json!({
            "routing": store.get_mail_routing()?,
            "ipConfig": store.get_mail_ip_config()?,
            "settings": store.extended().read_or_default("mail/server-config.json", json!({}))?,
        })),
    }
}

fn default_mailx_policy(section: &str) -> Value {
    match section {
        "spam" => json!({
            "enabled": true,
            "rejectScore": 15,
            "headerScore": 5,
            "greylistScore": 4,
            "blockedDomains": [],
        }),
        "greylist" => json!({ "domains": [] }),
        "spamd" => json!({
            "allowedIps": ["127.0.0.1"],
            "maxConnPerChild": 200,
            "children": 4,
            "timeoutTcp": 30,
            "timeoutChild": 300,
        }),
        "country" => json!({ "blocked": [] }),
        "bcc" => json!({ "alwaysBcc": Value::Null, "recipient": [], "sender": [] }),
        "marketing" => json!({
            "messageRateLimit": 60,
            "recipientRateLimit": 120,
            "recipientsPerMessage": 50,
            "destinationRateDelay": 1,
            "destinationConcurrency": 5,
            "rateWindow": 60,
        }),
        "routing" => json!({ "domains": [] }),
        "server" => json!({
            "postfix": {},
            "dovecot": {},
            "rbl": [],
            "certificates": { "smtp": Value::Null, "submission": Value::Null, "imap": Value::Null },
        }),
        "advanced" => json!({ "postfix": {} }),
        "relay" => json!({
            "enabled": false,
            "host": Value::Null,
            "port": 587,
            "username": Value::Null,
            "passwordSet": false,
        }),
        _ => json!({}),
    }
}

/// Canonical payload for `GET /api/server/mailx/{section}` (`MailxSectionResponse<TPolicy>`).
pub(crate) fn build_server_mailx_section(
    store: &StateStore,
    section: &str,
) -> xpanel_core::Result<Value> {
    let saved_doc = store
        .extended()
        .read_value_if_exists("server/server-mailx-put.json")?;
    let defaults = default_mailx_policy(section);
    let policy = saved_doc
        .as_ref()
        .filter(|d| d.get("section").and_then(Value::as_str) == Some(section))
        .and_then(|d| d.get("policy").cloned())
        .unwrap_or_else(|| defaults.clone());
    let revision = panel_config_revision(&format!("mailx-{section}"), &policy);
    Ok(json!({
        "section": section,
        "saved": saved_doc.is_some(),
        "revision": revision,
        "policy": policy,
        "defaults": defaults,
        "updatedAt": Value::Null,
        "updatedBy": Value::Null,
        "host": "unavailable",
        "observedAt": Value::Null,
        "state": "default",
    }))
}

/// Canonical payload for `GET /api/server/mail/{rest}` & `/api/server/mail/marketing`.
pub(crate) fn build_server_mail_dispatch(
    store: &StateStore,
    path: &str,
) -> xpanel_core::Result<Value> {
    match path {
        "marketing" => {
            let doc = store
                .extended()
                .read_or_default("mail/marketing.json", json!({}))?;
            let rev = panel_config_revision("mail-marketing", &doc);
            Ok(json!({
                "revision": rev,
                "groups": doc.get("groups").cloned().unwrap_or_else(|| json!([])),
                "subscribersTotal": doc.get("subscribersTotal").cloned().unwrap_or_else(|| json!(0)),
                "subscribers": doc.get("subscribers").cloned().unwrap_or_else(|| json!([])),
                "suppressedTotal": doc.get("suppressedTotal").cloned().unwrap_or_else(|| json!(0)),
                "suppressed": doc.get("suppressed").cloned().unwrap_or_else(|| json!([])),
                "templates": doc.get("templates").cloned().unwrap_or_else(|| json!([])),
                "campaigns": doc.get("campaigns").cloned().unwrap_or_else(|| json!([])),
                "flows": doc.get("flows").cloned().unwrap_or_else(|| json!([])),
            }))
        }
        "outbound" => {
            let rev = panel_config_revision("mail-outbound", &json!({}));
            Ok(json!({
                "revision": rev,
                "policy": {
                    "enabled": true,
                    "mailboxHourly": 100,
                    "mailboxDaily": 500,
                    "accountHourly": 250,
                    "accountDaily": 1500,
                    "domainHourly": 250,
                    "domainDaily": 1500,
                    "rules": [],
                },
                "holds": [],
                "usage": [],
            }))
        }
        _ => Ok(json!({
            "mailDomains": store.list_mail_domains(None)?,
            "routing": store.get_mail_routing()?,
            "mailIpConfig": store.get_mail_ip_config()?,
        })),
    }
}

/// Canonical payload for `GET /api/server/nginx-proxy` & `/api/server/nginx-proxy/domains/{domain}`.
pub(crate) fn build_server_nginx_proxy(
    store: &StateStore,
    domain_name: Option<&str>,
) -> xpanel_core::Result<Value> {
    let domains = store.list_domains(None)?;
    let accounts = store.list_stored_accounts(None)?;
    let acct_map: HashMap<&str, &str> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();

    if let Some(dname) = domain_name {
        let dom = domains
            .iter()
            .find(|d| d.name == dname)
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
        let account = acct_map
            .get(dom.account_id.as_str())
            .copied()
            .unwrap_or("unknown");
        let rules = store
            .get_domain_custom_config(&dom.id)?
            .map(|c| {
                c.cache_bypass_paths
                    .into_iter()
                    .map(|p| json!({ "path": p, "target": "", "websocket": false, "hostHeader": "", "refusal": Value::Null }))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let rev = panel_config_revision(&format!("nginx-proxy-{dname}"), &json!(&rules));
        return Ok(json!({
            "domain": {
                "name": dom.name,
                "account": account,
                "siteType": dom.site_type,
            },
            "state": "default",
            "revision": rev,
            "limit": 20,
            "updatedAt": Value::Null,
            "rules": rules,
        }));
    }

    let account_rows: Vec<Value> = accounts
        .iter()
        .map(|a| {
            let rev = panel_config_revision(&format!("nginx-acct-{}", a.id), &json!(&a.id));
            json!({
                "id": a.id,
                "username": a.username,
                "primaryDomain": a.primary_domain,
                "rules": 0,
                "cache": {
                    "state": "default",
                    "revision": rev,
                    "enabled": false,
                    "purgedAt": Value::Null,
                },
            })
        })
        .collect();
    let domain_rows: Vec<Value> = domains
        .iter()
        .map(|d| {
            json!({
                "name": d.name,
                "account": acct_map.get(d.account_id.as_str()).copied().unwrap_or("unknown"),
            })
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
        "publicOrigin": Value::Null,
    }))
}

/// Canonical payload for `backups.workspace.get` & `backups.workspace.dispatch`.
pub(crate) fn build_backups_workspace(
    store: &StateStore,
    path: Option<&str>,
) -> xpanel_core::Result<Value> {
    let destinations = store.extended().list_backup_destinations()?;
    let schedule = store.extended().get_backup_schedule()?;
    let snapshots = store.extended().list_backup_snapshots(None)?;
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
    let dest_rows: Vec<Value> = destinations
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "kind": d.protocol,
                "endpoint": d.host,
                "bucket": Value::Null,
                "region": Value::Null,
                "pathPrefix": d.bucket_or_path,
                "username": Value::Null,
                "retentionDays": d.retention_days,
                "enabled": d.enabled,
                "credentialRef": Value::Null,
                "state": if d.enabled { "unverified" } else { "unavailable" },
                "effectiveActive": false,
                "createdAt": d.updated_at,
            })
        })
        .collect();
    let rev = panel_config_revision(
        "backups-workspace",
        &json!({ "d": destinations.len(), "s": &schedule.updated_at }),
    );

    if let Some(sub) = path {
        return match sub {
            "destinations" => Ok(json!({ "destinations": destinations })),
            "schedule" => Ok(json!({ "schedule": schedule })),
            "snapshots" => Ok(json!({ "snapshots": snapshots })),
            "runs" => Ok(json!({
                "revision": rev,
                "lastScheduledAt": Value::Null,
                "runs": [],
            })),
            "destination-lifecycle" => Ok(json!({
                "revision": rev,
                "destinations": dest_rows,
                "capabilities": {
                    "canTest": false,
                    "profiles": [],
                },
            })),
            "credentials" => Ok(json!({ "profiles": [] })),
            _ => Err(XpanelError::new(
                ErrorCode::NotFound,
                "backup workspace path not found",
            )),
        };
    }

    let schedule_wire = json!({
        "enabled": schedule.enabled,
        "frequency": schedule.frequency,
        "cron": "0 3 * * *",
        "retentionCount": schedule.retain_count,
        "retentionWeekly": 4,
        "retentionMonthly": 3,
        "compress": "zstd",
        "includeDatabases": schedule.include_databases,
        "includeMail": schedule.include_mail,
        "includeDns": true,
        "includeControl": true,
        "selectedAccounts": if schedule.selected_account_ids.is_empty() { json!("all") } else { json!(schedule.selected_account_ids) },
        "destinationIds": schedule.destination_ids,
        "updatedAt": schedule.updated_at,
    });
    let dest_items: Vec<Value> = destinations
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.protocol, "enabled": d.enabled }))
        .collect();
    let restore_points: Vec<Value> = snapshots
        .iter()
        .map(|s| {
            json!({
                "username": s.username,
                "file": format!("{}.tar.zst", s.id),
                "bytes": s.size_bytes,
                "createdAt": s.created_at,
            })
        })
        .collect();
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
            "schedulerVerified": false,
            "schedulerReason": Value::Null,
        },
    }))
}

/// Canonical payload for `GET /api/transfers/sessions` & `/api/transfers/credentials` & `convert-addon`.
pub(crate) fn build_transfers_sessions(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw_sessions = store.extended().list_transfers()?;
    let sessions: Vec<Value> = raw_sessions
        .into_iter()
        .map(|s| {
            let rev = panel_config_revision(&s.id, &json!(&s.updated_at));
            json!({
                "session": {
                    "id": s.id,
                    "state": s.status,
                    "createdAt": s.updated_at,
                },
                "revision": rev,
                "summary": {
                    "source": s.source_host,
                    "state": s.status,
                    "foundCount": s.selected_accounts.len(),
                    "selectedCount": s.selected_accounts.len(),
                    "conflictCount": 0,
                    "unresolvedConflictCount": 0,
                    "readyCount": s.selected_accounts.len(),
                },
            })
        })
        .collect();
    Ok(json!({
        "sessions": sessions,
        "cpanelImports": [],
        "capabilities": {
            "discover": false,
            "execute": false,
            "live": false,
            "cpanelImport": true,
            "cpanelUploadMaxBytes": 1_073_741_824u64,
        },
    }))
}

pub(crate) fn build_transfers_credentials(store: &StateStore) -> xpanel_core::Result<Value> {
    let doc = store
        .extended()
        .read_or_default("transfers/credentials.json", json!({ "credentials": [] }))?;
    let creds = doc.get("credentials").cloned().unwrap_or_else(|| json!([]));
    let rev = panel_config_revision("transfer-credentials", &creds);
    Ok(json!({ "revision": rev, "credentials": creds }))
}

pub(crate) fn build_transfers_convert_addon(store: &StateStore) -> xpanel_core::Result<Value> {
    let accounts = store.list_stored_accounts(None)?;
    let acct_map: HashMap<&str, &StoredAccount> =
        accounts.iter().map(|a| (a.id.as_str(), a)).collect();
    let candidates: Vec<Value> = store
        .list_domains(None)?
        .into_iter()
        .filter(|d| format!("{:?}", d.kind).eq_ignore_ascii_case("addon"))
        .filter_map(|d| {
            acct_map.get(d.account_id.as_str()).map(|a| {
                json!({
                    "domainId": d.id,
                    "domain": d.name,
                    "docRoot": d.doc_root,
                    "account": {
                        "id": a.id,
                        "username": a.username,
                        "status": format!("{:?}", a.status).to_ascii_lowercase(),
                    },
                })
            })
        })
        .collect();
    let plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    Ok(json!({
        "candidates": candidates,
        "plans": plans,
        "capabilities": {
            "preview": true,
            "apply": false,
            "reason": "host_agent_required",
        },
        "journal": [],
    }))
}

/// Canonical payload for `GET /api/server/monitoring-alerts` (`MonitoringAlertsView`).
pub(crate) fn build_monitoring_alerts(store: &StateStore) -> xpanel_core::Result<Value> {
    let rel = "server/monitoring-alerts.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let raw = store.extended().read_or_default(rel, json!({}))?;
    let default_rules = json!([
        { "id": "load", "enabled": true, "threshold": 4.0 },
        { "id": "memory", "enabled": true, "threshold": 90 },
        { "id": "swap", "enabled": false, "threshold": 80 },
        { "id": "disk-space", "enabled": true, "threshold": 85 },
        { "id": "disk-inodes", "enabled": true, "threshold": 85 },
        { "id": "services", "enabled": true, "threshold": Value::Null },
        { "id": "drift", "enabled": false, "threshold": Value::Null },
        { "id": "certificates", "enabled": true, "threshold": 14 },
        { "id": "reboot", "enabled": false, "threshold": Value::Null },
        { "id": "bandwidth", "enabled": false, "threshold": 90 },
    ]);
    let rules = raw
        .get("rules")
        .filter(|v| v.is_array())
        .cloned()
        .unwrap_or(default_rules);
    let rev = panel_config_revision("monitoring-alerts", &rules);
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "rules": rules,
        "quiet": raw.get("quiet").cloned().unwrap_or(Value::Null),
        "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        "updatedBy": raw.get("updatedBy").cloned().unwrap_or(Value::Null),
        "revision": rev,
        "bounds": {
            "load": { "unit": "per-processor", "direction": "above", "min": 0.5, "max": 32, "decimals": 1, "default": 4.0 },
            "memory": { "unit": "percent", "direction": "above", "min": 50, "max": 99, "decimals": 0, "default": 90 },
            "swap": { "unit": "percent", "direction": "above", "min": 10, "max": 99, "decimals": 0, "default": 80 },
            "disk-space": { "unit": "percent", "direction": "above", "min": 50, "max": 99, "decimals": 0, "default": 85 },
            "disk-inodes": { "unit": "percent", "direction": "above", "min": 50, "max": 99, "decimals": 0, "default": 85 },
            "services": Value::Null,
            "drift": Value::Null,
            "certificates": { "unit": "days", "direction": "below", "min": 1, "max": 60, "decimals": 0, "default": 14 },
            "reboot": Value::Null,
            "bandwidth": { "unit": "percent", "direction": "above", "min": 50, "max": 100, "decimals": 0, "default": 90 },
        },
        "delivery": {
            "scheduler": { "everyMinutes": 5, "lastRun": Value::Null },
            "state": "none",
            "channels": { "alerts": false, "email": 0, "webhook": false, "active": [] },
            "pending": [],
            "log": [],
        },
        "evaluationState": "none",
        "evaluation": Value::Null,
    }))
}

/// Canonical payload for `GET /api/server/panel/notifications` (`NotificationChannelsView`).
pub(crate) fn build_panel_notifications(store: &StateStore) -> xpanel_core::Result<Value> {
    let rel = "panel/notifications.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let raw = store.extended().read_or_default(rel, json!({}))?;
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "settings": {
            "recipients": raw.get("recipients").cloned().unwrap_or_else(|| json!([])),
            "events": raw.get("events").cloned().unwrap_or_else(|| json!([])),
            "webhook": raw.get("webhook").cloned().unwrap_or(Value::Null),
            "emailMinimumSeverity": raw.get("emailMinimumSeverity").cloned().unwrap_or_else(|| json!("warning")),
            "telegram": raw.get("telegram").cloned().unwrap_or(Value::Null),
        },
        "channels": raw.get("channels").cloned().unwrap_or_else(|| json!({})),
        "templates": raw.get("templates").cloned().unwrap_or_else(|| json!([])),
    }))
}

/// Canonical payload for `GET /api/server/file-sharing` (`NfsWorkspaceResponse`).
pub(crate) fn build_server_file_sharing(store: &StateStore) -> xpanel_core::Result<Value> {
    let doc = store
        .extended()
        .read_or_default("file-sharing/shares.json", json!({ "shares": [] }))?;
    let shares = doc.get("shares").cloned().unwrap_or_else(|| json!([]));
    let rev = panel_config_revision("file-sharing", &shares);
    Ok(json!({
        "config": { "shares": shares },
        "savedRevision": rev,
        "activeRevision": rev,
        "invalid": false,
        "observed": {
            "state": "unavailable",
            "managedPresent": false,
            "shares": [],
            "foreignExports": [],
            "reason": Value::Null,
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

/// Canonical payload for `GET /api/ips/usage` (`{ ips: IpUsageRow[] }`).
pub(crate) fn build_ips_usage(store: &StateStore) -> xpanel_core::Result<Value> {
    let ips: Vec<ServerIpEntry> = store.get_ip_pool()?;
    let accounts = store.list_stored_accounts(None)?;
    let domains = store.list_domains(None)?;
    let rows: Vec<Value> = ips
        .into_iter()
        .map(|ip| {
            let matching_accounts: Vec<Value> = accounts
                .iter()
                .filter(|a| a.ipv4 == ip.address || a.ipv6.as_deref() == Some(ip.address.as_str()))
                .map(|a| json!({ "username": a.username }))
                .collect();
            let matching_domains: Vec<Value> = accounts
                .iter()
                .filter(|a| a.ipv4 == ip.address || a.ipv6.as_deref() == Some(ip.address.as_str()))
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
                "binding": "unverified",
                "accounts": matching_accounts,
                "domains": matching_domains,
            })
        })
        .collect();
    Ok(json!({ "ips": rows }))
}

/// Canonical payload for `GET /api/server/trusted-proxies` (`TrustedProxiesResponse`).
pub(crate) fn build_trusted_proxies(store: &StateStore) -> xpanel_core::Result<Value> {
    let rel = "server/trusted-proxies.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let raw = store.extended().read_or_default(rel, json!({}))?;
    let policy = json!({
        "cidrs": raw.get("cidrs").or_else(|| raw.get("proxies")).cloned().unwrap_or_else(|| json!([])),
        "header": raw.get("header").and_then(Value::as_str).unwrap_or("X-Forwarded-For"),
    });
    let rev = panel_config_revision("trusted-proxies", &policy);
    Ok(json!({
        "state": if exists { "saved" } else { "default" },
        "policy": policy,
        "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        "revision": rev,
        "observation": {
            "state": "unavailable",
            "active": Value::Null,
            "activation": "unavailable",
            "reason": Value::Null,
        },
        "application": "idle",
    }))
}

/// Canonical payload for `GET /api/server/nodes` (`NodesResponse`).
pub(crate) fn build_server_nodes(store: &StateStore) -> xpanel_core::Result<Value> {
    let nodes = store.extended().list_cluster_nodes()?;
    let srv_hostname = store
        .get_server_settings()?
        .map(|s| s.settings.hostname)
        .filter(|h| !h.is_empty());
    let rev = panel_config_revision("server-nodes", &json!(&nodes));
    Ok(json!({
        "config": { "nodes": nodes },
        "savedRevision": rev,
        "invalid": false,
        "thisServer": {
            "hostname": srv_hostname,
            "id": "local",
        },
        "singleNode": nodes.is_empty(),
        "channel": {
            "verification": "unavailable",
            "reason": Value::Null,
        },
        "invitations": {
            "active": 0,
            "expiresAt": Value::Null,
        },
        "nodes": nodes,
    }))
}

/// Canonical payload for `GET /api/server/panel/languages` (`LanguagesResponse`).
pub(crate) fn build_panel_languages(store: &StateStore) -> xpanel_core::Result<Value> {
    let rel = "panel/languages.json";
    let exists = store.extended().read_value_if_exists(rel)?.is_some();
    let raw = store.extended().read_or_default(rel, json!({}))?;
    let offered_set: HashSet<String> = raw
        .get("offered")
        .or_else(|| raw.get("locales"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().or_else(|| v.get("tag").and_then(Value::as_str)))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| HashSet::from(["en".to_owned(), "ar".to_owned()]));
    let locales = json!([
        {
            "tag": "en",
            "name": "English",
            "nativeName": "English",
            "dir": "ltr",
            "source": "built-in",
            "offered": offered_set.contains("en"),
            "messages": 1,
            "override": false,
        },
        {
            "tag": "ar",
            "name": "Arabic",
            "nativeName": "العربية",
            "dir": "rtl",
            "source": "built-in",
            "offered": offered_set.contains("ar"),
            "messages": 1,
            "override": false,
        }
    ]);
    let copies = raw.get("copies").cloned().unwrap_or_else(|| json!([]));
    let default_locale = raw
        .get("defaultLocale")
        .and_then(Value::as_str)
        .unwrap_or("en");
    let rev = panel_config_revision(
        "languages",
        &json!({ "offered": offered_set, "defaultLocale": default_locale }),
    );
    Ok(json!({
        "locales": locales,
        "defaultLocale": default_locale,
        "policyState": if exists { "saved" } else { "default" },
        "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        "revision": rev,
        "copies": copies,
    }))
}

/// Canonical payload for `/api/server/panel/developer*` & `/api/account/developer*`.
pub(crate) fn build_developer_surface(
    store: &StateStore,
    surface: &str,
) -> xpanel_core::Result<Value> {
    let command = if surface == "xwhm" {
        "xwhmapi"
    } else {
        "xuapi"
    };
    let functions = if surface == "xwhm" {
        json!([
            { "module": "system", "fn": "health", "method": "GET", "path": "/api/server/health", "params": [] },
            { "module": "accounts", "fn": "list", "method": "GET", "path": "/api/accounts", "params": [] },
            { "module": "services", "fn": "status", "method": "GET", "path": "/api/services", "params": [] },
        ])
    } else {
        json!([
            { "module": "account", "fn": "home", "method": "GET", "path": "/api/account/home", "params": [] },
            { "module": "domains", "fn": "list", "method": "GET", "path": "/api/domains", "params": [] },
            { "module": "cron", "fn": "list", "method": "GET", "path": "/api/account/cron", "params": [] },
        ])
    };
    Ok(json!({
        "surface": surface,
        "command": command,
        "available": true,
        "writes": false,
        "rawResponses": true,
        "functions": functions,
        "operations": [],
        "webhooks": store.extended().read_or_default("developer/webhooks.json", json!({ "hooks": [] }))?,
    }))
}

/// Canonical payload for `GET /api/account/site-health` (`SiteHealthView`).
pub(crate) fn build_account_site_health(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let domains = store.list_domains(Some(aid))?;
    let total = domains.len();
    let domain_rows: Vec<Value> = domains
        .into_iter()
        .map(|d| {
            json!({
                "domainId": d.id,
                "name": d.name,
                "kind": d.kind,
                "checks": [],
            })
        })
        .collect();
    Ok(json!({
        "context": { "accountId": aid },
        "checkedAt": now_iso_utc(),
        "domains": domain_rows,
        "total": total,
        "truncated": false,
        "scope": {
            "dns": "unavailable",
            "http": "unavailable",
            "certificate": "unavailable",
            "php": "unavailable",
        },
    }))
}

/// Canonical payload for `GET /api/account/mailx/{rest}` (including `archive`).
pub(crate) fn build_account_mailx_dispatch(
    store: &StateStore,
    aid: &str,
    path: &str,
) -> xpanel_core::Result<Value> {
    let domains = store.list_domains(Some(aid))?;
    let users = store.list_service_users(Some(aid))?;
    let mail_logins: Vec<String> = users
        .into_iter()
        .filter(|u| u.services.email)
        .map(|u| u.login)
        .collect();
    if path == "collections" {
        let mailboxes: Vec<Value> = mail_logins
            .iter()
            .map(|login| {
                json!({
                    "login": login,
                    "calendars": [],
                    "contacts": [],
                    "count": 0,
                })
            })
            .collect();
        return Ok(json!({ "mailboxes": mailboxes }));
    }
    if path == "archive" {
        let choices: Vec<Value> = domains
            .iter()
            .map(|d| {
                let dom_boxes: Vec<&str> = mail_logins
                    .iter()
                    .filter(|l| l.ends_with(&format!("@{}", d.name)))
                    .map(String::as_str)
                    .collect();
                json!({ "domain": d.name, "mailboxes": dom_boxes })
            })
            .collect();
        let policy = store.extended().read_or_default(
            &format!("mailx/archive-{aid}.json"),
            json!({ "domains": [] }),
        )?;
        let rev = panel_config_revision(&format!("mailx-archive-{aid}"), &policy);
        return Ok(json!({
            "saved": false,
            "revision": rev,
            "choices": choices,
            "policy": policy,
            "updatedAt": Value::Null,
            "host": "unavailable",
            "observedAt": Value::Null,
            "state": "default",
            "rows": [],
            "capabilities": { "retentionJobs": false },
        }));
    }
    Ok(json!({
        "mailDomains": store.list_mail_domains(Some(aid))?,
        "routing": store.get_mail_routing()?,
        "mailIpConfig": store.get_mail_ip_config()?,
    }))
}

/// Canonical payload for `GET /api/account/directory-privacy` (`DirectoryPrivacyView`).
pub(crate) fn build_directory_privacy(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let roots: Vec<Value> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| json!({ "domain": d.name, "path": d.doc_root }))
        .collect();
    let saved = store.extended().read_or_default(
        &format!("web/directory-privacy/{aid}.json"),
        json!({ "directories": [] }),
    )?;
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "roots": roots,
        "capabilities": { "canSave": false, "reason": "engine" },
        "directories": saved.get("directories").cloned().unwrap_or_else(|| json!([])),
        "application": {
            "status": "read",
            "httpStatus": Value::Null,
            "protectionVerified": Value::Null,
        },
    }))
}

/// Canonical payload for `GET /api/account/web-disk` (`WebDiskView`).
pub(crate) fn build_account_web_disk(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let domains = store.list_domains(Some(aid))?;
    let addresses: Vec<Value> = domains
        .iter()
        .map(|d| json!({ "domain": d.name, "url": format!("https://{}:2078", d.name) }))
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
        "unsecuredDomains": [],
        "logins": logins,
        "authentication": "basic-over-tls",
    }))
}

/// Canonical payload for `GET /api/account/calendars-contacts/connection` (`DavConfigView`).
pub(crate) fn build_dav_connection_info(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let mut principals = Vec::new();
    if aid != "global"
        && let Some(acc) = store.get_account_by_id(aid)?
    {
        principals.push(json!({
            "kind": "main",
            "login": acc.username,
            "profile": Value::Null,
        }));
        for u in store.list_service_users(Some(aid))? {
            if u.services.email {
                principals.push(json!({
                    "kind": "mailbox",
                    "login": u.login,
                    "profile": Value::Null,
                }));
            }
        }
    }
    Ok(json!({ "principals": principals }))
}

/// Canonical payload for `GET /api/account/database-remote-access` (`RemoteDbAccessResponse`).
pub(crate) fn build_db_remote_access(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let hosts = store.extended().get_remote_db_hosts(aid)?;
    let entries = acc.database_remote_access.unwrap_or_default();
    let users = store.list_database_users(Some(aid))?.len();
    let databases = store.list_databases(Some(aid))?.len();
    let rev = panel_config_revision(
        &format!("db-remote-{aid}"),
        &json!({ "e": &entries, "h": &hosts }),
    );
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "revision": rev,
        "entries": entries,
        "hosts": hosts,
        "limit": 50,
        "users": users,
        "databases": databases,
        "capability": {
            "canChange": false,
            "reason": "native_provider_unavailable",
        },
        "application": {
            "status": "read",
            "nativeQualified": false,
        },
    }))
}

/// Canonical payload for `GET /api/account/staging` (`StagingWorkspaceResponse`).
pub(crate) fn build_staging_list(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let apps = store.extended().list_installed_apps(aid)?;
    let domains: Vec<Value> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.kind }))
        .collect();
    let rev = panel_config_revision(&format!("staging-{aid}"), &json!(&apps));
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "domains": domains,
        "records": [],
        "apps": apps,
        "revision": rev,
        "capabilities": { "agent": false },
    }))
}

/// Canonical payload for `GET /api/domains/{domainId}/web-directives/{kind}` (`DirectiveResponse<TModel>`).
pub(crate) fn build_domain_web_directives(
    store: &StateStore,
    dom: &Domain,
    kind: &str,
) -> xpanel_core::Result<Value> {
    let cfg = store.get_domain_custom_config(&dom.id)?;
    let rev = panel_config_revision(&format!("web-dir-{}-{kind}", dom.id), &json!(&cfg));
    let model = match kind {
        "hotlink" => json!({
            "enabled": false,
            "allowedHosts": [],
            "extensions": ["jpg", "jpeg", "gif", "png", "bmp"],
            "allowEmptyReferrer": true,
            "redirectUrl": Value::Null,
        }),
        "indexes" => json!({ "listing": "inherit" }),
        "redirects" | "error-pages" | "handlers" | "mime-types" => json!({ "entries": [] }),
        _ => json!({}),
    };
    let managed = if matches!(kind, "redirects" | "hotlink") {
        json!(false)
    } else {
        json!({ "present": false })
    };
    Ok(json!({
        "feature": kind,
        "context": {
            "accountId": dom.account_id,
            "domainId": dom.id,
            "domainName": dom.name,
            "path": format!("{}/.htaccess", dom.doc_root),
            "engine": "apache",
        },
        "document": {
            "exists": false,
            "revision": rev,
            "sizeBytes": 0,
            "unmanagedLines": 0,
        },
        "managed": managed,
        "model": model,
        "conflict": Value::Null,
        "capabilities": {
            "canSave": false,
            "reason": "engine",
        },
        "system": [],
        "domain": dom,
        "kind": kind,
        "customConfig": cfg,
    }))
}

/// Canonical payload for `GET /api/domains/{domainId}/htaccess` (`HtaccessView`).
pub(crate) fn build_domain_htaccess(
    store: &StateStore,
    dom: &Domain,
) -> xpanel_core::Result<Value> {
    let saved = store.extended().read_or_default(
        &format!("domains/htaccess/{}.json", dom.id),
        json!({ "content": "" }),
    )?;
    let content = saved.get("content").and_then(Value::as_str).unwrap_or("");
    let rev = panel_config_revision(&format!("htaccess-{}", dom.id), &saved);
    Ok(json!({
        "context": {
            "domainId": dom.id,
            "domainName": dom.name,
            "path": format!("{}/.htaccess", dom.doc_root),
            "engine": "apache",
        },
        "document": {
            "exists": !content.is_empty(),
            "content": content,
            "sizeBytes": content.len(),
            "mtime": Value::Null,
            "revision": rev,
        },
        "versions": [],
        "policy": { "valid": true, "issues": [] },
        "capabilities": {
            "canValidate": false,
            "canSave": false,
            "canRestore": false,
            "reason": "engine",
        },
        "domain": dom,
        "htaccess": saved,
    }))
}

/// Canonical payload for `GET /api/account/dynamic-dns` (`DynamicDnsResponse`).
pub(crate) fn build_account_dynamic_dns(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let saved = store
        .extended()
        .read_or_default(&format!("dns/dynamic/{aid}.json"), json!({ "entries": [] }))?;
    let entries = saved.get("entries").cloned().unwrap_or_else(|| json!([]));
    let zones: Vec<Value> = store
        .list_zones(Some(aid))?
        .into_iter()
        .map(|z| json!({ "name": z.name }))
        .collect();
    let rev = panel_config_revision(&format!("ddns-{aid}"), &entries);
    Ok(json!({
        "context": { "accountId": aid },
        "revision": rev,
        "entries": entries,
        "zones": zones,
        "limit": 25,
    }))
}

/// Canonical payload for `GET /api/account/web-stats` (`WebStatsView`).
pub(crate) fn build_account_web_stats(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let rev = panel_config_revision(&format!("web-stats-{aid}"), &json!(&acc.id));
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "observedAt": now_iso_utc(),
        "engines": {
            "analog": { "installed": false, "entitled": true },
            "awstats": { "installed": false, "entitled": true },
            "webalizer": { "installed": false, "entitled": true },
        },
        "geoip": { "installed": false, "month": Value::Null, "source": "none" },
        "schedule": { "intervalHours": Value::Null, "lastRunAt": Value::Null, "nextRunAt": Value::Null },
        "choice": { "choosable": ["awstats", "webalizer", "analog"], "revision": rev },
        "sites": [],
        "selection": Value::Null,
        "months": [],
        "report": Value::Null,
    }))
}

/// Canonical payload for `GET /api/account/sec/waf` (`AccountWafView`).
pub(crate) fn build_account_waf(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let saved = store.extended().read_or_default(
        &format!("web/account-waf/{aid}.json"),
        json!({ "modsecurity": true }),
    )?;
    let default_modsec = saved
        .get("modsecurity")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let site_modsec = store
        .get_sec_waf_sites()?
        .and_then(|s| s.policy.sites.get(aid).map(|e| e.modsecurity));
    let modsecurity = site_modsec.unwrap_or(default_modsec);
    let domains: Vec<Value> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| json!({ "domain": d.name, "modsecurity": modsecurity }))
        .collect();
    let srv_waf = store.get_sec_waf()?;
    let server_view = srv_waf.map(|rec| {
        json!({
            "requestsPerSecond": rec.policy.requests_per_second.unwrap_or(0),
            "burst": rec.policy.burst.unwrap_or(0),
            "maxBodyMb": rec.policy.max_body_mb.unwrap_or(0),
            "deniedResponse": rec.policy.denied_response,
            "modsecurity": rec.policy.modsecurity,
            "lists": {
                "addresses": rec.policy.deny_ips.len(),
                "paths": rec.policy.deny_paths.len(),
                "userAgents": rec.policy.deny_user_agents.len(),
            },
        })
    });
    let rev = panel_config_revision(
        &format!("account-waf-{aid}"),
        &json!({ "m": modsecurity, "d": domains.len() }),
    );
    Ok(json!({
        "server": server_view,
        "live": Value::Null,
        "revision": rev,
        "domains": domains,
    }))
}

/// Canonical payload for `GET /api/account/ip-blocker` (`IpBlockerView`).
pub(crate) fn build_account_ip_blocker(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let extras = store.extended().get_web_extras(aid)?;
    let entries: Vec<Value> = extras
        .ip_blocker
        .iter()
        .map(|ip| json!({ "entry": ip, "first": ip, "last": ip }))
        .collect();
    let rev = panel_config_revision(&format!("ip-blocker-{aid}"), &json!(&entries));
    Ok(json!({
        "revision": rev,
        "limit": 100,
        "updatedAt": extras.updated_at,
        "entries": entries,
        "accountId": aid,
        "blockedIps": extras.ip_blocker,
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
            json!({
                "id": j.id,
                "schedule": j.schedule,
                "command": j.command,
                "comment": j.comment,
                "enabled": j.enabled,
                "onCalendar": [],
                "scheduleSupported": true,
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
            "runNow": false,
            "observation": false,
            "outputEmail": true,
            "unitPreview": true,
        },
    }))
}

/// Canonical payload for `GET /api/server/monitoring/performance` (`PerformanceHistory`).
pub(crate) fn build_monitoring_performance_history(raw: &Value, query: &str) -> Value {
    let window = query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == "window")
        .map(|(_, v)| v)
        .filter(|w| matches!(*w, "1h" | "6h" | "24h" | "7d" | "30d"))
        .unwrap_or("24h");
    let now = now_iso_utc();
    let from = raw
        .get("from")
        .and_then(Value::as_str)
        .unwrap_or(now.as_str())
        .to_owned();
    let to = raw
        .get("to")
        .and_then(Value::as_str)
        .unwrap_or(now.as_str())
        .to_owned();
    let items = raw
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let points: Vec<Value> = items
        .iter()
        .map(|s| {
            let cpu = s.get("cpuPercent").and_then(Value::as_f64);
            let mem = s.get("memoryMb").and_then(Value::as_f64);
            let load1 = s.get("load1").and_then(Value::as_f64);
            let procs = s.get("processes").and_then(Value::as_f64);
            let disk = s.get("diskMb").and_then(Value::as_f64);
            let mut vals = Map::new();
            let mut insert_metric = |k: &str, v: Option<f64>| {
                if let Some(n) = v {
                    vals.insert(k.to_owned(), json!({ "avg": n, "max": n }));
                } else {
                    vals.insert(k.to_owned(), Value::Null);
                }
            };
            insert_metric("cpuPercent", cpu);
            insert_metric("memoryMb", mem);
            insert_metric("load1", load1);
            insert_metric("processes", procs);
            insert_metric("diskMb", disk);
            json!({
                "at": s.get("at").cloned().unwrap_or_else(|| json!(now)),
                "samples": 1,
                "values": Value::Object(vals),
            })
        })
        .collect();
    json!({
        "state": "read",
        "window": window,
        "from": from,
        "to": to,
        "bucketSeconds": 300,
        "samples": points.len(),
        "truncated": raw.get("hasMore").and_then(Value::as_bool).unwrap_or(false),
        "points": points,
    })
}

/// Canonical payload for `GET /api/account/ftp/anonymous` (`AnonymousFtpView`).
pub(crate) fn build_ftp_anonymous(store: &StateStore, aid: &str) -> xpanel_core::Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let saved = store.extended().read_or_default(
        &format!("ftp/anonymous/{aid}.json"),
        json!({ "enabled": false, "incomingEnabled": false }),
    )?;
    let enabled = saved
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let uploads = saved
        .get("incomingEnabled")
        .or_else(|| saved.get("uploads"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rev = panel_config_revision(&format!("ftp-anon-{aid}"), &saved);
    Ok(json!({
        "revision": rev,
        "server": {
            "enabled": false,
            "anonymous": false,
            "anonymousUploads": false,
        },
        "enabled": enabled,
        "uploads": uploads,
        "welcome": saved.get("welcome").cloned().unwrap_or(Value::Null),
        "logins": [],
        "directory": format!("{}/public_ftp", acc.home),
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
    let srv = store.get_server_settings()?;
    let port = srv.as_ref().map(|s| s.settings.ssh_port).unwrap_or(22);
    let ssh = srv.and_then(|s| s.settings.ssh);
    let keys_doc = store
        .extended()
        .read_or_default("server/ssh-keys.json", json!({ "keys": [] }))?;
    let password_auth = ssh.as_ref().map(|s| s.password_auth).unwrap_or(true);
    let pubkey_auth = ssh.as_ref().map(|s| s.pubkey_auth).unwrap_or(true);
    let login_alarm = ssh.as_ref().map(|s| s.login_alarm).unwrap_or(false);
    let previous_port = ssh.as_ref().and_then(|s| s.previous_port);
    let root_login = ssh
        .as_ref()
        .map(|s| json!(s.root_login))
        .unwrap_or_else(|| json!("prohibit-password"));
    let settings_core = json!({
        "port": port,
        "passwordAuth": password_auth,
        "pubkeyAuth": pubkey_auth,
        "rootLogin": root_login,
        "loginAlarm": login_alarm,
        "previousPort": previous_port,
    });
    let rev = panel_config_revision("server-ssh", &settings_core);
    let mut settings = settings_core;
    if let Some(obj) = settings.as_object_mut() {
        obj.insert("revision".to_owned(), json!(rev));
    }
    Ok(json!({
        "settings": settings,
        "alarmChannels": [],
        "host": Value::Null,
        "ssh": ssh,
        "keys": keys_doc.get("keys").cloned().unwrap_or_else(|| json!([])),
    }))
}

/// Canonical payload for `GET /api/server/site-software` (`SiteSoftwareView`).
pub(crate) fn build_server_site_software(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw = store
        .extended()
        .read_or_default("server/site-software.json", json!({}))?;
    let offered = raw
        .get("offered")
        .or_else(|| raw.get("packages"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let rev = panel_config_revision("site-software", &offered);
    Ok(json!({
        "host": {
            "trust": { "state": "unavailable", "keyIds": [], "reason": Value::Null },
            "catalog": {
                "state": "unavailable",
                "keyId": Value::Null,
                "sequence": Value::Null,
                "issuedAt": Value::Null,
                "expiresAt": Value::Null,
                "revision": Value::Null,
                "applications": [],
            },
        },
        "offer": {
            "state": "default",
            "offered": offered,
            "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
            "revision": rev,
        },
    }))
}

/// Canonical payload for `GET /api/server/maintenance-schedule` (`MaintenanceScheduleResponse`).
pub(crate) fn build_maintenance_schedule(store: &StateStore) -> xpanel_core::Result<Value> {
    let raw = store
        .extended()
        .read_or_default("server/ops-maintenance.json", json!({ "enabled": false }))?;
    let rev = panel_config_revision("maintenance-schedule", &raw);
    Ok(json!({
        "revision": rev,
        "updater": raw.get("updater").and_then(Value::as_str).unwrap_or("30 3 * * *"),
        "backup": raw.get("backup").cloned().unwrap_or(Value::Null),
        "enabled": raw.get("enabled").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// Canonical payload for `GET /api/account/edge-cache` (`EdgeCacheView`).
pub(crate) fn build_account_edge_cache(
    store: &StateStore,
    aid: &str,
) -> xpanel_core::Result<Value> {
    let saved = store.extended().read_or_default(
        &format!("web/edge-cache/{aid}.json"),
        json!({ "enabled": false, "ttlSec": 300, "bypassPaths": [] }),
    )?;
    let rev = panel_config_revision(&format!("edge-cache-{aid}"), &saved);
    Ok(json!({
        "enabled": saved.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        "purgedAt": saved.get("purgedAt").cloned().unwrap_or(Value::Null),
        "updatedAt": saved.get("updatedAt").cloned().unwrap_or(Value::Null),
        "revision": rev,
        "ttlSec": saved.get("ttlSec").cloned().unwrap_or_else(|| json!(300)),
        "bypassPaths": saved.get("bypassPaths").cloned().unwrap_or_else(|| json!([])),
    }))
}
