//! xWHM NGINX Reverse Proxy Manager, per-domain rules: path-scoped proxy locations one site
//! carries at the nginx edge. Saved per account (`AccountSetting::EdgeProxyRules`); the
//! agent renders them into the account's nginx sites, so the generation's config test runs first.
//! The account owner keeps the same rules on its own domains (`/api/account/domains/proxy-rules`).

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use xpanel_core::{DomainKind, ErrorCode, XpanelError};
use xpanel_os::types::{HostHeaderMode, ProxyOptions};
use xpanel_os::validate::{AddressClass, UpstreamHostKind, classify_ip};
use xpanel_os::web::{
    PROXY_RULES_MAX, ProxyRule, ProxyRuleEntry, ProxyRulesRecord, check_proxy_rule,
};
use xpanel_state::paths::{self, AccountSetting};
use xpanel_state::{Domain, MutationOptions, StateStore, now_iso_utc};

use crate::AppState;
use crate::domain_ops::{Preimage, apply_or_restore, audit, blocking};
use crate::proxy_projects::{self, TargetCheck, TargetScope, check_target};
use crate::routes::{ApiError, CallerContext};

fn revision(raw: Option<&Value>) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_string(raw.unwrap_or(&Value::Null))
            .unwrap_or_default()
            .as_bytes(),
    ))
}

fn field(message: &str, name: &str, code: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e.detail
        .insert("fields".into(), json!([{ "field": name, "code": code }]));
    e
}

/// Panel and web backend ports a rule may never reach.
fn panel_ports(store: &StateStore) -> xpanel_core::Result<Vec<u16>> {
    let s = store
        .get_server_settings()?
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "server settings are unavailable",
            )
        })?
        .settings;
    Ok(vec![s.panel_port, s.backend_port, s.backend_tls_port])
}

struct Site {
    domain: Domain,
    username: String,
    rel: String,
}

fn site(store: &StateStore, name: &str) -> xpanel_core::Result<Site> {
    let not_found = || XpanelError::new(ErrorCode::NotFound, "domain not found");
    let domain = store.get_domain(name)?.ok_or_else(not_found)?;
    let acc = store
        .get_account_by_id(&domain.account_id)?
        .ok_or_else(not_found)?;
    Ok(Site {
        domain,
        rel: paths::account_setting(&acc.username, AccountSetting::EdgeProxyRules),
        username: acc.username,
    })
}

/// The overview's rule count of one account: `None` when its saved record is not canonical.
pub(crate) fn account_rule_count(
    store: &StateStore,
    username: &str,
) -> xpanel_core::Result<Option<usize>> {
    let rel = paths::account_setting(username, AccountSetting::EdgeProxyRules);
    Ok(match store.read_json_value(&rel)? {
        None => Some(0),
        Some(raw) => ProxyRulesRecord::parse(&raw).map(|r| r.rules.len()),
    })
}

fn view(store: &StateStore, s: &Site) -> xpanel_core::Result<Value> {
    let raw = store.read_json_value(&s.rel)?;
    let record = raw.as_ref().and_then(ProxyRulesRecord::parse);
    let ports = panel_ports(store)?;
    let rules: Vec<Value> = record
        .iter()
        .flat_map(|r| r.rules.iter())
        .filter(|r| r.domain == s.domain.name)
        .map(|r| {
            let rule = ProxyRule {
                path: r.path.clone(),
                target: r.target.clone(),
                options: r.options.clone(),
                pinned_address: r.pinned_address.clone(),
            };
            json!({
                "path": r.path,
                "target": r.target,
                "websocket": r.options.websocket,
                "hostHeader": r.options.host_header,
                "refusal": check_proxy_rule(&rule, &ports).err().map(|e| e.message),
            })
        })
        .collect();
    Ok(json!({
        "domain": { "name": s.domain.name, "account": s.username, "siteType": s.domain.site_type },
        "state": match (&raw, &record) {
            (None, _) => "default",
            (Some(_), Some(_)) => "saved",
            (Some(_), None) => "invalid",
        },
        "revision": revision(raw.as_ref()),
        "limit": PROXY_RULES_MAX,
        "updatedAt": record.as_ref().map(|r| r.updated_at.clone()),
        "rules": rules,
    }))
}

