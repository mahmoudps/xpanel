//! Standalone reverse-proxy projects of one account (`/api/account/proxy-projects`): proxy-only
//! sites on host names the account brings, each a list of path rules to upstream targets. The
//! saved record (`AccountSetting::EdgeProxyProjects`, `xpanel_os::proxy_projects`)
//! is rendered by the agent into the account's nginx site. Every target passes the SSRF checks
//! here; a host name target is resolved once and pinned to the public address it resolved to.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::proxy_projects::{
    self as record, DOMAINS_MAX, NAME_MAX, NOTE_MAX, NameOwners, PROJECTS_MAX, ProxyProject,
    ProxyProjectRule, ProxyProjectSsl, ProxyProjectsFile, RULES_MAX, is_plain_text,
};
use xpanel_os::types::{HostHeaderMode, ProxyHeader, ProxyOptions};
use xpanel_os::validate::{
    MANAGEMENT_BACKEND_PORTS, MANAGEMENT_PUBLIC_PORTS, UpstreamAddressClass, UpstreamHostKind,
    assert_proxy_options, is_proxy_rule_path, is_public_address, parse_upstream,
    validate_domain_name,
};
use xpanel_state::StateStore;
use xpanel_state::now_iso_utc;
use xpanel_state::paths::AccountSetting;
use xpanel_state::validate::panel_config_revision;

use crate::ip_blocker::field_error;

/// Resolves a host name to its addresses; `None` when it cannot be resolved.
pub type Resolve<'a> = &'a dyn Fn(&str) -> Option<Vec<IpAddr>>;

/// The system resolver, used once when a rule is saved.
pub fn system_resolve(host: &str) -> Option<Vec<IpAddr>> {
    use std::net::ToSocketAddrs;
    (host, 0)
        .to_socket_addrs()
        .ok()
        .map(|addrs| addrs.map(|a| a.ip()).collect())
}

fn rel(store: &StateStore, aid: &str) -> Result<String> {
    store
        .account_setting_path(aid, AccountSetting::EdgeProxyProjects)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))
}

fn read(store: &StateStore, aid: &str) -> Result<Value> {
    Ok(store
        .read_account_setting(aid, AccountSetting::EdgeProxyProjects)?
        .unwrap_or(Value::Null))
}

fn revision(aid: &str, raw: &Value) -> String {
    panel_config_revision(&format!("proxy-projects-{aid}"), raw)
}

fn fail(code: ErrorCode, message: &str, extra: &[(&str, Value)]) -> XpanelError {
    let mut detail = BTreeMap::from([("stateChanged".to_owned(), json!(false))]);
    detail.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    XpanelError::with_detail(code, message, detail)
}

/// Ports of the account's enabled application projects, the only loopback ports a rule may
/// reach. The handler reads them from the agent (the runtime registry is root-only) and passes
/// them as `runtimePorts`; none read leaves no owned port, so loopback targets stay refused.
pub fn runtime_ports_of(params: &Value) -> BTreeSet<u16> {
    params
        .get("runtimePorts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .filter_map(|port| u16::try_from(port).ok())
        .collect()
}

fn view_of(store: &StateStore, aid: &str, raw: &Value, ports: &BTreeSet<u16>) -> Result<Value> {
    let account = store
        .get_account_by_id(aid)?
        .ok_or_else(|| fail(ErrorCode::NotFound, "account not found", &[]))?;
    let file = (!raw.is_null()).then(|| record::parse_file(raw)).flatten();
    let state = match (&file, raw.is_null()) {
        (_, true) => "default",
        (Some(_), _) => "saved",
        (None, _) => "invalid",
    };
    let projects: Vec<&ProxyProject> = file
        .as_ref()
        .map(|f| f.projects.iter().filter(|p| p.account_id == aid).collect())
        .unwrap_or_default();
    Ok(json!({
        "context": { "accountId": aid, "username": account.username },
        "state": state,
        "revision": revision(aid, raw),
        "limit": PROJECTS_MAX,
        "updatedAt": file.as_ref().map(|f| f.updated_at.clone()),
        "runtimePorts": ports,
        "projects": projects,
    }))
}

/// `GET /api/account/proxy-projects`.
pub fn view(store: &StateStore, aid: &str, ports: &BTreeSet<u16>) -> Result<Value> {
    view_of(store, aid, &read(store, aid)?, ports)
}

/// `GET /api/account/proxy-projects/{id}`.
pub fn get(store: &StateStore, aid: &str, id: &str, ports: &BTreeSet<u16>) -> Result<Value> {
    let full = view(store, aid, ports)?;
    let project = full["projects"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["id"] == id))
        .cloned()
        .ok_or_else(|| fail(ErrorCode::NotFound, "proxy project not found", &[]))?;
    Ok(json!({
        "context": full["context"],
        "state": full["state"],
        "revision": full["revision"],
        "runtimePorts": full["runtimePorts"],
        "project": project,
    }))
}

