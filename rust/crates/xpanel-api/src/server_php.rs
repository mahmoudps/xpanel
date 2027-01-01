//! Server PHP settings kept in the desired state: the default version, per-domain version
//! assignment, server php.ini values, PHP-FPM pool defaults and function exceptions. The agent
//! renders them into every account pool and tests each pool with `php-fpm -t`; `store_mutate`
//! applies the change before the reply is sent. Host observation (installed versions and the
//! revision a change is bound to) comes from the agent's `/host/php/manage`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, PhpHandler, Result, SiteType, XpanelError};
use xpanel_os::validate::{
    PHP_EXCEPTION_FUNCTIONS, assert_php_version, assert_upload_sizes, limit_upload_sizes,
    php_function_switch, sanitize_php_ini,
};
use xpanel_state::validate::{panel_config_revision, refuse_server_upload_sizes};
use xpanel_state::{
    Domain, DomainPatch, FpmSettings, MutationOptions, PhpFunctionException, PhpSettings,
    ServerSettings, StateStore, now_iso_utc,
};

use crate::server_settings::largest_upload_mb;

const EXCEPTIONS_NAMESPACE: &str = "php-exceptions";
const POOL_DEFAULTS_NAMESPACE: &str = "php-pool-defaults";
const INI_NAMESPACE: &str = "php-ini";
const RELEASE_DEFAULT_VERSION: &str = "8.3";

fn err(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::new(code, message)
}

/// The body has only these keys, so a misspelt field is refused rather than ignored.
fn only<'a>(body: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let obj = body
        .as_object()
        .ok_or_else(|| err(ErrorCode::Validation, "a JSON object is required"))?;
    if let Some(extra) = obj.keys().find(|k| !keys.contains(&k.as_str())) {
        return Err(err(ErrorCode::Validation, format!("unknown field {extra}")));
    }
    Ok(obj)
}

fn str_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(ErrorCode::Validation, format!("{key} is required")))
}

fn check_revision(obj: &Map<String, Value>, current: &str, message: &str) -> Result<()> {
    match obj.get("expectedRevision").and_then(Value::as_str) {
        Some(given) if given == current => Ok(()),
        Some(_) => Err(err(ErrorCode::Conflict, message)),
        None => Err(err(ErrorCode::Validation, "expectedRevision is required")),
    }
}

fn applied(mut view: Value) -> Value {
    view["application"] = json!({ "status": "applied" });
    view
}

fn settings(store: &StateStore) -> Result<ServerSettings> {
    store
        .get_server_settings()?
        .map(|s| s.settings)
        .ok_or_else(|| {
            err(
                ErrorCode::PreconditionFailed,
                "server settings have not been set up",
            )
        })
}

fn save(store: &StateStore, next: &ServerSettings, opts: &MutationOptions) -> Result<()> {
    store.save_server_settings(next, None, opts).map(|_| ())
}

pub(crate) fn built_in_pool() -> FpmSettings {
    serde_json::from_value(json!(xpanel_os::FpmSettings::default()))
        .expect("the built-in FPM settings are valid")
}

pub(crate) fn default_version(settings: Option<&ServerSettings>) -> String {
    settings
        .and_then(|s| s.default_php_version.clone())
        .unwrap_or_else(|| RELEASE_DEFAULT_VERSION.to_owned())
}

/// The host has PHP-FPM for this version, as the agent observed it.
pub(crate) fn fpm_installed(observed: &Value, version: &str) -> bool {
    observed["state"] == json!("read")
        && observed["versions"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["version"] == json!(version) && r["fpmInstalled"] == json!(true))
        })
}

/// The versions this host runs PHP-FPM for, as the agent observed them.
fn fpm_versions(observed: &Value) -> impl Iterator<Item = &str> {
    let rows = observed["versions"].as_array().into_iter().flatten();
    rows.filter(move |r| observed["state"] == json!("read") && r["fpmInstalled"] == json!(true))
        .filter_map(|r| r["version"].as_str())
}

/// The default for settings that name none: the release default where this host runs it, else
/// the installed version nearest to it, as the installer's `--php` set up. `None` while the host
/// is unread.
pub(crate) fn host_default_version(installed: &[String]) -> Option<String> {
    xpanel_os::validate::nearest_php_version(
        RELEASE_DEFAULT_VERSION,
        installed.iter().map(String::as_str),
    )
    .map(str::to_owned)
}

/// The installed version a site that asks for `wanted` runs on here: `wanted` itself, else the
/// nearest one above it, else the highest one below it. `None` while the host is unread or has
/// no PHP-FPM at all.
pub(crate) fn runs_on<'a>(observed: &'a Value, wanted: &str) -> Option<&'a str> {
    xpanel_os::validate::nearest_php_version(wanted, fpm_versions(observed))
}

