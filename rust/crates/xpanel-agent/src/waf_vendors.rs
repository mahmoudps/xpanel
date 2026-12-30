//! Rule sets of other vendors for the edge ModSecurity. A vendor publishes a small metadata file
//! that pins one archive by its digest; nothing of an archive is written until all of it passed.
//! Both the cPanel `meta_<vendor>.yaml` and the panel's own JSON document are read.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::web::{MODSEC_VENDOR_DIR, modsec_rule_ids, modsec_rule_problem, modsec_rule_text};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::host_call::{self as call, HostCall, argv, invalid, refused, revision, saved};
use crate::owasp_rules;
use crate::ports::{LiveEventScope, now_iso_millis_utc};
use crate::routes::AgentAppState;

pub(crate) const FILE: &str = "security-tools/waf-vendors.json";
const METADATA_MAX: u64 = 64 * 1024;
const ARCHIVE_MAX: u64 = 32 * 1024 * 1024;
const UNPACKED_MAX: u64 = 128 * 1024 * 1024;
const FILES_MAX: usize = 512;
const VENDORS_MAX: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Vendors {
    #[serde(default)]
    pub crs_disabled_files: Vec<String>,
    #[serde(default)]
    pub vendors: Vec<Vendor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Vendor {
    pub id: String,
    name: String,
    description: String,
    #[serde(default)]
    docs_url: Option<String>,
    #[serde(default)]
    metadata_url: String,
    #[serde(default)]
    pub archive_sha256: String,
    /// The digest a cPanel vendor pins; the nightly update compares it.
    #[serde(default)]
    archive_sha512: String,
    version: String,
    pub enabled: bool,
    auto_update: bool,
    pub disabled_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    id: String,
    name: String,
    description: String,
    docs_url: Option<String>,
    version: String,
    archive_url: String,
    digest: String,
    /// The one top directory a cPanel archive must hold.
    #[serde(skip)]
    directory: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/waf-vendors";
    Router::new()
        .route(BASE, call::get(view).merge(call::put(update)))
        .route(&format!("{BASE}/preview"), call::post(preview))
        .route(&format!("{BASE}/install"), call::post(install))
        .route(&format!("{BASE}/remove"), call::post(remove))
}

impl Vendors {
    /// The shipped OWASP rules stay out as a whole when their first file is left out, whatever
    /// names an earlier edition had, and while a vendor's edition of the same rules is on: the
    /// engine starts with one of them only.
    pub(crate) fn settled(mut self, probe: &dyn crate::waf::Probe) -> Self {
        let first = owasp_rules::FIRST_FILE.to_owned();
        let elsewhere = self.vendors.iter().any(|v| {
            v.enabled
                && !v.disabled_files.contains(&first)
                && probe
                    .rule_files(&format!("{MODSEC_VENDOR_DIR}/{}", v.id))
                    .contains(&first)
        });
        if elsewhere || self.crs_disabled_files.contains(&first) {
            self.crs_disabled_files = owasp_rules::rule_files();
        }
        self
    }
}

fn load(state: &AgentAppState) -> Result<Vendors> {
    let saved: Vendors = saved(state, FILE)?.unwrap_or_default();
    Ok(saved.settled(&crate::waf::HostProbe))
}

pub(crate) fn rule_files(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".conf") && is_file_name(name))
        .collect();
    // The load order: `crs-setup.conf` has to come before the `REQUEST-` files that read it.
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names
}

/// The rule texts of every set that loads, the shipped one first as `crs`.
fn active_sets(all: &Vendors) -> Vec<(String, Vec<String>)> {
    let shipped = if all
        .crs_disabled_files
        .contains(&owasp_rules::rule_files()[0])
    {
        Vec::new()
    } else {
        owasp_rules::texts().map(str::to_owned).collect()
    };
    let vendors = all.vendors.iter().filter(|v| v.enabled).map(|v| {
        let directory = Path::new(MODSEC_VENDOR_DIR).join(&v.id);
        let texts = rule_files(&directory)
            .into_iter()
            .filter(|name| !v.disabled_files.contains(name))
            .filter_map(|name| std::fs::read_to_string(directory.join(name)).ok())
            .collect();
        (v.id.clone(), texts)
    });
    std::iter::once(("crs".to_owned(), shipped))
        .chain(vendors)
        .collect()
}

