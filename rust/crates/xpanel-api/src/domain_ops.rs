//! Domain operations that change several saved files and apply them to the host as one change:
//! the xWHM bulk site actions and the xPanel primary domain rename. Each change captures the
//! files it touches first; a generation the host refuses puts them back, so the saved state never
//! claims a configuration the server is not running.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;

use axum::http::Method;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{DomainKind, ErrorCode, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::validate::{UpstreamAddressClass, UpstreamHostKind, parse_upstream};
use xpanel_state::{Domain, DomainPatch, MutationOptions, SiteOptions, StateStore, format_iso_utc};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

/// What a site may proxy to: an application on this server's loopback, or a remote host root
/// allowed in the panel settings. Loopback ports are one namespace for every account, so a port
/// another account already proxies to is refused. The store checks the server's own ports.
pub(crate) fn check_site_upstream(
    store: &StateStore,
    account_id: &str,
    upstream: &str,
) -> xpanel_core::Result<()> {
    let refuse = |code: &str, message: &str| {
        Err(XpanelError::with_detail(
            ErrorCode::Validation,
            message,
            [
                ("stateChanged".to_owned(), json!(false)),
                (
                    "fields".to_owned(),
                    json!([{ "field": "upstream", "code": code }]),
                ),
            ]
            .into(),
        ))
    };
    let Ok(target) = parse_upstream(upstream, "upstream") else {
        return refuse(
            "invalid",
            "upstream must be http(s)://HOST[:PORT] with an optional path, without credentials, query or spaces",
        );
    };
    if target.address_class == UpstreamAddressClass::Loopback {
        if !matches!(target.host.as_str(), "127.0.0.1" | "::1") {
            return refuse(
                "not_loopback",
                "use 127.0.0.1 or [::1] for an application on this server",
            );
        }
        let taken = store.list_domains(None)?.iter().any(|d| {
            d.account_id != account_id
                && d.upstream
                    .as_deref()
                    .and_then(|u| parse_upstream(u, "upstream").ok())
                    .is_some_and(|u| {
                        u.address_class == UpstreamAddressClass::Loopback && u.port == target.port
                    })
        });
        return if taken {
            refuse("port_taken", "another account already uses this local port")
        } else {
            Ok(())
        };
    }
    let allowed = store
        .get_panel_settings()?
        .settings
        .is_some_and(|s| s.reverse_proxy_allowed_hosts.contains(&target.host));
    if !allowed {
        return refuse(
            "host_not_allowed",
            "only 127.0.0.1, [::1] and the remote hosts the server administrator allowed are available",
        );
    }
    match target.address_class {
        UpstreamAddressClass::Forbidden | UpstreamAddressClass::Private => refuse(
            "host_not_allowed",
            "private, link-local and reserved addresses are not available",
        ),
        _ if target.host_kind != UpstreamHostKind::Ip
            && crate::dns_tools::resolvers_view(store)?["resolvers"].is_null() =>
        {
            refuse(
                "resolver_unavailable",
                "this server has no saved DNS resolvers for named upstream hosts; use the host IP address",
            )
        }
        _ => Ok(()),
    }
}

/// Sites one bulk request changes; each runs its own apply, so a small host does them in turn.
pub(crate) const BULK_LIMIT: usize = 25;

/// Saved state files (root-relative) as they were before a change: content and mode, or absent.
pub(crate) struct Preimage(Vec<(String, Option<(Value, u32)>)>);

impl Preimage {
    pub(crate) fn capture(store: &StateStore, rels: &[String]) -> xpanel_core::Result<Self> {
        let mut out = Vec::with_capacity(rels.len());
        for rel in rels {
            let saved = match store.read_json_value(rel)? {
                Some(v) => {
                    let mode = std::fs::metadata(store.root().join(rel))
                        .map(|m| m.permissions().mode() & 0o777)
                        .unwrap_or(0o600);
                    Some((v, mode))
                }
                None => None,
            };
            out.push((rel.clone(), saved));
        }
        Ok(Self(out))
    }

    pub(crate) fn restore(&self, store: &StateStore) -> xpanel_core::Result<()> {
        let opts = MutationOptions::default();
        for (rel, saved) in &self.0 {
            match saved {
                Some((v, mode)) => {
                    store.write_json(rel, v, *mode, &opts)?;
                }
                None => {
                    store.remove_path(rel, &opts)?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "domain worker failed"))?
        .map_err(ApiError::from_xpanel)
}

/// Applies the saved state to the host. A refused or failed apply puts the preimage back: a
/// refused generation leaves the previous configuration running, so nothing changed. `account_id`
/// is the account a change belongs to; the host goes past what does not work in the others.
pub(crate) async fn apply_or_restore(
    state: &AppState,
    caller: &CallerContext,
    account_id: Option<&str>,
    preimage: Preimage,
) -> Result<(), ApiError> {
    let scope = json!({ "accountId": account_id });
    let Err(host) = state
        .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(scope))
        .await
    else {
        return Ok(());
    };
    let store = state.store.clone();
    let restored = blocking(move || preimage.restore(&store)).await.is_ok();
    if !restored {
        let mut err = ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the host refused the change and the previous saved state could not be restored; review before retrying",
        );
        err.detail.insert("stateChanged".into(), json!(true));
        err.detail
            .insert("verificationRequired".into(), json!(true));
        err.detail.insert("reason".into(), json!(host.message));
        return Err(err);
    }
    let refused = host.code == "CONFIG_TEST_FAILED";
    let mut err = ApiError::unchanged(
        if refused {
            ErrorCode::ConfigTestFailed
        } else {
            ErrorCode::ServiceUnavailable
        },
        if refused {
            "the configuration test refused this change; the previous setting stays saved and running"
        } else {
            "applying the change to the server failed; the previous saved state was restored"
        },
    );
    err.detail.insert("rolledBack".into(), json!(true));
    err.detail.insert("reason".into(), json!(host.message));
    if !refused {
        // The host outcome of a failed transport is unknown until the next apply.
        err.detail
            .insert("verificationRequired".into(), json!(true));
    }
    Err(err)
}

pub(crate) async fn audit(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    target: String,
    detail: Value,
) {
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target,
                detail: detail
                    .as_object()
                    .map(|m| m.clone().into_iter().collect())
                    .unwrap_or_default(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

fn invalid(msg: impl Into<String>) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, msg)
}

pub(crate) fn domain_rel(username: &str, name: &str) -> String {
    xpanel_state::paths::account_domain(username, name)
}

// ---- Bulk site actions (xWHM Domains) ------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum BulkAction {
    Stop,
    Start,
    Expiry,
    Php,
    Category,
    Backup,
    Delete,
}

