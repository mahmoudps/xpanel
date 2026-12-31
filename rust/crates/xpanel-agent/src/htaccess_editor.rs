//! The domain `.htaccess` editor and the Web Directives pages built on it. The file lives in the
//! account's document root and is read and written only through the confined account file helper.
//! A candidate passes the account policy, then Apache's own parser (`-t` on a protected
//! copy), and a save keeps the site answering: a 5xx or unreachable site after the write puts the
//! previous file back. Each domain keeps its last 30 versions in a root-only history file.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, DomainKind, Engine, ErrorCode, Result, SiteType, XpanelError};

use crate::directory_privacy::{PrivacyFiles, Text};
use crate::htaccess_blocks::Htaccess;
use crate::htaccess_policy::{MAX_BYTES, inspect, plan_php_migration};
use crate::ports::DomainRecord as Domain;
use crate::web_directives;

pub const HISTORY_ROOT: &str = "/var/lib/xpanel/htaccess-history";
pub const CHECK_ROOT: &str = "/run/xpanel/htaccess-check";
const MAX_VERSIONS: usize = 30;

/// One save at a time; the account file helper re-checks each write against what was read.
static SAVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Apache's parser loads the whole server configuration; one check runs at a time.
static CHECK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub account_id: String,
    pub domain_id: String,
    pub domain_name: String,
    /// Absolute served document root.
    pub doc_root: String,
    /// Home-relative path of the `.htaccess`.
    pub path: String,
    pub engine: Option<Engine>,
    pub backend_port: u16,
    pub php_handler: Option<String>,
    pub active: bool,
    pub itk: bool,
}

fn fail(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn uncertain(message: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::ServiceUnavailable, message);
    for k in ["stateChanged", "verificationRequired", "unknownOutcome"] {
        e.detail.insert(k.to_owned(), json!(true));
    }
    e
}

/// The only target a request may reach: the served document root of an owned domain, from
/// current state and never from request paths. An alias edits its parent's file.
pub fn derive(
    account: &xpanel_core::Account,
    domains: &[Domain],
    domain_id: &str,
    engine: Option<Engine>,
    backend_port: u16,
    itk: bool,
) -> Result<Target> {
    let domain = domains
        .iter()
        .find(|d| d.id == domain_id && d.account_id == account.id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "domain not found"))?;
    let serving = match domain.kind {
        DomainKind::Alias => domain.parent_id.as_deref().and_then(|p| {
            domains
                .iter()
                .find(|d| d.id == p && d.account_id == account.id && d.kind != DomainKind::Alias)
        }),
        _ => Some(domain),
    }
    .ok_or_else(|| {
        fail(
            ErrorCode::PreconditionFailed,
            "the current serving domain could not be resolved",
        )
    })?;
    let served = serving.served_folder().trim_end_matches('/').to_owned();
    let rel = served
        .strip_prefix(&format!("{}/", account.home))
        .filter(|r| {
            !r.split('/').any(|s| s.is_empty() || s == "." || s == "..")
                && *r != ".trash"
                && !r.starts_with(".trash/")
        })
        .ok_or_else(|| {
            fail(
                ErrorCode::Forbidden,
                "domain document root is outside the account file workspace",
            )
        })?;
    if served
        .chars()
        .any(|c| c == '"' || c == '\\' || c == '\'' || c.is_control())
        || served.contains("${")
    {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "domain file target is not canonical",
        ));
    }
    Ok(Target {
        account_id: account.id.clone(),
        domain_id: domain.id.clone(),
        domain_name: domain.name.clone(),
        path: format!("{rel}/.htaccess"),
        doc_root: served,
        engine,
        backend_port,
        php_handler: (serving.site_type == SiteType::Php)
            .then(|| {
                serving
                    .php
                    .as_ref()
                    .and_then(|p| serde_json::to_value(p.handler).ok())
            })
            .flatten()
            .and_then(|v| v.as_str().map(str::to_owned)),
        active: account.status == AccountStatus::Active
            && !domain.suspended
            && !serving.suspended
            && matches!(serving.site_type, SiteType::Php | SiteType::Static),
        itk,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub id: String,
    pub at: String,
    pub actor: String,
    pub content: Option<String>,
    pub revision: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub id: String,
    pub at: String,
    pub actor: String,
    pub before: Option<String>,
    pub content: Option<String>,
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub versions: Vec<Version>,
    pub pending: Option<Pending>,
}

pub fn revision(t: &Target, content: Option<&str>) -> String {
    let v = json!({ "accountId": t.account_id, "domainId": t.domain_id, "path": t.path, "content": content });
    crate::crypto_util::sha256_hex(v.to_string().as_bytes())
}

/// What the editor needs from the host; tests supply an in-memory one.
pub(crate) trait EditorHost {
    async fn read(&self, path: &str) -> Result<Option<Text>>;
    async fn write(&self, path: &str, content: Option<&str>, before: Option<&Text>) -> Result<()>;
    fn validator_available(&self) -> bool;
    /// Apache's verdict on the candidate inside the domain's `<Directory>`.
    async fn check(&self, t: &Target, content: &str) -> Result<Value>;
    /// The status the site answers on the Apache backend.
    async fn probe(&self, t: &Target) -> Result<u16>;
    fn history(&self, t: &Target) -> Result<Option<History>>;
    fn persist(&self, t: &Target, h: &History) -> Result<()>;
    fn now(&self) -> String;
}

async fn file<H: EditorHost>(host: &H, t: &Target) -> Result<Option<Text>> {
    let f = host.read(&t.path).await?;
    if f.as_ref().is_some_and(|f| f.content.len() > MAX_BYTES) {
        return Err(fail(
            ErrorCode::LimitExceeded,
            ".htaccess file cannot be edited within the 64 KiB limit",
        ));
    }
    Ok(f)
}

fn history<H: EditorHost>(host: &H, t: &Target) -> Result<History> {
    let h = host.history(t)?.unwrap_or_default();
    let valid = h.versions.len() <= MAX_VERSIONS
        && h.versions.iter().all(|v| {
            revision(t, v.content.as_deref()) == v.revision
                && matches!(
                    v.state.as_str(),
                    "kept" | "saved" | "restored" | "rolled_back" | "failed"
                )
        });
    if !valid {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            ".htaccess history requires inspection",
        ));
    }
    Ok(h)
}