/// The engine refuses to start when two rules have one number, so two editions of one rule set
/// cannot be on together. The refusal names them.
fn refuse_overlap(sets: &[(String, Vec<String>)]) -> Result<()> {
    let mut owner: BTreeMap<u32, &str> = BTreeMap::new();
    for (id, texts) in sets {
        for text in texts {
            for number in modsec_rule_ids(text) {
                let first = *owner.entry(number).or_insert(id);
                if first != id {
                    let mut e = refused(
                        ErrorCode::Conflict,
                        "rule_sets_overlap",
                        "two rule sets use the same rule numbers; turn one of them off first",
                    );
                    e.detail.insert("sets".to_owned(), json!([first, id]));
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// The engine protects nothing until the sites' configuration turns it on, so its installation ends
/// here. A rule set the operator added stays on: the packaged one starts off when both use the same
/// rule numbers.
pub(crate) async fn start_engine(
    state: &AgentAppState,
    actor: &str,
) -> std::result::Result<(), String> {
    let mut all = load(state).map_err(|e| e.message)?;
    if refuse_overlap(&active_sets(&all)).is_err() {
        all.crs_disabled_files = owasp_rules::rule_files();
        call::save(state, FILE, &all).map_err(|e| e.message)?;
    }
    state
        .reconciler
        .reconcile_async(false, actor, LiveEventScope::default())
        .await
        .map(|_| ())
        .map_err(|e| e.message)
}

fn shown(all: &Vendors) -> Value {
    let files: BTreeMap<&str, Vec<String>> = all
        .vendors
        .iter()
        .map(|v| {
            let names = rule_files(&Path::new(MODSEC_VENDOR_DIR).join(&v.id));
            (v.id.as_str(), names)
        })
        .collect();
    json!({
        "revision": revision(all),
        "policy": all,
        "files": files,
        "crsFiles": owasp_rules::rule_files(),
        "crsVersion": owasp_rules::VERSION,
        "observedAt": now_iso_millis_utc(),
    })
}

async fn view(op: HostCall) -> Result<Value> {
    Ok(shown(&load(&op.state)?))
}

/// Switches: what is on, what updates by itself, and which files stay out. What a vendor is, and
/// its digest, only change by an install.
async fn update(op: HostCall) -> Result<Value> {
    let previous = load(&op.state)?;
    let sent: Vendors = op.policy(&previous)?;
    let files =
        |names: &[String]| names.len() <= FILES_MAX && names.iter().all(|n| is_file_name(n));
    let mut next = previous.clone();
    if sent.vendors.len() != next.vendors.len()
        || !files(&sent.crs_disabled_files)
        || !sent.vendors.iter().all(|v| files(&v.disabled_files))
    {
        return Err(not_valid());
    }
    next.crs_disabled_files = sent.crs_disabled_files;
    for vendor in &mut next.vendors {
        let sent = sent.vendors.iter().find(|v| v.id == vendor.id);
        let sent = sent.ok_or_else(not_valid)?;
        vendor.enabled = sent.enabled;
        vendor.auto_update = sent.auto_update;
        vendor.disabled_files = sent.disabled_files.clone();
    }
    refuse_overlap(&active_sets(&next))?;
    op.save_and_apply(FILE, &previous, &next).await?;
    Ok(shown(&next))
}

fn not_valid() -> XpanelError {
    invalid(
        "settings_invalid",
        "these settings are not complete or not valid",
    )
}

fn bad_metadata() -> XpanelError {
    invalid(
        "vendor_metadata",
        "the vendor metadata is not in a supported format",
    )
}

fn bad_archive(reason: &str) -> XpanelError {
    invalid(reason, "the vendor archive cannot be used")
}

fn is_file_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_vendor_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn https(url: &str) -> Option<url::Url> {
    let parsed = url::Url::parse(url).ok()?;
    let plain = url.len() <= 512
        && parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none();
    (plain && parsed.host_str().is_some()).then_some(parsed)
}

fn plain(text: &str, max: usize) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).take(max).collect();
    text.trim().to_owned()
}

/// `section: { field: text }` of a cPanel vendor file: two levels of plain or quoted text.
/// shortcut: other YAML (lists, block text) reads as no value; add a YAML reader when a vendor
/// needs one.
fn yaml_sections(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let unquoted = |raw: &str| {
        let raw = raw.trim();
        let inner = ['"', '\'']
            .iter()
            .find_map(|q| raw.strip_prefix(*q)?.strip_suffix(*q));
        inner.unwrap_or(raw).to_owned()
    };
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim_start().starts_with('#') {
            continue;
        }
        if key.starts_with(char::is_whitespace) {
            if let Some(section) = sections.get_mut(&current) {
                section.insert(unquoted(key), unquoted(value));
            }
        } else {
            current = unquoted(key);
            sections.entry(current.clone()).or_default();
        }
    }
    sections
}

fn version_key(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

fn hex_digest(text: &str, length: usize) -> Result<String> {
    if text.len() != length || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "vendor_digest",
            "the vendor metadata does not pin its archive with a SHA digest",
        ));
    }
    Ok(text.to_ascii_lowercase())
}