impl BulkAction {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "stop" => Self::Stop,
            "start" => Self::Start,
            "expiry" => Self::Expiry,
            "php" => Self::Php,
            "category" => Self::Category,
            "backup" => Self::Backup,
            "delete" => Self::Delete,
            _ => return None,
        })
    }
    fn param(self) -> Option<&'static str> {
        match self {
            Self::Expiry => Some("expiresAt"),
            Self::Php => Some("version"),
            Self::Category => Some("category"),
            _ => None,
        }
    }
    fn audit(self) -> &'static str {
        match self {
            Self::Stop => "domain.site_stopped",
            Self::Start => "domain.site_started",
            Self::Delete => "domain.deleted",
            _ => "domain.updated",
        }
    }
}

/// An ISO instant, a date (midnight UTC) or null for no expiry.
fn parse_expiry(v: &Value) -> xpanel_core::Result<Option<String>> {
    let bad = || {
        XpanelError::new(
            ErrorCode::Validation,
            "the expiry is a date, or empty for no expiry",
        )
    };
    match v {
        Value::Null => Ok(None),
        Value::String(s) if s.len() <= 32 => {
            if let Ok(t) = OffsetDateTime::parse(s, &Rfc3339) {
                return Ok(Some(format_iso_utc(t)));
            }
            let fmt = time::macros::format_description!("[year]-[month]-[day]");
            let d = time::Date::parse(s, &fmt).map_err(|_| bad())?;
            Ok(Some(format_iso_utc(d.midnight().assume_utc())))
        }
        _ => Err(bad()),
    }
}

