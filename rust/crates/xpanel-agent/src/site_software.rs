//! WHM Site Software: the signed application catalog and the store of signed releases.
//!
//! The only trust anchors are the release signing keys (`/etc/xpanel/release-keys.json`, the
//! same keyring that verifies panel releases), so a catalog is accepted only when the release
//! publisher signed it. The stored envelope is verified again on every read, an import is
//! verified before it replaces the stored one, and the highest accepted sequence is kept so an
//! older (rolled-back) catalog is refused. Release artifacts are received in chunks, and the
//! last chunk verifies the signed digest and the bundle grammar before the file enters the store
//! under its digest.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use ed25519_dalek::pkcs8::DecodePublicKey;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::error::xpanel_err_detail;

pub const CATALOG_DIR: &str = "/var/lib/xpanel-agent/catalog";
pub const RELEASE_KEYS: &str = "/etc/xpanel/release-keys.json";
const ENVELOPE_MAX_BYTES: usize = 1024 * 1024;
const PAYLOAD_MAX_BYTES: usize = 512 * 1024;
const MAX_APPS: usize = 64;
const MAX_RELEASES: usize = 8;
const LIFETIME_MS: i128 = 31 * 86_400_000;
const FUTURE_SKEW_MS: i128 = 300_000;
const SIGNING_DOMAIN: &str = "xpanel-application-catalog-v1\n";
/// Below the API's request limit once in base64 JSON.
pub const CHUNK_BYTES: usize = 512 * 1024;
const ARTIFACT_MAX_BYTES: u64 = 128 * 1024 * 1024;
const HEADER_MAX_BYTES: usize = 2 * 1024 * 1024;
const FILE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILES: usize = 8192;
const PATH_MAX: usize = 240;
const TEMPLATE_MAX_BYTES: u64 = 64 * 1024;

/// Where the catalog, its sequence floor and the artifacts live, and which keyring is trusted.
#[derive(Clone, Debug)]
pub struct CatalogPaths {
    pub dir: PathBuf,
    pub keys: PathBuf,
}

impl Default for CatalogPaths {
    fn default() -> Self {
        Self {
            dir: PathBuf::from(CATALOG_DIR),
            keys: PathBuf::from(RELEASE_KEYS),
        }
    }
}

impl CatalogPaths {
    fn envelope(&self) -> PathBuf {
        self.dir.join("applications.signed.json")
    }
    fn floor(&self) -> PathBuf {
        self.dir.join("applications.sequence")
    }
    fn artifacts(&self) -> PathBuf {
        self.dir.join("artifacts")
    }
}

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut pairs = vec![("stateChanged", json!(false))];
    if let Some(r) = reason {
        pairs.push(("reason", json!(r)));
    }
    xpanel_err_detail(code, message, &pairs)
}

fn invalid_catalog() -> XpanelError {
    unchanged(
        ErrorCode::Validation,
        "the signed application catalog is malformed or not current",
        Some("catalog_invalid"),
    )
}

fn invalid_artifact() -> XpanelError {
    unchanged(
        ErrorCode::Validation,
        "the file does not match the signed release",
        Some("application_artifact_invalid"),
    )
}

pub fn is_application_id(v: &str) -> bool {
    (1..=64).contains(&v.len())
        && v.as_bytes()[0].is_ascii_lowercase()
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn is_application_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            (1..=6).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        })
}

pub(crate) fn version_key(v: &str) -> [u32; 3] {
    let mut out = [0; 3];
    for (slot, part) in out.iter_mut().zip(v.split('.')) {
        *slot = part.parse().unwrap_or(0);
    }
    out
}