/// What a target may not reach, or the address a host name target is pinned to.
#[derive(Debug, PartialEq, Eq)]
pub enum TargetCheck {
    Allowed(Option<String>),
    Refused(&'static str),
}

pub struct TargetScope<'a> {
    pub panel_ports: &'a [u16],
    pub own_addresses: &'a BTreeSet<IpAddr>,
    pub runtime_ports: &'a BTreeSet<u16>,
}

/// SSRF checks of one rule target, in order: a URL without a path; no link-local, multicast or
/// mapped address; no panel, SSH or web backend port; loopback only over HTTP to one of the
/// account's own application ports; no private address; never this server's own addresses; a host
/// name must resolve only to public addresses of other servers, and the first one is pinned.
pub fn check_target(target: &str, scope: &TargetScope<'_>, resolve: Resolve<'_>) -> TargetCheck {
    let Ok(upstream) = parse_upstream(target, "proxy rule target") else {
        return TargetCheck::Refused("invalid");
    };
    if !upstream.path.is_empty() {
        return TargetCheck::Refused("invalid");
    }
    if upstream.address_class == UpstreamAddressClass::Forbidden {
        return TargetCheck::Refused("forbidden_range");
    }
    if scope.panel_ports.contains(&upstream.port) {
        return TargetCheck::Refused("panel_port");
    }
    if upstream.address_class == UpstreamAddressClass::Loopback {
        let owned = upstream.scheme == "http"
            && matches!(upstream.host.as_str(), "127.0.0.1" | "::1")
            && upstream.port >= 1024
            && scope.runtime_ports.contains(&upstream.port);
        return if owned {
            TargetCheck::Allowed(None)
        } else {
            TargetCheck::Refused("loopback")
        };
    }
    let own = |ip: &IpAddr| scope.own_addresses.contains(ip);
    if upstream.host_kind == UpstreamHostKind::Ip {
        if upstream.address_class == UpstreamAddressClass::Private {
            return TargetCheck::Refused("private_address");
        }
        if upstream.host.parse::<IpAddr>().is_ok_and(|ip| own(&ip)) {
            return TargetCheck::Refused("own_address");
        }
        return TargetCheck::Allowed(None);
    }
    let addresses = resolve(&upstream.host).unwrap_or_default();
    let Some(first) = addresses.first() else {
        return TargetCheck::Refused("unresolved");
    };
    if addresses.iter().any(|ip| !is_public_address(ip) || own(ip)) {
        return TargetCheck::Refused("resolves_internal");
    }
    TargetCheck::Allowed(Some(first.to_string()))
}

fn target_message(problem: &str) -> &'static str {
    match problem {
        "loopback" => {
            "loopback addresses are blocked unless targeting an owned application runtime port"
        }
        "private_address" => "private network addresses are not available",
        "forbidden_range" => "link-local, multicast and mapped addresses are not available",
        "panel_port" => "a proxy target cannot reach a panel, SSH or web backend port",
        "own_address" => "a proxy target cannot reach this server through its own address",
        "unresolved" => "the target host name could not be resolved",
        "resolves_internal" => {
            "the target host name resolves to a private, loopback or server address"
        }
        _ => "use http(s)://host[:port] without a path, credentials or query",
    }
}