fn compact(site: SiteOptions) -> Option<SiteOptions> {
    (site != SiteOptions::default()).then_some(site)
}

/// Fields of `PUT /api/domains/{id}/site-settings`; administrator fields (upstream, addresses,
/// certificate, PHP, redirect) have their own routes and are refused here.
const OWNER_SETTINGS_KEYS: [&str; 7] = [
    "expectedRevision",
    "suspended",
    "docRoot",
    "wildcardDocRoot",
    "expiresAt",
    "pathQuotaMb",
    "site",
];
const OWNER_DOMAIN_KEYS: [&str; 7] = [
    "expectedRevision",
    "docRoot",
    "php",
    "forceHttps",
    "wildcard",
    "wildcardDocRoot",
    "site",
];
/// Site options the owner edits; `stoppedByOwner` and `category` belong to the stop path and
/// the administrator and are kept as saved.
const OWNER_SITE_KEYS: [&str; 7] = [
    "runDirectory",
    "openBasedir",
    "visitorLogOff",
    "denyRules",
    "traffic",
    "stoppedMessage",
    "expiryReminder",
];

fn refused(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// The patch the site's owner asked for. Stopping or starting changes nothing else, and only
/// a site the owner stopped can be started here: an administrator's suspension stays.
pub(crate) fn owner_site_patch(dom: &Domain, body: &Value) -> xpanel_core::Result<DomainPatch> {
    let obj = body
        .as_object()
        .filter(|o| o.keys().all(|k| OWNER_SETTINGS_KEYS.contains(&k.as_str())))
        .ok_or_else(|| refused("site settings take expectedRevision and the changed settings"))?;
    let mut patch = DomainPatch::default();
    if let Some(v) = obj.get("suspended") {
        let suspended = v
            .as_bool()
            .filter(|_| {
                obj.keys()
                    .all(|k| k == "suspended" || k == "expectedRevision")
            })
            .ok_or_else(|| refused("stopping or starting a site changes nothing else"))?;
        if dom.suspended == suspended {
            return Err(refused(if suspended {
                "the site is already stopped"
            } else {
                "the site is already running"
            }));
        }
        let mut site = dom.site.clone().unwrap_or_default();
        if dom.suspended && site.stopped_by_owner != Some(true) {
            return Err(XpanelError::with_detail(
                ErrorCode::PreconditionFailed,
                "the server administrator stopped this site",
                [("reason".to_owned(), json!("stopped_by_administrator"))].into(),
            ));
        }
        site.stopped_by_owner = suspended.then_some(true);
        patch.suspended = Some(suspended);
        patch.site = Some(compact(site));
        return Ok(patch);
    }
    if dom.kind == DomainKind::Alias {
        return Err(refused(
            "an alias follows the settings of the domain it points at",
        ));
    }
    if let Some(v) = obj.get("docRoot") {
        let root = v
            .as_str()
            .ok_or_else(|| refused("the document root must be a path"))?;
        patch.doc_root = Some(root.to_owned());
    }
    if let Some(v) = obj.get("wildcardDocRoot") {
        if !v.is_string() && !v.is_null() {
            return Err(refused("the folder of the wildcard must be a path"));
        }
        patch.wildcard_doc_root = Some(v.as_str().map(str::to_owned));
    }
    if let Some(v) = obj.get("expiresAt") {
        patch.expires_at = Some(parse_expiry(v)?);
    }
    if let Some(v) = obj.get("pathQuotaMb") {
        patch.path_quota_mb = Some(
            serde_json::from_value(v.clone())
                .map_err(|_| refused("the path quota is a size in MB, or unlimited"))?,
        );
    }
    if let Some(v) = obj.get("site") {
        patch.site = Some(owner_site_options(dom, v)?);
    }
    Ok(patch)
}

fn owner_site_options(dom: &Domain, sent: &Value) -> xpanel_core::Result<Option<SiteOptions>> {
    if !sent
        .as_object()
        .is_some_and(|o| o.keys().all(|k| OWNER_SITE_KEYS.contains(&k.as_str())))
    {
        return Err(refused("unsupported site option"));
    }
    let mut site: SiteOptions = serde_json::from_value(sent.clone())
        .map_err(|e| refused(&format!("invalid site options: {e}")))?;
    let saved = dom.site.clone().unwrap_or_default();
    site.stopped_by_owner = saved.stopped_by_owner;
    site.category = saved.category;
    site.doc_root_slash = saved.doc_root_slash;
    Ok(compact(site))
}

/// The general change of a domain by its owner. Stopping a site, its expiry, disk limit,
/// redirect, proxy target and certificate have routes of their own with their own checks, and
/// its address is the administrator's.
pub(crate) fn owner_domain_patch(dom: &Domain, body: &Value) -> xpanel_core::Result<DomainPatch> {
    if let Some(key) = body
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .find(|k| !OWNER_DOMAIN_KEYS.contains(&k.as_str()))
    {
        return Err(refused(&format!(
            "\"{key}\" of a domain is not changed by this request"
        )));
    }
    let mut patch = domain_patch(dom, body)?;
    if let Some(v) = body.get("site") {
        patch.site = Some(owner_site_options(dom, v)?);
    }
    Ok(patch)
}

pub(crate) fn domain_patch(dom: &Domain, body: &Value) -> xpanel_core::Result<DomainPatch> {
    let mut patch: DomainPatch = serde_json::from_value(body.clone())
        .map_err(|e| refused(&format!("invalid domain patch: {e}")))?;
    if let Some(sent) = &mut patch.site {
        let mut site = sent.take().unwrap_or_default();
        site.doc_root_slash = dom.site.as_ref().and_then(|s| s.doc_root_slash);
        *sent = compact(site);
    }
    Ok(patch)
}

/// The patch one action makes to one site; `None` when the site already has it.
fn bulk_patch(
    dom: &Domain,
    action: BulkAction,
    body: &Value,
) -> Result<Option<DomainPatch>, ApiError> {
    let mut patch = DomainPatch::default();
    match action {
        BulkAction::Stop | BulkAction::Start => {
            let mut site = dom.site.clone().unwrap_or_default();
            site.stopped_by_owner = None;
            let site = compact(site);
            let suspended = action == BulkAction::Stop;
            if dom.suspended == suspended && dom.site == site {
                return Ok(None);
            }
            patch.suspended = Some(suspended);
            patch.site = Some(site);
        }
        _ if dom.kind == DomainKind::Alias => {
            return Err(invalid(
                "an alias follows the settings of the domain it points at",
            ));
        }
        BulkAction::Expiry => {
            let at = parse_expiry(&body["expiresAt"])?;
            if dom.expires_at == at {
                return Ok(None);
            }
            patch.expires_at = Some(at);
        }
        BulkAction::Php => {
            let version = body["version"]
                .as_str()
                .ok_or_else(|| invalid("choose a PHP version"))?;
            if dom.php.version == version {
                return Ok(None);
            }
            let mut php = dom.php.clone();
            php.version = version.to_owned();
            patch.php = Some(php);
        }
        BulkAction::Category => {
            let category = match &body["category"] {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                _ => return Err(invalid("the category is text, or null to clear it")),
            };
            let mut site = dom.site.clone().unwrap_or_default();
            site.category = category;
            let site = compact(site);
            if dom.site == site {
                return Ok(None);
            }
            patch.site = Some(site);
        }
        BulkAction::Backup | BulkAction::Delete => unreachable!("not a patch action"),
    }
    Ok(Some(patch))
}

/// One site's outcome: refused when nothing changed, review-required when the host state is
/// not proven.
fn verdict(err: &ApiError) -> &'static str {
    let changed = err.detail.get("stateChanged") == Some(&json!(true))
        || err.detail.get("verificationRequired") == Some(&json!(true));
    if changed {
        "review-required"
    } else {
        "refused"
    }
}