pub(crate) fn is_digest(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn exact(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

/// A strict `YYYY-MM-DDTHH:MM:SS.mmmZ` instant, in epoch milliseconds.
pub(crate) fn instant_ms(v: &Value) -> Option<i128> {
    let s = v.as_str()?;
    let b = s.as_bytes();
    let shape = b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let at = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    Some(at.unix_timestamp_nanos() / 1_000_000)
}

/// A product name shown as given: 1..=120 UTF-16 units, no control or bidi override characters.
fn is_title(v: &str) -> bool {
    (1..=120).contains(&v.encode_utf16().count())
        && !v.chars().any(|c| {
            c.is_control()
                || ('\u{2028}'..='\u{202e}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
                || c == '\u{feff}'
        })
}

fn js(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub minimum_panel_version: String,
    pub artifact: Descriptor,
}

#[derive(Clone, Debug)]
pub struct Application {
    pub id: String,
    pub name: String,
    pub releases: Vec<Release>,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub key_id: String,
    pub sequence: u64,
    pub issued_at: String,
    pub expires_at: String,
    pub revision: String,
    pub applications: Vec<Application>,
}

fn descriptor(v: &Value) -> Option<Descriptor> {
    let o = v
        .as_object()
        .filter(|o| exact(o, &["format", "sha256", "bytes"]))?;
    let sha = o["sha256"].as_str().filter(|s| is_digest(s))?;
    let bytes = o["bytes"]
        .as_u64()
        .filter(|b| (1..=ARTIFACT_MAX_BYTES).contains(b))?;
    (o["format"] == "xpanel-files-v1").then(|| Descriptor {
        sha256: sha.to_owned(),
        bytes,
    })
}

/// The catalog payload, which must be exactly its own canonical JSON (the publisher's
/// `JSON.stringify` order), so one digest never covers two readings.
fn parse_payload(payload: &str) -> Option<(u64, String, String, Vec<Application>)> {
    let raw: Value = serde_json::from_str(payload).ok()?;
    let o = raw.as_object().filter(|o| {
        exact(
            o,
            &[
                "schemaVersion",
                "sequence",
                "issuedAt",
                "expiresAt",
                "applications",
            ],
        )
    })?;
    let sequence = o["sequence"]
        .as_u64()
        .filter(|s| (1..=9_007_199_254_740_991).contains(s))?;
    instant_ms(&o["issuedAt"])?;
    instant_ms(&o["expiresAt"])?;
    let list = o["applications"]
        .as_array()
        .filter(|l| l.len() <= MAX_APPS)?;
    if o["schemaVersion"] != 1 {
        return None;
    }
    let mut previous = String::new();
    let mut apps = Vec::new();
    for raw in list {
        let a = raw
            .as_object()
            .filter(|a| exact(a, &["id", "name", "releases"]))?;
        let id = a["id"]
            .as_str()
            .filter(|id| is_application_id(id) && *id > previous.as_str())?;
        let name = a["name"].as_str().filter(|n| is_title(n))?;
        let rels = a["releases"]
            .as_array()
            .filter(|r| (1..=MAX_RELEASES).contains(&r.len()))?;
        let mut releases: Vec<Release> = Vec::new();
        for r in rels {
            let r = r
                .as_object()
                .filter(|r| exact(r, &["version", "minimumPanelVersion", "artifact"]))?;
            let version = r["version"]
                .as_str()
                .filter(|v| is_application_version(v))?;
            let minimum = r["minimumPanelVersion"]
                .as_str()
                .filter(|v| is_application_version(v))?;
            // Newest first, strictly descending.
            if releases
                .last()
                .is_some_and(|last| version_key(&last.version) <= version_key(version))
            {
                return None;
            }
            releases.push(Release {
                version: version.to_owned(),
                minimum_panel_version: minimum.to_owned(),
                artifact: descriptor(&r["artifact"])?,
            });
        }
        previous = id.to_owned();
        apps.push(Application {
            id: id.to_owned(),
            name: name.to_owned(),
            releases,
        });
    }
    let issued = o["issuedAt"].as_str()?.to_owned();
    let expires = o["expiresAt"].as_str()?.to_owned();
    let canonical = format!(
        r#"{{"schemaVersion":1,"sequence":{sequence},"issuedAt":{},"expiresAt":{},"applications":[{}]}}"#,
        js(&issued),
        js(&expires),
        apps.iter()
            .map(|a| format!(
                r#"{{"id":{},"name":{},"releases":[{}]}}"#,
                js(&a.id),
                js(&a.name),
                a.releases
                    .iter()
                    .map(|r| format!(
                        r#"{{"version":{},"minimumPanelVersion":{},"artifact":{{"format":"xpanel-files-v1","sha256":{},"bytes":{}}}}}"#,
                        js(&r.version),
                        js(&r.minimum_panel_version),
                        js(&r.artifact.sha256),
                        r.artifact.bytes
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    (canonical == payload).then_some((sequence, issued, expires, apps))
}

/// One trusted release signing key.
pub struct TrustKey {
    pub key_id: String,
    pub key: VerifyingKey,
}

/// `trust` of the view: `configured`, `missing` or `invalid`, with the usable Ed25519 keys.
pub struct Trust {
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub keys: Vec<TrustKey>,
}

/// Reads the release keyring. A keyring another user could write is refused, as is any
/// key that is not an Ed25519 public key.
pub fn read_trust(path: &Path) -> Trust {
    let bad = |reason| Trust {
        state: "invalid",
        reason: Some(reason),
        keys: Vec::new(),
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Trust {
                state: "missing",
                reason: Some("release_keys_unavailable"),
                keys: Vec::new(),
            };
        }
        Err(_) => return bad("release_keys_unreadable"),
    };
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != euid || meta.mode() & 0o022 != 0 || meta.len() > 64 * 1024 {
        return bad("release_keys_unsafe");
    }
    let Some(ring) = fs::read(path)
        .ok()
        .and_then(|b| {
            serde_json::from_slice::<xpanel_lifecycle::release::TrustedPublisherKeyring>(&b).ok()
        })
        .filter(|r| r.schema_version == 1 && (1..=8).contains(&r.keys.len()))
    else {
        return bad("release_keys_invalid");
    };
    let mut keys = Vec::new();
    for entry in &ring.keys {
        let Some(key) = (entry.algorithm == "ed25519")
            .then(|| VerifyingKey::from_public_key_pem(&entry.public_key).ok())
            .flatten()
        else {
            return bad("release_keys_invalid");
        };
        if keys.iter().any(|k: &TrustKey| k.key_id == entry.key_id) {
            return bad("release_keys_invalid");
        }
        keys.push(TrustKey {
            key_id: entry.key_id.clone(),
            key,
        });
    }
    Trust {
        state: "configured",
        reason: None,
        keys,
    }
}

fn read_floor(paths: &CatalogPaths) -> Result<u64> {
    read_floor_at(&paths.floor())
}

/// The highest accepted sequence kept at `path`; a missing record is 0.
pub(crate) fn read_floor_at(path: &Path) -> Result<u64> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let t = text.strip_suffix('\n').unwrap_or(&text);
            if t.is_empty()
                || t.len() > 15
                || !t.bytes().all(|b| b.is_ascii_digit())
                || (t.len() > 1 && t.starts_with('0'))
            {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "the catalog sequence record is invalid",
                    None,
                ));
            }
            Ok(t.parse().unwrap_or(0))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        Err(e) => Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("the catalog sequence could not be read: {e}"),
        )),
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let io = |e: std::io::Error| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("the catalog store could not be written: {e}"),
        )
    };
    let dir = path.parent().unwrap_or(Path::new("/"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(io)?;
    f.write_all(bytes).map_err(io)?;
    f.sync_all().map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}

/// Checks an envelope `{keyId,payload,signature}`: its shape, a trusted signer and an Ed25519
/// signature over `domain` + payload. Returns the signer and the payload.
pub(crate) fn verified_payload(
    text: &str,
    trust: &Trust,
    domain: &str,
    max_payload: usize,
    untrusted: &str,
    invalid_catalog: fn() -> XpanelError,
) -> Result<(String, String)> {
    if trust.state != "configured" || trust.keys.is_empty() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "no trusted release signing key is configured",
            Some("release_keys_unavailable"),
        ));
    }
    let env: Value = (text.len() <= ENVELOPE_MAX_BYTES)
        .then(|| serde_json::from_str(text).ok())
        .flatten()
        .ok_or_else(invalid_catalog)?;
    let o = env
        .as_object()
        .filter(|o| exact(o, &["keyId", "payload", "signature"]))
        .ok_or_else(invalid_catalog)?;
    let key_id = o["keyId"]
        .as_str()
        .filter(|k| {
            (1..=64).contains(&k.len())
                && k.as_bytes()[0].is_ascii_lowercase()
                && k.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
        })
        .ok_or_else(invalid_catalog)?;
    let payload = o["payload"]
        .as_str()
        .filter(|p| p.len() <= max_payload)
        .ok_or_else(invalid_catalog)?;
    let signature = o["signature"]
        .as_str()
        .filter(|s| s.len() == 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .ok_or_else(invalid_catalog)?;
    let trusted = trust
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Forbidden,
                untrusted,
                Some("catalog_signer_untrusted"),
            )
        })?;
    let mut signed = domain.as_bytes().to_vec();
    signed.extend_from_slice(payload.as_bytes());
    trusted
        .key
        .verify_strict(&signed, &Signature::from_bytes(&signature))
        .map_err(|_| invalid_catalog())?;
    Ok((key_id.to_owned(), payload.to_owned()))
}