/// The version nearest to `wanted`, by the rule of [`runs_on`], of those this host runs or can install.
pub(crate) fn could_run_on<'a>(observed: &'a Value, wanted: &str) -> Option<&'a str> {
    let here = fpm_versions(observed);
    let built = observed["installable"].as_array().into_iter().flatten();
    let built = built.filter_map(Value::as_str);
    xpanel_os::validate::nearest_php_version(wanted, here.chain(built))
}

/// This system's package source builds the version and the host does not have it yet.
pub(crate) fn installable(observed: &Value, version: &str) -> bool {
    observed["state"] == json!("read")
        && observed["installable"]
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(version)))
}

/// The version to name beside the one without fixes that a site which ran `wanted` gets here.
pub(crate) fn other_choice<'a>(observed: &'a Value, wanted: &str) -> Option<&'a str> {
    let list = observed["installable"].as_array().into_iter().flatten();
    xpanel_os::validate::php_other_choice(
        wanted,
        list.filter_map(Value::as_str).chain(fpm_versions(observed)),
    )
}

/// The versions this host runs PHP-FPM for, read by the API itself: every account sees them
/// in its selector. `None` when the host could not be read.
pub(crate) async fn installed_versions(state: &crate::AppState) -> Option<Vec<String>> {
    let read = state
        .forward_agent_json(None, axum::http::Method::GET, "/host/php-installed", None)
        .await
        .ok()?;
    serde_json::from_value(read["versions"].clone()).ok()
}

/// The versions [`installed_versions`] reads, in the form of `/host/php/manage`, for a site that
/// takes its version now. That view follows the package manager, which does not call a version
/// installed while it works on one of its packages.
pub(crate) async fn versions_now(
    state: &crate::AppState,
) -> std::result::Result<Value, crate::routes::ApiError> {
    let read = state
        .forward_agent_json(None, axum::http::Method::GET, "/host/php-installed", None)
        .await?;
    let versions = read["versions"].as_array().into_iter().flatten();
    let rows = versions.map(|v| json!({ "version": v, "fpmInstalled": true }));
    Ok(json!({ "state": "read", "versions": rows.collect::<Vec<_>>() }))
}

/// Puts `phpVersions` on a domain workspace: the installed versions, each with its upstream
/// support state. Nothing is offered while the host is unread.
pub(crate) async fn offer_versions(state: &crate::AppState, workspace: &mut Value) {
    let installed = installed_versions(state).await.unwrap_or_default();
    let today = crate::session::now_iso_utc();
    let offered: Vec<Value> = xpanel_os::validate::php_versions_with_lifecycle(&today[..10])
        .into_iter()
        .filter(|row| installed.iter().any(|v| row["version"] == json!(v)))
        .collect();
    workspace["phpVersions"] = json!(offered);
}

/// A site is put only on a version in `installed`, the host's list as `installed_versions`
/// read it for this request.
pub(crate) fn assert_installed(installed: &Value, version: &str) -> Result<()> {
    let Some(list) = installed.as_array() else {
        return Err(err(
            ErrorCode::ServiceUnavailable,
            "the installed PHP versions could not be read",
        ));
    };
    if list.iter().any(|v| v.as_str() == Some(version)) {
        return Ok(());
    }
    Err(err(
        ErrorCode::Validation,
        "this PHP version has no PHP-FPM on the server",
    ))
}

/// The functions without a switch of their own that the old server kept from sites of the account:
/// the administrator frees them for it like the [`PHP_EXCEPTION_FUNCTIONS`].
fn own_disabled_functions<'a>(domains: impl IntoIterator<Item = &'a Domain>) -> BTreeSet<&'a str> {
    domains
        .into_iter()
        .flat_map(|d| &d.php.disabled_functions)
        .map(String::as_str)
        .filter(|f| php_function_switch(f).is_none())
        .collect()
}

/// A record that still names one of the two is read as PHP-FPM ([`PhpHandler`]); a request that asks
/// for one is told that it does not exist.
pub(crate) fn refuse_gone_handler(body: &Value) -> Result<()> {
    match body["php"]["handler"].as_str() {
        Some("cgi" | "suphp") => Err(err(
            ErrorCode::Validation,
            "CGI and suPHP are not PHP handlers here: a site runs PHP through PHP-FPM, or through LiteSpeed PHP when the web server is OpenLiteSpeed",
        )),
        _ => Ok(()),
    }
}

/// The PHP settings a create request names, its version checked against the host's list;
/// `None` when the request names none.
pub(crate) fn named_settings(
    store: &StateStore,
    body: &Value,
    installed: &Value,
) -> Result<Option<PhpSettings>> {
    let Some(php) = body
        .get("php")
        .and_then(|v| serde_json::from_value::<PhpSettings>(v.clone()).ok())
    else {
        return Ok(None);
    };
    assert_installed(installed, &php.version)?;
    check_upload_sizes(store, &php.ini)?;
    Ok(Some(php))
}

