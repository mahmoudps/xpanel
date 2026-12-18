//! Root's index file order per serving domain (`/api/server/default-index`): the ordered
//! `DirectoryIndex` (Apache) or `indexFiles` (OpenLiteSpeed) of one active static or PHP domain.
//! The order is the domain's saved `indexFiles`; the compiler renders it into the vhost and the
//! reconciler applies it after `store_mutate`. Aliases inherit their serving vhost.

use serde_json::{Map, Value, json};
use xpanel_core::{AccountStatus, DomainKind, Engine, ErrorCode, Result, SiteType, XpanelError};
use xpanel_os::validate::{DEFAULT_INDEX_FILES, validate_domain_index_files};
use xpanel_state::validate::{panel_config_revision, validate_domain_name};
use xpanel_state::{Domain, DomainPatch, MutationOptions, StateStore};

use crate::session::{now_ms, parse_iso_ms};

const SOURCE: &str = "saved-domain-configuration";
const NAMESPACE: &str = "default-index:v1";
const MAX_DOMAINS: usize = 10_000;
const MAX_LIST_CHARS: usize = 1055;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

struct Saved {
    domain: Domain,
    engine: Engine,
    index_files: Vec<String>,
    revision: String,
    supported: bool,
}

/// `GET /api/server/default-index`: every domain with its kind and runtime.
pub(crate) fn list(store: &StateStore) -> Result<Value> {
    let domains = store.list_domains(None)?;
    if domains.len() > MAX_DOMAINS {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            "domain inventory exceeds workspace capacity",
        ));
    }
    let rows: Vec<Value> = domains
        .iter()
        .map(|d| json!({ "name": d.name, "kind": d.kind, "siteType": d.site_type }))
        .collect();
    Ok(json!({ "source": SOURCE, "domains": rows }))
}

/// Splits `{domain}[/{action}]`; the domain must already be canonical.
fn target<'a>(params: &'a Value, action: Option<&str>) -> Result<(String, &'a str)> {
    let path = params.get("path").and_then(Value::as_str).unwrap_or("");
    let (name, rest) = path.split_once('/').unwrap_or((path, ""));
    if rest != action.unwrap_or("") {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "index workspace route not found",
        ));
    }
    let canonical = validate_domain_name(name)
        .ok()
        .filter(|n| n == name)
        .ok_or_else(|| invalid("a canonical domain name is required"))?;
    Ok((canonical, rest))
}

fn capture(store: &StateStore, name: &str) -> Result<Saved> {
    let domain = store
        .list_domains(None)?
        .into_iter()
        .find(|d| d.name == name)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
    let account = store
        .get_account_by_id(&domain.account_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
    let engine = store
        .get_server_settings()?
        .map(|s| s.settings.engine)
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the configured web engine is unavailable",
            )
        })?;
    let unexpired = domain
        .expires_at
        .as_deref()
        .is_none_or(|e| parse_iso_ms(e).is_some_and(|ms| ms > now_ms()));
    let supported = domain.kind != DomainKind::Alias
        && matches!(domain.site_type, SiteType::Static | SiteType::Php)
        && domain.redirect.is_none()
        && account.status == AccountStatus::Active
        && !domain.suspended
        && unexpired;
    let index_files = match &domain.index_files {
        Some(saved) => validate_domain_index_files(saved)?,
        None => DEFAULT_INDEX_FILES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };
    let revision = panel_config_revision(
        NAMESPACE,
        &json!({ "domain": domain, "accountStatus": account.status, "engine": engine }),
    );
    Ok(Saved {
        domain,
        engine,
        index_files,
        revision,
        supported,
    })
}

fn project(saved: &Saved, application: &str) -> Value {
    json!({
        "configuration": {
            "state": "read",
            "source": SOURCE,
            "domain": { "name": saved.domain.name, "siteType": saved.domain.site_type, "kind": saved.domain.kind },
            "engine": saved.engine,
            "indexFiles": saved.index_files,
            "explicit": saved.domain.index_files.is_some(),
            "revision": saved.revision,
        },
        "actions": { "preview": saved.supported, "save": saved.supported, "reset": saved.supported },
        "application": { "status": application, "targetVerified": false },
    })
}