/// `GET /api/server/nginx-proxy/domains/{name}`.
pub(crate) fn domain_view(store: &StateStore, name: &str) -> xpanel_core::Result<Value> {
    view(store, &site(store, name)?)
}

/// This server's own addresses: a rule never proxies back into the server.
fn own_addresses(store: &StateStore) -> xpanel_core::Result<Vec<String>> {
    let mut own: Vec<String> = store
        .get_ip_pool()?
        .into_iter()
        .map(|e| e.address)
        .collect();
    for a in store.list_stored_accounts(None)? {
        own.push(a.ipv4);
        own.extend(a.ipv6);
    }
    Ok(own)
}

fn same_ip(a: &str, b: &str) -> bool {
    match (a.parse::<std::net::IpAddr>(), b.parse::<std::net::IpAddr>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Address checks only the API can make: the target is not this server, and a host name
/// resolves now, to public or private addresses that are not this server's.
async fn target_problem(
    host: &str,
    host_kind: UpstreamHostKind,
    port: u16,
    own: &[String],
) -> Option<&'static str> {
    let is_own = |ip: &str| own.iter().any(|o| same_ip(o, ip));
    if host_kind == UpstreamHostKind::Ip {
        return is_own(host.trim_matches(['[', ']'])).then_some("own_address");
    }
    // shortcut: DNS is checked at save time only; nginx resolves per request, so a later answer can differ.
    let addrs: Vec<String> = match tokio::net::lookup_host((host, port)).await {
        Ok(it) => it.map(|sa| sa.ip().to_string()).collect(),
        Err(_) => return Some("unresolved"),
    };
    if addrs.is_empty() {
        return Some("unresolved");
    }
    addrs
        .iter()
        .any(|a| {
            !matches!(classify_ip(a), AddressClass::Public | AddressClass::Private) || is_own(a)
        })
        .then_some("resolves_internal")
}

const TARGET_MESSAGES: [(&str, &str); 3] = [
    (
        "own_address",
        "a rule cannot reach this server through its own address",
    ),
    ("unresolved", "the target host name could not be resolved"),
    (
        "resolves_internal",
        "the target host name resolves to this server or to an address that is not available",
    ),
];

/// `POST /api/server/nginx-proxy/domains/{name}`: adds or removes one rule against the read
/// revision, then applies; a refused generation restores the previous rules.
pub(crate) async fn domain_change(
    state: &AppState,
    caller: &CallerContext,
    name: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "a JSON object is required"))?;
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let adding = match keys.as_slice() {
        ["add", "expectedRevision"] => true,
        ["expectedRevision", "remove"] => false,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a change takes expectedRevision and exactly one of add or remove",
            ));
        }
    };
    let expected = body["expectedRevision"]
        .as_str()
        .filter(|r| r.len() == 64)
        .ok_or_else(|| {
            ApiError::from_xpanel(field(
                "the exact read revision is required",
                "expectedRevision",
                "revision",
            ))
        })?
        .to_owned();

    let store = state.store.clone();
    let n = name.to_owned();
    let (s, ports, own) = blocking(move || {
        let s = site(&store, &n)?;
        Ok((s, panel_ports(&store)?, own_addresses(&store)?))
    })
    .await?;
    if s.domain.kind == DomainKind::Alias {
        let mut e = ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "an alias follows the site of the domain it points at",
        );
        e.detail.insert("reason".into(), json!("domain_alias"));
        return Err(e);
    }
    let change: Box<
        dyn FnOnce(Vec<ProxyRuleEntry>) -> xpanel_core::Result<Vec<ProxyRuleEntry>> + Send,
    > = if adding {
        if s.domain.redirect.is_some() {
            let mut e = ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "this domain redirects; its redirect takes precedence over a proxy rule",
            );
            e.detail.insert("reason".into(), json!("domain_redirect"));
            return Err(e);
        }
        let add = &body["add"];
        let mut add_keys: Vec<&str> = add
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        add_keys.sort_unstable();
        if add_keys != ["hostHeader", "path", "target", "websocket"] {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a rule takes path, target, websocket and hostHeader",
            ));
        }
        let host_header = serde_json::from_value(add["hostHeader"].clone())
            .ok()
            .filter(|mode| !matches!(mode, HostHeaderMode::Other(_)))
            .ok_or_else(|| {
                ApiError::from_xpanel(field(
                    "choose the WebSocket and Host header options",
                    "hostHeader",
                    "invalid",
                ))
            })?;
        let websocket = add["websocket"].as_bool().ok_or_else(|| {
            ApiError::from_xpanel(field(
                "choose the WebSocket and Host header options",
                "websocket",
                "invalid",
            ))
        })?;
        let entry = ProxyRuleEntry {
            domain: s.domain.name.clone(),
            path: add["path"].as_str().unwrap_or_default().to_owned(),
            target: add["target"].as_str().unwrap_or_default().to_owned(),
            options: ProxyOptions {
                websocket,
                host_header,
                headers: Vec::new(),
            },
            pinned_address: None,
        };
        let rule = ProxyRule {
            path: entry.path.clone(),
            target: entry.target.clone(),
            options: entry.options.clone(),
            pinned_address: None,
        };
        let upstream = check_proxy_rule(&rule, &ports).map_err(|e| {
            let code = if e.message.contains("path") {
                "path"
            } else {
                "target"
            };
            ApiError::from_xpanel(field(&e.message, code, "invalid"))
        })?;
        if upstream.address_class == xpanel_os::validate::UpstreamAddressClass::Loopback {
            return Err(ApiError::from_xpanel(field(
                "a rule cannot reach this server through loopback",
                "target",
                "loopback",
            )));
        }
        if let Some(problem) =
            target_problem(&upstream.host, upstream.host_kind, upstream.port, &own).await
        {
            let message = TARGET_MESSAGES
                .iter()
                .find(|(k, _)| *k == problem)
                .map_or(problem, |(_, m)| m);
            return Err(ApiError::from_xpanel(field(message, "target", problem)));
        }
        Box::new(move |mut rules: Vec<ProxyRuleEntry>| {
            if rules
                .iter()
                .any(|r| r.domain == entry.domain && r.path == entry.path)
            {
                return Err(field("this path already has a rule", "path", "duplicate"));
            }
            if rules.len() >= PROXY_RULES_MAX {
                return Err(field(
                    &format!("an account keeps at most {PROXY_RULES_MAX} rules"),
                    "path",
                    "too_many",
                ));
            }
            rules.push(entry);
            Ok(rules)
        })
    } else {
        let path = body["remove"].as_str().unwrap_or_default().to_owned();
        let domain = s.domain.name.clone();
        Box::new(move |rules: Vec<ProxyRuleEntry>| {
            let before = rules.len();
            let rest: Vec<ProxyRuleEntry> = rules
                .into_iter()
                .filter(|r| r.domain != domain || r.path != path)
                .collect();
            if rest.len() == before {
                return Err(field("the path is not a saved rule", "remove", "not_found"));
            }
            Ok(rest)
        })
    };

    let store = state.store.clone();
    let rel = s.rel.clone();
    let pre = blocking(move || {
        let raw = store.read_json_value(&rel)?;
        if revision(raw.as_ref()) != expected {
            let mut e = XpanelError::new(
                ErrorCode::Conflict,
                "saved rules changed; read them before saving",
            );
            e.detail.insert("stateChanged".into(), json!(false));
            return Err(e);
        }
        let current = match &raw {
            None => Vec::new(),
            Some(v) => {
                ProxyRulesRecord::parse(v)
                    .ok_or_else(|| {
                        XpanelError::new(
                            ErrorCode::PreconditionFailed,
                            "saved rules require review before changing them",
                        )
                    })?
                    .rules
            }
        };
        let record = ProxyRulesRecord {
            version: 1,
            rules: change(current)?,
            updated_at: now_iso_utc(),
        };
        let pre = Preimage::capture(&store, std::slice::from_ref(&rel))?;
        store.write_json(&rel, &record, 0o640, &MutationOptions::default())?;
        Ok(pre)
    })
    .await?;
    apply_or_restore(state, caller, Some(&s.domain.account_id), pre).await?;
    audit(
        state,
        caller,
        if adding {
            "server.nginx_proxy.rule_added"
        } else {
            "server.nginx_proxy.rule_removed"
        },
        format!("domain:{}", s.domain.name),
        json!({ "account": s.username }),
    )
    .await;
    let store = state.store.clone();
    let mut out = blocking(move || view(&store, &s)).await?;
    out["reconcile"] = json!("applied");
    Ok(out)
}