fn reason<H: EditorHost>(host: &H, t: &Target, h: &History) -> Option<&'static str> {
    if h.pending.is_some() {
        Some("review_required")
    } else if t.engine != Some(Engine::Apache) {
        Some("engine")
    } else if !t.active {
        Some("inactive")
    } else if !host.validator_available() {
        Some("validator")
    } else {
        None
    }
}

fn reason_message(code: &str) -> &'static str {
    match code {
        "review_required" => "A previous file operation requires inspection.",
        "engine" => ".htaccess requires the Apache engine.",
        "inactive" => "The domain is not an active file-backed site.",
        _ => "The protected Apache validation service is unavailable.",
    }
}

fn view<H: EditorHost>(
    host: &H,
    t: &Target,
    f: Option<&Text>,
    h: &History,
    status: &str,
    validation: Option<Value>,
    http: Option<u16>,
) -> Result<Value> {
    let content = f.map(|f| f.content.as_str());
    let rev = revision(t, content);
    let why = reason(host, t, h);
    let versions: Vec<Value> = h
        .versions
        .iter()
        .map(|v| {
            let can = why.is_none()
                && v.state != "failed"
                && v.content.as_deref() != content
                && inspect(v.content.as_deref().unwrap_or("")).is_ok_and(|p| p.valid);
            json!({ "id": v.id, "at": v.at, "actor": v.actor, "sizeBytes": v.content.as_ref().map_or(0, String::len),
                "revision": v.revision, "state": v.state, "current": v.revision == rev, "canRestore": can })
        })
        .collect();
    let mut out = json!({
        "context": { "accountId": t.account_id, "domainId": t.domain_id, "domainName": t.domain_name, "path": t.path,
            "engine": t.engine.map_or(json!("unavailable"), |e| json!(e)), "phpHandler": t.php_handler },
        "document": { "exists": f.is_some(), "content": content.unwrap_or(""), "sizeBytes": content.map_or(0, str::len),
            "mtime": f.map(|f| f.mtime.clone()), "revision": rev },
        "versions": versions,
        "policy": inspect(content.unwrap_or(""))?,
        "capabilities": { "canValidate": why.is_none(), "canSave": why.is_none(), "canRestore": why.is_none(), "canMigrate": false,
            "reason": why.map(reason_message), "reasonCode": why },
        "application": { "status": status, "nativeQualified": false,
            "syntaxChecked": validation.as_ref().is_some_and(|v| v["nativeChecked"] == true), "httpStatus": http },
        "reviewRequired": h.pending.is_some(),
    });
    if let Some(v) = validation {
        out["validation"] = v;
    }
    Ok(out)
}

fn expected_revision(body: &Value) -> Result<&str> {
    body["expectedRevision"]
        .as_str()
        .filter(|r| r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| {
            fail(
                ErrorCode::Validation,
                "a saved .htaccess revision is required",
            )
        })
}