/// The ports and addresses no target may reach: the panel, SSH, web backend and management
/// ports, and every address of this server.
pub(crate) fn scope_parts(store: &StateStore) -> Result<(Vec<u16>, BTreeSet<IpAddr>)> {
    let settings = store
        .get_server_settings()?
        .ok_or_else(|| {
            fail(
                ErrorCode::PreconditionFailed,
                "server settings are unavailable",
                &[("reason", json!("server_settings_unavailable"))],
            )
        })?
        .settings;
    let mut panel_ports = vec![
        settings.panel_port,
        settings.backend_port,
        settings.backend_tls_port,
        settings.ssh_port,
    ];
    panel_ports.extend(MANAGEMENT_PUBLIC_PORTS);
    panel_ports.extend(MANAGEMENT_BACKEND_PORTS);
    Ok((panel_ports, own_addresses(store)?))
}

/// Every address of this server: its IP pool and the addresses of every account.
fn own_addresses(store: &StateStore) -> Result<BTreeSet<IpAddr>> {
    let mut out: BTreeSet<IpAddr> = store
        .get_ip_pool()?
        .iter()
        .filter_map(|ip| ip.address.parse().ok())
        .collect();
    for acc in store.list_stored_accounts(None)? {
        let extra = acc.extra_ips.unwrap_or_default();
        let all = std::iter::once(acc.ipv4).chain(acc.ipv6).chain(extra);
        out.extend(all.filter_map(|a| a.parse::<IpAddr>().ok()));
    }
    Ok(out)
}

/// A rule from the request body, its target checked and pinned.
pub(crate) fn rule_from(
    body: &Value,
    path: &str,
    scope: &TargetScope<'_>,
    resolve: Resolve<'_>,
) -> Result<ProxyProjectRule> {
    let options = parse_options(body)?;
    let target = body.get("target").and_then(Value::as_str).unwrap_or("");
    let pinned_address = match check_target(target, scope, resolve) {
        TargetCheck::Allowed(pinned) => pinned,
        TargetCheck::Refused(problem) => {
            let mut err = field_error(target_message(problem), "target", problem);
            err.detail
                .insert("reason".to_owned(), json!("INVALID_TARGET"));
            return Err(err);
        }
    };
    Ok(ProxyProjectRule {
        id: Uuid::new_v4().to_string(),
        path: path.to_owned(),
        target: target.to_owned(),
        pinned_address,
        websocket: options.websocket,
        host_header: options.host_header,
        headers: options.headers,
    })
}

fn parse_options(body: &Value) -> Result<ProxyOptions> {
    let invalid = || {
        field_error(
            "choose valid WebSocket, Host header and extra header options",
            "hostHeader",
            "invalid",
        )
    };
    let get = |key: &str| body.get(key).filter(|v| !v.is_null());
    let websocket = match get("websocket") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(invalid)?,
    };
    let host_header = match get("hostHeader").map(Value::as_str) {
        None | Some(Some("client")) => HostHeaderMode::Client,
        Some(Some("upstream")) => HostHeaderMode::Upstream,
        Some(_) => return Err(invalid()),
    };
    let headers: Vec<ProxyHeader> = match get("headers") {
        None => Vec::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| invalid())?,
    };
    assert_proxy_options(&ProxyOptions {
        websocket,
        host_header,
        headers,
    })
    .map_err(|_| invalid())
}

pub(crate) fn rule_path(value: Option<&Value>) -> Result<String> {
    let invalid = || {
        field_error(
            "use / or a lowercase path without spaces",
            "path",
            "invalid",
        )
    };
    let trimmed = value.and_then(Value::as_str).ok_or_else(invalid)?.trim();
    let path = match trimmed.strip_suffix('/') {
        Some(stripped) if trimmed.len() > 1 => stripped,
        _ => trimmed,
    };
    if !is_proxy_rule_path(path) {
        return Err(invalid());
    }
    Ok(path.to_owned())
}

fn project_name(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|n| is_plain_text(n))
        .map(str::trim)
        .filter(|n| (1..=NAME_MAX).contains(&n.chars().count()))
        .map(str::to_owned)
        .ok_or_else(|| {
            field_error(
                "project name must be 1 to 64 printable characters",
                "name",
                "invalid",
            )
        })
}