/// The account's rules file (`AccountSetting::EdgeProxyRules`).
pub(crate) fn account_rules_rel(
    store: &StateStore,
    account_id: &str,
) -> xpanel_core::Result<String> {
    store
        .account_setting_path(account_id, AccountSetting::EdgeProxyRules)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))
}

/// Why a domain cannot carry proxy rules: an alias follows its parent site, a redirect wins.
fn domain_blocked(d: &Domain) -> Option<&'static str> {
    if d.kind == DomainKind::Alias {
        Some("domain_alias")
    } else if d.redirect.is_some() {
        Some("domain_redirect")
    } else {
        None
    }
}

fn domain_json(d: &Domain) -> Value {
    json!({ "id": d.id, "name": d.name, "kind": d.kind, "siteType": d.site_type, "blocked": domain_blocked(d) })
}

/// `GET /api/account/domains/proxy-rules[/{domain}]`: the account's path rules across its own
/// domains, each with the reason the server would leave it out, if any.
pub(crate) fn account_view(
    store: &StateStore,
    aid: &str,
    runtime_ports: &BTreeSet<u16>,
    filter: Option<&str>,
) -> xpanel_core::Result<Value> {
    let account = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let domains = store.list_domains(Some(aid))?;
    let filtered = filter.map(|key| owned_domain(&domains, key)).transpose()?;
    let raw = store.read_json_value(&account_rules_rel(store, aid)?)?;
    let record = raw.as_ref().and_then(ProxyRulesRecord::parse);
    let (panel, own) = proxy_projects::scope_parts(store)?;
    let scope = TargetScope {
        panel_ports: &panel,
        own_addresses: &own,
        runtime_ports,
    };
    let rules: Vec<Value> = record
        .iter()
        .flat_map(|r| r.rules.iter())
        .filter(|r| match filtered {
            Some(d) => r.domain == d.name,
            None => domains.iter().any(|d| d.name == r.domain),
        })
        .map(|r| {
            // A host name target is checked against the address pinned when it was saved.
            let pinned = r.pinned_address.as_deref().and_then(|a| a.parse().ok());
            let refusal = match check_target(&r.target, &scope, &|_| pinned.map(|ip| vec![ip])) {
                TargetCheck::Allowed(_) => None,
                TargetCheck::Refused(problem) => Some(problem),
            };
            json!({
                "domainId": domains.iter().find(|d| d.name == r.domain).map(|d| d.id.clone()),
                "domain": r.domain,
                "path": r.path,
                "target": r.target,
                "websocket": r.options.websocket,
                "hostHeader": r.options.host_header,
                "headers": r.options.headers,
                "refusal": refusal,
            })
        })
        .collect();
    let mut out = json!({
        "context": { "accountId": aid, "username": account.username },
        "state": match (&raw, &record) {
            (None, _) => "default",
            (Some(_), Some(_)) => "saved",
            (Some(_), None) => "invalid",
        },
        "revision": revision(raw.as_ref()),
        "limit": PROXY_RULES_MAX,
        "updatedAt": record.as_ref().map(|r| r.updated_at.clone()),
        "runtimePorts": runtime_ports,
        "domains": domains.iter().map(domain_json).collect::<Vec<_>>(),
        "rules": rules,
    });
    if let Some(d) = filtered {
        out["domain"] = domain_json(d);
    }
    Ok(out)
}