/// Verifies an envelope `{keyId,payload,signature}` against the trusted keys, the sequence
/// floor and the clock. `allow_expired` serves removals only.
pub fn verify_envelope(
    text: &str,
    trust: &Trust,
    floor: u64,
    now_ms: i128,
    allow_expired: bool,
) -> Result<Catalog> {
    let (key_id, payload) = verified_payload(
        text,
        trust,
        SIGNING_DOMAIN,
        PAYLOAD_MAX_BYTES,
        "the application catalog signer is not trusted",
        invalid_catalog,
    )?;
    let payload = payload.as_str();
    let (sequence, issued_at, expires_at, applications) =
        parse_payload(payload).ok_or_else(invalid_catalog)?;
    let issued = instant_ms(&json!(issued_at)).ok_or_else(invalid_catalog)?;
    let expires = instant_ms(&json!(expires_at)).ok_or_else(invalid_catalog)?;
    if sequence < floor
        || issued > now_ms + FUTURE_SKEW_MS
        || (!allow_expired && expires <= now_ms)
        || expires <= issued
        || expires - issued > LIFETIME_MS
    {
        return Err(invalid_catalog());
    }
    Ok(Catalog {
        key_id: key_id.to_owned(),
        sequence,
        issued_at,
        expires_at,
        revision: sha256_hex(payload.as_bytes()),
        applications,
    })
}

