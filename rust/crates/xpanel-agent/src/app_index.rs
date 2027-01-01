//! The application index: one signed file that describes every application this panel offers, for
//! the sites of accounts and for their containers. None of them is code of the panel. The agent
//! reads the file in the nightly turn of the release channel, checks its signature and keeps it; a
//! server without a way out takes the same file by hand.
//!
//! An index that is not signed, or older than the last accepted one, changes nothing. Every
//! address in it is pinned by a digest, so an application is the same on every server.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;
use xpanel_core::{ErrorCode, Result};
use xpanel_state::update_policy::version as panel_version;

use crate::error::{xpanel_err, xpanel_err_detail};
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::signed_files::{
    CatalogPaths, Trust, is_digest, is_plain_path, read_floor_at, read_trust, trusted_keys,
    verified_payload, write_atomic,
};
use crate::state_store::{atomic_write_json, read_json_if_exists};

const INDEX_URL: &str = "https://xpanel.atyaf.co/applications/index.json";
const SIGNING_DOMAIN: &str = "xpanel-application-index-v1\n";
const INDEX_MAX_BYTES: u64 = 1024 * 1024;
const PAYLOAD_MAX_BYTES: usize = 900 * 1024;
const CHECK_SECS: u32 = 25;
const MAX_APPLICATIONS: usize = 200;
const ARCHIVE_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// The keys that may sign this index and nothing else, beside those of the panel's releases.
const APPLICATION_KEYS: &str = include_str!("application_keys.json");

/// One check at a time.
static TURN: Mutex<()> = Mutex::const_new(());

/// Why an index was not taken.
type Refusal = &'static str;
const UNREACHABLE: Refusal = "index_unreachable";
const NOT_PUBLISHED: Refusal = "index_not_published";
const KEYS_UNAVAILABLE: Refusal = "release_keys_unavailable";
const UNTRUSTED: Refusal = "index_signer_untrusted";
const INVALID: Refusal = "index_invalid";
const OLDER: Refusal = "index_older";
const NOT_STORED: Refusal = "index_not_stored";

/// A sentence in both languages of the interface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Words {
    pub en: String,
    pub ar: String,
}