/// The settings a moved or imported site gets for the version its source ran: that version
/// when the host has it, else the nearest installed one, never silently the server default.
/// With the host unread the settings stay as given.
pub(crate) fn settle_version(mut php: PhpSettings, observed: &Value, wanted: &str) -> PhpSettings {
    if let Some(v) = runs_on(observed, wanted) {
        v.clone_into(&mut php.version);
    }
    php
}

fn bound_to_host(obj: &Map<String, Value>, observed: &Value) -> Result<()> {
    let current = observed["revision"].as_str().unwrap_or("");
    if current.is_empty() || obj.get("expectedRevision").and_then(Value::as_str) != Some(current) {
        return Err(err(
            ErrorCode::Conflict,
            "PHP on this host changed since it was reviewed; reload before saving",
        ));
    }
    Ok(())
}

// --- Pool defaults ------------------------------------------------------------------------------

fn pool_count(store: &StateStore) -> Result<usize> {
    let pools: BTreeSet<(String, String)> = store
        .live()
        .list_domains(None)?
        .into_iter()
        .filter(|d| d.site_type == SiteType::Php && d.php.handler == PhpHandler::Fpm)
        .map(|d| (d.account_id, d.php.version))
        .collect();
    Ok(pools.len())
}

fn pool_defaults_of(settings: Option<&ServerSettings>) -> FpmSettings {
    settings
        .and_then(|s| s.php_pool_defaults.clone())
        .unwrap_or_else(built_in_pool)
}

fn pool_defaults_view(store: &StateStore) -> Result<Value> {
    let stored = store.get_server_settings()?;
    let pool = pool_defaults_of(stored.as_ref().map(|s| &s.settings));
    Ok(json!({
        "pool": pool,
        "revision": panel_config_revision(POOL_DEFAULTS_NAMESPACE, &json!(pool)),
        "updatedAt": stored
            .filter(|s| s.settings.php_pool_defaults.is_some())
            .map(|s| s.updated_at),
        "poolCount": pool_count(store)?,
    }))
}

pub fn fpm_summary(store: &StateStore) -> Result<Value> {
    let view = pool_defaults_view(store)?;
    let srv = store.get_server_settings()?;
    Ok(json!({
        "defaultPhpVersion": default_version(srv.as_ref().map(|s| &s.settings)),
        "fpmPoolDefaults": view["pool"],
        "fpmPoolCount": view["poolCount"],
    }))
}

pub fn pool_defaults_get(store: &StateStore) -> Result<Value> {
    Ok(json!({ "poolDefaults": pool_defaults_view(store)? }))
}

pub fn pool_defaults_put(
    store: &StateStore,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(
        body,
        &[
            "mode",
            "maxChildren",
            "startServers",
            "minSpareServers",
            "maxSpareServers",
            "maxRequests",
            "processIdleTimeoutSec",
            "expectedRevision",
        ],
    )?;
    let mut next = settings(store)?;
    let current = pool_defaults_of(Some(&next));
    check_revision(
        obj,
        &panel_config_revision(POOL_DEFAULTS_NAMESPACE, &json!(current)),
        "the pool defaults changed since they were read; reload before saving",
    )?;
    let mut raw = obj.clone();
    raw.remove("expectedRevision");
    let pool: FpmSettings = serde_json::from_value(Value::Object(raw))
        .map_err(|e| err(ErrorCode::Validation, format!("invalid pool defaults: {e}")))?;
    next.php_pool_defaults = Some(pool);
    save(store, &next, opts)?;
    Ok(applied(pool_defaults_get(store)?))
}

// --- Function exceptions ------------------------------------------------------------------------

fn exceptions_of(settings: &ServerSettings) -> Vec<PhpFunctionException> {
    settings.php_function_exceptions.clone().unwrap_or_default()
}

fn exceptions_revision(list: &[PhpFunctionException]) -> String {
    panel_config_revision(EXCEPTIONS_NAMESPACE, &json!(list))
}

fn exceptions_reply(account: &str, list: &[PhpFunctionException]) -> Value {
    let allowed = list
        .iter()
        .find(|e| e.account == account)
        .map(|e| e.functions.clone())
        .unwrap_or_default();
    applied(json!({
        "account": account,
        "allowed": allowed,
        "exceptions": list,
        "exceptionsRevision": exceptions_revision(list),
    }))
}