async fn bulk_one(
    state: &AppState,
    caller: &CallerContext,
    action: BulkAction,
    id: &str,
    body: &Value,
    name: &mut Option<String>,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    let did = id.to_owned();
    let (dom, username, dependents) = blocking(move || {
        let dom = store
            .get_domain_by_id(&did)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
        let acc = store
            .get_account_by_id(&dom.account_id)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
        let children = store
            .list_domains(Some(&dom.account_id))?
            .iter()
            .any(|d| d.parent_id.as_deref() == Some(dom.id.as_str()));
        let users = store
            .list_stored_service_users(Some(&dom.account_id))?
            .iter()
            .any(|u| u.domain_id == dom.id);
        Ok((dom, acc.username, children || users))
    })
    .await?;
    *name = Some(dom.name.clone());
    let preimage_rels = vec![
        domain_rel(&username, &dom.name),
        xpanel_state::paths::account_userdata(&username, &dom.id),
    ];
    match action {
        BulkAction::Backup => {
            state
                .forward_agent_json(
                    Some(caller),
                    Method::POST,
                    &format!("/accounts/{username}/website-backups"),
                    Some(json!({ "op": "create", "domainId": dom.id, "databases": [] })),
                )
                .await?;
        }
        BulkAction::Delete => {
            // The single-site path refuses a site with dependents; a bulk request never cascades either.
            if dependents {
                let mut err = ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "remove dependent domains and service users first",
                );
                err.detail
                    .insert("reason".into(), json!("domain_dependencies"));
                return Err(err);
            }
            let store = state.store.clone();
            let did = dom.id.clone();
            let pre = blocking(move || {
                let pre = Preimage::capture(&store, &preimage_rels)?;
                store.delete_domain(&did, &MutationOptions::default())?;
                Ok(pre)
            })
            .await?;
            apply_or_restore(state, caller, Some(&dom.account_id), pre).await?;
        }
        _ => {
            let Some(patch) = bulk_patch(&dom, action, body)? else {
                return Ok(());
            };
            let store = state.store.clone();
            let did = dom.id.clone();
            let pre = blocking(move || {
                let pre = Preimage::capture(&store, &preimage_rels)?;
                store.update_domain(&did, &patch, &MutationOptions::default())?;
                Ok(pre)
            })
            .await?;
            apply_or_restore(state, caller, Some(&dom.account_id), pre).await?;
        }
    }
    audit(
        state,
        caller,
        action.audit(),
        format!("domain:{}", dom.name),
        json!({ "bulk": true }),
    )
    .await;
    Ok(())
}