/// `GET /api/server/default-index/{domain}`.
pub(crate) fn detail(store: &StateStore, params: &Value) -> Result<Value> {
    let (name, _) = target(params, None)?;
    Ok(project(&capture(store, &name)?, "unverified"))
}

/// The body with only `keys`, a current `expectedRevision`, on a domain that can be edited.
fn checked<'a>(saved: &Saved, body: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let obj = body
        .as_object()
        .filter(|o| o.keys().all(|k| keys.contains(&k.as_str())))
        .filter(|o| {
            o.get("expectedRevision")
                .and_then(Value::as_str)
                .is_some_and(crate::mail_filters::is_revision)
        })
        .ok_or_else(|| invalid("a saved index revision and supported fields are required"))?;
    if obj["expectedRevision"] != json!(saved.revision) {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "index configuration changed; explicitly reload before retrying",
        ));
    }
    if !saved.supported {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            "index editing requires an active static or PHP serving domain; aliases inherit their serving vhost",
        ));
    }
    Ok(obj)
}

/// A bounded comma-separated list of safe index basenames.
fn parse_list(raw: Option<&Value>) -> Result<Vec<String>> {
    let text = raw
        .and_then(Value::as_str)
        .filter(|s| s.chars().count() <= MAX_LIST_CHARS)
        .ok_or_else(|| invalid("a bounded comma-separated index list is required"))?;
    let names: Vec<String> = text.split(',').map(|s| s.trim().to_owned()).collect();
    validate_domain_index_files(&names)
}

/// `POST /api/server/default-index/{domain}/preview`: the directives a save would render; nothing
/// is saved.
pub(crate) fn preview(store: &StateStore, params: &Value) -> Result<Value> {
    let (name, _) = target(params, Some("preview"))?;
    let saved = capture(store, &name)?;
    let body = params.get("body").unwrap_or(&Value::Null);
    let obj = checked(&saved, body, &["expectedRevision", "indexFiles"])?;
    let files = parse_list(obj.get("indexFiles"))?;
    let lines = match saved.engine {
        Engine::Apache => vec![
            "DirectoryIndex disabled".to_owned(),
            format!("DirectoryIndex {}", files.join(" ")),
        ],
        Engine::Openlitespeed => vec![
            "useServer 0".to_owned(),
            format!("indexFiles {}", files.join(", ")),
        ],
    };
    let mut out = project(&saved, "unverified");
    out["preview"] = json!({
        "indexFiles": files,
        "revision": saved.revision,
        "engine": saved.engine,
        "syntaxChecked": false,
        "lines": lines,
    });
    Ok(out)
}

/// `PUT /api/server/default-index/{domain}` saves an order; `POST …/{domain}/reset` returns the
/// domain to the server default. Both need the domain name typed as `confirmation`.
pub(crate) fn save(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let reset = params
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|p| p.ends_with("/reset"));
    let (name, _) = target(params, reset.then_some("reset"))?;
    let saved = capture(store, &name)?;
    let body = params.get("body").unwrap_or(&Value::Null);
    let keys: &[&str] = if reset {
        &["expectedRevision", "confirmation"]
    } else {
        &["expectedRevision", "indexFiles", "confirmation"]
    };
    let obj = checked(&saved, body, keys)?;
    let files = if reset {
        None
    } else {
        Some(parse_list(obj.get("indexFiles"))?)
    };
    if obj.get("confirmation").and_then(Value::as_str) != Some(name.as_str()) {
        return Err(invalid("confirmation must match the selected domain name"));
    }
    store.update_domain(
        &saved.domain.id,
        &DomainPatch {
            index_files: Some(files.clone()),
            ..DomainPatch::default()
        },
        opts,
    )?;
    let after = capture(store, &name)?;
    if after.domain.index_files != files {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "index configuration requires inspection before retrying",
        ));
    }
    let mut out = project(&after, "not_requested");
    out["stateChanged"] = json!(true);
    Ok(out)
}