pub fn exception_grant(
    store: &StateStore,
    granted_by: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(
        body,
        &["account", "functions", "reason", "expectedRevision"],
    )?;
    let mut next = settings(store)?;
    let current = exceptions_of(&next);
    check_revision(
        obj,
        &exceptions_revision(&current),
        "the function exceptions changed since they were read; reload before saving",
    )?;
    let account = str_field(obj, "account")?;
    let Some(record) = store.get_account(account)? else {
        return Err(err(ErrorCode::NotFound, "account not found"));
    };
    let sites = store.list_domains(Some(&record.id))?;
    let can_be_allowed: Vec<&str> = PHP_EXCEPTION_FUNCTIONS
        .iter()
        .copied()
        .chain(own_disabled_functions(&sites))
        .collect();
    let reason = match obj.get("reason") {
        None | Some(Value::Null) => "",
        Some(value) => value
            .as_str()
            .ok_or_else(|| err(ErrorCode::Validation, "reason must be text"))?
            .trim(),
    };
    if reason.chars().count() > 500 || reason.chars().any(char::is_control) {
        return Err(err(
            ErrorCode::Validation,
            "reason must be one line of at most 500 characters",
        ));
    }
    let mut functions = BTreeSet::new();
    for f in obj
        .get("functions")
        .and_then(Value::as_array)
        .ok_or_else(|| err(ErrorCode::Validation, "functions must be a list"))?
    {
        let name = f.as_str().unwrap_or("");
        if !can_be_allowed.contains(&name) {
            return Err(err(
                ErrorCode::Validation,
                format!("only {} can be allowed", can_be_allowed.join(", ")),
            ));
        }
        functions.insert(name.to_owned());
    }
    if functions.is_empty() {
        return Err(err(ErrorCode::Validation, "choose at least one function"));
    }
    let mut list: Vec<PhpFunctionException> = current
        .into_iter()
        .filter(|e| e.account != account)
        .collect();
    list.push(PhpFunctionException {
        account: account.to_owned(),
        functions: functions.into_iter().collect(),
        reason: reason.to_owned(),
        granted_at: now_iso_utc(),
        granted_by: granted_by.to_owned(),
    });
    list.sort_by(|a, b| a.account.cmp(&b.account));
    next.php_function_exceptions = Some(list.clone());
    save(store, &next, opts)?;
    Ok(exceptions_reply(account, &list))
}

pub fn exception_revoke(
    store: &StateStore,
    account: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(body, &["expectedRevision"])?;
    let mut next = settings(store)?;
    let current = exceptions_of(&next);
    check_revision(
        obj,
        &exceptions_revision(&current),
        "the function exceptions changed since they were read; reload before saving",
    )?;
    let list: Vec<PhpFunctionException> = current
        .iter()
        .filter(|e| e.account != account)
        .cloned()
        .collect();
    if list.len() == current.len() {
        return Err(err(
            ErrorCode::NotFound,
            "this account has no function exception",
        ));
    }
    next.php_function_exceptions = Some(list.clone());
    save(store, &next, opts)?;
    Ok(exceptions_reply(account, &list))
}

// --- Server php.ini ----------------------------------------------------------------------------

/// What a pool gets: the values, and both upload sizes within the server's largest upload.
fn render_ini(version: &str, ini: &BTreeMap<String, String>, upload_mb: u64) -> String {
    let mut lines = vec![format!(
        "; Managed by xPanel: server php.ini values for PHP {version}, inherited by every pool"
    )];
    let mut ini = ini.clone();
    limit_upload_sizes(&mut ini, upload_mb);
    lines.extend(ini.iter().map(|(k, v)| format!("{k} = {v}")));
    lines.join("\n") + "\n"
}

fn ini_of(settings: Option<&ServerSettings>, version: &str) -> BTreeMap<String, String> {
    settings
        .and_then(|s| s.php_ini.as_ref())
        .and_then(|m| m.get(version))
        .cloned()
        .unwrap_or_default()
}

fn ini_revision(version: &str, ini: &BTreeMap<String, String>) -> String {
    panel_config_revision(INI_NAMESPACE, &json!({ "version": version, "ini": ini }))
}

fn ini_version(raw: Option<&str>, fallback: &str) -> Result<String> {
    let version = raw
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(fallback);
    Ok(assert_php_version(version)?.to_owned())
}

pub fn ini_get(store: &StateStore, version: Option<&str>) -> Result<Value> {
    let stored = store.get_server_settings()?;
    let srv = stored.as_ref().map(|s| &s.settings);
    let version = ini_version(version, &default_version(srv))?;
    let ini = ini_of(srv, &version);
    let upload_mb = largest_upload_mb(store)?;
    Ok(json!({
        "version": version,
        "ini": ini,
        "clientMaxBodyMb": upload_mb,
        "previewText": render_ini(&version, &ini, upload_mb),
        "revision": ini_revision(&version, &ini),
        "updatedAt": stored.filter(|_| !ini.is_empty()).map(|s| s.updated_at),
    }))
}