/// A cPanel vendor file lists one release per ModSecurity version. The newest is read, because
/// the rule check and the web server's own test decide whether its rules load here. MD5 is no pin.
fn parse_cpanel(text: &str, url: &url::Url) -> Result<Metadata> {
    let name = url.path().rsplit('/').next().unwrap_or("");
    let directory = name
        .strip_prefix("meta_")
        .and_then(|n| n.strip_suffix(".yaml"))
        .ok_or_else(bad_metadata)?;
    let sections = yaml_sections(text);
    let attributes = sections.get("attributes").ok_or_else(bad_metadata)?;
    let newest = sections
        .iter()
        .filter_map(|(key, release)| Some((version_key(key)?, key, release)))
        .max_by(|a, b| a.0.cmp(&b.0));
    let (_, version, release) = newest.ok_or_else(bad_metadata)?;
    let field = |of: &BTreeMap<String, String>, key: &str| of.get(key).cloned().unwrap_or_default();
    let distribution = plain(&field(release, "distribution"), 32);
    finish(Metadata {
        id: directory.to_ascii_lowercase(),
        name: plain(&field(attributes, "name"), 128),
        description: plain(&field(attributes, "description"), 512),
        docs_url: https(&field(attributes, "vendor_url")).map(String::from),
        version: if distribution.is_empty() {
            version.clone()
        } else {
            distribution
        },
        // The published files still name their archive over plain HTTP. The same server has it on
        // HTTPS, and the digest pins the content.
        archive_url: field(release, "url").replacen("http://", "https://", 1),
        digest: hex_digest(&field(release, "SHA512"), 128)?,
        directory: Some(directory.to_owned()),
    })
}

fn parse_json(text: &str) -> Result<Metadata> {
    let raw: Value = serde_json::from_str(text).map_err(|_| bad_metadata())?;
    let field = |name: &str| raw[name].as_str().unwrap_or("");
    if field("format") != "xpanel-waf-vendor/1" {
        return Err(bad_metadata());
    }
    finish(Metadata {
        id: field("id").to_owned(),
        name: plain(field("name"), 128),
        description: plain(field("description"), 512),
        docs_url: https(field("docsUrl")).map(String::from),
        version: plain(field("version"), 32),
        archive_url: field("archiveUrl").to_owned(),
        digest: hex_digest(field("archiveSha256"), 64)?,
        directory: None,
    })
}

fn finish(metadata: Metadata) -> Result<Metadata> {
    let complete = is_vendor_id(&metadata.id)
        && !metadata.name.is_empty()
        && !metadata.version.is_empty()
        && https(&metadata.archive_url).is_some();
    complete.then_some(metadata).ok_or_else(bad_metadata)
}