/// `POST /api/domains/bulk-actions`: root applies one action to 1..25 sites, one at a time, and
/// gets every site's outcome. Anything that leaves the host state unproven stops the rest.
pub(crate) async fn bulk_actions(
    state: &AppState,
    caller: &CallerContext,
    body: Value,
) -> Result<Value, ApiError> {
    let action_name = body["action"].as_str().unwrap_or_default().to_owned();
    let action =
        BulkAction::parse(&action_name).ok_or_else(|| invalid("unknown bulk site action"))?;
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    let param = action.param();
    if obj
        .keys()
        .any(|k| k != "action" && k != "domains" && Some(k.as_str()) != param)
        || param.is_some_and(|p| !obj.contains_key(p))
    {
        return Err(invalid("unsupported or missing bulk site field"));
    }
    let raw = body["domains"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= BULK_LIMIT)
        .ok_or_else(|| invalid(format!("1..{BULK_LIMIT} sites are required")))?;
    let mut targets = Vec::with_capacity(raw.len());
    let mut seen = BTreeSet::new();
    for item in raw {
        let id = item
            .as_object()
            .filter(|site| site.len() == 1)
            .and_then(|site| site.get("id")?.as_str())
            .filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
            .ok_or_else(|| invalid("each site is its id alone"))?;
        if !seen.insert(id.to_owned()) {
            return Err(invalid("each site may be listed once"));
        }
        targets.push(id.to_owned());
    }

    let mut results = Vec::with_capacity(targets.len());
    let mut stopped = false;
    for id in &targets {
        if stopped {
            results.push(json!({ "domainId": id, "name": null, "outcome": "not-attempted", "code": null, "reason": null }));
            continue;
        }
        let mut name = None;
        match bulk_one(state, caller, action, id, &body, &mut name).await {
            Ok(()) => results.push(json!({ "domainId": id, "name": name, "outcome": "applied", "code": null, "reason": null })),
            Err(e) => {
                let outcome = verdict(&e);
                stopped = outcome == "review-required";
                results.push(json!({ "domainId": id, "name": name, "outcome": outcome, "code": e.code, "reason": e.message }));
            }
        }
    }
    let count = |o: &str| results.iter().filter(|r| r["outcome"] == o).count();
    let summary = json!({
        "applied": count("applied"),
        "refused": count("refused"),
        "reviewRequired": count("review-required"),
        "notAttempted": count("not-attempted"),
    });
    Ok(json!({ "action": action_name, "results": results, "summary": summary }))
}