/// The submitted values with blanks dropped, checked by the same rules as the pools use.
fn requested_ini(obj: &Map<String, Value>) -> Result<BTreeMap<String, String>> {
    let raw = obj
        .get("ini")
        .and_then(Value::as_object)
        .ok_or_else(|| err(ErrorCode::Validation, "ini must be an object"))?;
    let mut ini = BTreeMap::new();
    for (k, v) in raw {
        let value = v
            .as_str()
            .ok_or_else(|| err(ErrorCode::Validation, format!("{k} needs a text value")))?;
        if !value.trim().is_empty() {
            ini.insert(k.clone(), value.trim().to_owned());
        }
    }
    sanitize_php_ini(&ini, None)
}

pub fn ini_preview(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = only(body, &["version", "ini"])?;
    let srv = store.get_server_settings()?.map(|s| s.settings);
    let version = ini_version(
        obj.get("version").and_then(Value::as_str),
        &default_version(srv.as_ref()),
    )?;
    let ini = requested_ini(obj)?;
    refuse_server_upload_sizes(&ini)?;
    let upload_mb = largest_upload_mb(store)?;
    Ok(json!({
        "version": version,
        "ini": ini,
        "clientMaxBodyMb": upload_mb,
        "previewText": render_ini(&version, &ini, upload_mb),
        "revision": ini_revision(&version, &ini_of(srv.as_ref(), &version)),
        "updatedAt": Value::Null,
    }))
}

pub fn ini_apply(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let obj = only(body, &["version", "ini", "expectedRevision"])?;
    let mut next = settings(store)?;
    let version = ini_version(
        obj.get("version").and_then(Value::as_str),
        &default_version(Some(&next)),
    )?;
    check_revision(
        obj,
        &ini_revision(&version, &ini_of(Some(&next), &version)),
        "the php.ini values changed since they were read; reload before saving",
    )?;
    let ini = requested_ini(obj)?;
    let mut by_version = next.php_ini.take().unwrap_or_default();
    if ini.is_empty() {
        by_version.remove(&version);
    } else {
        by_version.insert(version.clone(), ini);
    }
    next.php_ini = Some(by_version);
    save(store, &next, opts)?;
    Ok(applied(ini_get(store, Some(&version))?))
}

// --- Versions -----------------------------------------------------------------------------------

/// The agent's host observation, merged with the saved default, assignments, php.ini values,
/// exceptions and pool defaults.
pub fn manage_view(store: &StateStore, observed: &Value) -> Result<Value> {
    let srv = store.get_server_settings()?.map(|s| s.settings);
    let domains = store.list_domains(None)?;
    let owners: BTreeMap<String, String> = store
        .list_stored_accounts(None)?
        .into_iter()
        .map(|a| (a.id, a.username))
        .collect();
    let built_in = built_in_pool();
    let php_domains: Vec<_> = domains
        .iter()
        .filter(|d| d.site_type == SiteType::Php)
        .collect();
    let mut view = observed.clone();
    if let Some(rows) = view["versions"].as_array_mut() {
        for row in rows {
            let version = row["version"].as_str().unwrap_or("").to_owned();
            let users: Vec<_> = php_domains
                .iter()
                .filter(|d| d.php.version == version)
                .collect();
            let accounts: BTreeSet<&str> = users.iter().map(|d| d.account_id.as_str()).collect();
            let ini = ini_of(srv.as_ref(), &version);
            row["domainCount"] = json!(users.len());
            row["accountCount"] = json!(accounts.len());
            row["ini"] = if ini.is_empty() {
                Value::Null
            } else {
                json!(ini)
            };
        }
    }
    let mut domain_rows: Vec<Value> = php_domains
        .iter()
        .map(|d| {
            json!({
                "name": d.name,
                "account": owners.get(&d.account_id),
                "version": d.php.version,
                "handler": d.php.handler,
                "inherited": d.php.fpm == built_in,
                "fpm": d.php.fpm,
                "disabledFunctions": own_disabled_functions([*d]),
            })
        })
        .collect();
    domain_rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let exceptions = srv.as_ref().map(exceptions_of).unwrap_or_default();
    view["defaultVersion"] = json!(default_version(srv.as_ref()));
    view["domains"] = json!(domain_rows);
    view["exceptionsRevision"] = json!(exceptions_revision(&exceptions));
    view["exceptions"] = json!(exceptions);
    view["poolDefaults"] = pool_defaults_view(store)?;
    Ok(view)
}

pub fn default_version_put(
    store: &StateStore,
    body: &Value,
    observed: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(body, &["defaultPhpVersion", "expectedRevision"])?;
    let version = assert_php_version(str_field(obj, "defaultPhpVersion")?)?;
    if !fpm_installed(observed, version) {
        return Err(err(
            ErrorCode::PreconditionFailed,
            "install PHP-FPM for this version before making it the default",
        ));
    }
    let mut next = settings(store)?;
    next.default_php_version = Some(version.to_owned());
    save(store, &next, opts)?;
    Ok(applied(json!({
        "defaultVersion": version,
        "scope": "new-domains-only",
    })))
}