/// A page that shows the application works, by words an error page does not have.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub path: String,
    pub contains: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct About {
    pub id: String,
    pub name: String,
    pub category: String,
    pub website: String,
    pub license: String,
    pub summary: Words,
    pub minimum_panel_version: Option<String>,
    pub check: Check,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhpNeeds {
    pub minimum: String,
    pub maximum: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionPlace {
    pub file: String,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cron {
    pub schedule: String,
    pub script: String,
    #[serde(default)]
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    /// An archive inside this one, which holds the application.
    pub inner: Option<String>,
    /// What is taken of it, and where that goes.
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteRelease {
    pub version: String,
    /// The oldest version its makers update from in one go.
    pub updates_from: Option<String>,
    pub archives: Vec<Archive>,
}

/// An application of a site: files its PHP runs, and a database.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteApp {
    pub php: PhpNeeds,
    pub database: bool,
    #[serde(default)]
    pub data_folder: bool,
    pub served_folder: Option<String>,
    pub version: VersionPlace,
    pub admin_path: String,
    /// `email` when its administration asks for the address instead of the name.
    pub sign_in_with: Option<String>,
    pub cron: Option<Cron>,
    /// The page of the panel that updates it.
    pub managed_by: Option<String>,
    pub releases: Vec<SiteRelease>,
    /// Steps, as `application_step.php` reads them.
    pub install: Vec<Map<String, Value>>,
    pub update: Vec<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerRelease {
    pub version: String,
    pub images: BTreeMap<String, String>,
}

/// An application of containers: a compose file whose images are pinned by digest.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContainerApp {
    pub port: u16,
    pub memory_mb: u64,
    pub secrets: Vec<String>,
    pub compose: String,
    pub first_steps: Words,
    pub releases: Vec<ContainerRelease>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Site(Box<SiteApp>),
    Container(ContainerApp),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Application {
    pub about: About,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppIndex {
    pub key_id: String,
    pub sequence: u64,
    pub issued_at: String,
    pub applications: Vec<Application>,
    /// How many the index holds that this version of the panel cannot offer.
    pub left_out: usize,
}

impl Application {
    pub fn versions(&self) -> Vec<&str> {
        match &self.kind {
            Kind::Site(app) => app.releases.iter().map(|r| r.version.as_str()).collect(),
            Kind::Container(app) => app.releases.iter().map(|r| r.version.as_str()).collect(),
        }
    }

    /// What a page shows of it.
    pub fn view(&self) -> Value {
        let a = &self.about;
        let mut view = json!({
            "id": a.id, "name": a.name, "category": a.category, "website": a.website,
            "license": a.license, "summary": a.summary, "versions": self.versions(),
        });
        let more = match &self.kind {
            Kind::Site(app) => json!({
                "kind": "site", "database": app.database, "servedFolder": app.served_folder,
                "phpMinimum": app.php.minimum, "phpMaximum": app.php.maximum,
                "managedBy": app.managed_by, "signInWith": app.sign_in_with,
            }),
            Kind::Container(app) => json!({
                "kind": "container", "port": app.port, "memoryMb": app.memory_mb,
                "firstSteps": app.first_steps, "secrets": app.secrets,
            }),
        };
        if let (Some(view), Value::Object(more)) = (view.as_object_mut(), more) {
            view.extend(more);
        }
        view
    }
}

fn is_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_text(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

/// `8.4` as a pair that compares.
pub fn php_number(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The numbers of a version of an application, which compare as its makers count.
pub fn version_number(text: &str) -> Vec<u64> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

fn is_version(text: &str) -> bool {
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    text.len() <= 40
        && SHAPE
            .get_or_init(|| {
                Regex::new(r"^[0-9]+(\.[0-9]+){0,3}(-[a-z0-9.]+)?$").expect("static regex")
            })
            .is_match(text)
}

/// Multi-line, as the description of the version's place is written.
pub fn version_pattern(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .multi_line(true)
        .size_limit(1 << 20)
        .build()
        .ok()
        .filter(|r| r.captures_len() >= 2)
}

/// One of `code`, `script`, `lay` and `replace`, with the words that belong to it.
fn is_step(step: &Map<String, Value>) -> bool {
    let list = |value: Option<&Value>| {
        value.is_none_or(|v| v.as_array().is_some_and(|l| l.iter().all(Value::is_string)))
    };
    let paths = |value: Option<&Value>| {
        value.is_none_or(|v| {
            v.as_array()
                .is_some_and(|l| l.iter().all(|p| p.as_str().is_some_and(is_plain_path)))
        })
    };
    let only =
        |of: &Map<String, Value>, keys: &[&str]| of.keys().all(|k| keys.contains(&k.as_str()));
    if let Some(code) = step.get("code") {
        return code.is_string() && step.len() == 1;
    }
    if let Some(script) = step.get("script") {
        return script.as_str().is_some_and(is_plain_path)
            && list(step.get("arguments"))
            && step
                .get("from")
                .is_none_or(|f| f.as_str().is_some_and(is_plain_path))
            && only(step, &["script", "arguments", "from"]);
    }
    if let Some(lay) = step.get("lay").and_then(Value::as_object) {
        return step.len() == 1 && only(lay, &["except"]) && paths(lay.get("except"));
    }
    if let Some(replace) = step.get("replace").and_then(Value::as_object) {
        return step.len() == 1
            && only(replace, &["keep", "gone"])
            && paths(replace.get("keep"))
            && paths(replace.get("gone"));
    }
    false
}

fn site_is_sound(app: &SiteApp) -> bool {
    let archives_are_sound = app.releases.iter().all(|r| {
        is_version(&r.version)
            && r.updates_from.as_deref().is_none_or(is_version)
            && (1..=8).contains(&r.archives.len())
            && r.archives.iter().all(|a| {
                a.url.starts_with("https://")
                    && a.url.len() <= 500
                    && a.url.bytes().all(|b| b.is_ascii_graphic())
                    && archive_ending(&a.url).is_some()
                    && is_digest(&a.sha256)
                    && (1..=ARCHIVE_MAX_BYTES).contains(&a.bytes)
                    && [Some(&a.folder), Some(&a.to), a.inner.as_ref()]
                        .into_iter()
                        .flatten()
                        .all(|p| p.is_empty() || is_plain_path(p))
            })
    });
    let words = |text: &str| !text.contains('\0') && !text.contains('\n');
    php_number(&app.php.minimum).is_some()
        && php_number(&app.php.maximum).is_some()
        && app.php.extensions.len() <= 40
        && app.served_folder.as_deref().is_none_or(is_plain_path)
        && is_plain_path(&app.version.file)
        && version_pattern(&app.version.pattern).is_some()
        && words(&app.admin_path)
        && app.sign_in_with.as_deref().is_none_or(|w| w == "email")
        && app.cron.as_ref().is_none_or(|c| {
            c.schedule.split(' ').count() == 5
                && is_plain_path(&c.script)
                && c.arguments.iter().all(|a| words(a))
        })
        && archives_are_sound
        && app.install.iter().chain(&app.update).all(is_step)
}

/// The ending of an archive's address, by which it is unpacked.
pub fn archive_ending(url: &str) -> Option<&'static str> {
    [".zip", ".tar.gz", ".tgz", ".tar.bz2"]
        .into_iter()
        .find(|ending| url.ends_with(ending))
}

fn container_is_sound(app: &ContainerApp) -> bool {
    let name = |key: &str| {
        key.starts_with(|c: char| c.is_ascii_uppercase())
            && key.len() <= 64
            && key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    };
    app.port != 0
        && app.compose.len() <= 32 * 1024
        && app.secrets.len() <= 16
        && app.secrets.iter().all(|key| name(key))
        && app.releases.iter().all(|r| {
            is_version(&r.version)
                && (1..=8).contains(&r.images.len())
                && r.images.iter().all(|(key, image)| {
                    let pinned = image.split_once("@sha256:");
                    name(key)
                        && key.starts_with("IMAGE")
                        && pinned.is_some_and(|(place, digest)| {
                            is_digest(digest)
                                && place.contains('/')
                                && place.bytes().all(|b| {
                                    b.is_ascii_lowercase()
                                        || b.is_ascii_digit()
                                        || b"./_-".contains(&b)
                                })
                        })
                })
        })
}

/// One application of the index, when this panel understands all of it.
fn application(raw: &Value, panel: &str) -> Option<Application> {
    let mut rest = raw.as_object()?.clone();
    let mut common = Map::new();
    for key in [
        "id",
        "name",
        "category",
        "website",
        "license",
        "summary",
        "minimumPanelVersion",
        "check",
    ] {
        if let Some(value) = rest.remove(key) {
            common.insert(key.to_owned(), value);
        }
    }
    let about: About = serde_json::from_value(Value::Object(common)).ok()?;
    let sound = is_id(&about.id)
        && is_text(&about.name, 64)
        && is_text(&about.category, 32)
        && is_text(&about.license, 120)
        && about.website.starts_with("https://")
        && is_text(&about.website, 200)
        && is_text(&about.summary.en, 200)
        && is_text(&about.summary.ar, 200)
        && about.check.path.starts_with('/')
        && about.check.path.bytes().all(|b| b.is_ascii_graphic())
        && !about.check.contains.is_empty();
    let new_enough = about
        .minimum_panel_version
        .as_deref()
        .is_none_or(|needed| panel_version(needed) <= panel_version(panel));
    if !sound || !new_enough {
        return None;
    }
    let kind = rest.remove("kind")?;
    let rest = Value::Object(rest);
    let kind = match kind.as_str()? {
        "site" => Kind::Site(
            serde_json::from_value(rest)
                .ok()
                .filter(|a: &SiteApp| !a.releases.is_empty() && site_is_sound(a))
                .map(Box::new)?,
        ),
        "container" => Kind::Container(
            serde_json::from_value(rest)
                .ok()
                .filter(|a: &ContainerApp| !a.releases.is_empty() && container_is_sound(a))?,
        ),
        _ => return None,
    };
    Some(Application { about, kind })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    schema_version: u32,
    sequence: u64,
    issued_at: String,
    applications: Vec<Value>,
}

fn parse(payload: &str, key_id: String, panel: &str) -> Option<AppIndex> {
    let read: Payload = serde_json::from_str(payload).ok()?;
    let sound = read.schema_version == 1
        && read.sequence > 0
        && OffsetDateTime::parse(&read.issued_at, &Rfc3339).is_ok()
        && read.applications.len() <= MAX_APPLICATIONS;
    let mut applications: Vec<Application> = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in sound.then_some(&read.applications)? {
        if let Some(app) = application(raw, panel)
            && seen.insert(app.about.id.clone())
        {
            applications.push(app);
        }
    }
    applications.sort_by_key(|a| a.about.name.to_lowercase());
    Some(AppIndex {
        key_id,
        sequence: read.sequence,
        issued_at: read.issued_at,
        left_out: read.applications.len() - applications.len(),
        applications,
    })
}

fn envelope(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("application-index.signed.json")
}

fn floor(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("application-index.sequence")
}

fn last_check(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("application-index.check.json")
}

/// The keys of the panel's releases, and those that sign only this index.
fn trust(paths: &CatalogPaths) -> Trust {
    let mut trust = read_trust(&paths.keys);
    let own = trusted_keys(APPLICATION_KEYS.as_bytes()).unwrap_or_default();
    if !own.is_empty() {
        trust.keys.extend(own);
        trust.state = "configured";
        trust.reason = None;
    }
    trust
}

fn verify(paths: &CatalogPaths, text: &str) -> std::result::Result<AppIndex, Refusal> {
    let (key_id, payload) = verified_payload(
        text,
        &trust(paths),
        SIGNING_DOMAIN,
        PAYLOAD_MAX_BYTES,
        "the application index signer is not trusted",
        || xpanel_err(ErrorCode::Validation, "the application index is malformed"),
    )
    .map_err(|e| match e.code {
        ErrorCode::PreconditionFailed => KEYS_UNAVAILABLE,
        ErrorCode::Forbidden => UNTRUSTED,
        _ => INVALID,
    })?;
    let index = parse(&payload, key_id, &xpanel_os::panel_release::version()).ok_or(INVALID)?;
    match read_floor_at(&floor(paths)) {
        Ok(floor) if index.sequence >= floor => Ok(index),
        Ok(_) => Err(OLDER),
        Err(_) => Err(NOT_STORED),
    }
}

/// Verifies a new index, stores it, then raises the floor: a failed write keeps the stored index
/// readable.
fn accept(paths: &CatalogPaths, text: &str) -> std::result::Result<AppIndex, Refusal> {
    let index = verify(paths, text)?;
    write_atomic(&envelope(paths), text.as_bytes())
        .and_then(|()| write_atomic(&floor(paths), format!("{}\n", index.sequence).as_bytes()))
        .map_err(|_| NOT_STORED)?;
    Ok(index)
}

/// The accepted index, verified again; `None` before the first one.
fn stored(paths: &CatalogPaths) -> std::result::Result<Option<AppIndex>, Refusal> {
    match fs::read_to_string(envelope(paths)) {
        Ok(text) => verify(paths, &text).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(NOT_STORED),
    }
}

/// The applications this server offers; none while no index was accepted.
pub async fn read() -> Option<AppIndex> {
    tokio::task::spawn_blocking(|| stored(&CatalogPaths::default()).ok().flatten())
        .await
        .ok()
        .flatten()
}

/// One application of the index, or why it cannot be had.
pub async fn find(id: &str) -> Result<Application> {
    read()
        .await
        .and_then(|index| index.applications.into_iter().find(|a| a.about.id == id))
        .ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::NotFound,
                "this application is not in the index of this server",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("application_not_offered")),
                ],
            )
        })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LastCheck {
    checked_at: Option<String>,
    /// Why the last check took no index.
    reason: Option<String>,
}

fn read_check(paths: &CatalogPaths) -> LastCheck {
    read_json_if_exists(&last_check(paths))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// `GET /host/applications`: the index as it stands.
fn view(paths: &CatalogPaths) -> Value {
    let last = read_check(paths);
    let (index, unread) = match stored(paths) {
        Ok(index) => (index, None),
        Err(reason) => (None, Some(reason.to_owned())),
    };
    json!({
        "state": if index.is_some() { "read" } else { "unavailable" },
        "reason": last.reason.or(unread),
        "checkedAt": last.checked_at,
        "sequence": index.as_ref().map(|i| i.sequence),
        "issuedAt": index.as_ref().map(|i| i.issued_at.clone()),
        "keyId": index.as_ref().map(|i| i.key_id.clone()),
        "leftOut": index.as_ref().map_or(0, |i| i.left_out),
        "applications": index
            .iter()
            .flat_map(|i| i.applications.iter().map(Application::view))
            .collect::<Vec<_>>(),
    })
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the application index is busy",
        )
    })
}