// ---- Primary domain rename (xPanel Domains) -------------------------------------------------

/// Moves `mail/<from>` to `mail/<to>` in the account home, as the account (confined helper). A
/// domain without mail has nothing to move.
async fn move_maildir(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    from: &str,
    to: &str,
) -> Result<bool, ApiError> {
    match state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{username}/files"),
            Some(json!({ "op": "move", "path": format!("mail/{from}"), "destination": format!("mail/{to}") })),
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(e) if e.code == "NOT_FOUND" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Puts moved Maildirs back after a refused rename; returns false when one could not be moved.
async fn move_maildirs_back(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    moved: &[(String, String)],
) -> bool {
    let mut ok = true;
    for (from, to) in moved.iter().rev() {
        ok &= move_maildir(state, caller, username, to, from)
            .await
            .is_ok();
    }
    ok
}

/// Refuses a name that an account adds and cannot prove to be its own, where the administrator
/// asked for a proof; the refusal carries the record that proves it. The administrator's own
/// change is never asked.
pub(crate) async fn require_proof(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    name: &str,
) -> Result<(), ApiError> {
    if caller.is_root() || account_id.is_empty() || name.is_empty() {
        return Ok(());
    }
    let answer = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/domain-proof/check",
            Some(json!({ "account": account_id, "name": name.trim().to_ascii_lowercase() })),
        )
        .await?;
    if answer["allowed"] != json!(false) {
        return Ok(());
    }
    let record = &answer["record"];
    let line = format!(
        "{}. {} \"{}\"",
        record["name"].as_str().unwrap_or_default(),
        record["type"].as_str().unwrap_or_default(),
        record["value"].as_str().unwrap_or_default(),
    );
    let mut refusal = ApiError::unchanged(
        ErrorCode::PreconditionFailed,
        format!(
            "show that this domain is yours by adding this TXT record to its DNS zone, then try again: {line}"
        ),
    );
    refusal
        .detail
        .insert("reason".into(), json!("domain_unproven"));
    refusal.detail.insert("record".into(), record.clone());
    Err(refusal)
}