fn assert_expected(t: &Target, f: Option<&Text>, expected: &str) -> Result<()> {
    if revision(t, f.map(|f| f.content.as_str())) != expected {
        return Err(fail(
            ErrorCode::Conflict,
            ".htaccess changed; read and review it before retrying",
        ));
    }
    Ok(())
}

fn content_param(body: &Value) -> Result<&str> {
    body["content"]
        .as_str()
        .filter(|c| c.len() <= MAX_BYTES)
        .ok_or_else(|| {
            fail(
                ErrorCode::Validation,
                ".htaccess content must be bounded Unicode text",
            )
        })
}

async fn validate_candidate<H: EditorHost>(host: &H, t: &Target, content: &str) -> Result<Value> {
    let policy = inspect(content)?;
    if !policy.valid {
        return Ok(
            json!({ "valid": false, "nativeChecked": false, "issues": policy.issues, "checkedAt": host.now() }),
        );
    }
    if !host.validator_available() {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "protected Apache candidate validation is unavailable",
        ));
    }
    host.check(t, content).await.map_err(|_| {
        fail(
            ErrorCode::ConfigTestFailed,
            "protected Apache candidate validation could not complete",
        )
    })
}

fn push(
    h: &mut History,
    at: String,
    actor: &str,
    t: &Target,
    content: Option<String>,
    state: &str,
) {
    h.versions.push(Version {
        id: uuid::Uuid::new_v4().to_string(),
        at,
        actor: actor.to_owned(),
        revision: revision(t, content.as_deref()),
        content,
        state: state.to_owned(),
    });
    let excess = h.versions.len().saturating_sub(MAX_VERSIONS);
    h.versions.drain(..excess);
}

/// Writes `replacement` (None removes the file) after both checks of `checked`, its new part, then
/// proves the site still answers.
async fn apply<H: EditorHost>(
    host: &H,
    t: &Target,
    actor: &str,
    expected: &str,
    replacement: Option<String>,
    checked: &str,
    op: &str,
) -> Result<Value> {
    let _guard = SAVE_LOCK.lock().await;
    if !t.active || t.engine != Some(Engine::Apache) {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            ".htaccess target is unavailable",
        ));
    }
    let current = file(host, t).await?;
    let mut h = history(host, t)?;
    assert_expected(t, current.as_ref(), expected)?;
    if h.pending.is_some() {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "a previous .htaccess operation requires inspection",
        ));
    }
    let validation = validate_candidate(host, t, checked).await?;
    if validation["valid"] != true {
        return view(
            host,
            t,
            current.as_ref(),
            &h,
            "validated",
            Some(validation),
            None,
        );
    }
    let done = if op == "save" { "saved" } else { "restored" };
    let before = current.as_ref().map(|f| f.content.clone());
    if before == replacement {
        return view(host, t, current.as_ref(), &h, done, Some(validation), None);
    }
    match host.probe(t).await {
        Ok(s) if (100..=599).contains(&s) => {}
        _ => {
            return Err(fail(
                ErrorCode::PreconditionFailed,
                "the existing site check is unavailable",
            ));
        }
    }
    let at = host.now();
    if !h.versions.iter().any(|v| v.revision == expected) {
        push(&mut h, at.clone(), actor, t, before.clone(), "kept");
    }
    h.pending = Some(Pending {
        id: uuid::Uuid::new_v4().to_string(),
        at,
        actor: actor.to_owned(),
        before: before.clone(),
        content: replacement.clone(),
        state: "pending".into(),
    });
    host.persist(t, &h)?;
    let unknown = |mut h: History, message: &str| -> XpanelError {
        if let Some(p) = h.pending.as_mut() {
            p.state = "unknown".into();
        }
        let _ = host.persist(t, &h);
        uncertain(message)
    };
    if let Err(e) = host
        .write(&t.path, replacement.as_deref(), current.as_ref())
        .await
    {
        let refused = matches!(
            e.code,
            ErrorCode::Conflict
                | ErrorCode::Forbidden
                | ErrorCode::NotFound
                | ErrorCode::Validation
                | ErrorCode::PreconditionFailed
                | ErrorCode::LimitExceeded
        ) && e.detail.get("stateChanged") != Some(&json!(true));
        if refused {
            h.pending = None;
            host.persist(t, &h)
                .map_err(|_| uncertain("file outcome and recovery metadata require inspection"))?;
            return Err(fail(e.code, &e.message));
        }
        return Err(unknown(
            h,
            ".htaccess outcome requires inspection; no retry was sent",
        ));
    }
    let saved = match file(host, t).await {
        Ok(s) if s.as_ref().map(|f| &f.content) == replacement.as_ref() => s,
        _ => return Err(unknown(h, "the file write requires inspection")),
    };
    let status = host.probe(t).await.ok().filter(|s| (100..=599).contains(s));
    if status.is_none_or(|s| s >= 500) {
        // Compensation replaces only the exact just-written candidate, never a different file.
        if host
            .write(&t.path, before.as_deref(), saved.as_ref())
            .await
            .is_err()
        {
            return Err(unknown(h, "file compensation requires inspection"));
        }
        let restored = match file(host, t).await {
            Ok(r) if r.as_ref().map(|f| &f.content) == before.as_ref() => r,
            _ => return Err(unknown(h, "file compensation requires inspection")),
        };
        h.pending = None;
        push(&mut h, host.now(), actor, t, replacement, "failed");
        push(&mut h, host.now(), actor, t, before, "rolled_back");
        host.persist(t, &h)
            .map_err(|_| uncertain("file outcome and recovery metadata require inspection"))?;
        return view(
            host,
            t,
            restored.as_ref(),
            &h,
            "rolled_back",
            Some(validation),
            status,
        );
    }
    h.pending = None;
    push(&mut h, host.now(), actor, t, replacement, done);
    host.persist(t, &h)
        .map_err(|_| uncertain("file outcome and recovery metadata require inspection"))?;
    view(host, t, saved.as_ref(), &h, done, Some(validation), status)
}