/// The PHP domains an assignment names: `domains` (names) or every PHP domain of `account`,
/// exactly one of the two.
fn assignment_targets(store: &StateStore, obj: &Map<String, Value>) -> Result<Vec<Domain>> {
    match (obj.get("domains"), obj.get("account")) {
        (Some(names), None) => {
            let names = names
                .as_array()
                .filter(|list| !list.is_empty())
                .ok_or_else(|| {
                    err(
                        ErrorCode::Validation,
                        "domains must list at least one domain",
                    )
                })?;
            let wanted = names
                .iter()
                .map(|n| {
                    n.as_str()
                        .map(|n| n.trim().to_ascii_lowercase())
                        .filter(|n| !n.is_empty())
                        .ok_or_else(|| err(ErrorCode::Validation, "domains must be domain names"))
                })
                .collect::<Result<BTreeSet<String>>>()?;
            let mut by_name: BTreeMap<String, Domain> = store
                .list_domains(None)?
                .into_iter()
                .map(|d| (d.name.clone(), d))
                .collect();
            wanted
                .into_iter()
                .map(|name| {
                    let domain = by_name.remove(&name).ok_or_else(|| {
                        err(ErrorCode::NotFound, format!("domain {name} not found"))
                    })?;
                    if domain.site_type != SiteType::Php {
                        return Err(err(
                            ErrorCode::Validation,
                            format!("domain {name} does not run PHP"),
                        ));
                    }
                    Ok(domain)
                })
                .collect()
        }
        (None, Some(_)) => {
            let account = store
                .get_account(str_field(obj, "account")?)?
                .ok_or_else(|| err(ErrorCode::NotFound, "account not found"))?;
            Ok(store
                .list_domains(Some(&account.id))?
                .into_iter()
                .filter(|d| d.site_type == SiteType::Php)
                .collect())
        }
        _ => Err(err(
            ErrorCode::Validation,
            "send either domains or account, exactly one",
        )),
    }
}

/// Moves the named PHP domains, or every PHP domain of one account, to a version the host has
/// PHP-FPM for. Domains already on that version are left as they are.
pub fn assign(
    store: &StateStore,
    body: &Value,
    observed: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(body, &["domains", "account", "version", "expectedRevision"])?;
    bound_to_host(obj, observed)?;
    let version = assert_php_version(str_field(obj, "version")?)?;
    if !fpm_installed(observed, version) {
        return Err(err(
            ErrorCode::PreconditionFailed,
            "install PHP-FPM for this version before assigning it",
        ));
    }
    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    for domain in assignment_targets(store, obj)? {
        if domain.php.version == version {
            unchanged.push(domain.name);
            continue;
        }
        let mut php = domain.php.clone();
        php.version = version.to_owned();
        store.update_domain(
            &domain.id,
            &DomainPatch {
                php: Some(php),
                ..Default::default()
            },
            opts,
        )?;
        changed.push(domain.name);
    }
    Ok(applied(json!({
        "version": version,
        "changed": changed,
        "unchanged": unchanged,
    })))
}

/// The sites a request gives another PHP version, as they were, so a version that does not start
/// on the host leaves them saved with the one they run on.
pub struct VersionUndo(Vec<(Domain, PhpSettings)>);

impl VersionUndo {
    /// The sites `op` names, before it runs; what is wrong with the request is for `op` to say.
    pub fn before(store: &StateStore, op: &str, params: &Value) -> Result<Option<Self>> {
        let sites: Vec<Domain> = match (op, params["path"].as_str()) {
            ("domains.update", _) => match params["domainId"].as_str() {
                Some(id) => store.get_domain_by_id(id)?.into_iter().collect(),
                None => return Ok(None),
            },
            ("server.php.dispatch", Some("assign")) => params["body"]
                .as_object()
                .and_then(|body| assignment_targets(store, body).ok())
                .unwrap_or_default(),
            _ => return Ok(None),
        };
        Ok(Some(Self(
            sites
                .into_iter()
                .map(|site| (site.clone(), site.php))
                .collect(),
        )))
    }

    /// Keeps the sites whose version changed; none when the request changed more of a site.
    pub fn saved(self, store: &StateStore) -> Result<Self> {
        let mut changed = Vec::new();
        for (before, _) in self.0 {
            let Some(after) = store.get_domain_by_id(&before.id)? else {
                continue;
            };
            if after.php.version == before.php.version {
                continue;
            }
            let php = after.php.clone();
            let back = Domain {
                php: before.php.clone(),
                ..after
            };
            if back != before {
                return Ok(Self(Vec::new()));
            }
            changed.push((before, php));
        }
        Ok(Self(changed))
    }