fn owned_domain<'a>(domains: &'a [Domain], key: &str) -> xpanel_core::Result<&'a Domain> {
    let key = key.to_ascii_lowercase();
    domains
        .iter()
        .find(|d| d.id == key || d.name == key)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))
}

/// What an account change does to one rule of one domain.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuleChange {
    Add,
    Update,
    Remove,
}

/// `POST`, `PUT` or `DELETE /api/account/domains/proxy-rules[/{domain}]`: one rule of one owned
/// domain against the read revision. The target passes the same checks as a proxy project's and
/// a host name is pinned to the public address it resolved to. The caller applies the record.
pub(crate) fn account_change(
    store: &StateStore,
    aid: &str,
    change: RuleChange,
    target_domain: Option<&str>,
    body: &Value,
    runtime_ports: &BTreeSet<u16>,
    resolve: proxy_projects::Resolve<'_>,
) -> xpanel_core::Result<Value> {
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            field(
                "the exact read revision is required",
                "expectedRevision",
                "revision",
            )
        })?;
    let domains = store.list_domains(Some(aid))?;
    let key = target_domain
        .or_else(|| body.get("domainId").and_then(Value::as_str))
        .ok_or_else(|| field("choose an owned domain", "domain", "required"))?;
    let domain = owned_domain(&domains, key)?;
    if let Some(reason) = domain_blocked(domain) {
        let mut e = XpanelError::new(
            ErrorCode::PreconditionFailed,
            "this domain cannot carry proxy rules",
        );
        e.detail.insert("stateChanged".into(), json!(false));
        e.detail.insert("reason".into(), json!(reason));
        return Err(e);
    }
    let (panel, own) = proxy_projects::scope_parts(store)?;
    let path = proxy_projects::rule_path(body.get("path"))?;
    let entry = if change == RuleChange::Remove {
        None
    } else {
        let scope = TargetScope {
            panel_ports: &panel,
            own_addresses: &own,
            runtime_ports,
        };
        let rule = proxy_projects::rule_from(body, &path, &scope, resolve)?;
        Some(ProxyRuleEntry {
            domain: domain.name.clone(),
            path: path.clone(),
            target: rule.target,
            options: ProxyOptions {
                websocket: rule.websocket,
                host_header: rule.host_header,
                headers: rule.headers,
            },
            pinned_address: rule.pinned_address,
        })
    };

    let rel = account_rules_rel(store, aid)?;
    let raw = store.read_json_value(&rel)?;
    if revision(raw.as_ref()) != expected {
        let mut e = XpanelError::new(
            ErrorCode::Conflict,
            "saved proxy configuration changed; read it again before saving",
        );
        e.detail.insert("stateChanged".into(), json!(false));
        return Err(e);
    }
    let mut rules = match &raw {
        None => Vec::new(),
        Some(v) => {
            ProxyRulesRecord::parse(v)
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        "saved rules require review before changing them",
                    )
                })?
                .rules
        }
    };
    let at = rules
        .iter()
        .position(|r| r.domain == domain.name && r.path == path);
    match (change, at, entry) {
        (RuleChange::Add, Some(_), _) => {
            return Err(field("this path already has a rule", "path", "duplicate"));
        }
        (RuleChange::Update | RuleChange::Remove, None, _) => {
            return Err(field("the path is not a saved rule", "path", "not_found"));
        }
        (RuleChange::Add, None, Some(entry)) => {
            if rules.len() >= PROXY_RULES_MAX {
                return Err(field(
                    &format!("an account keeps at most {PROXY_RULES_MAX} rules"),
                    "path",
                    "too_many",
                ));
            }
            rules.push(entry);
        }
        (RuleChange::Update, Some(i), Some(entry)) => rules[i] = entry,
        (_, Some(i), _) => {
            rules.remove(i);
        }
        (_, None, None) => {}
    }
    let record = ProxyRulesRecord {
        version: 1,
        rules,
        updated_at: now_iso_utc(),
    };
    store.write_setting_json(
        &rel,
        &serde_json::to_value(&record)
            .map_err(|e| XpanelError::new(ErrorCode::Validation, format!("proxy rules: {e}")))?,
        0o600,
    )?;
    account_view(store, aid, runtime_ports, target_domain)
}