fn exact_keys(body: &Value, keys: &[&str]) -> bool {
    body.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

/// One Web Directives page: the feature's model over the checked editor view; the file itself is not returned.
fn project(feature: &str, t: &Target, view: &Value) -> Value {
    let doc = Htaccess::parse(view["document"]["content"].as_str().unwrap_or(""));
    let (model, managed, conflict) = web_directives::read(&doc, feature, &t.domain_name);
    let agent_reason = view["capabilities"]["reasonCode"].as_str();
    let why = agent_reason.or(conflict.map(|_| "conflict"));
    let mut out = json!({
        "feature": feature,
        "context": { "accountId": t.account_id, "domainId": t.domain_id, "domainName": t.domain_name, "path": t.path, "engine": view["context"]["engine"] },
        "document": { "exists": view["document"]["exists"], "revision": view["document"]["revision"], "sizeBytes": view["document"]["sizeBytes"],
            "unmanagedLines": doc.unmanaged_lines, "managedFeatures": doc.names() },
        "managed": managed,
        "model": model.to_json(),
        "conflict": conflict.map(|(code, line)| json!({ "code": code, "line": line })),
        "capabilities": { "canSave": why.is_none(), "reason": why },
        "application": { "status": view["application"]["status"], "syntaxChecked": view["application"]["syntaxChecked"],
            "httpStatus": view["application"]["httpStatus"], "nativeQualified": false },
    });
    if let Some(v) = view.get("validation") {
        let issues: Vec<Value> = v["issues"]
            .as_array()
            .map(|a| {
                a.iter()
                    .take(50)
                    .map(|i| json!({ "line": i["line"], "code": i["code"] }))
                    .collect()
            })
            .unwrap_or_default();
        out["validation"] =
            json!({ "valid": v["valid"], "nativeChecked": v["nativeChecked"], "issues": issues });
    }
    if feature == "error-pages" {
        out["existence"] = json!("not-checked");
    }
    if feature == "handlers" {
        // The server's own mapping for the domain (cPanel's read-only system handlers).
        out["system"] = json!(
            t.php_handler
                .as_ref()
                .map(|h| vec![json!({ "handler": format!("php-{h}"), "extensions": [".php"] })])
                .unwrap_or_default()
        );
    }
    out
}

/// Runs one editor request: read, validate, save, restore, plan-php or directive.
pub(crate) async fn run<H: EditorHost>(
    host: &H,
    t: &Target,
    actor: &str,
    body: &Value,
) -> Result<Value> {
    let op = body["op"].as_str().unwrap_or_default();
    let keys: &[&str] = match op {
        "read" => &["op"],
        "validate" | "save" | "plan-php" => &["op", "content", "expectedRevision"],
        "restore" => &["op", "versionId", "expectedRevision"],
        "directive" if body.get("model").is_some() => {
            &["op", "feature", "model", "expectedRevision"]
        }
        "directive" => &["op", "feature"],
        _ => return Err(fail(ErrorCode::Validation, "invalid .htaccess operation")),
    };
    if !exact_keys(body, keys) {
        return Err(fail(
            ErrorCode::Validation,
            "unsupported .htaccess request field",
        ));
    }
    match op {
        "read" => {
            let f = file(host, t).await?;
            view(host, t, f.as_ref(), &history(host, t)?, "read", None, None)
        }
        "validate" => {
            let (content, expected) = (content_param(body)?, expected_revision(body)?);
            let f = file(host, t).await?;
            let h = history(host, t)?;
            assert_expected(t, f.as_ref(), expected)?;
            if reason(host, t, &h).is_some() {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    ".htaccess validation is unavailable for this target",
                ));
            }
            let validation = validate_candidate(host, t, content).await?;
            view(host, t, f.as_ref(), &h, "validated", Some(validation), None)
        }
        "save" => {
            let content = content_param(body)?;
            inspect(content)?;
            apply(
                host,
                t,
                actor,
                expected_revision(body)?,
                Some(content.to_owned()),
                content,
                "save",
            )
            .await
        }
        "restore" => {
            let expected = expected_revision(body)?;
            let id = body["versionId"]
                .as_str()
                .filter(|i| uuid::Uuid::parse_str(i).is_ok());
            let version = history(host, t)?
                .versions
                .into_iter()
                .find(|v| Some(v.id.as_str()) == id && v.state != "failed")
                .ok_or_else(|| fail(ErrorCode::NotFound, "restorable kept version not found"))?;
            let content = version.content.clone().unwrap_or_default();
            apply(
                host,
                t,
                actor,
                expected,
                version.content,
                &content,
                "restore",
            )
            .await
        }
        "plan-php" => {
            let (content, expected) = (content_param(body)?, expected_revision(body)?);
            let f = file(host, t).await?;
            assert_expected(t, f.as_ref(), expected)?;
            if let Some(why) = reason(host, t, &history(host, t)?) {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    "PHP migration is unavailable for this target",
                )
                .tap_detail("reason", json!(why)));
            }
            Ok(json!({ "plan": plan_php_migration(content)? }))
        }
        _ => {
            let feature = body["feature"]
                .as_str()
                .filter(|f| web_directives::FEATURES.contains(f))
                .ok_or_else(|| fail(ErrorCode::NotFound, "web directive kind not found"))?;
            let f = file(host, t).await?;
            let current = view(host, t, f.as_ref(), &history(host, t)?, "read", None, None)?;
            let projected = project(feature, t, &current);
            let Some(raw) = body.get("model") else {
                return Ok(projected);
            };
            let expected = expected_revision(body)?;
            let model = web_directives::parse(feature, raw, &t.domain_name)?;
            if model.uses_cgi() && !t.itk {
                // Only an mpm-itk child already runs as the account; a shared prefork identity would not.
                let at = raw["entries"]
                    .as_array()
                    .and_then(|e| e.iter().position(|x| x["handler"] == "cgi-script"))
                    .unwrap_or(0);
                return Err(fail(ErrorCode::Validation, "CGI programs need the per-account Apache identity")
                    .tap_detail("fields", json!([{ "field": format!("entries.{at}.handler"), "code": "handler_requires_itk" }])));
            }
            if current["document"]["revision"] != expected {
                return Err(fail(
                    ErrorCode::Conflict,
                    ".htaccess changed; read it before saving",
                ));
            }
            if projected["capabilities"]["canSave"] != true {
                return Err(fail(
                    ErrorCode::PreconditionFailed,
                    "this web directive cannot be saved now",
                )
                .tap_detail("reason", projected["capabilities"]["reason"].clone())
                .tap_detail("conflict", projected["conflict"].clone()));
            }
            let before = f.as_ref().map_or("", |f| f.content.as_str());
            let lines = web_directives::render(&model);
            let content = Htaccess::parse(before).with_block(feature, &lines);
            if content == before {
                return Err(
                    fail(ErrorCode::Validation, "there is no managed change to save")
                        .tap_detail("fields", json!([{ "field": "model", "code": "unchanged" }])),
                );
            }
            if content.len() > MAX_BYTES {
                return Err(fail(
                    ErrorCode::LimitExceeded,
                    "the .htaccess file would exceed 64 KiB",
                )
                .tap_detail("fields", json!([{ "field": "model", "code": "too_large" }])));
            }
            let replacement = (!content.is_empty()).then_some(content);
            // The other lines are the account's own, which the site runs on already.
            let block = Htaccess::parse("").with_block(feature, &lines);
            let saved = apply(host, t, actor, expected, replacement, &block, "save").await?;
            Ok(project(feature, t, &saved))
        }
    }
}