/// HTTPS from a public address, without a redirect: the request runs as root for a saved URL.
pub(crate) async fn fetch(url: &str, max: u64) -> Result<Vec<u8>> {
    let target = https(url).ok_or_else(|| invalid("vendor_url", "an https address is required"))?;
    let host = target.host_str().unwrap_or("").to_owned();
    let port = target.port_or_known_default().unwrap_or(443);
    let found: Vec<std::net::IpAddr> =
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
            .await
            .map(|all| all.map(|a| a.ip()).collect())
            .unwrap_or_default();
    let public = |ip: &std::net::IpAddr| xpanel_core::validation::is_public_ip(&ip.to_string());
    let Some(address) = found.first().filter(|_| found.iter().all(public)) else {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "vendor_address",
            "the vendor address is not a public address",
        ));
    };
    let directory = tempdir()?;
    let output = directory.0.join("download");
    let shown = match address {
        std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        std::net::IpAddr::V4(v4) => v4.to_string(),
    };
    // The address that was checked is the one that is asked.
    let command = argv([
        "/usr/bin/curl",
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--noproxy",
        "*",
        "--proto",
        "=https",
        "--max-time",
        "60",
        "--max-filesize",
        &max.to_string(),
        "--write-out",
        "%{http_code}",
        "--resolve",
        &format!("{host}:{port}:{shown}"),
        "--output",
        &output.display().to_string(),
        "--",
        target.as_str(),
    ]);
    let done = LinuxHostExecutor::with_limits(70_000, 4096)
        .run_command(&command)
        .await?;
    let body = std::fs::read(&output).unwrap_or_default();
    if !done.ok || body.is_empty() || body.len() as u64 > max {
        let missing = done.stdout.trim() == "404";
        return Err(refused(
            if missing {
                ErrorCode::NotFound
            } else {
                ErrorCode::ServiceUnavailable
            },
            "vendor_unreachable",
            "the vendor could not be reached or refused the download",
        ));
    }
    Ok(body)
}

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tempdir() -> Result<Scratch> {
    use std::os::unix::fs::DirBuilderExt;
    let path = Path::new("/var/lib/xpanel").join(format!("waf-vendor-{}", call::new_id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    Ok(Scratch(path))
}

async fn metadata(url: &str) -> Result<Metadata> {
    let body = fetch(url, METADATA_MAX).await?;
    let text = String::from_utf8(body).map_err(|_| bad_metadata())?;
    let parsed = https(url).ok_or_else(bad_metadata)?;
    if parsed.path().ends_with(".yaml") {
        return parse_cpanel(&text, &parsed);
    }
    parse_json(&text)
}

/// The rule and data files of a zip or gzip tar, by name. Links, devices and paths that climb out
/// never count, and every rule file must be one this server can load.
fn unpack(archive: &[u8], directory: Option<&str>) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut left = UNPACKED_MAX;
    let mut keep = |path: &str, source: &mut dyn Read| -> Result<()> {
        if path.starts_with('/') || path.split(['/', '\\']).any(|part| part == "..") {
            return Err(bad_archive("archive_path"));
        }
        if directory.is_some_and(|d| !path.starts_with(&format!("{d}/"))) {
            return Err(bad_archive("archive_layout"));
        }
        let name = path.rsplit('/').next().unwrap_or("");
        if !is_file_name(name) || !(name.ends_with(".conf") || name.ends_with(".data")) {
            return Ok(());
        }
        let mut bytes = Vec::new();
        let read = source.take(left + 1).read_to_end(&mut bytes);
        let size = read.map_err(|_| bad_archive("archive_unreadable"))? as u64;
        left = left
            .checked_sub(size)
            .ok_or_else(|| bad_archive("archive_size"))?;
        if files.len() >= FILES_MAX {
            return Err(bad_archive("archive_files"));
        }
        if files.insert(name.to_owned(), bytes).is_some() {
            return Err(bad_archive("archive_duplicate"));
        }
        Ok(())
    };
    let unreadable = || bad_archive("archive_unreadable");
    if archive.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|_| unreadable())?;
        for at in 0..zip.len() {
            let mut entry = zip.by_index(at).map_err(|_| unreadable())?;
            if entry.is_file() {
                let path = entry.name().map_err(|_| unreadable())?.into_owned();
                keep(&path, &mut entry)?;
            }
        }
    } else {
        // The whole stream is bounded, so a small file that grows without end stops here.
        let stream = flate2::read::GzDecoder::new(archive).take(UNPACKED_MAX);
        let mut tar = tar::Archive::new(stream);
        for entry in tar.entries().map_err(|_| unreadable())? {
            let mut entry = entry.map_err(|_| unreadable())?;
            if entry.header().entry_type().is_file() {
                let path = entry.path().map_err(|_| unreadable())?.into_owned();
                keep(path.to_str().ok_or_else(unreadable)?, &mut entry)?;
            }
        }
    }
    if !files.keys().any(|name| name.ends_with(".conf")) {
        return Err(bad_archive("archive_rules"));
    }
    for (name, bytes) in files.iter_mut().filter(|(name, _)| name.ends_with(".conf")) {
        let problem = match std::str::from_utf8(bytes) {
            Ok(text) => match modsec_rule_problem(text) {
                None => {
                    *bytes = modsec_rule_text(text).into_bytes();
                    continue;
                }
                problem => problem,
            },
            Err(_) => Some("text"),
        };
        if let Some(problem) = problem {
            let mut e = invalid("vendor_rule", "a vendor rule file cannot be loaded");
            e.detail.insert("file".to_owned(), json!(name));
            e.detail.insert("problem".to_owned(), json!(problem));
            return Err(e);
        }
    }
    Ok(files)
}