pub(crate) fn now_ms() -> i128 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000
}

/// The stored catalog, verified now; raises the floor when the stored sequence is above it.
pub fn stored_catalog(paths: &CatalogPaths) -> Result<Catalog> {
    read_stored(paths, false)
}

/// The stored catalog, still signed and above the floor but possibly expired: only a removal
/// may use it, since it reads nothing from the catalog.
pub fn removal_catalog(paths: &CatalogPaths) -> Result<Catalog> {
    read_stored(paths, true)
}

fn read_stored(paths: &CatalogPaths, allow_expired: bool) -> Result<Catalog> {
    let text = match fs::read_to_string(paths.envelope()) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "no signed application catalog is configured on this server",
                Some("application_catalog_unavailable"),
            ));
        }
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("the stored catalog could not be read: {e}"),
            ));
        }
    };
    let floor = read_floor(paths)?;
    let catalog = verify_envelope(
        &text,
        &read_trust(&paths.keys),
        floor,
        now_ms(),
        allow_expired,
    )?;
    if catalog.sequence > floor {
        write_atomic(&paths.floor(), format!("{}\n", catalog.sequence).as_bytes())?;
    }
    Ok(catalog)
}

/// Verifies a new envelope, then stores it, then raises the floor: a failed write keeps the
/// stored catalog readable.
pub fn import_catalog(paths: &CatalogPaths, text: &str) -> Result<Catalog> {
    if text.len() > ENVELOPE_MAX_BYTES {
        return Err(unchanged(
            ErrorCode::Validation,
            "the signed catalog is too large",
            None,
        ));
    }
    let floor = read_floor(paths)?;
    let catalog = verify_envelope(text, &read_trust(&paths.keys), floor, now_ms(), false)?;
    write_atomic(&paths.envelope(), text.as_bytes())?;
    if catalog.sequence > floor {
        write_atomic(&paths.floor(), format!("{}\n", catalog.sequence).as_bytes())?;
    }
    Ok(catalog)
}

fn reason_of(e: &XpanelError) -> String {
    match e.detail.get("reason").and_then(Value::as_str) {
        Some(r) => r.to_owned(),
        None if e.code == ErrorCode::Forbidden => "catalog_signer_untrusted".to_owned(),
        None if e.code == ErrorCode::Validation => "catalog_invalid".to_owned(),
        None => "application_catalog_unverified".to_owned(),
    }
}

fn unread(reason: &str) -> Value {
    json!({
        "state": "unavailable", "reason": reason, "keyId": null, "sequence": null,
        "issuedAt": null, "expiresAt": null, "revision": null, "applications": [],
    })
}

pub(crate) fn stored_path(paths: &CatalogPaths, sha256: &str) -> PathBuf {
    paths.artifacts().join(sha256)
}

/// `GET /host/site-software`: `{ trust, catalog }`.
pub fn view(paths: &CatalogPaths) -> Value {
    let trust = read_trust(&paths.keys);
    let catalog = match stored_catalog(paths) {
        Ok(c) => json!({
            "state": "read", "reason": null, "keyId": c.key_id, "sequence": c.sequence,
            "issuedAt": c.issued_at, "expiresAt": c.expires_at, "revision": c.revision,
            "applications": c.applications.iter().map(|a| json!({
                "id": a.id,
                "name": a.name,
                "versions": a.releases.iter().map(|r| r.version.clone()).collect::<Vec<_>>(),
                "stored": a.releases.iter()
                    .filter(|r| stored_path(paths, &r.artifact.sha256).is_file())
                    .map(|r| r.version.clone())
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }),
        Err(e) => unread(&reason_of(&e)),
    };
    json!({
        "trust": {
            "state": trust.state,
            "keyIds": trust.keys.iter().map(|k| k.key_id.clone()).collect::<Vec<_>>(),
            "reason": trust.reason,
        },
        "catalog": catalog,
    })
}

/// `POST /host/site-software/import` with exactly `{ envelope }`. A refused catalog is a
/// verification result with its reason, not a transport failure.
pub fn import(paths: &CatalogPaths, body: &Value) -> Result<Value> {
    let envelope = body
        .as_object()
        .filter(|o| exact(o, &["envelope"]))
        .and_then(|o| o["envelope"].as_str())
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "exactly one signed catalog envelope is required",
                None,
            )
        })?;
    let (outcome, reason) = match import_catalog(paths, envelope) {
        Ok(_) => ("imported", Value::Null),
        Err(e) if e.detail.get("stateChanged") == Some(&json!(false)) => {
            ("refused", json!(reason_of(&e)))
        }
        Err(e) => return Err(e),
    };
    let mut out = view(paths);
    out["outcome"] = json!(outcome);
    out["reason"] = reason;
    Ok(out)
}