trait TapDetail {
    fn tap_detail(self, key: &str, value: Value) -> Self;
}

impl TapDetail for XpanelError {
    fn tap_detail(mut self, key: &str, value: Value) -> Self {
        self.detail.insert(key.to_owned(), value);
        self
    }
}

/// The host side: the confined account file helper, Apache's own `-t` and a loopback site probe.
pub(crate) struct NativeHost<'a> {
    pub files: crate::directory_privacy::ConfinedFiles<'a>,
    pub executor: &'a crate::executor::LinuxHostExecutor,
    pub apache_ctl: String,
    pub main_conf: String,
}

fn root_protected(path: &std::path::Path, file: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        m.uid() == 0
            && m.mode() & 0o022 == 0
            && if file {
                m.file_type().is_file()
            } else {
                m.file_type().is_dir()
            }
    })
}

/// The 1-based line Apache names in its complaint, when it names one.
fn complaint_line(stderr: &str) -> usize {
    stderr
        .split("line ")
        .skip(1)
        .find_map(|r| {
            r.split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|d| d.parse().ok())
        })
        .unwrap_or(1)
}

impl EditorHost for NativeHost<'_> {
    async fn read(&self, path: &str) -> Result<Option<Text>> {
        self.files.read(path).await
    }
    async fn write(&self, path: &str, content: Option<&str>, before: Option<&Text>) -> Result<()> {
        self.files
            .write(path, content, before, xpanel_core::protocol::MAX_FILE_MODE)
            .await
    }
    fn validator_available(&self) -> bool {
        nix::unistd::geteuid().is_root()
            && root_protected(std::path::Path::new(&self.apache_ctl), true)
            && root_protected(std::path::Path::new(&self.main_conf), true)
    }
    async fn check(&self, t: &Target, content: &str) -> Result<Value> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let _slot = CHECK_LOCK.lock().await;
        let root = PathBuf::from(CHECK_ROOT);
        let io = |e: std::io::Error| {
            fail(
                ErrorCode::PreconditionFailed,
                &format!("Apache validation workspace: {e}"),
            )
        };
        match std::fs::DirBuilder::new().mode(0o700).create(&root) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(io(e)),
            _ => {}
        }
        if !root_protected(&root, false) {
            return Err(fail(
                ErrorCode::PreconditionFailed,
                "Apache validation paths must be root-owned and protected",
            ));
        }
        let dir = root.join(format!("candidate-{}", uuid::Uuid::new_v4().simple()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(io)?;
        let candidate = dir.join("candidate.conf");
        let config = dir.join("apache.conf");
        let write = |p: &PathBuf, text: &str| -> std::io::Result<()> {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(p)?
                .write_all(text.as_bytes())
        };
        // The server configuration is the trusted root-owned file; the account adds only the vetted Directory include.
        let wrapper = format!(
            "Include \"{}\"\n<Directory \"{}\">\nInclude \"{}\"\n</Directory>\n",
            self.main_conf,
            t.doc_root,
            candidate.display()
        );
        let outcome = match write(&candidate, content).and_then(|()| write(&config, &wrapper)) {
            Ok(()) => {
                let argv = [
                    self.apache_ctl.clone(),
                    "-t".into(),
                    "-f".into(),
                    config.display().to_string(),
                ];
                self.executor.run_command(&argv).await
            }
            Err(e) => Err(io(e)),
        };
        let _ = std::fs::remove_dir_all(&dir);
        let r = outcome?;
        let stderr = format!("{}{}", r.stderr, r.stdout);
        let mine = stderr.contains(&candidate.display().to_string());
        let issues = if r.ok {
            json!([])
        } else if mine {
            json!([{ "line": complaint_line(&stderr), "code": "apache_config_test", "message": "Apache rejected the protected per-directory candidate; review the directive at this line." }])
        } else {
            json!([{ "line": 1, "code": "apache_baseline", "message": "The trusted Apache configuration could not be checked. No file change was made." }])
        };
        Ok(
            json!({ "valid": r.ok, "nativeChecked": true, "issues": issues, "checkedAt": self.now() }),
        )
    }
    async fn probe(&self, t: &Target) -> Result<u16> {
        probe_site(&t.domain_name, t.backend_port).await
    }
    fn history(&self, t: &Target) -> Result<Option<History>> {
        crate::state_store::read_json_if_exists(&history_path(t))
    }
    fn persist(&self, t: &Target, h: &History) -> Result<()> {
        crate::state_store::atomic_write_json(&history_path(t), h, 0o640)
    }
    fn now(&self) -> String {
        crate::schedulers::iso(time::OffsetDateTime::now_utc())
    }
}