pub async fn host_view() -> Result<Value> {
    blocking(|| view(&CatalogPaths::default())).await
}

/// Reads the published index now. A refusal is part of the answer, not an error.
pub async fn check(st: &AgentAppState) -> Result<Value> {
    let _turn = TURN.lock().await;
    let got =
        crate::alerts::https_get_bounded(&st.executor, INDEX_URL, CHECK_SECS, INDEX_MAX_BYTES)
            .await;
    blocking(move || {
        let paths = CatalogPaths::default();
        let taken = match got {
            Ok((200, text)) => accept(&paths, &text).map(drop),
            Ok((404, _)) => Err(NOT_PUBLISHED),
            _ => Err(UNREACHABLE),
        };
        if let Err(reason) = taken {
            tracing::warn!(reason, "the application index was not taken");
        }
        let last = LastCheck {
            checked_at: Some(iso(OffsetDateTime::now_utc())),
            reason: taken.err().map(str::to_owned),
        };
        fs::create_dir_all(&paths.dir)
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
        atomic_write_json(&last_check(&paths), &last, 0o600)?;
        Ok(view(&paths))
    })
    .await?
}

/// Asks for the index once a day, and each hour while this server has none. The hour of the first
/// answer decides the hour of the others, so servers do not all ask at once.
pub async fn tick(st: &AgentAppState, now: OffsetDateTime) -> Result<()> {
    let due = blocking(move || {
        let paths = CatalogPaths::default();
        let held = matches!(stored(&paths), Ok(Some(_)));
        let wait = time::Duration::hours(if held { 24 } else { 1 });
        let last = read_check(&paths).checked_at;
        last.and_then(|at| OffsetDateTime::parse(&at, &Rfc3339).ok())
            .is_none_or(|at| at > now || now - at >= wait)
    })
    .await?;
    if due {
        check(st).await?;
    }
    Ok(())
}