fn project_note(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|n| n.chars().count() <= NOTE_MAX && is_plain_text(n))
        .map(|n| n.trim().to_owned())
        .ok_or_else(|| {
            field_error(
                "note must be plain text of at most 256 characters",
                "note",
                "invalid",
            )
        })
}

fn flag(value: &Value, field: &str) -> Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| field_error(&format!("{field} must be a boolean"), field, "invalid"))
}

fn ssl_enabled(value: &Value) -> Result<bool> {
    value
        .as_bool()
        .or_else(|| value.get("enabled").and_then(Value::as_bool))
        .ok_or_else(|| field_error("ssl must be a boolean or { enabled }", "ssl", "invalid"))
}

fn project_domains(value: &Value) -> Result<Vec<String>> {
    let invalid = |message: &str, code: &str| field_error(message, "domains", code);
    let list = value
        .as_array()
        .filter(|l| (1..=DOMAINS_MAX).contains(&l.len()))
        .ok_or_else(|| invalid("provide 1 to 16 canonical domain names", "invalid"))?;
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        let name = item
            .as_str()
            .and_then(|n| validate_domain_name(&n.trim().to_ascii_lowercase()).ok())
            .ok_or_else(|| invalid("each domain must be a valid domain name", "invalid"))?;
        if out.contains(&name) {
            return Err(invalid("duplicate domains are not allowed", "duplicate"));
        }
        out.push(name);
    }
    Ok(out)
}

fn domain_conflict(message: &str, code: &str) -> XpanelError {
    fail(
        ErrorCode::Conflict,
        message,
        &[("fields", json!([{ "field": "domains", "code": code }]))],
    )
}

/// Owners of every name on this server: sites and DNS zones of each account, and the server's
/// hostname, management hosts and WHM domain forwards.
fn name_owners(store: &StateStore) -> Result<NameOwners> {
    let mut owners = NameOwners::default();
    for d in store.list_domains(None)? {
        owners.add(&d.name, Some(&d.account_id));
    }
    for z in store.list_zones(None)? {
        owners.add(&z.name, z.account_id.as_deref());
    }
    if let Some(s) = store.get_server_settings()? {
        owners.add(&s.settings.hostname, None);
    }
    for key in [
        "XPANEL_PANEL_PUBLIC_ORIGIN",
        "XPANEL_WHM_PUBLIC_ORIGIN",
        "XPANEL_MAIL_PUBLIC_ORIGIN",
    ] {
        let origin = std::env::var(key).unwrap_or_default();
        if let Some(host) = origin
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', ':']).next())
        {
            owners.add(host, None);
        }
    }
    for f in crate::domain_forwards::read(store)?.0 {
        owners.add(&f.domain, None);
    }
    Ok(owners)
}

/// A project's names must not be, or sit under, a name another account or the server owns; nor
/// be one of the account's website names (with its www twin), another account's project names, or
/// another project's names of this account.
fn assert_domains_available(
    store: &StateStore,
    aid: &str,
    names: &[String],
    current: &[ProxyProject],
    exclude: Option<&str>,
) -> Result<()> {
    let owners = name_owners(store)?;
    if names.iter().any(|n| owners.taken_from(n, aid)) {
        return Err(domain_conflict(
            "one of the domains belongs to another account or to the server",
            "domain_taken",
        ));
    }
    for d in store.list_domains(Some(aid))? {
        let site = d.name.to_ascii_lowercase();
        let www = (!site.starts_with("www.")).then(|| format!("www.{site}"));
        if names.iter().any(|n| *n == site || Some(n) == www.as_ref()) {
            return Err(domain_conflict(
                "one of the domains is already configured as a website; use site reverse-proxy rules instead",
                "duplicate",
            ));
        }
    }
    for (other, raw) in store.account_settings(AccountSetting::EdgeProxyProjects)? {
        if other == aid {
            continue;
        }
        let claimed = record::parse_file(&raw).is_some_and(|f| {
            f.projects
                .iter()
                .flat_map(|p| &p.domains)
                .any(|d| names.contains(d))
        });
        if claimed {
            return Err(domain_conflict(
                "one of the domains belongs to another account",
                "domain_taken",
            ));
        }
    }
    if current
        .iter()
        .filter(|p| Some(p.id.as_str()) != exclude)
        .any(|p| p.domains.iter().any(|d| names.contains(d)))
    {
        return Err(domain_conflict(
            "one of the domains is already assigned to another proxy project",
            "duplicate",
        ));
    }
    Ok(())
}