/// The HTTP status `domain` answers `GET /` with on loopback port `port`; only the status line
/// is read.
pub(crate) async fn probe_site(domain: &str, port: u16) -> Result<u16> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let unavailable = || {
        fail(
            ErrorCode::PreconditionFailed,
            "the local site probe is unavailable",
        )
    };
    if port == 0
        || xpanel_core::validation::validate_domain_name(domain)
            .ok()
            .as_deref()
            != Some(domain)
    {
        return Err(unavailable());
    }
    let request = format!(
        "GET /?xpanel_site_check={} HTTP/1.1\r\nHost: {domain}\r\nX-Forwarded-Proto: https\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        uuid::Uuid::new_v4().simple(),
    );
    let exchange = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        s.write_all(request.as_bytes()).await?;
        let mut buf = vec![0u8; 64];
        let n = s.read(&mut buf).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&buf[..n]).into_owned())
    };
    let head = tokio::time::timeout(std::time::Duration::from_secs(3), exchange)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    head.strip_prefix("HTTP/1.")
        .and_then(|r| r.get(2..5))
        .and_then(|c| c.parse().ok())
        .ok_or_else(unavailable)
}

fn history_path(t: &Target) -> PathBuf {
    PathBuf::from(HISTORY_ROOT)
        .join(&t.account_id)
        .join(format!("{}.json", t.domain_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};

    #[derive(Default)]
    struct Mem {
        files: RefCell<BTreeMap<String, String>>,
        writes: RefCell<usize>,
        history: RefCell<Option<History>>,
        probes: RefCell<VecDeque<u16>>,
        apache_ok: bool,
    }

    /// The check runs a plain file only, and Debian and Ubuntu ship `apachectl` as a link; the
    /// one of Enterprise Linux refuses `-f`.
    #[test]
    fn the_program_that_checks_a_file_takes_one_on_every_system() {
        for (release, program) in [
            (
                "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
                "/usr/sbin/apache2ctl",
            ),
            (
                "ID=debian\nVERSION_ID=\"13\"\nVERSION_CODENAME=trixie\n",
                "/usr/sbin/apache2ctl",
            ),
            (
                "ID=almalinux\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=\"9.6\"\n",
                "/usr/sbin/httpd",
            ),
        ] {
            let profile = xpanel_os::profile_for_raw(release).unwrap();
            assert_eq!(profile.paths.apache_ctl, program);
        }
    }

    impl EditorHost for Mem {
        async fn read(&self, path: &str) -> Result<Option<Text>> {
            Ok(self.files.borrow().get(path).map(|c| Text {
                content: c.clone(),
                mtime: format!("m{}", c.len()),
            }))
        }
        async fn write(
            &self,
            path: &str,
            content: Option<&str>,
            before: Option<&Text>,
        ) -> Result<()> {
            let mut files = self.files.borrow_mut();
            if files.get(path).map(String::as_str) != before.map(|b| b.content.as_str()) {
                return Err(fail(ErrorCode::Conflict, "changed"));
            }
            *self.writes.borrow_mut() += 1;
            match content {
                Some(c) => files.insert(path.to_owned(), c.to_owned()),
                None => files.remove(path),
            };
            Ok(())
        }
        fn validator_available(&self) -> bool {
            true
        }
        async fn check(&self, _: &Target, _: &str) -> Result<Value> {
            Ok(
                json!({ "valid": self.apache_ok, "nativeChecked": true, "issues": [], "checkedAt": "t" }),
            )
        }
        async fn probe(&self, _: &Target) -> Result<u16> {
            self.probes
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| fail(ErrorCode::ServiceUnavailable, "down"))
        }
        fn history(&self, _: &Target) -> Result<Option<History>> {
            Ok(self.history.borrow().clone())
        }
        fn persist(&self, _: &Target, h: &History) -> Result<()> {
            *self.history.borrow_mut() = Some(h.clone());
            Ok(())
        }
        fn now(&self) -> String {
            "2026-12-16T00:00:00Z".into()
        }
    }

    fn target() -> Target {
        Target {
            account_id: "a1".into(),
            domain_id: "d1".into(),
            domain_name: "example.com".into(),
            doc_root: "/home/alice/public_html".into(),
            path: "public_html/.htaccess".into(),
            engine: Some(Engine::Apache),
            backend_port: 8080,
            php_handler: Some("fpm".into()),
            active: true,
            itk: false,
        }
    }

    fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn a_save_writes_keeps_history_and_restores_a_kept_version() {
        let host = Mem {
            apache_ok: true,
            ..Default::default()
        };
        host.files
            .borrow_mut()
            .insert("public_html/.htaccess".into(), "Options -Indexes\n".into());
        *host.probes.borrow_mut() = [200, 200, 200, 200].into();
        let t = target();
        block_on(async {
            let read = run(&host, &t, "alice", &json!({ "op": "read" }))
                .await
                .unwrap();
            assert_eq!(read["capabilities"]["canSave"], true);
            let rev = read["document"]["revision"].as_str().unwrap().to_owned();
            let saved = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "save", "content": "Options +Indexes\n", "expectedRevision": rev }),
            )
            .await
            .unwrap();
            assert_eq!(saved["application"]["status"], "saved");
            assert_eq!(saved["application"]["syntaxChecked"], true);
            assert_eq!(
                host.files.borrow()["public_html/.htaccess"],
                "Options +Indexes\n"
            );
            let states: Vec<&str> = saved["versions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["state"].as_str().unwrap())
                .collect();
            assert_eq!(states, ["kept", "saved"]);
            let stale = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "save", "content": "x", "expectedRevision": rev }),
            )
            .await
            .unwrap_err();
            assert_eq!(stale.code, ErrorCode::Conflict);
            let kept = saved["versions"][0]["id"].as_str().unwrap();
            let restored = run(&host, &t, "alice", &json!({ "op": "restore", "versionId": kept, "expectedRevision": saved["document"]["revision"] })).await.unwrap();
            assert_eq!(restored["application"]["status"], "restored");
            assert_eq!(
                host.files.borrow()["public_html/.htaccess"],
                "Options -Indexes\n"
            );
        });
    }

    #[test]
    fn a_policy_or_apache_refusal_writes_nothing_and_a_broken_site_rolls_back() {
        let t = target();
        block_on(async {
            let host = Mem {
                apache_ok: false,
                ..Default::default()
            };
            let rev = revision(&t, None);
            let refused = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "save", "content": "SetHandler x\n", "expectedRevision": rev }),
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    refused["application"]["status"].as_str(),
                    refused["validation"]["nativeChecked"].as_bool()
                ),
                (Some("validated"), Some(false))
            );
            let apache = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "save", "content": "Options -Indexes\n", "expectedRevision": rev }),
            )
            .await
            .unwrap();
            assert_eq!(apache["validation"]["valid"], false);
            assert_eq!(*host.writes.borrow(), 0);

            let host = Mem {
                apache_ok: true,
                ..Default::default()
            };
            *host.probes.borrow_mut() = [200, 500].into();
            let back = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "save", "content": "Options -Indexes\n", "expectedRevision": rev }),
            )
            .await
            .unwrap();
            assert_eq!(back["application"]["status"], "rolled_back");
            assert_eq!(back["application"]["httpStatus"], 500);
            assert!(host.files.borrow().is_empty());
            let states: Vec<&str> = back["versions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["state"].as_str().unwrap())
                .collect();
            assert_eq!(states, ["kept", "failed", "rolled_back"]);
        });
    }

    #[test]
    fn a_web_directive_save_merges_only_its_block_beside_lines_the_editor_refuses() {
        const OWN: &str = "Options +FollowSymLinks\n<IfModule lsapi_module>\nphp_value memory_limit 300M\n</IfModule>\n";
        let host = Mem {
            apache_ok: true,
            ..Default::default()
        };
        host.files
            .borrow_mut()
            .insert("public_html/.htaccess".into(), OWN.into());
        *host.probes.borrow_mut() = [200, 200].into();
        let t = target();
        block_on(async {
            let read = run(
                &host,
                &t,
                "alice",
                &json!({ "op": "directive", "feature": "redirects" }),
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    read["managed"].as_bool(),
                    read["capabilities"]["canSave"].as_bool()
                ),
                (Some(false), Some(true))
            );
            let model = json!({ "entries": [{ "status": 301, "path": "/old", "target": "https://example.net/new" }] });
            let saved = run(&host, &t, "alice", &json!({ "op": "directive", "feature": "redirects", "model": model, "expectedRevision": read["document"]["revision"] })).await.unwrap();
            assert_eq!(saved["managed"], true);
            assert_eq!(saved["application"]["status"], "saved");
            assert_eq!(
                host.files.borrow()["public_html/.htaccess"],
                format!(
                    "# BEGIN xPanel redirects\nRedirect 301 /old https://example.net/new\n# END xPanel redirects\n{OWN}"
                )
            );
            let cgi = json!({ "entries": [{ "handler": "cgi-script", "extensions": [".pl"] }] });
            let err = run(&host, &t, "alice", &json!({ "op": "directive", "feature": "handlers", "model": cgi, "expectedRevision": saved["document"]["revision"] })).await.unwrap_err();
            assert_eq!(err.detail["fields"][0]["code"], "handler_requires_itk");
        });
    }
}