    /// Gives the sites their version back unless another change saved over this one since; true
    /// when they have it again.
    pub fn restore(&self, store: &StateStore) -> Result<bool> {
        for (before, saved) in &self.0 {
            let now = store.get_domain_by_id(&before.id)?;
            if now.is_none_or(|site| site.php != *saved) {
                return Ok(false);
            }
        }
        for (before, _) in &self.0 {
            let patch = DomainPatch {
                php: Some(before.php.clone()),
                ..Default::default()
            };
            store.update_domain(&before.id, &patch, &MutationOptions::default())?;
        }
        Ok(!self.0.is_empty())
    }
}

// --- Account php.ini ----------------------------------------------------------------------------

/// The account's PHP domain the editor works on: `domainId`, or its first PHP domain.
fn account_php_domain(
    store: &StateStore,
    account_id: &str,
    domain_id: Option<&str>,
) -> Result<Domain> {
    store
        .list_domains(Some(account_id))?
        .into_iter()
        .filter(|d| d.site_type == SiteType::Php)
        .find(|d| domain_id.is_none_or(|id| d.id == id))
        .ok_or_else(|| err(ErrorCode::NotFound, "PHP domain not found for this account"))
}

fn account_ini_view(store: &StateStore, domain: &Domain, shared: &[String]) -> Result<Value> {
    let upload_mb = largest_upload_mb(store)?;
    Ok(json!({
        "domainId": domain.id,
        "domainName": domain.name,
        "version": domain.php.version,
        "ini": domain.php.ini,
        "clientMaxBodyMb": upload_mb,
        "previewText": render_ini(&domain.php.version, &domain.php.ini, upload_mb),
        "sharedWith": shared,
    }))
}

/// What the site runs with where its own values say nothing: the server's values for the version
/// and its largest upload. PHP's own come from the host, by [`with_php_settings`].
fn account_defaults(store: &StateStore, version: &str) -> Result<BTreeMap<String, String>> {
    let stored = store.get_server_settings()?;
    let mut defaults = ini_of(stored.as_ref().map(|s| &s.settings), version);
    let most = format!("{}M", largest_upload_mb(store)?);
    for size in ["upload_max_filesize", "post_max_size"] {
        defaults.insert(size.to_owned(), most.clone());
    }
    Ok(defaults)
}

/// Completes `defaults` of a view of php.ini values with what the installed PHP itself runs with.
/// A host that does not answer leaves those out.
pub(crate) async fn with_php_settings(state: &crate::AppState, mut view: Value) -> Value {
    let version = view["version"].as_str().unwrap_or_default();
    let path = format!("/host/php-settings?version={version}");
    let read = state
        .forward_agent_json(None, axum::http::Method::GET, &path, None)
        .await;
    let mut defaults = match read.ok().map(|mut read| read["settings"].take()) {
        Some(Value::Object(settings)) => settings,
        _ => Map::new(),
    };
    if let Value::Object(above) = view["defaults"].take() {
        defaults.extend(above);
    }
    view["defaults"] = Value::Object(defaults);
    view
}

/// Refuses a site's own upload size above the server's largest upload.
pub(crate) fn check_upload_sizes(store: &StateStore, ini: &BTreeMap<String, String>) -> Result<()> {
    assert_upload_sizes(ini, largest_upload_mb(store)?)
}

/// Domains of the account on the same PHP version share one pool, so they share its values.
fn pool_siblings(store: &StateStore, domain: &Domain) -> Result<Vec<Domain>> {
    Ok(store
        .list_domains(Some(&domain.account_id))?
        .into_iter()
        .filter(|d| d.site_type == SiteType::Php && d.php.version == domain.php.version)
        .collect())
}

pub fn account_ini_get(
    store: &StateStore,
    account_id: &str,
    domain_id: Option<&str>,
) -> Result<Value> {
    let domain = account_php_domain(store, account_id, domain_id)?;
    let shared: Vec<String> = pool_siblings(store, &domain)?
        .into_iter()
        .filter(|d| d.id != domain.id)
        .map(|d| d.name)
        .collect();
    let mut view = account_ini_view(store, &domain, &shared)?;
    view["defaults"] = json!(account_defaults(store, &domain.php.version)?);
    Ok(view)
}

/// The values checked against the directive rules and the account's memory limit.
fn account_requested_ini(
    store: &StateStore,
    account_id: &str,
    obj: &Map<String, Value>,
) -> Result<BTreeMap<String, String>> {
    let account = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| err(ErrorCode::NotFound, "account not found"))?;
    let plan = store
        .get_plan(&account.plan_id)?
        .ok_or_else(|| err(ErrorCode::NotFound, "plan not found"))?;
    let memory = xpanel_state::validate::effective_plan(&plan, &account)
        .resources
        .memory_mb;
    let ini = sanitize_php_ini(&requested_ini(obj)?, Some(memory))?;
    check_upload_sizes(store, &ini)?;
    Ok(ini)
}