/// One change of `create`, `put`, `delete`, `rules.add` or `rules.delete` against the read
/// revision. The caller applies the saved record to the host.
pub fn change(
    store: &StateStore,
    aid: &str,
    op: &str,
    id: Option<&str>,
    body: &Value,
    ports: &BTreeSet<u16>,
    resolve: Resolve<'_>,
) -> Result<Value> {
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            field_error(
                "the exact read revision is required",
                "expectedRevision",
                "revision",
            )
        })?;
    let (panel_ports, own) = scope_parts(store)?;
    let scope = TargetScope {
        panel_ports: &panel_ports,
        own_addresses: &own,
        runtime_ports: ports,
    };
    let get = |key: &str| body.get(key).filter(|v| !v.is_null());

    // Input first: nothing is read or written for a request that cannot be saved.
    enum Edit {
        Create(Box<ProxyProject>),
        Put {
            name: Option<String>,
            domains: Option<Vec<String>>,
            note: Option<String>,
            cache: Option<bool>,
            gzip: Option<bool>,
            ssl: Option<bool>,
        },
        Delete,
        AddRule(ProxyProjectRule),
        RemoveRule(String),
    }
    let now = now_iso_utc();
    let edit = match op {
        "create" => {
            let name = project_name(get("name").unwrap_or(&Value::Null))?;
            let domains = project_domains(get("domains").unwrap_or(&Value::Null))?;
            let path = rule_path(Some(get("path").unwrap_or(&json!("/"))))?;
            let rule = rule_from(body, &path, &scope, resolve)?;
            Edit::Create(Box::new(ProxyProject {
                id: Uuid::new_v4().to_string(),
                account_id: aid.to_owned(),
                name,
                domains,
                note: get("note")
                    .map(project_note)
                    .transpose()?
                    .unwrap_or_default(),
                ssl: ProxyProjectSsl {
                    enabled: get("ssl").map(ssl_enabled).transpose()?.unwrap_or(false),
                    certificate_id: None,
                },
                cache: get("cache")
                    .map(|v| flag(v, "cache"))
                    .transpose()?
                    .unwrap_or(true),
                gzip: get("gzip")
                    .map(|v| flag(v, "gzip"))
                    .transpose()?
                    .unwrap_or(true),
                rules: vec![rule],
                created_at: now.clone(),
                updated_at: now.clone(),
            }))
        }
        "put" => Edit::Put {
            name: get("name").map(project_name).transpose()?,
            domains: get("domains").map(project_domains).transpose()?,
            note: get("note").map(project_note).transpose()?,
            cache: get("cache").map(|v| flag(v, "cache")).transpose()?,
            gzip: get("gzip").map(|v| flag(v, "gzip")).transpose()?,
            ssl: get("ssl").map(ssl_enabled).transpose()?,
        },
        "delete" => Edit::Delete,
        "rules.add" => {
            let path = rule_path(get("path"))?;
            Edit::AddRule(rule_from(body, &path, &scope, resolve)?)
        }
        "rules.delete" => Edit::RemoveRule(rule_path(get("path"))?),
        _ => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                "unknown proxy project change",
            ));
        }
    };

    let raw = read(store, aid)?;
    let mut file = if raw.is_null() {
        ProxyProjectsFile {
            rules_version: 1,
            projects: Vec::new(),
            updated_at: now.clone(),
        }
    } else {
        record::parse_file(&raw).ok_or_else(|| {
            fail(
                ErrorCode::PreconditionFailed,
                "saved proxy projects require review before changing them",
                &[],
            )
        })?
    };
    let index = match &edit {
        Edit::Create(_) => None,
        _ => Some(
            file.projects
                .iter()
                .position(|p| Some(p.id.as_str()) == id && p.account_id == aid)
                .ok_or_else(|| fail(ErrorCode::NotFound, "proxy project not found", &[]))?,
        ),
    };
    if revision(aid, &raw) != expected {
        return Err(fail(
            ErrorCode::Conflict,
            "saved proxy configuration changed; read it again before saving",
            &[],
        ));
    }

    let changed = match edit {
        Edit::Create(project) => {
            assert_domains_available(store, aid, &project.domains, &file.projects, None)?;
            if file.projects.len() >= PROJECTS_MAX {
                return Err(field_error(
                    &format!("an account keeps at most {PROJECTS_MAX} proxy projects"),
                    "name",
                    "too_many",
                ));
            }
            file.projects.push(*project);
            file.projects.last().cloned()
        }
        Edit::Delete => {
            file.projects.remove(index.unwrap_or_default());
            None
        }
        edit => {
            let at = index.unwrap_or_default();
            let mut project = file.projects[at].clone();
            match edit {
                Edit::Put {
                    name,
                    domains,
                    note,
                    cache,
                    gzip,
                    ssl,
                } => {
                    if let Some(domains) = domains {
                        assert_domains_available(
                            store,
                            aid,
                            &domains,
                            &file.projects,
                            Some(&project.id),
                        )?;
                        project.domains = domains;
                    }
                    project.name = name.unwrap_or(project.name);
                    project.note = note.unwrap_or(project.note);
                    project.cache = cache.unwrap_or(project.cache);
                    project.gzip = gzip.unwrap_or(project.gzip);
                    project.ssl.enabled = ssl.unwrap_or(project.ssl.enabled);
                }
                Edit::AddRule(rule) => {
                    if project.rules.iter().any(|r| r.path == rule.path) {
                        return Err(field_error(
                            "this path already has a rule",
                            "path",
                            "duplicate",
                        ));
                    }
                    if project.rules.len() >= RULES_MAX {
                        return Err(field_error(
                            &format!("a proxy project keeps at most {RULES_MAX} rules"),
                            "path",
                            "too_many",
                        ));
                    }
                    project.rules.push(rule);
                }
                Edit::RemoveRule(path) => {
                    if !project.rules.iter().any(|r| r.path == path) {
                        return Err(field_error(
                            "the path is not a saved rule",
                            "path",
                            "not_found",
                        ));
                    }
                    if project.rules.len() <= 1 {
                        return Err(fail(
                            ErrorCode::Conflict,
                            "a proxy project must keep at least one proxy rule",
                            &[
                                ("reason", json!("LAST_PROXY_RULE")),
                                (
                                    "fields",
                                    json!([{ "field": "path", "code": "last_proxy_rule" }]),
                                ),
                            ],
                        ));
                    }
                    project.rules.retain(|r| r.path != path);
                }
                Edit::Create(_) | Edit::Delete => {}
            }
            project.updated_at = now.clone();
            file.projects[at] = project.clone();
            Some(project)
        }
    };
    file.updated_at = now;
    let next = serde_json::to_value(&file)
        .map_err(|e| XpanelError::new(ErrorCode::Validation, format!("proxy projects: {e}")))?;
    if record::parse_file(&next).is_none() {
        return Err(fail(
            ErrorCode::Validation,
            "the proxy project is not valid",
            &[],
        ));
    }
    store.write_setting_json(&rel(store, aid)?, &next, 0o600)?;
    let mut out = view_of(store, aid, &next, ports)?;
    if let Some(project) = changed {
        out["project"] = json!(project);
    }
    Ok(out)
}