/// `POST /host/applications/import`: takes the published file from the hand of the administrator.
pub async fn import(text: String) -> Result<Value> {
    let _turn = TURN.lock().await;
    blocking(move || {
        let paths = CatalogPaths::default();
        accept(&paths, &text).map_err(|reason| {
            let message = match reason {
                KEYS_UNAVAILABLE => "no trusted release signing key is configured",
                UNTRUSTED => "the application index signer is not trusted",
                OLDER => "this index is older than the one this server has",
                NOT_STORED => "the application index could not be saved",
                _ => "this file is not a signed application index",
            };
            xpanel_err_detail(
                ErrorCode::Validation,
                message,
                &[("stateChanged", json!(false)), ("reason", json!(reason))],
            )
        })?;
        Ok(view(&paths))
    })
    .await?
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::signed_files::tests::{sandbox, signer};
    use ed25519_dalek::{Signer, SigningKey};

    pub(crate) fn site_app() -> Value {
        json!({
            "id": "notes", "name": "Notes", "category": "wiki", "website": "https://notes.example",
            "license": "MIT", "summary": { "en": "Notes for a team.", "ar": "ملاحظات لفريق." },
            "kind": "site", "php": { "minimum": "8.1", "maximum": "8.5", "extensions": ["json"] },
            "database": true, "dataFolder": true,
            "version": { "file": "version.php", "pattern": "^\\$release = '([^']+)';" },
            "adminPath": "admin/", "check": { "path": "/", "contains": "Notes" },
            "releases": [{ "version": "2.1", "updatesFrom": "2.0", "archives": [{
                "url": "https://notes.example/notes-2.1.zip", "sha256": "ab".repeat(32), "bytes": 9 }] }],
            "install": [{ "code": "echo 1;" }],
            "update": [{ "replace": { "keep": ["config.php"] } },
                { "script": "bin/update.php", "arguments": ["--yes"], "from": "bin" }],
        })
    }

    pub(crate) fn container_app() -> Value {
        json!({
            "id": "board", "name": "Board", "category": "office", "website": "https://board.example",
            "license": "MIT", "summary": { "en": "A board.", "ar": "لوحة." }, "kind": "container",
            "port": 3000, "memoryMb": 256, "secrets": ["DB_PASSWORD"],
            "compose": "services:\n  app:\n    image: ${IMAGE}\n",
            "check": { "path": "/", "contains": "Board" },
            "firstSteps": { "en": "Open it.", "ar": "افتحها." },
            "releases": [{ "version": "1.2.3",
                "images": { "IMAGE": format!("docker.io/board/board@sha256:{}", "cd".repeat(32)) } }],
        })
    }

    pub(crate) fn read_one(raw: &Value) -> Application {
        application(raw, "9.9.9").expect("a good description")
    }

    fn signed(key: &SigningKey, key_id: &str, sequence: u64, applications: &[Value]) -> String {
        let payload = json!({ "schemaVersion": 1, "sequence": sequence,
            "issuedAt": "2027-01-05T10:00:00Z", "applications": applications })
        .to_string();
        let bytes = [SIGNING_DOMAIN.as_bytes(), payload.as_bytes()].concat();
        let signature = hex::encode(key.sign(&bytes).to_bytes());
        json!({ "keyId": key_id, "payload": payload, "signature": signature }).to_string()
    }

    #[test]
    fn an_index_is_taken_only_when_it_is_signed_and_not_older() {
        let (_dir, paths) = sandbox();
        assert_eq!(stored(&paths), Ok(None));
        let list = [site_app(), container_app()];
        let good = signed(&signer(), "rel-1", 5, &list);
        let index = accept(&paths, &good).unwrap();
        assert_eq!((index.sequence, index.left_out), (5, 0));
        let names: Vec<&str> = (index.applications.iter())
            .map(|a| a.about.name.as_str())
            .collect();
        assert_eq!(names, ["Board", "Notes"]);

        let other = SigningKey::from_bytes(&[8; 32]);
        for (text, reason) in [
            (signed(&other, "rel-1", 6, &list), INVALID),
            (signed(&other, "rel-2", 6, &list), UNTRUSTED),
            (good.replace("Notes for", "Files for"), INVALID),
            (signed(&signer(), "rel-1", 4, &list), OLDER),
            ("<html>".to_owned(), INVALID),
        ] {
            assert_eq!(accept(&paths, &text).unwrap_err(), reason);
            assert_eq!(stored(&paths).unwrap().unwrap().sequence, 5);
        }
        // An older index put in the place of the accepted one is refused as well.
        fs::write(envelope(&paths), signed(&signer(), "rel-1", 4, &list)).unwrap();
        assert_eq!(stored(&paths), Err(OLDER));
        fs::remove_file(&paths.keys).unwrap();
        // The keys built into the panel did not sign it.
        assert_eq!(stored(&paths), Err(UNTRUSTED));
    }

    #[test]
    fn an_application_this_panel_cannot_run_is_left_out_and_the_others_stay() {
        let with = |of: Value, path: &str, value: Value| {
            let mut app = of;
            *app.pointer_mut(path).unwrap() = value;
            app
        };
        let mut later = site_app();
        later["minimumPanelVersion"] = json!("999.0.0");
        let mut unknown = site_app();
        unknown["runsAs"] = json!("root");
        let bad = [
            later,
            unknown,
            with(site_app(), "/kind", json!("program")),
            with(site_app(), "/version/file", json!("../../etc/passwd")),
            with(site_app(), "/version/pattern", json!("no group")),
            with(site_app(), "/update/1/from", json!("../bin")),
            with(site_app(), "/update/0/replace/keep", json!(["/etc"])),
            with(
                site_app(),
                "/releases/0/archives/0/url",
                json!("http://notes.example/n.zip"),
            ),
            with(site_app(), "/releases/0/archives/0/sha256", json!("ab")),
            with(
                container_app(),
                "/releases/0/images/IMAGE",
                json!("docker.io/board/board:latest"),
            ),
            with(container_app(), "/secrets/0", json!("bad name")),
        ];
        for app in &bad {
            assert_eq!(application(app, "1.0.0"), None, "{app}");
        }
        let mut list = bad.to_vec();
        list.push(site_app());
        let payload = json!({ "schemaVersion": 1, "sequence": 1,
            "issuedAt": "2027-01-05T10:00:00Z", "applications": list })
        .to_string();
        let index = parse(&payload, "k".to_owned(), "1.0.0").unwrap();
        assert_eq!((index.applications.len(), index.left_out), (1, bad.len()));
    }

    #[test]
    fn versions_compare_by_their_numbers() {
        assert!(version_number("1.46.10") > version_number("1.46.9"));
        assert!(version_number("7.2") > version_number("7.1.5"));
        assert!(php_number("8.10") > php_number("8.9"));
    }

    /// The sample is what the tools of the application factory built and signed, with the key of
    /// these tests, so both sides agree on the format.
    #[test]
    fn a_signed_index_of_the_factory_is_read_whole_and_its_stacks_are_sound() {
        let (_dir, paths) = sandbox();
        let text = include_str!("../tests/fixtures/application-index.json");
        let index = accept(&paths, text).unwrap();
        // The list the releases publish is signed with the key of the publisher.
        let published = include_str!("../../../../docs/applications/index.json");
        let published: Value = serde_json::from_str(published).unwrap();
        let payload = published["payload"].as_str().unwrap();
        let published = parse(payload, "k".to_owned(), "1.0.0").unwrap();
        assert_eq!((index.left_out, published.left_out), (0, 0));
        let mut kinds = (0, 0);
        for app in index.applications.iter().chain(&published.applications) {
            let Kind::Container(app) = &app.kind else {
                kinds.0 += 1;
                continue;
            };
            kinds.1 += 1;
            let url = "http://127.0.0.1:8080";
            let place = [("BIND", "127.0.0.1"), ("HOST_PORT", "8080"), ("URL", url)]
                .map(|(k, v)| (k.to_owned(), v.to_owned()));
            let secret = || Ok("s".repeat(36));
            let env =
                crate::ctr_apps::environment(app, &app.releases[0], place.into(), secret).unwrap();
            let services =
                crate::ctr_compose::parse_compose_services("sample", &app.compose, &env).unwrap();
            assert_eq!(services.len(), app.releases[0].images.len());
            crate::ctr_compose::refuse_host_variables(&services).unwrap();
        }
        assert!(kinds.0 > 0 && kinds.1 > 0);
        assert!(trusted_keys(APPLICATION_KEYS.as_bytes()).is_some());
    }
}