async fn download(url: &str) -> Result<(Metadata, Vec<u8>)> {
    let metadata = metadata(url).await?;
    let archive = fetch(&metadata.archive_url, ARCHIVE_MAX).await?;
    let pinned = if metadata.digest.len() == 64 {
        sha256_hex(&archive)
    } else {
        hex::encode(Sha512::digest(&archive))
    };
    if pinned != metadata.digest {
        return Err(bad_archive("archive_digest"));
    }
    Ok((metadata, archive))
}

/// The directory of a vendor with exactly these files.
async fn write_files(
    state: &AgentAppState,
    id: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let directory = format!("{MODSEC_VENDOR_DIR}/{id}");
    for path in [MODSEC_VENDOR_DIR, &directory] {
        let action = HostAction::EnsureDir {
            path: path.to_owned(),
            mode: 0o755,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        };
        state.executor.run_action(&action).await?;
    }
    for (name, bytes) in files {
        let path = Path::new(&directory).join(name);
        crate::state_store::atomic_write_bytes(&path, bytes, 0o644)?;
    }
    let keep: BTreeSet<&String> = files.keys().collect();
    for entry in std::fs::read_dir(&directory)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !keep.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

fn current_files(id: &str) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(Path::new(MODSEC_VENDOR_DIR).join(id))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name, std::fs::read(entry.path()).ok()?))
        })
        .collect()
}