pub(crate) fn is_artifact_path(p: &str) -> bool {
    (1..=PATH_MAX).contains(&p.len())
        && p.split('/').all(|part| {
            (1..=64).contains(&part.len())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && ![".", "..", ".git", ".ssh", ".secrets"]
                    .contains(&part.to_ascii_lowercase().as_str())
        })
}

/// Refuses a path that aliases an earlier one, or uses a file as a directory, even on a
/// case-folding file system.
#[derive(Default)]
struct PathTracker {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl PathTracker {
    fn fresh(&mut self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        let parts: Vec<&str> = lower.split('/').collect();
        let parents: Vec<String> = (1..parts.len()).map(|i| parts[..i].join("/")).collect();
        if self.files.contains(&lower)
            || self.dirs.contains(&lower)
            || parents.iter().any(|p| self.files.contains(p))
        {
            return false;
        }
        self.files.insert(lower);
        self.dirs.extend(parents);
        true
    }
}

/// One file of a verified release and where its bytes start in the release file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub offset: u64,
}

/// A verified release: its files in header order, whether it asks for a database, and the
/// `(path, template)` of the config the panel renders for it.
#[derive(Clone, Debug)]
pub struct Artifact {
    pub files: Vec<ArtifactFile>,
    pub database: bool,
    pub config: Option<(String, String)>,
}

/// Verifies a stored candidate against its signed descriptor: one canonical JSON header line,
/// then the file bytes in header order, read as a stream so a large release never sits in
/// memory.
pub fn verify_artifact(
    path: &Path,
    d: &Descriptor,
    app_id: &str,
    version: &str,
) -> Result<Artifact> {
    let file = File::open(path).map_err(|_| invalid_artifact())?;
    if file.metadata().map(|m| m.len()).ok() != Some(d.bytes) {
        return Err(invalid_artifact());
    }
    let mut whole = Sha256::new();
    let mut reader = BufReader::new(file);
    let mut header = Vec::new();
    loop {
        let mut b = [0u8; 1];
        reader.read_exact(&mut b).map_err(|_| invalid_artifact())?;
        whole.update(b);
        if b[0] == b'\n' {
            break;
        }
        header.push(b[0]);
        if header.len() > HEADER_MAX_BYTES {
            return Err(invalid_artifact());
        }
    }
    let text = std::str::from_utf8(&header).map_err(|_| invalid_artifact())?;
    let h: Value = serde_json::from_str(text).map_err(|_| invalid_artifact())?;
    let o = h
        .as_object()
        .filter(|o| exact(o, &["schemaVersion", "appId", "version", "setup", "files"]))
        .filter(|o| o["schemaVersion"] == 1 && o["appId"] == app_id && o["version"] == version)
        .ok_or_else(invalid_artifact)?;
    let files = o["files"]
        .as_array()
        .filter(|f| (1..=MAX_FILES).contains(&f.len()))
        .ok_or_else(invalid_artifact)?;
    let mut tracker = PathTracker::default();
    let mut previous = String::new();
    let mut sizes = std::collections::HashMap::new();
    let mut listed = Vec::new();
    let mut rows = Vec::new();
    let mut offset = header.len() as u64 + 1;
    let mut buf = vec![0u8; 64 * 1024];
    for raw in files {
        let f = raw
            .as_object()
            .filter(|f| exact(f, &["path", "sha256", "bytes", "mode"]))
            .ok_or_else(invalid_artifact)?;
        let p = f["path"].as_str().unwrap_or_default();
        let sha = f["sha256"].as_str().unwrap_or_default();
        let bytes = f["bytes"].as_u64().ok_or_else(invalid_artifact)?;
        if !is_artifact_path(p)
            || p <= previous.as_str()
            || !tracker.fresh(p)
            || !is_digest(sha)
            || bytes > FILE_MAX_BYTES
            || f["mode"] != "0644"
        {
            return Err(invalid_artifact());
        }
        let mut one = Sha256::new();
        let mut left = bytes;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            reader
                .read_exact(&mut buf[..n])
                .map_err(|_| invalid_artifact())?;
            one.update(&buf[..n]);
            whole.update(&buf[..n]);
            left -= n as u64;
        }
        if hex::encode(one.finalize()) != sha {
            return Err(invalid_artifact());
        }
        previous = p.to_owned();
        sizes.insert(p.to_owned(), bytes);
        rows.push(ArtifactFile {
            path: p.to_owned(),
            sha256: sha.to_owned(),
            bytes,
            offset,
        });
        offset += bytes;
        listed.push(format!(
            r#"{{"path":{},"sha256":{},"bytes":{bytes},"mode":"0644"}}"#,
            js(p),
            js(sha)
        ));
    }
    if reader.read(&mut buf[..1]).map_err(|_| invalid_artifact())? != 0
        || hex::encode(whole.finalize()) != d.sha256
    {
        return Err(invalid_artifact());
    }
    let setup = o["setup"]
        .as_object()
        .filter(|s| exact(s, &["database", "config"]))
        .ok_or_else(invalid_artifact)?;
    let database = setup["database"].as_bool().ok_or_else(invalid_artifact)?;
    let mut config_paths = None;
    let config = match &setup["config"] {
        Value::Null => "null".to_owned(),
        Value::Object(c) if exact(c, &["path", "template"]) => {
            let (cp, tp) = (
                c["path"].as_str().unwrap_or_default(),
                c["template"].as_str().unwrap_or_default(),
            );
            // The rendered config belongs to the site owner, so it is never also a managed file.
            if !is_artifact_path(cp)
                || !is_artifact_path(tp)
                || !tracker.fresh(cp)
                || sizes.get(tp).is_none_or(|s| *s > TEMPLATE_MAX_BYTES)
            {
                return Err(invalid_artifact());
            }
            config_paths = Some((cp.to_owned(), tp.to_owned()));
            format!(r#"{{"path":{},"template":{}}}"#, js(cp), js(tp))
        }
        _ => return Err(invalid_artifact()),
    };
    let canonical = format!(
        r#"{{"schemaVersion":1,"appId":{},"version":{},"setup":{{"database":{database},"config":{config}}},"files":[{}]}}"#,
        js(app_id),
        js(version),
        listed.join(",")
    );
    (canonical == text)
        .then_some(Artifact {
            files: rows,
            database,
            config: config_paths,
        })
        .ok_or_else(invalid_artifact)
}