pub fn account_ini_preview(store: &StateStore, account_id: &str, body: &Value) -> Result<Value> {
    let obj = only(body, &["domainId", "ini"])?;
    let mut domain = account_php_domain(
        store,
        account_id,
        obj.get("domainId").and_then(Value::as_str),
    )?;
    domain.php.ini = account_requested_ini(store, account_id, obj)?;
    account_ini_view(store, &domain, &[])
}

pub fn account_ini_apply(
    store: &StateStore,
    account_id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(body, &["domainId", "ini"])?;
    let domain = account_php_domain(
        store,
        account_id,
        obj.get("domainId").and_then(Value::as_str),
    )?;
    let ini = account_requested_ini(store, account_id, obj)?;
    let mut shared = Vec::new();
    for sibling in pool_siblings(store, &domain)? {
        let mut php = sibling.php.clone();
        php.ini = ini.clone();
        store.update_domain(
            &sibling.id,
            &DomainPatch {
                php: Some(php),
                ..Default::default()
            },
            opts,
        )?;
        if sibling.id != domain.id {
            shared.push(sibling.name);
        }
    }
    let saved = account_php_domain(store, account_id, Some(&domain.id))?;
    Ok(applied(account_ini_view(store, &saved, &shared)?))
}

/// The limit after which a page of the site is named in its slow log; no `seconds` is off. The
/// sites that share its PHP-FPM pool take it too.
pub fn account_slow_log_set(
    store: &StateStore,
    account_id: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = only(body, &["domainId", "seconds"])?;
    let seconds: Option<u32> = serde_json::from_value(body["seconds"].clone()).map_err(|_| {
        err(
            ErrorCode::Validation,
            "the slow log limit is a number of seconds, or empty for off",
        )
    })?;
    let id = obj
        .get("domainId")
        .and_then(Value::as_str)
        .ok_or_else(|| err(ErrorCode::Validation, "domainId is required"))?;
    let domain = account_php_domain(store, account_id, Some(id))?;
    let siblings = pool_siblings(store, &domain)?;
    for sibling in &siblings {
        let mut php = sibling.php.clone();
        php.slow_log_seconds = seconds;
        let patch = DomainPatch {
            php: Some(php),
            ..Default::default()
        };
        store.update_domain(&sibling.id, &patch, opts)?;
    }
    Ok(applied(json!({
        "domainId": domain.id, "seconds": seconds,
        "sharedWith": siblings.iter().filter(|d| d.id != domain.id).map(|d| &d.name).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Value {
        json!({ "state": "read", "installable": ["7.2", "8.4"], "versions": [
            { "version": "7.4", "fpmInstalled": true },
            { "version": "8.1", "fpmInstalled": false },
            { "version": "8.3", "fpmInstalled": true } ] })
    }

    #[test]
    fn a_site_runs_on_its_version_or_the_nearest_installed_one() {
        let h = host();
        assert_eq!(runs_on(&h, "8.3"), Some("8.3"));
        // packages without PHP-FPM do not run a site
        assert_eq!(runs_on(&h, "8.1"), Some("8.3"));
        assert_eq!(runs_on(&h, "5.6"), Some("7.4"));
        assert_eq!(runs_on(&h, "8.6"), Some("8.3"));
        assert_eq!(runs_on(&json!(null), "8.3"), None);
        assert_eq!(
            runs_on(&json!({ "state": "unavailable", "versions": [] }), "8.3"),
            None
        );
        assert!(installable(&h, "7.2") && !installable(&h, "5.6") && !installable(&h, "8.3"));
        assert!(!installable(&json!(null), "7.2"));
        let old = json!({ "state": "read", "installable": ["8.4", "5.4"] });
        assert_eq!(could_run_on(&old, "5.3"), Some("5.4"));
        assert_eq!(could_run_on(&old, "5.5"), Some("8.4"));
        assert!(assert_installed(&json!(["7.4", "8.3"]), "8.3").is_ok());
        let missing = assert_installed(&json!(["7.4", "8.3"]), "5.6").unwrap_err();
        assert_eq!(missing.code, ErrorCode::Validation);
        let unread = assert_installed(&json!(null), "8.3").unwrap_err();
        assert_eq!(unread.code, ErrorCode::ServiceUnavailable);
    }

    #[test]
    fn settled_settings_keep_everything_but_the_version() {
        let given = PhpSettings {
            version: "8.3".to_owned(),
            handler: PhpHandler::Fpm,
            fpm: built_in_pool(),
            ini: BTreeMap::from([("memory_limit".to_owned(), "256M".to_owned())]),
            disabled_functions: Vec::new(),
            slow_log_seconds: None,
        };
        let settled = settle_version(given.clone(), &host(), "5.6");
        assert_eq!(settled.version, "7.4");
        assert_eq!(settled.ini, given.ini);
        // an unread host changes nothing
        assert_eq!(settle_version(given.clone(), &json!(null), "5.6"), given);
    }
}