/// The saved record before a change, so a change the host refused can be taken back.
pub struct Undo {
    rel: String,
    before: Option<Value>,
    after: Option<Value>,
}

impl Undo {
    /// The settings file at `rel` under the state root, before the change.
    pub fn before(store: &StateStore, rel: String) -> Result<Self> {
        Ok(Self {
            before: store.read_json_value(&rel)?,
            rel,
            after: None,
        })
    }

    /// The proxy projects record of one account, before the change.
    pub fn projects(store: &StateStore, aid: &str) -> Result<Self> {
        Self::before(store, rel(store, aid)?)
    }

    pub fn saved(mut self, store: &StateStore) -> Result<Self> {
        self.after = store.read_json_value(&self.rel)?;
        Ok(self)
    }

    /// Puts the previous record back unless another change saved over this one since; true when
    /// the saved state is the previous one again.
    pub fn restore(&self, store: &StateStore) -> Result<bool> {
        if store.read_json_value(&self.rel)? != self.after {
            return Ok(false);
        }
        match &self.before {
            Some(previous) => store.write_setting_json(&self.rel, previous, 0o600)?,
            None => store.remove_setting(&self.rel)?,
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_checked_in_order_and_names_are_pinned() {
        let own: BTreeSet<IpAddr> = ["203.0.113.20".parse().unwrap()].into();
        let runtime: BTreeSet<u16> = [3000].into();
        let scope = TargetScope {
            panel_ports: &[2083, 2087, 2096, 8080, 22],
            own_addresses: &own,
            runtime_ports: &runtime,
        };
        let dns = |host: &str| -> Option<Vec<IpAddr>> {
            match host {
                "public.example.net" => Some(vec!["198.51.100.7".parse().unwrap()]),
                "inside.example.net" => Some(vec![
                    "198.51.100.8".parse().unwrap(),
                    "10.0.0.8".parse().unwrap(),
                ]),
                "self.example.net" => Some(vec!["203.0.113.20".parse().unwrap()]),
                "mapped.example.net" => Some(vec!["::ffff:198.51.100.9".parse().unwrap()]),
                _ => None,
            }
        };
        let check = |t: &str| check_target(t, &scope, &dns);
        assert_eq!(check("http://127.0.0.1:3000"), TargetCheck::Allowed(None));
        assert_eq!(check("http://[::1]:3000"), TargetCheck::Allowed(None));
        assert_eq!(
            check("https://127.0.0.1:3000"),
            TargetCheck::Refused("loopback")
        );
        assert_eq!(
            check("http://127.0.0.1:3001"),
            TargetCheck::Refused("loopback")
        );
        assert_eq!(
            check("http://localhost:3000"),
            TargetCheck::Refused("loopback")
        );
        assert_eq!(
            check("http://127.0.0.1:2083"),
            TargetCheck::Refused("panel_port")
        );
        assert_eq!(
            check("http://198.51.100.1:22"),
            TargetCheck::Refused("panel_port")
        );
        assert_eq!(
            check("http://169.254.169.254"),
            TargetCheck::Refused("forbidden_range")
        );
        assert_eq!(
            check("http://10.1.2.3"),
            TargetCheck::Refused("private_address")
        );
        assert_eq!(
            check("http://203.0.113.20"),
            TargetCheck::Refused("own_address")
        );
        assert_eq!(
            check("http://198.51.100.1/x"),
            TargetCheck::Refused("invalid")
        );
        assert_eq!(check("ftp://198.51.100.1"), TargetCheck::Refused("invalid"));
        assert_eq!(
            check("http://198.51.100.1:8081"),
            TargetCheck::Allowed(None)
        );
        assert_eq!(
            check("https://public.example.net"),
            TargetCheck::Allowed(Some("198.51.100.7".to_owned()))
        );
        assert_eq!(
            check("https://inside.example.net"),
            TargetCheck::Refused("resolves_internal")
        );
        assert_eq!(
            check("https://self.example.net"),
            TargetCheck::Refused("resolves_internal")
        );
        assert_eq!(
            check("https://mapped.example.net"),
            TargetCheck::Refused("resolves_internal")
        );
        assert_eq!(
            check("https://nowhere.example.net"),
            TargetCheck::Refused("unresolved")
        );
    }

    #[test]
    fn rule_paths_are_normalised() {
        assert_eq!(rule_path(Some(&json!(" /api/ "))).unwrap(), "/api");
        assert_eq!(rule_path(Some(&json!("/"))).unwrap(), "/");
        assert!(rule_path(Some(&json!("/API"))).is_err());
        assert!(rule_path(Some(&json!("api"))).is_err());
        assert!(rule_path(None).is_err());
    }
}