/// Puts one downloaded release in place. The web server tests every generation, so rules it
/// refuses bring the previous files and settings back.
async fn put(
    op: &HostCall,
    previous: &Vendors,
    url: &str,
    metadata: Metadata,
    archive: &[u8],
) -> Result<Vendors> {
    let files = unpack(archive, metadata.directory.as_deref())?;
    let prior = previous.vendors.iter().find(|v| v.id == metadata.id);
    let vendor = Vendor {
        archive_sha256: sha256_hex(archive),
        archive_sha512: hex::encode(Sha512::digest(archive)),
        metadata_url: url.to_owned(),
        enabled: prior.is_none_or(|v| v.enabled),
        auto_update: prior.is_some_and(|v| v.auto_update),
        disabled_files: prior
            .map(|v| v.disabled_files.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|name| files.contains_key(name))
            .collect(),
        id: metadata.id,
        name: metadata.name,
        description: metadata.description,
        docs_url: metadata.docs_url,
        version: metadata.version,
    };
    let id = vendor.id.clone();
    let mut next = previous.clone();
    next.vendors.retain(|v| v.id != id);
    next.vendors.push(vendor);
    next.vendors.sort_by(|a, b| a.id.cmp(&b.id));
    if next.vendors.len() > VENDORS_MAX {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    let before = current_files(&id);
    let applied = match write_files(&op.state, &id, &files)
        .await
        .and_then(|()| refuse_overlap(&active_sets(&next)))
    {
        Ok(()) => op.save_and_apply(FILE, previous, &next).await,
        Err(e) => Err(e),
    };
    if let Err(e) = applied {
        if before.is_empty() {
            let _ = std::fs::remove_dir_all(Path::new(MODSEC_VENDOR_DIR).join(&id));
        } else {
            write_files(&op.state, &id, &before).await?;
        }
        return Err(e);
    }
    Ok(next)
}

fn url_of(op: &HostCall) -> Result<String> {
    let url = op.body["url"].as_str().unwrap_or("").trim();
    https(url)
        .map(String::from)
        .ok_or_else(|| invalid("vendor_url", "an https address is required"))
}

/// What an install would bring, without writing anything.
async fn preview(op: HostCall) -> Result<Value> {
    let url = url_of(&op)?;
    let (metadata, archive) = download(&url).await?;
    let files = unpack(&archive, metadata.directory.as_deref())?;
    let all = load(&op.state)?;
    let installed = all.vendors.iter().find(|v| v.id == metadata.id);
    Ok(json!({
        "revision": revision(&all),
        "url": url,
        "vendor": metadata,
        "files": files.keys().filter(|n| n.ends_with(".conf")).collect::<Vec<_>>(),
        "installedVersion": installed.map(|v| &v.version),
    }))
}

async fn install(op: HostCall) -> Result<Value> {
    let previous = load(&op.state)?;
    op.require_revision(&revision(&previous))?;
    let url = url_of(&op)?;
    let (metadata, archive) = download(&url).await?;
    let id = metadata.id.clone();
    let next = put(&op, &previous, &url, metadata, &archive).await?;
    let mut view = shown(&next);
    view["id"] = json!(id);
    Ok(view)
}

async fn remove(op: HostCall) -> Result<Value> {
    let previous = load(&op.state)?;
    op.require_revision(&revision(&previous))?;
    let id = op.body["id"].as_str().unwrap_or("").to_owned();
    let mut next = previous.clone();
    next.vendors.retain(|v| v.id != id);
    if next.vendors.len() == previous.vendors.len() {
        return Err(refused(
            ErrorCode::NotFound,
            "entry_unknown",
            "this entry no longer exists",
        ));
    }
    op.save_and_apply(FILE, &previous, &next).await?;
    // The web server no longer includes them.
    let _ = std::fs::remove_dir_all(Path::new(MODSEC_VENDOR_DIR).join(&id));
    let mut view = shown(&next);
    view["id"] = json!(id);
    Ok(view)
}

/// The nightly update of the vendors that ask for it. One whose metadata still pins what is
/// installed downloads nothing.
pub(crate) async fn nightly(state: &Arc<AgentAppState>) -> Result<()> {
    let due: Vec<Vendor> = load(state)?
        .vendors
        .into_iter()
        .filter(|v| v.enabled && v.auto_update)
        .collect();
    let mut failed = Vec::new();
    for vendor in due {
        if let Err(e) = update_one(state, &vendor).await {
            failed.push(format!("{}: {}", vendor.id, e.message));
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(xpanel_err(ErrorCode::ServiceUnavailable, failed.join("; ")))
}

async fn update_one(state: &Arc<AgentAppState>, vendor: &Vendor) -> Result<()> {
    let pinned = metadata(&vendor.metadata_url).await?;
    if pinned.digest == vendor.archive_sha256 || pinned.digest == vendor.archive_sha512 {
        return Ok(());
    }
    let (next, archive) = download(&vendor.metadata_url).await?;
    if next.id != vendor.id {
        return Err(bad_metadata());
    }
    let op = HostCall::internal(state.clone());
    put(&op, &load(state)?, &vendor.metadata_url, next, &archive).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "SecRule ARGS \"@contains x\" \"id:900100,phase:2,deny,status:403\"\n";

    fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn a_cpanel_vendor_file_pins_its_newest_release() {
        let url = url::Url::parse("https://rules.example.com/meta_Example.yaml").unwrap();
        let text = format!(
            "---\nattributes:\n  name: 'Example rules'\n  vendor_url: https://rules.example.com/\n\
             2.9.0:\n  SHA512: {a}\n  url: https://rules.example.com/old.zip\n\
             2.10.1:\n  SHA512: {b}\n  distribution: example-7\n  url: http://rules.example.com/a.zip\n",
            a = "a".repeat(128),
            b = "B".repeat(128),
        );
        let read = parse_cpanel(&text, &url).unwrap();
        assert_eq!(
            (read.id.as_str(), read.version.as_str()),
            ("example", "example-7")
        );
        assert_eq!(read.archive_url, "https://rules.example.com/a.zip");
        assert_eq!(read.digest, "b".repeat(128));
        assert_eq!(read.directory.as_deref(), Some("Example"));
        let unpinned = text.replace("SHA512", "MD5");
        assert!(parse_cpanel(&unpinned, &url).is_err());
    }

    #[test]
    fn only_rule_and_data_files_of_a_safe_archive_are_kept() {
        let archive = zip_of(&[
            ("ex/rules/a.conf", RULE),
            ("ex/b.data", "x"),
            ("ex/run.sh", "x"),
        ]);
        let files = unpack(&archive, Some("ex")).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["a.conf", "b.data"]);
        // A comment is not written: in an open quotation the engine would read it as rule text.
        let hidden = "SecAction \"id:7,pass,msg:'a\n#',exec:/x.data\"\n";
        let files = unpack(&zip_of(&[("ex/a.conf", hidden)]), Some("ex")).unwrap();
        assert_eq!(files["a.conf"], b"SecAction \"id:7,pass,msg:'a\n");
        for bad in [
            vec![("../a.conf", RULE)],
            vec![("other/a.conf", RULE)],
            vec![("ex/a.conf", RULE), ("ex/x/a.conf", RULE)],
            vec![("ex/b.data", "x")],
            vec![("ex/a.conf", "Include /etc/passwd\n")],
        ] {
            assert!(unpack(&zip_of(&bad), Some("ex")).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_setup_file_loads_before_the_rules_that_read_it() {
        let dir = crate::test_dir::TestDir::new("waf-order");
        for name in [
            "REQUEST-901.conf",
            "RESPONSE-980.conf",
            "crs-setup.conf",
            "x.data",
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        // As nginx gets them.
        use crate::waf::Probe;
        assert_eq!(
            crate::waf::HostProbe.rule_files(dir.to_str().unwrap()),
            ["crs-setup.conf", "REQUEST-901.conf", "RESPONSE-980.conf"]
        );
    }

    #[test]
    fn two_sets_with_one_rule_number_are_refused_by_name() {
        let set = |id: &str, number: u32| {
            let text = format!("SecAction \"id:{number},pass\"\n");
            (id.to_owned(), vec![text])
        };
        assert!(refuse_overlap(&[set("crs", 901001), set("ex", 7)]).is_ok());
        let e = refuse_overlap(&[set("crs", 901001), set("owasp3", 901001)]).unwrap_err();
        assert_eq!(e.detail["sets"], json!(["crs", "owasp3"]));
    }

    #[test]
    fn another_edition_of_the_same_rules_keeps_the_shipped_one_out() {
        struct Disk(bool);
        impl crate::waf::Probe for Disk {
            fn file(&self, _: &str) -> bool {
                false
            }
            fn rule_files(&self, _: &str) -> Vec<String> {
                let own = vec!["a.conf".to_owned()];
                if self.0 {
                    vec![owasp_rules::FIRST_FILE.to_owned()]
                } else {
                    own
                }
            }
        }
        let vendor = |enabled: bool| -> Vendors {
            let vendor = json!({ "id": "owasp3", "name": "", "description": "", "version": "1",
                "enabled": enabled, "autoUpdate": false, "disabledFiles": [] });
            serde_json::from_value(json!({ "vendors": [vendor] })).unwrap()
        };
        let left_out = |v: Vendors, disk| v.settled(&Disk(disk)).crs_disabled_files.len();
        assert_eq!(
            left_out(vendor(true), true),
            owasp_rules::rule_files().len()
        );
        assert_eq!(left_out(vendor(false), true), 0);
        assert_eq!(left_out(vendor(true), false), 0);
        // The whole set was off under the names of an earlier edition.
        let before = Vendors {
            crs_disabled_files: vec![
                owasp_rules::FIRST_FILE.to_owned(),
                "REQUEST-910-IP-REPUTATION.conf".to_owned(),
            ],
            ..Vendors::default()
        };
        assert!(refuse_overlap(&active_sets(&before.settled(&Disk(false)))).is_ok());
    }
}