/// Whether the stored release at `path` asks for a database, from its header line alone: a
/// request answers this at once, and only [`verify_artifact`] makes the release trusted.
pub fn stored_needs_database(path: &Path) -> Result<bool> {
    let file = File::open(path).map_err(|_| invalid_artifact())?;
    let mut line = Vec::new();
    BufReader::new(file)
        .take(HEADER_MAX_BYTES as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(|_| invalid_artifact())?;
    let header: Value = line
        .strip_suffix(b"\n")
        .and_then(|h| serde_json::from_slice(h).ok())
        .ok_or_else(invalid_artifact)?;
    header["setup"]["database"]
        .as_bool()
        .ok_or_else(invalid_artifact)
}

/// `POST /host/site-software/artifacts` with exactly `{ appId, version, offset, contentBase64 }`.
/// Offset 0 starts over; the last chunk verifies the release before it enters the store.
pub fn receive_artifact(paths: &CatalogPaths, body: &Value) -> Result<Value> {
    let bad = || {
        unchanged(
            ErrorCode::Validation,
            "one application release, offset and chunk are required",
            None,
        )
    };
    let o = body
        .as_object()
        .filter(|o| exact(o, &["appId", "version", "offset", "contentBase64"]))
        .ok_or_else(bad)?;
    let app_id = o["appId"]
        .as_str()
        .filter(|a| is_application_id(a))
        .ok_or_else(bad)?;
    let version = o["version"]
        .as_str()
        .filter(|v| is_application_version(v))
        .ok_or_else(bad)?;
    let offset = o["offset"].as_u64().ok_or_else(bad)?;
    let encoded = o["contentBase64"].as_str().ok_or_else(bad)?;
    let chunk = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
        .filter(|c| !c.is_empty() && base64::engine::general_purpose::STANDARD.encode(c) == encoded)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "the chunk is not canonical base64",
                None,
            )
        })?;
    let catalog = stored_catalog(paths)?;
    let d = catalog
        .applications
        .iter()
        .find(|a| a.id == app_id)
        .and_then(|a| a.releases.iter().find(|r| r.version == version))
        .map(|r| r.artifact.clone())
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the application release is not in the signed catalog",
                Some("application_not_in_catalog"),
            )
        })?;
    let io = |e: std::io::Error| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("the release store could not be written: {e}"),
        )
    };
    let done = json!({ "received": d.bytes, "complete": true, "bytes": d.bytes });
    let final_path = stored_path(paths, &d.sha256);
    if final_path.is_file() {
        return Ok(done);
    }
    let part = final_path.with_extension("part");
    if offset == 0 {
        match fs::remove_file(&part) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(io(e)),
            _ => {}
        }
    }
    let received = match fs::symlink_metadata(&part) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return Err(invalid_artifact()),
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(io(e)),
    };
    if offset != received {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the upload offset does not match what was received",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("application_artifact_offset")),
                ("received", json!(received)),
            ],
        ));
    }
    let end = offset + chunk.len() as u64;
    if end > d.bytes || chunk.len() > CHUNK_BYTES {
        return Err(unchanged(
            ErrorCode::Validation,
            "the upload is larger than the signed release",
            None,
        ));
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(paths.artifacts())
        .map_err(io)?;
    let mut f = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)
        .map_err(io)?;
    f.write_all(&chunk).map_err(io)?;
    f.sync_all().map_err(io)?;
    if end < d.bytes {
        return Ok(json!({ "received": end, "complete": false, "bytes": d.bytes }));
    }
    if let Err(e) = verify_artifact(&part, &d, app_id, version) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, &final_path).map_err(io)?;
    Ok(done)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ed25519_dalek::pkcs8::EncodePublicKey;
    use ed25519_dalek::{Signer, SigningKey};

    pub(crate) fn signer() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    /// A keyring holding `signer()` as `rel-1`, mode 0644.
    pub(crate) fn sandbox() -> (crate::test_dir::TestDir, CatalogPaths) {
        let dir = crate::test_dir::TestDir::new("xpanel-sw");
        let keys = dir.join("release-keys.json");
        let pem = signer()
            .verifying_key()
            .to_public_key_pem(Default::default())
            .unwrap();
        fs::write(
            &keys,
            json!({ "schemaVersion": 1, "keys": [{ "keyId": "rel-1", "algorithm": "ed25519", "publicKey": pem }] })
                .to_string(),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o644)).unwrap();
        let paths = CatalogPaths {
            dir: dir.join("catalog"),
            keys,
        };
        (dir, paths)
    }

    pub(crate) fn bundle() -> Vec<u8> {
        let content = b"<?php echo 1;\n";
        let header = format!(
            r#"{{"schemaVersion":1,"appId":"demo","version":"1.2.0","setup":{{"database":false,"config":null}},"files":[{{"path":"index.php","sha256":"{}","bytes":{},"mode":"0644"}}]}}"#,
            sha256_hex(content),
            content.len()
        );
        let mut out = header.into_bytes();
        out.push(b'\n');
        out.extend_from_slice(content);
        out
    }

    pub(crate) fn envelope(sequence: u64, artifact: &[u8]) -> String {
        let now = time::OffsetDateTime::now_utc();
        let fmt = |t: time::OffsetDateTime| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        };
        let payload = format!(
            r#"{{"schemaVersion":1,"sequence":{sequence},"issuedAt":"{}","expiresAt":"{}","applications":[{{"id":"demo","name":"Demo CMS","releases":[{{"version":"1.2.0","minimumPanelVersion":"0.1.0","artifact":{{"format":"xpanel-files-v1","sha256":"{}","bytes":{}}}}}]}}]}}"#,
            fmt(now - time::Duration::minutes(1)),
            fmt(now + time::Duration::days(7)),
            sha256_hex(artifact),
            artifact.len()
        );
        let mut signed = SIGNING_DOMAIN.as_bytes().to_vec();
        signed.extend_from_slice(payload.as_bytes());
        let sig = hex::encode(signer().sign(&signed).to_bytes());
        json!({ "keyId": "rel-1", "payload": payload, "signature": sig }).to_string()
    }

    #[test]
    fn import_verifies_signature_stores_envelope_and_raises_floor() {
        let (_d, paths) = sandbox();
        let art = bundle();
        let out = import(&paths, &json!({ "envelope": envelope(3, &art) })).unwrap();
        assert_eq!(out["outcome"], "imported", "{out}");
        assert_eq!(out["trust"]["state"], "configured");
        assert_eq!(out["trust"]["keyIds"], json!(["rel-1"]));
        assert_eq!(out["catalog"]["state"], "read");
        assert_eq!(out["catalog"]["sequence"], 3);
        assert_eq!(
            out["catalog"]["applications"][0]["versions"],
            json!(["1.2.0"])
        );
        assert_eq!(out["catalog"]["applications"][0]["stored"], json!([]));
        assert_eq!(fs::read_to_string(paths.floor()).unwrap(), "3\n");
        let mode = fs::metadata(paths.envelope()).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // An older sequence is a rollback and is refused; the stored catalog stays.
        let old = import(&paths, &json!({ "envelope": envelope(2, &art) })).unwrap();
        assert_eq!(
            (old["outcome"].as_str(), old["reason"].as_str()),
            (Some("refused"), Some("catalog_invalid"))
        );
        assert_eq!(old["catalog"]["sequence"], 3);

        // A tampered payload fails the signature.
        let mut env: Value = serde_json::from_str(&envelope(4, &art)).unwrap();
        env["payload"] = json!(
            env["payload"]
                .as_str()
                .unwrap()
                .replace("Demo CMS", "Evil CMS")
        );
        let bad = import(&paths, &json!({ "envelope": env.to_string() })).unwrap();
        assert_eq!(bad["outcome"], "refused");

        // An unknown signer is untrusted.
        let mut env: Value = serde_json::from_str(&envelope(5, &art)).unwrap();
        env["keyId"] = json!("rel-9");
        let other = import(&paths, &json!({ "envelope": env.to_string() })).unwrap();
        assert_eq!(other["reason"], "catalog_signer_untrusted");
    }

    #[test]
    fn missing_or_writable_keyring_is_not_trusted() {
        let (_d, paths) = sandbox();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&paths.keys, fs::Permissions::from_mode(0o664)).unwrap();
        let t = read_trust(&paths.keys);
        assert_eq!(
            (t.state, t.reason),
            ("invalid", Some("release_keys_unsafe"))
        );
        fs::remove_file(&paths.keys).unwrap();
        let v = view(&paths);
        assert_eq!(v["trust"]["state"], "missing");
        assert_eq!(v["catalog"]["reason"], "application_catalog_unavailable");
        let refused = import(&paths, &json!({ "envelope": envelope(1, &bundle()) })).unwrap();
        assert_eq!(refused["reason"], "release_keys_unavailable");
        assert!(!paths.envelope().exists());
    }

    #[test]
    fn chunked_release_is_verified_before_it_enters_the_store() {
        let (_d, paths) = sandbox();
        let art = bundle();
        import(&paths, &json!({ "envelope": envelope(1, &art) })).unwrap();
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let first = receive_artifact(
            &paths,
            &json!({ "appId": "demo", "version": "1.2.0", "offset": 0, "contentBase64": b64(&art[..10]) }),
        )
        .unwrap();
        assert_eq!(
            first,
            json!({ "received": 10, "complete": false, "bytes": art.len() })
        );
        let gap = receive_artifact(
            &paths,
            &json!({ "appId": "demo", "version": "1.2.0", "offset": 20, "contentBase64": b64(&art[20..]) }),
        )
        .unwrap_err();
        assert_eq!(
            (gap.code, gap.detail["received"].clone()),
            (ErrorCode::Conflict, json!(10))
        );
        let last = receive_artifact(
            &paths,
            &json!({ "appId": "demo", "version": "1.2.0", "offset": 10, "contentBase64": b64(&art[10..]) }),
        )
        .unwrap();
        assert_eq!(last["complete"], true);
        let stored = paths.artifacts().join(sha256_hex(&art));
        assert_eq!(fs::read(&stored).unwrap(), art);
        assert_eq!(fs::metadata(&stored).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            view(&paths)["catalog"]["applications"][0]["stored"],
            json!(["1.2.0"])
        );

        let missing = receive_artifact(
            &paths,
            &json!({ "appId": "other", "version": "1.0.0", "offset": 0, "contentBase64": b64(b"x") }),
        )
        .unwrap_err();
        assert_eq!(missing.detail["reason"], "application_not_in_catalog");
    }

    #[test]
    fn bundle_with_wrong_bytes_is_discarded() {
        let (_d, paths) = sandbox();
        let mut art = bundle();
        import(&paths, &json!({ "envelope": envelope(1, &art) })).unwrap();
        let n = art.len();
        art[n - 2] ^= 1;
        let e = receive_artifact(
            &paths,
            &json!({ "appId": "demo", "version": "1.2.0", "offset": 0,
                "contentBase64": base64::engine::general_purpose::STANDARD.encode(&art) }),
        )
        .unwrap_err();
        assert_eq!(e.detail["reason"], "application_artifact_invalid");
        assert_eq!(fs::read_dir(paths.artifacts()).unwrap().count(), 0);
    }

    #[test]
    fn artifact_paths_refuse_aliases_and_traversal() {
        let mut t = PathTracker::default();
        assert!(t.fresh("a/b.php"));
        assert!(!t.fresh("A/B.php"));
        assert!(!t.fresh("a/b.php/c"));
        assert!(!t.fresh("a"));
        assert!(!is_artifact_path("../x"));
        assert!(!is_artifact_path(".git/config"));
        assert!(is_application_version("10.0.1") && !is_application_version("01.0.0"));
    }
}