/// `POST /api/account/domains/rename-primary`: `{ newDomain, currentDomain,
/// keepOldAsAlias? }`. The primary and its subdomains move to the new name with their service
/// users, DNS zones and Maildirs; a refused apply puts all of it back.
pub(crate) async fn rename_primary(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("request body must be a JSON object"))?;
    if let Some(k) = obj
        .keys()
        .find(|k| !["newDomain", "currentDomain", "keepOldAsAlias"].contains(&k.as_str()))
    {
        return Err(invalid(format!("unsupported field: {k}")));
    }
    let lower = |k: &str| {
        body[k]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };
    // currentDomain names the domain renamed, so a rename read before another one is refused.
    let (new_name, current) = (lower("newDomain"), lower("currentDomain"));
    if new_name.is_empty() || current.is_empty() {
        return Err(invalid("newDomain and currentDomain are required"));
    }
    let keep_alias = body["keepOldAsAlias"].as_bool() == Some(true);
    require_proof(state, caller, account_id, &new_name).await?;

    let store = state.store.clone();
    let aid = account_id.to_owned();
    let opts = MutationOptions {
        by_administrator: caller.is_root(),
        ..MutationOptions::default()
    };
    let (plan, username, pre) = blocking(move || {
        let acc = store
            .get_account_by_id(&aid)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        if current != acc.primary_domain {
            return Err(XpanelError::new(
                ErrorCode::Conflict,
                "currentDomain is no longer your primary domain; reload and retry",
            ));
        }
        let plan = store.plan_primary_rename(&aid, &new_name)?;
        let pre = Preimage::capture(&store, &plan.files)?;
        store.rename_primary_domain(&plan, &opts)?;
        Ok((plan, acc.username, pre))
    })
    .await?;

    let mut moved: Vec<(String, String)> = Vec::new();
    for m in &plan.moves {
        match move_maildir(state, caller, &username, &m.from, &m.to).await {
            Ok(true) => moved.push((m.from.clone(), m.to.clone())),
            Ok(false) => {}
            Err(e) => {
                let back = move_maildirs_back(state, caller, &username, &moved).await;
                let store = state.store.clone();
                let restored = blocking(move || pre.restore(&store)).await.is_ok();
                let mut err = ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "the mail folders could not be moved to the new name; nothing was renamed",
                );
                err.detail.insert("reason".into(), json!(e.message));
                if !(back && restored) {
                    err.detail.insert("stateChanged".into(), json!(true));
                    err.detail
                        .insert("verificationRequired".into(), json!(true));
                }
                return Err(err);
            }
        }
    }

    let mut alias_created = Value::Null;
    let mut alias_warning = Value::Null;
    if keep_alias {
        let store = state.store.clone();
        let (aid, previous, primary_id) = (
            account_id.to_owned(),
            plan.previous.clone(),
            plan.moves[0].id.clone(),
        );
        match blocking(move || {
            let primary = store
                .get_domain_by_id(&primary_id)?
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "primary domain not found"))?;
            store.create_domain(
                &xpanel_state::NewDomain {
                    account_id: aid,
                    name: previous,
                    kind: DomainKind::Alias,
                    parent_id: Some(primary.id),
                    doc_root: primary.doc_root,
                    site_type: primary.site_type,
                    upstream: None,
                    redirect: None,
                    php: primary.php,
                    wildcard: false,
                    wildcard_doc_root: None,
                    certificate_id: None,
                    suspended: false,
                    expires_at: None,
                    path_quota_mb: primary.path_quota_mb,
                    index_files: None,
                    ipv4: None,
                    ipv6: None,
                    proxy: None,
                    force_https: None,
                    site: None,
                },
                // The account held this name until now.
                &MutationOptions::by_administrator(),
            )
        })
        .await
        {
            Ok(alias) => alias_created = json!({ "id": alias.id, "name": alias.name }),
            Err(e) => alias_warning = json!(e.message),
        }
    }

    if let Err(e) = apply_or_restore(state, caller, Some(account_id), pre).await {
        if !move_maildirs_back(state, caller, &username, &moved).await {
            let mut err = e;
            err.detail.insert("stateChanged".into(), json!(true));
            err.detail
                .insert("verificationRequired".into(), json!(true));
            return Err(err);
        }
        return Err(e);
    }
    audit(
        state,
        caller,
        "account.domain.primary_renamed",
        format!("account:{username}"),
        json!({ "from": plan.previous, "to": plan.name, "aliasCreated": alias_created != Value::Null }),
    )
    .await;
    let subdomain_renames: Vec<_> = plan.moves.iter().skip(1).collect();
    Ok(json!({
        "previousDomain": plan.previous,
        "primaryDomain": plan.name,
        "subdomainRenames": subdomain_renames,
        "aliasCreated": alias_created,
        "aliasWarning": alias_warning,
        "mailMoved": moved.len(),
        "stateChanged": true,
        "reconcile": "applied",
    }))
}
