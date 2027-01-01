//! Pure-Rust release archive packaging, HMAC-SHA256 + Ed25519 verification,
//! safe extraction, and release retention pruning.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown, fchown};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use hmac::{Hmac, KeyInit, Mac};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::unistd::{geteuid, getuid};
use pkcs8::{DecodePrivateKey, DecodePublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::{
    Archive as TarArchive, Builder as TarBuilder, EntryType as TarEntryType, Header as TarHeader,
};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::error::{LifecycleError, Result};
use crate::trust::verify_trusted_dir;

type HmacSha256 = Hmac<Sha256>;

pub const RELEASE_MANIFEST_SCHEMA_VERSION: u32 = 2;
pub const DEFAULT_HMAC_KEY_ID: &str = "xpanel-release-anchor";
pub const DEFAULT_PUBLISHER_KEY_ID: &str = "xpanel-publisher-1";

pub const MAX_COMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_TAR_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_ARCHIVE_MEMBERS: usize = 20_000;
pub const MAX_PATH_BYTES: usize = 255;
pub const MAX_PATH_DEPTH: usize = 32;

const DETERMINISTIC_MTIME_SECS: u64 = 1_792_627_200;
const STAGING_GRACE_MS: i64 = 15 * 60 * 1000;
const RETENTION_TREE_LIMIT: usize = 100_000;
const RETENTION_UNIT_FILE_LIMIT: usize = 4096;

pub const REQUIRED_RUST_BINARIES: &[&str] = &[
    "rust/bin/xpanel-agent",
    "rust/bin/xpanel-api",
    "rust/bin/xpanel-lifecycle",
    "rust/bin/xpanel-ctl",
    "rust/bin/xpanel-cli",
    "rust/bin/xpanel-mcp",
    "rust/bin/xpanel-boxtrapper",
    "rust/bin/xpanel-list-gate",
    "rust/bin/xpanel-host-task",
    "rust/bin/xpanel-bind-guard",
    "rust/bin/xpanel-account-files",
    "rust/bin/xpanel-terminal-pty",
];

/// The Apache module that tells Apache a request came over HTTPS. Every new release carries it, and
/// an installed one runs without it, so a rollback to a release from before it stays possible.
pub const APACHE_MODULE: &str = "rust/bin/mod_xpanel_https.so";

/// The sendmail of the accounts' programs. Every new release carries it, and an installed one runs
/// without it, so a rollback to a release from before it stays possible.
pub const SITE_SENDMAIL: &str = "rust/bin/xpanel-sendmail";

/// Reads the files of websites with the administrator's YARA rules. Every new release carries it,
/// and an installed one runs without it, so a rollback to a release from before it stays possible.
pub const FILE_RULES: &str = "rust/bin/xpanel-file-rules";

/// The setup page of a new server and the program that serves it. Every new release carries them, and
/// an installed one runs without them, so a rollback to a release from before them stays possible.
pub const SETUP_FILES: [&str; 2] = ["rust/bin/xpanel-setup", "apps/ui/dist/setup.html"];

pub const REQUIRED_SYSTEMD_UNITS: &[&str] = &[
    "deploy/systemd/xpanel-agent.service",
    "deploy/systemd/xpanel-api.service",
];

pub const REQUIRED_UI_ENTRYPOINT: &str = "apps/ui/dist/index.html";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRuntimeDecl {
    pub execution_mode: String,
    pub target: String,
}

impl ReleaseRuntimeDecl {
    pub fn rust_native() -> Self {
        Self {
            execution_mode: "rust-native".to_string(),
            target: "linux-x64".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseEntrypointsDecl {
    pub api: String,
    pub agent: String,
    pub lifecycle: String,
    pub ctl: String,
    pub cli: String,
    pub boxtrapper: String,
    pub list_gate: String,
    pub host_task: String,
}

impl Default for ReleaseEntrypointsDecl {
    fn default() -> Self {
        Self {
            api: "rust/bin/xpanel-api".to_string(),
            agent: "rust/bin/xpanel-agent".to_string(),
            lifecycle: "rust/bin/xpanel-lifecycle".to_string(),
            ctl: "rust/bin/xpanel-ctl".to_string(),
            cli: "rust/bin/xpanel-cli".to_string(),
            boxtrapper: "rust/bin/xpanel-boxtrapper".to_string(),
            list_gate: "rust/bin/xpanel-list-gate".to_string(),
            host_task: "rust/bin/xpanel-host-task".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseUnitMetadata {
    pub name: String,
    pub exec_start: String,
    pub user: Option<String>,
    pub group: Option<String>,
    pub supplementary_groups: Option<String>,
    pub umask: Option<String>,
    pub runtime_directory: Option<String>,
    pub runtime_directory_mode: Option<String>,
    pub runtime_directory_preserve: Option<String>,
    pub no_new_privileges: Option<String>,
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseMigrationMetadata {
    pub version: u32,
    pub name: String,
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseWebAssetMetadata {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifestFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub mode: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseHmacSignature {
    pub algorithm: String,
    pub key_id: String,
    pub payload_sha256: String,
    pub mac: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseManifestCore {
    pub schema_version: u32,
    pub version: String,
    pub control_db_schema_version: u32,
    pub runtime: ReleaseRuntimeDecl,
    pub entrypoints: ReleaseEntrypointsDecl,
    pub systemd_units: Vec<ReleaseUnitMetadata>,
    pub migrations: Vec<ReleaseMigrationMetadata>,
    pub web_assets: Vec<ReleaseWebAssetMetadata>,
    pub sbom_sha256: String,
    pub total_unpacked_bytes: u64,
    pub files: Vec<ReleaseManifestFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub version: String,
    pub control_db_schema_version: u32,
    pub runtime: ReleaseRuntimeDecl,
    pub entrypoints: ReleaseEntrypointsDecl,
    pub systemd_units: Vec<ReleaseUnitMetadata>,
    pub migrations: Vec<ReleaseMigrationMetadata>,
    pub web_assets: Vec<ReleaseWebAssetMetadata>,
    pub sbom_sha256: String,
    pub total_unpacked_bytes: u64,
    pub files: Vec<ReleaseManifestFile>,
    pub payload_sha256: String,
    pub signature: ReleaseHmacSignature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublisherManifest {
    pub version: String,
    pub schema_version: u32,
    pub sha256: String,
    pub bytes: u64,
    pub key_id: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedPublisherKeyEntry {
    pub key_id: String,
    pub algorithm: String,
    pub public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedPublisherKeyring {
    pub schema_version: u32,
    pub keys: Vec<TrustedPublisherKeyEntry>,
}

#[derive(Debug, Clone)]
pub struct PackageReleaseOptions {
    pub source_root: PathBuf,
    pub output_dir: PathBuf,
    pub version: String,
    pub hmac_key_file: PathBuf,
    pub hmac_key_id: String,
    pub ed25519_key_file: Option<PathBuf>,
    pub ed25519_key_id: Option<String>,
    pub allow_dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageReceipt {
    pub version: String,
    pub schema_version: u32,
    pub archive_path: PathBuf,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    pub manifest_path: PathBuf,
    pub manifest_sha256: String,
    pub total_unpacked_bytes: u64,
    pub files_count: usize,
    pub runtime: ReleaseRuntimeDecl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArchiveEntry {
    pub path: String,
    pub sha256: String,
    pub mode: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArchive {
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub manifest: ReleaseManifest,
    pub publisher: PublisherManifest,
    pub entries: Vec<VerifiedArchiveEntry>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_key_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'.' | b'_' | b'-'))
}

pub(crate) fn is_valid_semver_strict(version: &str) -> bool {
    if version.is_empty() || version.len() > 64 {
        return false;
    }
    let mut parts = version.split('.');
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [a, b, c].iter().all(|part| {
        !part.is_empty()
            && part.len() <= 9
            && part.bytes().all(|ch| ch.is_ascii_digit())
            && (*part == "0" || !part.starts_with('0'))
    })
}

fn is_valid_archive_rel_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return false;
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') || path.contains('\0') {
        return false;
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'+' | b'/' | b'-'))
    {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > MAX_PATH_DEPTH {
        return false;
    }
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return false;
        }
    }
    true
}

fn is_forbidden_release_path(path: &str) -> Option<&'static str> {
    let parts: Vec<&str> = path.split('/').collect();

    // Hidden directories or forbidden special directories anywhere.
    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if !is_last && part.starts_with('.') {
            return Some("hidden directory is forbidden in release archive");
        }
        if *part == "node_modules" {
            return Some("node_modules is forbidden in rust-native release archive");
        }
        if *part == ".node-version" {
            return Some(".node-version is forbidden in rust-native release archive");
        }
        if matches!(
            *part,
            ".git" | ".github" | ".secrets" | ".tools" | ".pnpm-store" | ".xpanel-data"
        ) {
            return Some("private/VCS directory is forbidden in release archive");
        }
        if part.eq_ignore_ascii_case(".env") || part.to_ascii_lowercase().starts_with(".env.") {
            return Some(".env file is forbidden in release archive");
        }
    }

    // Legacy JS/TS/C runtime directories strictly banned in rust-native archives.
    for prefix in ["apps/api", "apps/agent", "apps/web", "packages", "helpers"] {
        if path == prefix || path.starts_with(&format!("{prefix}/")) {
            return Some("legacy Node/TS/C workspace path is forbidden in rust-native release");
        }
    }

    // Forbidden extensions: .ts, .mjs, .cjs, .c everywhere; .js everywhere outside apps/ui/dist/.
    let lower = path.to_ascii_lowercase();
    for ext in [".ts", ".mjs", ".cjs", ".c"] {
        if lower.ends_with(ext) {
            return Some("TypeScript/ESM/C source files are forbidden in rust-native release");
        }
    }
    if lower.ends_with(".js") && !path.starts_with("apps/ui/dist/") {
        return Some("JavaScript files outside apps/ui/dist/ are forbidden in rust-native release");
    }

    if lower.ends_with("/agent.token")
        || lower == "agent.token"
        || lower.ends_with("/server.secret")
        || lower == "server.secret"
    {
        return Some("runtime secret file is forbidden in release archive");
    }

    for ext in [".pem", ".key", ".p12", ".pfx", ".exe", ".dll", ".dylib"] {
        if lower.ends_with(ext) {
            return Some(
                "key material or non-Linux binary extension is forbidden in release archive",
            );
        }
    }
    if lower.contains("win32-x64")
        || lower.contains("win32-arm64")
        || lower.contains("darwin-x64")
        || lower.contains("darwin-arm64")
    {
        return Some("non-Linux platform binary path is forbidden in release archive");
    }

    None
}

fn check_safe_mode(mode: u32, is_dir: bool) -> Result<u32> {
    if mode > 0o7777 || (mode & 0o7022) != 0 {
        return Err(LifecycleError::prerequisite(
            "UNSAFE_FILE_PERMISSIONS",
            format!("mode {:o} has set-ID or group/world write bits", mode),
        ));
    }
    let req = if is_dir { 0o500 } else { 0o400 };
    if (mode & req) != req {
        return Err(LifecycleError::prerequisite(
            "UNSAFE_FILE_PERMISSIONS",
            format!("mode {:o} lacks owner read/traverse bits", mode),
        ));
    }
    Ok(mode)
}

fn read_signing_key_bytes(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| LifecycleError::io(format!("lstat key file {}", path.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
        return Err(LifecycleError::prerequisite(
            "SIGNING_INPUT_UNSAFE",
            "signing key must be a single-link regular file",
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| LifecycleError::io(format!("open key file {}", path.display()), e))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|e| LifecycleError::io(format!("read key file {}", path.display()), e))?;
    if bytes.len() < 32 || bytes.len() > 4096 {
        return Err(LifecycleError::prerequisite(
            "TRUST_REQUIRED",
            "HMAC signing key must be between 32 and 4096 bytes",
        ));
    }
    Ok(bytes)
}

/// The Ed25519 key a publisher signs with, and the name it signs under.
pub(crate) fn read_publisher_key(path: &Path, key_id: &str) -> Result<SigningKey> {
    if !is_valid_key_id(key_id) {
        return Err(LifecycleError::usage(
            "PUBLISHER_KEY_INVALID",
            "invalid ed25519_key_id",
        ));
    }
    let pem_bytes = read_signing_key_bytes(path)?;
    let pem_str = std::str::from_utf8(&pem_bytes).map_err(|_| {
        LifecycleError::prerequisite("PUBLISHER_KEY_INVALID", "Ed25519 key must be UTF-8 PEM")
    })?;
    SigningKey::from_pkcs8_pem(pem_str).map_err(|e| {
        LifecycleError::prerequisite(
            "PUBLISHER_KEY_INVALID",
            format!("failed to parse PKCS#8 Ed25519 private key: {e}"),
        )
    })
}

fn compute_hmac_hex(key: &[u8], payload: &[u8]) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| LifecycleError::prerequisite("TRUST_REQUIRED", "invalid HMAC key"))?;
    mac.update(payload);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn publisher_wire_payload(version: &str, schema_version: u32, sha256: &str, bytes: u64) -> Vec<u8> {
    format!("xpanel-release-v1:{version}:{schema_version}:{sha256}:{bytes}").into_bytes()
}

fn is_elf_binary(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0..4] == [0x7f, b'E', b'L', b'F']
}

fn parse_systemd_unit_contract(
    unit_name: &str,
    content: &str,
    path: &str,
    sha256: &str,
) -> Result<ReleaseUnitMetadata> {
    let is_service = unit_name.ends_with(".service");
    let expected_section = if is_service {
        "[Service]"
    } else if unit_name.ends_with(".socket") {
        "[Socket]"
    } else if unit_name.ends_with(".timer") {
        "[Timer]"
    } else if unit_name.ends_with(".slice") {
        "[Slice]"
    } else {
        return Err(LifecycleError::prerequisite(
            "INVALID_SYSTEMD_UNIT",
            format!("{unit_name} has unsupported systemd unit extension"),
        ));
    };

    let mut map = BTreeMap::new();
    let mut in_expected_section = false;
    let mut saw_expected_section = false;
    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_expected_section = trimmed == expected_section;
            if in_expected_section {
                saw_expected_section = true;
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "ExecStartPre"
                && val
                    .split_whitespace()
                    .any(|w| w == "chown" || w.ends_with("/chown"))
            {
                return Err(LifecycleError::prerequisite(
                    "INVALID_SYSTEMD_UNIT",
                    format!("{unit_name} uses forbidden ExecStartPre chown workaround"),
                ));
            }
            if (key == "Environment" && val.contains("NODE_ENV=")) || val.contains("NODE_ENV=") {
                return Err(LifecycleError::prerequisite(
                    "INVALID_SYSTEMD_UNIT",
                    format!("{unit_name} retains forbidden NODE_ENV environment variable"),
                ));
            }
            if val.contains("/apps/") || val.contains("dist/index.js") {
                return Err(LifecycleError::prerequisite(
                    "INVALID_SYSTEMD_UNIT",
                    format!("{unit_name} references forbidden application path: {val}"),
                ));
            }
            if in_expected_section {
                map.entry(key.to_string())
                    .or_insert_with(|| val.to_string());
            }
        }
    }

    if !saw_expected_section {
        return Err(LifecycleError::prerequisite(
            "INVALID_SYSTEMD_UNIT",
            format!("{unit_name} is missing {expected_section} section"),
        ));
    }

    if !is_service {
        return Ok(ReleaseUnitMetadata {
            name: unit_name.to_string(),
            exec_start: String::new(),
            user: None,
            group: None,
            supplementary_groups: None,
            umask: None,
            runtime_directory: None,
            runtime_directory_mode: None,
            runtime_directory_preserve: None,
            no_new_privileges: None,
            path: path.to_string(),
            sha256: sha256.to_string(),
        });
    }

    let exec_start = map.get("ExecStart").cloned().ok_or_else(|| {
        LifecycleError::prerequisite(
            "INVALID_SYSTEMD_UNIT",
            format!("{unit_name} is missing ExecStart"),
        )
    })?;
    let exec_bin = exec_start.split_whitespace().next().unwrap_or("");
    if exec_start.contains("dist/index.js")
        || exec_start.contains("/apps/")
        || exec_start.contains("/node")
        || !(exec_bin.starts_with("/opt/xpanel/current/rust/bin/")
            || exec_bin.starts_with("/opt/xpanel/rust/bin/"))
    {
        return Err(LifecycleError::prerequisite(
            "INVALID_SYSTEMD_UNIT",
            format!(
                "{unit_name} ExecStart must target compiled Rust binary under /opt/xpanel[/current]/rust/bin/, got {exec_start}"
            ),
        ));
    }

    let user = map.get("User").cloned();
    let group = map.get("Group").cloned();
    let supplementary_groups = map.get("SupplementaryGroups").cloned();
    let umask = map.get("UMask").cloned();
    let runtime_directory = map.get("RuntimeDirectory").cloned();
    let runtime_directory_mode = map.get("RuntimeDirectoryMode").cloned();
    let runtime_directory_preserve = map.get("RuntimeDirectoryPreserve").cloned();
    let no_new_privileges = map.get("NoNewPrivileges").cloned();

    if unit_name == "xpanel-agent.service" {
        let valid_exec = exec_start == "/opt/xpanel/rust/bin/xpanel-agent"
            || exec_start == "/opt/xpanel/current/rust/bin/xpanel-agent";
        if user.as_deref() != Some("root")
            || group.as_deref() != Some("xpanel-agent")
            || supplementary_groups.as_deref() != Some("xpanel")
            || runtime_directory.as_deref() != Some("xpanel")
            || runtime_directory_mode.as_deref() != Some("0750")
            || runtime_directory_preserve.as_deref() != Some("no")
            || umask.as_deref() != Some("0007")
            || !valid_exec
        {
            return Err(LifecycleError::prerequisite(
                "INVALID_SYSTEMD_UNIT",
                "xpanel-agent.service violates the verified unit contract",
            ));
        }
    } else if unit_name == "xpanel-api.service" {
        let valid_exec = exec_start == "/opt/xpanel/rust/bin/xpanel-api"
            || exec_start == "/opt/xpanel/current/rust/bin/xpanel-api";
        if user.as_deref() != Some("xpanel")
            || group.as_deref() != Some("xpanel")
            || supplementary_groups.as_deref() != Some("xpanel-agent")
            || umask.as_deref() != Some("0007")
            || no_new_privileges.as_deref() != Some("yes")
            || !valid_exec
        {
            return Err(LifecycleError::prerequisite(
                "INVALID_SYSTEMD_UNIT",
                "xpanel-api.service violates the verified unit contract",
            ));
        }
    } else if unit_name == "xpanel-lifecycle.service" {
        let valid_exec = exec_start == "/opt/xpanel/rust/bin/xpanel-lifecycle"
            || exec_start == "/opt/xpanel/current/rust/bin/xpanel-lifecycle";
        if user.as_deref() != Some("root")
            || group.as_deref() != Some("root")
            || runtime_directory.as_deref() != Some("xpanel-lifecycle")
            || runtime_directory_mode.as_deref() != Some("0700")
            || runtime_directory_preserve.as_deref() != Some("yes")
            || umask.as_deref() != Some("0077")
            || !valid_exec
        {
            return Err(LifecycleError::prerequisite(
                "INVALID_SYSTEMD_UNIT",
                "xpanel-lifecycle.service violates the verified unit contract",
            ));
        }
    }

    Ok(ReleaseUnitMetadata {
        name: unit_name.to_string(),
        exec_start,
        user,
        group,
        supplementary_groups,
        umask,
        runtime_directory,
        runtime_directory_mode,
        runtime_directory_preserve,
        no_new_privileges,
        path: path.to_string(),
        sha256: sha256.to_string(),
    })
}

fn parse_migration_filename(name: &str) -> Option<u32> {
    if !name.ends_with(".sql") || name.len() < 10 {
        return None;
    }
    let bytes = name.as_bytes();
    if !bytes[..4].iter().all(u8::is_ascii_digit) || bytes[4] != b'_' {
        return None;
    }
    let prefix = &name[..4];
    let stem = &name[5..name.len() - 4];
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    prefix.parse::<u32>().ok().filter(|v| *v >= 1)
}

fn normalize_text_lf(rel_path: &str, raw: Vec<u8>) -> Vec<u8> {
    let is_text = rel_path == "VERSION"
        || rel_path.ends_with(".rs")
        || rel_path.ends_with(".toml")
        || rel_path.ends_with(".lock")
        || rel_path.ends_with(".json")
        || rel_path.ends_with(".sql")
        || rel_path.ends_with(".sh")
        || rel_path.ends_with(".service")
        || rel_path.ends_with(".socket")
        || rel_path.ends_with(".slice")
        || rel_path.ends_with(".timer")
        || rel_path.ends_with(".conf")
        || rel_path.ends_with(".css")
        || rel_path.ends_with(".html")
        || rel_path.ends_with(".txt")
        || rel_path.ends_with(".md");
    if !is_text {
        return raw;
    }
    let Ok(text) = String::from_utf8(raw.clone()) else {
        return raw;
    };
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    normalized.into_bytes()
}

fn scan_ui_asset_for_leaks(rel_path: &str, bytes: &[u8]) -> Result<()> {
    if !rel_path.starts_with("apps/ui/dist/") {
        return Ok(());
    }
    if !(rel_path.ends_with(".html")
        || rel_path.ends_with(".js")
        || rel_path.ends_with(".css")
        || rel_path.ends_with(".json")
        || rel_path.ends_with(".svg")
        || rel_path.ends_with(".txt"))
    {
        return Ok(());
    }
    let text = String::from_utf8_lossy(bytes);
    if text.contains("XPANEL_SERVER_SECRET=")
        || text.contains("XPANEL_AGENT_TOKEN=")
        || holds_private_key(&text)
    {
        return Err(LifecycleError::prerequisite(
            "SECRET_LEAK_DETECTED",
            format!("UI asset {rel_path} contains forbidden credential marker"),
        ));
    }
    Ok(())
}

/// A private key in PEM form: a `-----BEGIN … PRIVATE KEY-----` marker with 40 or more characters,
/// whatever they are, before the next `-----` or the end of the text. A hint that only names the
/// markers has a word or two there; an Ed25519 body, an encrypted key's headers or an escaped
/// string all reach 40.
fn holds_private_key(text: &str) -> bool {
    text.match_indices("-----BEGIN ").any(|(at, marker)| {
        let line = &text[at + marker.len()..];
        let Some(end) = line.find("-----") else {
            return false;
        };
        let body = &line[end + 5..];
        line[..end].ends_with("PRIVATE KEY")
            && body[..body.find("-----").unwrap_or(body.len())]
                .chars()
                .filter(|c| !c.is_whitespace())
                .count()
                >= 40
    })
}

fn collect_tree_files(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| LifecycleError::io(format!("readdir {}", dir.display()), e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| LifecycleError::io(format!("readdir entry {}", dir.display()), e))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let abs = entry.path();
        let meta = fs::symlink_metadata(&abs)
            .map_err(|e| LifecycleError::io(format!("lstat {}", abs.display()), e))?;
        if meta.file_type().is_symlink() {
            return Err(LifecycleError::prerequisite(
                "UNPORTABLE_SYMLINK",
                format!(
                    "symbolic link forbidden in release source tree: {}",
                    abs.display()
                ),
            ));
        }
        if meta.is_dir() {
            collect_tree_files(&abs, root, out)?;
        } else if meta.is_file() {
            let rel = abs
                .strip_prefix(root)
                .map_err(|_| LifecycleError::prerequisite("UNSAFE_PATH", "strip_prefix failed"))?;
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn load_binary_bytes(source_root: &Path, rel_path: &str) -> Result<Vec<u8>> {
    let direct = source_root.join(rel_path);
    let candidate = if direct.exists() {
        Some(direct)
    } else if let Some(bin_name) = Path::new(rel_path).file_name() {
        let target_rel = source_root.join("target/release").join(bin_name);
        if target_rel.exists() {
            Some(target_rel)
        } else {
            None
        }
    } else {
        None
    };

    let Some(path) = candidate else {
        return Err(LifecycleError::prerequisite(
            "DAEMON_BINARY_MISSING",
            format!("missing required compiled Rust binary: {rel_path}"),
        ));
    };

    let meta = fs::symlink_metadata(&path)
        .map_err(|e| LifecycleError::io(format!("lstat {}", path.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(LifecycleError::prerequisite(
            "UNPORTABLE_SYMLINK",
            format!("binary {rel_path} must be a regular non-symlink file"),
        ));
    }
    let bytes =
        fs::read(&path).map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))?;
    if !is_elf_binary(&bytes) {
        return Err(LifecycleError::prerequisite(
            "DAEMON_BINARY_INVALID",
            format!("binary {rel_path} is not a valid ELF executable"),
        ));
    }
    Ok(bytes)
}

/// The installer and every script it sources or runs; a release without one cannot install. Last
/// the package of ionCube's Loader, the Node.js and Python versions beside the server's own, and the
/// build of PHP 5.4, which a server makes when it needs them.
pub const INSTALLER_SCRIPTS: [&str; 7] = [
    "scripts/install.sh",
    "scripts/install-kernel-quotas.sh",
    "scripts/el-source-builds.sh",
    "scripts/ioncube-loader.sh",
    "scripts/language-runtime.sh",
    "scripts/selinux-account-homes.sh",
    "scripts/php-source/build.sh",
];

/// What the build of PHP 5.4 reads beside its script.
pub const PHP_SOURCE_FILES: [&str; 7] = [
    "scripts/php-source/LICENSE",
    "scripts/php-source/SOURCES.md",
    "scripts/php-source/libraries.patch",
    "scripts/php-source/opcache.patch",
    "scripts/php-source/openssl.patch",
    "scripts/php-source/parsers.patch",
    "scripts/php-source/security.patch",
];

/// The terms of xPanel and of the programs and fonts inside it. The AGPL and those licenses ask that
/// everyone who receives the release receives them too, so no release is made without one of them.
pub const LICENSE_FILES: [&str; 5] = [
    "COMMERCIAL-LICENSE.md",
    "LICENSE",
    "NOTICE",
    "THIRD-PARTY-NOTICES.md",
    "TRADEMARKS.md",
];

pub fn package_release(options: &PackageReleaseOptions) -> Result<PackageReceipt> {
    if !is_valid_semver_strict(&options.version) {
        return Err(LifecycleError::usage(
            "INVALID_VERSION",
            format!(
                "release version must be strict X.Y.Z semver: {}",
                options.version
            ),
        ));
    }
    if !is_valid_key_id(&options.hmac_key_id) {
        return Err(LifecycleError::usage(
            "TRUST_REQUIRED",
            "invalid hmac_key_id",
        ));
    }
    let hmac_key = read_signing_key_bytes(&options.hmac_key_file)?;

    let signing_key = if let Some(ed_path) = &options.ed25519_key_file {
        let ed_id = options.ed25519_key_id.as_deref().ok_or_else(|| {
            LifecycleError::usage(
                "PUBLISHER_KEY_INVALID",
                "ed25519_key_id is required with ed25519_key_file",
            )
        })?;
        let key = read_publisher_key(ed_path, ed_id)?;
        Some((ed_id.to_string(), key))
    } else {
        None
    };

    let source_root = fs::canonicalize(&options.source_root)
        .map_err(|e| LifecycleError::io("resolve source_root", e))?;
    let output_dir = options.output_dir.clone();
    fs::create_dir_all(&output_dir)
        .map_err(|e| LifecycleError::io(format!("mkdir {}", output_dir.display()), e))?;

    let archive_path = output_dir.join(format!("xpanel-release-{}.tar.gz", options.version));
    let manifest_path =
        output_dir.join(format!("xpanel-release-{}.manifest.json", options.version));
    if archive_path.exists() || manifest_path.exists() {
        return Err(LifecycleError::prerequisite(
            "PUBLISHER_OUTPUT_EXISTS",
            "refusing to overwrite existing release archive or manifest",
        ));
    }

    let mut files: BTreeMap<String, (Vec<u8>, u32)> = BTreeMap::new();

    // 1. Required Rust binaries (`rust/bin/xpanel-*`).
    for rel in REQUIRED_RUST_BINARIES.iter().chain([
        &APACHE_MODULE,
        &SITE_SENDMAIL,
        &FILE_RULES,
        &SETUP_FILES[0],
    ]) {
        let bytes = load_binary_bytes(&source_root, rel)?;
        files.insert((*rel).to_string(), (bytes, 0o755));
    }
    // 2. Built SPA under `apps/ui/dist/`.
    let ui_dist = source_root.join("apps/ui/dist");
    if !ui_dist.is_dir() || !ui_dist.join("index.html").is_file() {
        return Err(LifecycleError::prerequisite(
            "MISSING_ENTRYPOINT",
            "apps/ui/dist/index.html is required for rust-native release",
        ));
    }
    if !source_root.join(SETUP_FILES[1]).is_file() {
        return Err(LifecycleError::prerequisite(
            "MISSING_ENTRYPOINT",
            format!(
                "{} is required: a new server is set up with it",
                SETUP_FILES[1]
            ),
        ));
    }
    let mut ui_paths = Vec::new();
    collect_tree_files(&ui_dist, &source_root, &mut ui_paths)?;
    for rel_pb in ui_paths {
        let rel = rel_pb.to_string_lossy().replace('\\', "/");
        if let Some(reason) = is_forbidden_release_path(&rel) {
            return Err(LifecycleError::prerequisite(
                "FORBIDDEN_ARTIFACT_FILE",
                reason,
            ));
        }
        let raw = fs::read(source_root.join(&rel_pb))
            .map_err(|e| LifecycleError::io(format!("read {rel}"), e))?;
        let norm = normalize_text_lf(&rel, raw);
        scan_ui_asset_for_leaks(&rel, &norm)?;
        files.insert(rel, (norm, 0o644));
    }

    // 3. Systemd units under `deploy/systemd/`.
    let systemd_dir = source_root.join("deploy/systemd");
    if !systemd_dir.is_dir() {
        return Err(LifecycleError::prerequisite(
            "MISSING_ENTRYPOINT",
            "deploy/systemd directory is required",
        ));
    }
    let mut systemd_paths = Vec::new();
    collect_tree_files(&systemd_dir, &source_root, &mut systemd_paths)?;
    let mut systemd_units = Vec::new();
    for rel_pb in systemd_paths {
        let rel = rel_pb.to_string_lossy().replace('\\', "/");
        if !(rel.ends_with(".service")
            || rel.ends_with(".socket")
            || rel.ends_with(".slice")
            || rel.ends_with(".timer"))
        {
            continue;
        }
        let raw = fs::read(source_root.join(&rel_pb))
            .map_err(|e| LifecycleError::io(format!("read {rel}"), e))?;
        let norm = normalize_text_lf(&rel, raw);
        let sha = sha256_hex(&norm);
        let unit_name = Path::new(&rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let text = String::from_utf8(norm.clone()).map_err(|_| {
            LifecycleError::prerequisite("INVALID_SYSTEMD_UNIT", format!("{rel} is not UTF-8"))
        })?;
        let unit_meta = parse_systemd_unit_contract(&unit_name, &text, &rel, &sha)?;
        systemd_units.push(unit_meta);
        files.insert(rel, (norm, 0o644));
    }
    for req_unit in REQUIRED_SYSTEMD_UNITS {
        if !files.contains_key(*req_unit) {
            return Err(LifecycleError::prerequisite(
                "MISSING_ENTRYPOINT",
                format!("required systemd unit missing: {req_unit}"),
            ));
        }
    }

    // 4. SQL migrations under `rust/crates/xpanel-db/src/migrations/*.sql`.
    let migrations_dir = source_root.join("rust/crates/xpanel-db/src/migrations");
    if !migrations_dir.is_dir() {
        return Err(LifecycleError::prerequisite(
            "MISSING_MIGRATIONS",
            "rust/crates/xpanel-db/src/migrations is required",
        ));
    }
    let mut migration_paths = Vec::new();
    collect_tree_files(&migrations_dir, &source_root, &mut migration_paths)?;
    let mut migrations = Vec::new();
    for rel_pb in migration_paths {
        let rel = rel_pb.to_string_lossy().replace('\\', "/");
        let name = Path::new(&rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let Some(ver) = parse_migration_filename(&name) else {
            continue;
        };
        let raw = fs::read(source_root.join(&rel_pb))
            .map_err(|e| LifecycleError::io(format!("read {rel}"), e))?;
        let norm = normalize_text_lf(&rel, raw);
        let sha = sha256_hex(&norm);
        migrations.push(ReleaseMigrationMetadata {
            version: ver,
            name,
            path: rel.clone(),
            sha256: sha,
        });
        files.insert(rel, (norm, 0o644));
    }
    migrations.sort_by_key(|m| m.version);
    if migrations.is_empty() {
        return Err(LifecycleError::prerequisite(
            "MISSING_MIGRATIONS",
            "at least one SQL migration is required",
        ));
    }
    for (idx, m) in migrations.iter().enumerate() {
        if m.version as usize != idx + 1 {
            return Err(LifecycleError::prerequisite(
                "MISSING_MIGRATIONS",
                format!("migration sequence gap at version {}", idx + 1),
            ));
        }
    }
    let control_db_schema_version = migrations.last().map(|m| m.version).unwrap_or(0);

    // 5. Optional clean installer shell scripts (never .mjs/.ts/.js), and what one of them reads.
    let scripts = INSTALLER_SCRIPTS.iter().map(|rel| (*rel, 0o755));
    for (rel, mode) in scripts.chain(PHP_SOURCE_FILES.iter().map(|rel| (*rel, 0o644))) {
        let p = source_root.join(rel);
        if p.is_file() {
            let raw = fs::read(&p).map_err(|e| LifecycleError::io(format!("read {rel}"), e))?;
            files.insert(rel.to_string(), (normalize_text_lf(rel, raw), mode));
        }
    }
    for rel in LICENSE_FILES {
        let raw = fs::read(source_root.join(rel)).map_err(|e| {
            LifecycleError::prerequisite(
                "LICENSE_FILE_MISSING",
                format!("a release must carry {rel}: {e}"),
            )
        })?;
        files.insert(rel.to_string(), (normalize_text_lf(rel, raw), 0o644));
    }

    // 6. VERSION, the setting names this release knows, and SBOM provenance.
    let version_bytes = format!("{}\n", options.version).into_bytes();
    files.insert("VERSION".to_string(), (version_bytes, 0o644));
    files.insert(
        xpanel_state::state_keys::RELEASE_FILE.to_string(),
        (xpanel_state::state_keys::STATE_KEYS.into(), 0o644),
    );

    let web_assets: Vec<ReleaseWebAssetMetadata> = files
        .iter()
        .filter(|(p, _)| p.starts_with("apps/ui/dist/"))
        .map(|(p, (bytes, _))| ReleaseWebAssetMetadata {
            path: p.clone(),
            sha256: sha256_hex(bytes),
            bytes: bytes.len() as u64,
        })
        .collect();

    let sbom = json!({
        "bomFormat": "xpanel-sbom-v2",
        "specVersion": "2.0",
        "version": options.version,
        "runtime": ReleaseRuntimeDecl::rust_native(),
        "allowDirty": options.allow_dirty,
    });
    let mut sbom_bytes = serde_json::to_vec_pretty(&sbom)
        .map_err(|e| LifecycleError::json("serialize sbom-provenance.json", e))?;
    sbom_bytes.push(b'\n');
    let sbom_sha256 = sha256_hex(&sbom_bytes);
    files.insert("sbom-provenance.json".to_string(), (sbom_bytes, 0o644));

    // Final safety pass over all collected paths.
    let mut manifest_files = Vec::with_capacity(files.len());
    let mut total_unpacked_bytes = 0u64;
    for (path, (bytes, mode)) in &files {
        if !is_valid_archive_rel_path(path) {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_PATH",
                format!("invalid archive path: {path}"),
            ));
        }
        if let Some(reason) = is_forbidden_release_path(path) {
            return Err(LifecycleError::prerequisite(
                "FORBIDDEN_ARTIFACT_FILE",
                reason,
            ));
        }
        check_safe_mode(*mode, false)?;
        let len = bytes.len() as u64;
        total_unpacked_bytes = total_unpacked_bytes
            .checked_add(len)
            .ok_or_else(|| LifecycleError::prerequisite("LIMIT", "total bytes overflow"))?;
        manifest_files.push(ReleaseManifestFile {
            path: path.clone(),
            sha256: sha256_hex(bytes),
            bytes: len,
            mode: *mode,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }

    let core = ReleaseManifestCore {
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        version: options.version.clone(),
        control_db_schema_version,
        runtime: ReleaseRuntimeDecl::rust_native(),
        entrypoints: ReleaseEntrypointsDecl::default(),
        systemd_units,
        migrations,
        web_assets,
        sbom_sha256,
        total_unpacked_bytes,
        files: manifest_files,
    };

    let canonical_core = serde_json::to_string(&core)
        .map_err(|e| LifecycleError::json("serialize manifest core", e))?;
    let payload_sha256 = sha256_hex(canonical_core.as_bytes());
    let mac = compute_hmac_hex(&hmac_key, canonical_core.as_bytes())?;

    let manifest = ReleaseManifest {
        schema_version: core.schema_version,
        version: core.version,
        control_db_schema_version: core.control_db_schema_version,
        runtime: core.runtime.clone(),
        entrypoints: core.entrypoints,
        systemd_units: core.systemd_units,
        migrations: core.migrations,
        web_assets: core.web_assets,
        sbom_sha256: core.sbom_sha256,
        total_unpacked_bytes: core.total_unpacked_bytes,
        files: core.files,
        payload_sha256: payload_sha256.clone(),
        signature: ReleaseHmacSignature {
            algorithm: "hmac-sha256".to_string(),
            key_id: options.hmac_key_id.clone(),
            payload_sha256,
            mac,
        },
    };

    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| LifecycleError::json("serialize release-manifest.json", e))?;
    manifest_bytes.push(b'\n');
    let internal_manifest_sha256 = sha256_hex(&manifest_bytes);
    files.insert("release-manifest.json".to_string(), (manifest_bytes, 0o644));

    // Build deterministic USTAR .tar.gz in memory.
    let encoder = GzEncoder::new(Vec::new(), Compression::best());
    let mut builder = TarBuilder::new(encoder);
    for (rel_path, (bytes, mode)) in &files {
        let mut header = TarHeader::new_ustar();
        header.set_entry_type(TarEntryType::Regular);
        header.set_mode(*mode);
        header.set_uid(0);
        header.set_gid(0);
        header
            .set_username("root")
            .map_err(|e| LifecycleError::io("tar set_username", e))?;
        header
            .set_groupname("root")
            .map_err(|e| LifecycleError::io("tar set_groupname", e))?;
        header.set_mtime(DETERMINISTIC_MTIME_SECS);
        header.set_size(bytes.len() as u64);
        builder
            .append_data(&mut header, rel_path, bytes.as_slice())
            .map_err(|e| LifecycleError::io(format!("tar append {rel_path}"), e))?;
    }
    let encoder = builder
        .into_inner()
        .map_err(|e| LifecycleError::io("tar finish", e))?;
    let archive_bytes = encoder
        .finish()
        .map_err(|e| LifecycleError::io("gzip finish", e))?;

    let archive_sha256 = sha256_hex(&archive_bytes);
    let archive_len = archive_bytes.len() as u64;

    // Write archive exclusively (`O_CREAT | O_EXCL | O_NOFOLLOW`).
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o644)
            .open(&archive_path)
            .map_err(|e| LifecycleError::io(format!("create {}", archive_path.display()), e))?;
        f.write_all(&archive_bytes)
            .map_err(|e| LifecycleError::io(format!("write {}", archive_path.display()), e))?;
        f.sync_all()
            .map_err(|e| LifecycleError::io(format!("fsync {}", archive_path.display()), e))?;
    }

    // Write publisher manifest (.manifest.json) if Ed25519 key supplied, or unsigned error if missing.
    let (pub_key_id, pub_sig_hex) = if let Some((ed_id, sk)) = signing_key {
        let wire = publisher_wire_payload(
            &options.version,
            RELEASE_MANIFEST_SCHEMA_VERSION,
            &archive_sha256,
            total_unpacked_bytes,
        );
        let sig = sk.sign(&wire);
        (ed_id, hex::encode(sig.to_bytes()))
    } else {
        return Err(LifecycleError::prerequisite(
            "PUBLISHER_KEY_INVALID",
            "Ed25519 publisher signing key is required to emit release manifest",
        ));
    };

    let pub_manifest = PublisherManifest {
        version: options.version.clone(),
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        sha256: archive_sha256.clone(),
        bytes: total_unpacked_bytes,
        key_id: pub_key_id,
        signature: pub_sig_hex,
    };
    let mut pub_bytes = serde_json::to_vec_pretty(&pub_manifest)
        .map_err(|e| LifecycleError::json("serialize publisher manifest", e))?;
    pub_bytes.push(b'\n');
    let pub_manifest_sha256 = sha256_hex(&pub_bytes);

    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o644)
            .open(&manifest_path)
            .map_err(|e| LifecycleError::io(format!("create {}", manifest_path.display()), e))?;
        f.write_all(&pub_bytes)
            .map_err(|e| LifecycleError::io(format!("write {}", manifest_path.display()), e))?;
        f.sync_all()
            .map_err(|e| LifecycleError::io(format!("fsync {}", manifest_path.display()), e))?;
    }

    let _ = internal_manifest_sha256;

    Ok(PackageReceipt {
        version: options.version.clone(),
        schema_version: RELEASE_MANIFEST_SCHEMA_VERSION,
        archive_path,
        archive_sha256,
        archive_bytes: archive_len,
        manifest_path,
        manifest_sha256: pub_manifest_sha256,
        total_unpacked_bytes,
        files_count: manifest.files.len(),
        runtime: ReleaseRuntimeDecl::rust_native(),
    })
}

struct BoundedReader<R: Read> {
    inner: R,
    remaining: u64,
}

impl<R: Read> BoundedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit + 1,
        }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "expanded tar stream exceeds size limit",
            ));
        }
        let max_read = (buf.len() as u64).min(self.remaining) as usize;
        let n = self.inner.read(&mut buf[..max_read])?;
        self.remaining = self.remaining.saturating_sub(n as u64);
        if self.remaining == 0 && n > 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "expanded tar stream exceeds size limit",
            ));
        }
        Ok(n)
    }
}

/// The key named `key_id` in the keyring of trusted publishers.
fn trusted_publisher_key(keys_file: &Path, key_id: &str) -> Result<VerifyingKey> {
    let keys_bytes = fs::read(keys_file)
        .map_err(|e| LifecycleError::io(format!("read keys file {}", keys_file.display()), e))?;
    let keyring: TrustedPublisherKeyring = serde_json::from_slice(&keys_bytes)
        .map_err(|e| LifecycleError::json("parse trusted publisher keys file", e))?;
    if keyring.schema_version != 1 || keyring.keys.is_empty() || keyring.keys.len() > 8 {
        return Err(LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_KEYS_INVALID",
            "trusted publisher keyring schemaVersion/keys invalid",
        ));
    }

    let key_entry = keyring
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .ok_or_else(|| {
            LifecycleError::prerequisite(
                "INSTALL_PUBLISHER_UNTRUSTED",
                format!("publisher keyId {key_id} is not in trusted keyring"),
            )
        })?;
    if key_entry.algorithm != "ed25519" {
        return Err(LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_KEYS_INVALID",
            "only ed25519 publisher keys are supported",
        ));
    }

    VerifyingKey::from_public_key_pem(&key_entry.public_key).map_err(|e| {
        LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_KEYS_INVALID",
            format!("invalid Ed25519 public key PEM: {e}"),
        )
    })
}

/// Checks a publisher's signature, in hex, over `payload` with the trusted key named `key_id`.
pub(crate) fn verify_publisher_payload(
    keys_file: &Path,
    key_id: &str,
    payload: &[u8],
    signature: &str,
) -> Result<()> {
    let key = trusted_publisher_key(keys_file, key_id)?;
    let sig_vec = hex::decode(signature).map_err(|_| {
        LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_SIGNATURE_INVALID",
            "invalid hex in publisher signature",
        )
    })?;
    let sig_arr: [u8; 64] = sig_vec.try_into().map_err(|_| {
        LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_SIGNATURE_INVALID",
            "publisher signature must be 64 bytes",
        )
    })?;
    let sig = Signature::from_bytes(&sig_arr);
    key.verify_strict(payload, &sig).map_err(|_| {
        LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_SIGNATURE_INVALID",
            "Ed25519 publisher signature verification failed",
        )
    })
}

pub(crate) fn check_publisher_manifest(pub_manifest: &PublisherManifest) -> Result<()> {
    if !is_valid_semver_strict(&pub_manifest.version)
        || !is_lower_hex_64(&pub_manifest.sha256)
        || !is_valid_key_id(&pub_manifest.key_id)
        || pub_manifest.bytes == 0
        || pub_manifest.signature.len() != 128
        || !pub_manifest
            .signature
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_MANIFEST_INVALID",
            "invalid publisher manifest structure",
        ));
    }
    Ok(())
}

pub(crate) fn verify_publisher_manifest(
    pub_manifest: &PublisherManifest,
    keys_file: &Path,
) -> Result<()> {
    check_publisher_manifest(pub_manifest)?;
    let payload = publisher_wire_payload(
        &pub_manifest.version,
        pub_manifest.schema_version,
        &pub_manifest.sha256,
        pub_manifest.bytes,
    );
    verify_publisher_payload(
        keys_file,
        &pub_manifest.key_id,
        &payload,
        &pub_manifest.signature,
    )
}

fn verify_publisher_signature(
    pub_manifest: &PublisherManifest,
    keys_file: &Path,
    actual_archive_sha256: &str,
    internal: &ReleaseManifest,
) -> Result<()> {
    check_publisher_manifest(pub_manifest)?;
    if pub_manifest.version != internal.version
        || pub_manifest.sha256 != actual_archive_sha256
        || pub_manifest.bytes != internal.total_unpacked_bytes
        || (pub_manifest.schema_version != internal.schema_version
            && pub_manifest.schema_version != internal.control_db_schema_version)
    {
        return Err(LifecycleError::prerequisite(
            "INSTALL_PUBLISHER_RELEASE_MISMATCH",
            "publisher manifest metadata does not match archive",
        ));
    }

    verify_publisher_manifest(pub_manifest, keys_file)
}

pub fn verify_release_archive(
    archive: &Path,
    manifest: &Path,
    hmac_key_file: &Path,
    keys_file: &Path,
    expected_sha256: Option<&str>,
) -> Result<VerifiedArchive> {
    if let Some(exp) = expected_sha256 {
        let lower = exp.to_ascii_lowercase();
        if !is_lower_hex_64(&lower) {
            return Err(LifecycleError::usage(
                "INVALID_ARCHIVE_SHA256",
                "expected_sha256 must be 64 hex characters",
            ));
        }
    }

    let hmac_key = read_signing_key_bytes(hmac_key_file)?;
    let pub_bytes = fs::read(manifest).map_err(|e| {
        LifecycleError::io(format!("read publisher manifest {}", manifest.display()), e)
    })?;
    let pub_manifest: PublisherManifest = serde_json::from_slice(&pub_bytes)
        .map_err(|e| LifecycleError::json("parse publisher manifest", e))?;
    let pub_manifest_sha256 = sha256_hex(&pub_bytes);

    let archive_meta = fs::symlink_metadata(archive)
        .map_err(|e| LifecycleError::io(format!("lstat archive {}", archive.display()), e))?;
    if archive_meta.file_type().is_symlink() || !archive_meta.is_file() || archive_meta.nlink() != 1
    {
        return Err(LifecycleError::prerequisite(
            "UNSAFE_FILE",
            "archive must be a single-link regular file",
        ));
    }
    if archive_meta.size() == 0 || archive_meta.size() > MAX_COMPRESSED_BYTES {
        return Err(LifecycleError::prerequisite(
            "LIMIT",
            "archive compressed size out of bounds",
        ));
    }

    let mut archive_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(archive)
        .map_err(|e| LifecycleError::io(format!("open archive {}", archive.display()), e))?;
    let mut raw_archive = Vec::with_capacity(archive_meta.size() as usize);
    (&mut archive_file)
        .take(MAX_COMPRESSED_BYTES + 1)
        .read_to_end(&mut raw_archive)
        .map_err(|e| LifecycleError::io("read archive", e))?;
    if raw_archive.len() as u64 > MAX_COMPRESSED_BYTES {
        return Err(LifecycleError::prerequisite(
            "LIMIT",
            "archive exceeds 256 MiB compressed limit",
        ));
    }

    let actual_archive_sha256 = sha256_hex(&raw_archive);
    if let Some(exp) = expected_sha256
        && !constant_time_eq(
            actual_archive_sha256.as_bytes(),
            exp.to_ascii_lowercase().as_bytes(),
        )
    {
        return Err(LifecycleError::prerequisite(
            "ARCHIVE_CHECKSUM_MISMATCH",
            "archive SHA-256 does not match expected digest",
        ));
    }

    let gz = GzDecoder::new(Cursor::new(&raw_archive));
    let bounded = BoundedReader::new(gz, MAX_TAR_BYTES);
    let mut tar_reader = TarArchive::new(bounded);

    let mut entries = Vec::new();
    let mut seen_lower = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut seen_files = BTreeSet::new();
    let mut raw_manifest_bytes: Option<Vec<u8>> = None;

    let tar_entries = tar_reader.entries().map_err(|e| {
        LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("tar header read failed: {e}"))
    })?;

    for (idx, entry_res) in tar_entries.enumerate() {
        if idx >= MAX_ARCHIVE_MEMBERS {
            return Err(LifecycleError::prerequisite(
                "LIMIT",
                "archive member count exceeds limit",
            ));
        }
        let mut entry = entry_res.map_err(|e| {
            LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("corrupt tar entry: {e}"))
        })?;

        let entry_type = entry.header().entry_type();
        let is_dir = match entry_type {
            TarEntryType::Regular => false,
            TarEntryType::Directory => true,
            other => {
                return Err(LifecycleError::prerequisite(
                    "UNSAFE_ARCHIVE_ENTRY",
                    format!("forbidden tar entry type: {other:?}"),
                ));
            }
        };

        if entry
            .link_name()
            .map_err(|e| {
                LifecycleError::prerequisite(
                    "UNSAFE_ARCHIVE_ENTRY",
                    format!("invalid linkname: {e}"),
                )
            })?
            .is_some()
        {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_ARCHIVE_ENTRY",
                "tar entry specifies a link target",
            ));
        }

        let norm_path: String = {
            let path_bytes = entry.path_bytes();
            let raw_path = std::str::from_utf8(&path_bytes).map_err(|_| {
                LifecycleError::prerequisite("UNSAFE_PATH", "archive entry path is not valid UTF-8")
            })?;
            let trimmed = raw_path
                .strip_prefix("./")
                .unwrap_or(raw_path)
                .trim_end_matches('/');
            if !is_valid_archive_rel_path(trimmed) {
                return Err(LifecycleError::prerequisite(
                    "ARCHIVE_PATH_TRAVERSAL",
                    format!("unsafe archive entry path: {raw_path}"),
                ));
            }
            trimmed.to_string()
        };

        if let Some(reason) = is_forbidden_release_path(&norm_path) {
            return Err(LifecycleError::prerequisite(
                "FORBIDDEN_ARTIFACT_FILE",
                format!("{reason}: {norm_path}"),
            ));
        }

        let uid = entry.header().uid().map_err(|e| {
            LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("bad uid: {e}"))
        })?;
        let gid = entry.header().gid().map_err(|e| {
            LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("bad gid: {e}"))
        })?;
        if uid != 0 || gid != 0 {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_FILE_OWNER",
                format!("entry {norm_path} is not root-owned (uid={uid}, gid={gid})"),
            ));
        }
        if let Ok(Some(uname)) = entry.header().username()
            && !uname.is_empty()
            && uname != "root"
        {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_FILE_OWNER",
                format!("entry {norm_path} owner name is {uname}, expected root"),
            ));
        }
        if let Ok(Some(gname)) = entry.header().groupname()
            && !gname.is_empty()
            && gname != "root"
        {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_FILE_OWNER",
                format!("entry {norm_path} group name is {gname}, expected root"),
            ));
        }

        let mode = entry.header().mode().map_err(|e| {
            LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("bad mode: {e}"))
        })? & 0o7777;
        check_safe_mode(mode, is_dir)?;

        let lower = norm_path.to_ascii_lowercase();
        if !seen_lower.insert(lower.clone()) {
            return Err(LifecycleError::prerequisite(
                "DUPLICATE_ARCHIVE_ENTRY",
                format!("duplicate or case-aliased archive entry: {norm_path}"),
            ));
        }

        // Reject file shadowing directory or directory shadowing file.
        let parts: Vec<&str> = norm_path.split('/').collect();
        for i in 1..parts.len() {
            let prefix = parts[..i].join("/").to_ascii_lowercase();
            if seen_files.contains(&prefix) {
                return Err(LifecycleError::prerequisite(
                    "UNSAFE_PATH",
                    format!("archive file shadows directory at {norm_path}"),
                ));
            }
            seen_dirs.insert(prefix);
        }

        if is_dir {
            if entry.header().size().unwrap_or(0) != 0 {
                return Err(LifecycleError::prerequisite(
                    "CORRUPT_ARCHIVE",
                    format!("directory entry {norm_path} has nonzero size"),
                ));
            }
            seen_dirs.insert(lower);
            continue;
        }
        if seen_dirs.contains(&lower) {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_PATH",
                format!("archive file {norm_path} shadows existing directory"),
            ));
        }
        seen_files.insert(lower);

        let max_bytes = if norm_path == "release-manifest.json" {
            MAX_MANIFEST_BYTES
        } else {
            MAX_FILE_BYTES
        };
        let declared_size = entry.header().size().map_err(|e| {
            LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("bad size: {e}"))
        })?;
        if declared_size > max_bytes {
            return Err(LifecycleError::prerequisite(
                "LIMIT",
                format!("entry {norm_path} exceeds file byte limit"),
            ));
        }

        let mut content = Vec::with_capacity(declared_size as usize);
        (&mut entry)
            .take(max_bytes + 1)
            .read_to_end(&mut content)
            .map_err(|e| {
                LifecycleError::prerequisite("CORRUPT_ARCHIVE", format!("read {norm_path}: {e}"))
            })?;
        if content.len() as u64 != declared_size || content.len() as u64 > max_bytes {
            return Err(LifecycleError::prerequisite(
                "CORRUPT_ARCHIVE",
                format!("entry {norm_path} size mismatch"),
            ));
        }

        if norm_path == "release-manifest.json" {
            if mode != 0o644 {
                return Err(LifecycleError::prerequisite(
                    "UNSAFE_MODE",
                    "release-manifest.json mode must be 0644",
                ));
            }
            raw_manifest_bytes = Some(content);
            continue;
        }

        let sha = sha256_hex(&content);
        entries.push(VerifiedArchiveEntry {
            path: norm_path.to_string(),
            sha256: sha,
            mode,
            bytes: content,
        });
    }

    let raw_manifest = raw_manifest_bytes.ok_or_else(|| {
        LifecycleError::prerequisite(
            "MANIFEST_MISSING",
            "release-manifest.json missing from archive",
        )
    })?;
    let internal: ReleaseManifest = serde_json::from_slice(&raw_manifest)
        .map_err(|e| LifecycleError::json("parse release-manifest.json", e))?;

    verify_manifest_signature(&internal, &hmac_key)?;

    // Cross-check manifest inventory against tar entries 1:1.
    let mut entry_map: BTreeMap<&str, &VerifiedArchiveEntry> = BTreeMap::new();
    for e in &entries {
        entry_map.insert(e.path.as_str(), e);
    }

    let mut manifest_paths = BTreeSet::new();
    let mut total_bytes = 0u64;
    for f in &internal.files {
        if !is_valid_archive_rel_path(&f.path) || !manifest_paths.insert(f.path.as_str()) {
            return Err(LifecycleError::prerequisite(
                "MANIFEST_INVALID",
                format!("invalid or duplicate manifest path: {}", f.path),
            ));
        }
        if let Some(reason) = is_forbidden_release_path(&f.path) {
            return Err(LifecycleError::prerequisite(
                "FORBIDDEN_ARTIFACT_FILE",
                reason,
            ));
        }
        if f.owner != "root" || f.group != "root" {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_OWNER",
                "manifest entry must be root:root",
            ));
        }
        check_safe_mode(f.mode, false)?;
        let Some(actual) = entry_map.get(f.path.as_str()) else {
            return Err(LifecycleError::prerequisite(
                "MISSING_FILE",
                format!("manifest file missing from archive: {}", f.path),
            ));
        };
        if actual.sha256 != f.sha256
            || actual.bytes.len() as u64 != f.bytes
            || actual.mode != f.mode
        {
            return Err(LifecycleError::prerequisite(
                "CHECKSUM_MISMATCH",
                format!("archive entry {} differs from signed manifest", f.path),
            ));
        }
        total_bytes = total_bytes.checked_add(f.bytes).ok_or_else(|| {
            LifecycleError::prerequisite("LIMIT", "total unpacked bytes overflow")
        })?;
    }
    if total_bytes != internal.total_unpacked_bytes {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            "totalUnpackedBytes mismatch",
        ));
    }
    for e in &entries {
        if !manifest_paths.contains(e.path.as_str()) {
            return Err(LifecycleError::prerequisite(
                "UNEXPECTED_FILE",
                format!("archive contains unmanifested file: {}", e.path),
            ));
        }
    }

    // Verify required rust-native payload contents.
    for req_bin in REQUIRED_RUST_BINARIES {
        let Some(bin) = entry_map.get(req_bin) else {
            return Err(LifecycleError::prerequisite(
                "MISSING_ENTRYPOINT",
                format!("missing required rust binary: {req_bin}"),
            ));
        };
        if bin.mode != 0o755 || !is_elf_binary(&bin.bytes) {
            return Err(LifecycleError::prerequisite(
                "DAEMON_BINARY_INVALID",
                format!("binary {req_bin} must be 0755 ELF"),
            ));
        }
    }
    if !entry_map.contains_key(REQUIRED_UI_ENTRYPOINT) {
        return Err(LifecycleError::prerequisite(
            "MISSING_ENTRYPOINT",
            "missing apps/ui/dist/index.html",
        ));
    }
    for req_unit in REQUIRED_SYSTEMD_UNITS {
        let Some(unit) = entry_map.get(req_unit) else {
            return Err(LifecycleError::prerequisite(
                "MISSING_ENTRYPOINT",
                format!("missing required systemd unit: {req_unit}"),
            ));
        };
        let text = std::str::from_utf8(&unit.bytes).map_err(|_| {
            LifecycleError::prerequisite("INVALID_SYSTEMD_UNIT", "systemd unit is not UTF-8")
        })?;
        let name = Path::new(req_unit)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        parse_systemd_unit_contract(name, text, req_unit, &unit.sha256)?;
    }

    let migration_paths: Vec<&str> = entries
        .iter()
        .map(|e| e.path.as_str())
        .filter(|p| p.starts_with("rust/crates/xpanel-db/src/migrations/") && p.ends_with(".sql"))
        .collect();
    if migration_paths.is_empty()
        || migration_paths.len() != internal.migrations.len()
        || internal.control_db_schema_version as usize != internal.migrations.len()
    {
        return Err(LifecycleError::prerequisite(
            "MISSING_MIGRATIONS",
            "SQLite migration inventory mismatch",
        ));
    }

    let version_entry = entry_map.get("VERSION").ok_or_else(|| {
        LifecycleError::prerequisite("MANIFEST_INVALID", "VERSION file missing from archive")
    })?;
    if String::from_utf8_lossy(&version_entry.bytes).trim() != internal.version {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            "VERSION file does not match manifest version",
        ));
    }
    let sbom_entry = entry_map.get("sbom-provenance.json").ok_or_else(|| {
        LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            "sbom-provenance.json missing from archive",
        )
    })?;
    if sbom_entry.sha256 != internal.sbom_sha256 {
        return Err(LifecycleError::prerequisite(
            "SBOM_MISMATCH",
            "sbom-provenance.json digest mismatch",
        ));
    }

    verify_publisher_signature(&pub_manifest, keys_file, &actual_archive_sha256, &internal)?;

    Ok(VerifiedArchive {
        archive_sha256: actual_archive_sha256,
        manifest_sha256: pub_manifest_sha256,
        manifest: internal,
        publisher: pub_manifest,
        entries,
    })
}

fn verify_manifest_signature(internal: &ReleaseManifest, hmac_key: &[u8]) -> Result<()> {
    if internal.schema_version != RELEASE_MANIFEST_SCHEMA_VERSION {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            format!("expected schemaVersion 2, got {}", internal.schema_version),
        ));
    }
    if internal.runtime.execution_mode != "rust-native" || internal.runtime.target != "linux-x64" {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            "release runtime must be rust-native / linux-x64",
        ));
    }
    if !is_valid_semver_strict(&internal.version) {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_INVALID",
            "invalid manifest version",
        ));
    }
    if internal.signature.algorithm != "hmac-sha256"
        || !is_valid_key_id(&internal.signature.key_id)
        || !is_lower_hex_64(&internal.payload_sha256)
        || !is_lower_hex_64(&internal.signature.payload_sha256)
        || !is_lower_hex_64(&internal.signature.mac)
    {
        return Err(LifecycleError::prerequisite(
            "SIGNATURE_INVALID",
            "malformed HMAC signature metadata in release-manifest.json",
        ));
    }

    let core = ReleaseManifestCore {
        schema_version: internal.schema_version,
        version: internal.version.clone(),
        control_db_schema_version: internal.control_db_schema_version,
        runtime: internal.runtime.clone(),
        entrypoints: internal.entrypoints.clone(),
        systemd_units: internal.systemd_units.clone(),
        migrations: internal.migrations.clone(),
        web_assets: internal.web_assets.clone(),
        sbom_sha256: internal.sbom_sha256.clone(),
        total_unpacked_bytes: internal.total_unpacked_bytes,
        files: internal.files.clone(),
    };
    let canonical_core = serde_json::to_string(&core)
        .map_err(|e| LifecycleError::json("serialize manifest core", e))?;
    let actual_payload_sha = sha256_hex(canonical_core.as_bytes());
    if !constant_time_eq(
        actual_payload_sha.as_bytes(),
        internal.payload_sha256.as_bytes(),
    ) || !constant_time_eq(
        actual_payload_sha.as_bytes(),
        internal.signature.payload_sha256.as_bytes(),
    ) {
        return Err(LifecycleError::prerequisite(
            "MANIFEST_TAMPERED",
            "manifest payloadSha256 mismatch",
        ));
    }
    let expected_mac = compute_hmac_hex(hmac_key, canonical_core.as_bytes())?;
    if !constant_time_eq(expected_mac.as_bytes(), internal.signature.mac.as_bytes()) {
        return Err(LifecycleError::prerequisite(
            "SIGNATURE_INVALID",
            "HMAC-SHA256 verification failed for release-manifest.json",
        ));
    }

    Ok(())
}

fn tree_error(path: &Path) -> LifecycleError {
    LifecycleError::prerequisite(
        "RELEASE_TREE_INVALID",
        format!("unsafe or mismatched release file: {}", path.display()),
    )
}

/// Validate the complete on-disk inventory before trusting a previously extracted release.
/// Use the signed archive's manifest for install and the local HMAC for an installed release.
pub(crate) fn verify_release_tree(
    root: &Path,
    expected: Option<&ReleaseManifest>,
    key_path: &Path,
) -> Result<ReleaseManifest> {
    let is_root = geteuid().as_raw() == 0;
    if is_root {
        verify_trusted_dir(root)?;
    }
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() {
        return Err(tree_error(root));
    }
    let manifest_path = root.join("release-manifest.json");
    let meta = fs::symlink_metadata(&manifest_path)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.len() > MAX_MANIFEST_BYTES
        || meta.mode() & 0o7777 != 0o644
        || (is_root && meta.uid() != 0)
    {
        return Err(tree_error(&manifest_path));
    }
    let manifest: ReleaseManifest = serde_json::from_slice(&fs::read(&manifest_path)?)
        .map_err(|e| LifecycleError::json("parse installed release manifest", e))?;
    if let Some(expected) = expected {
        if *expected != manifest {
            return Err(tree_error(&manifest_path));
        }
    } else {
        verify_manifest_signature(&manifest, &read_signing_key_bytes(key_path)?)?;
    }
    let mut files = BTreeMap::new();
    let mut dirs = BTreeSet::new();
    for file in &manifest.files {
        if !is_valid_archive_rel_path(&file.path) || file.bytes > MAX_FILE_BYTES {
            return Err(tree_error(&manifest_path));
        }
        let path = root.join(&file.path);
        for dir in path.ancestors().skip(1).take_while(|p| *p != root) {
            dirs.insert(dir.to_path_buf());
        }
        if files.insert(path, file).is_some() {
            return Err(tree_error(&manifest_path));
        }
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path == manifest_path {
                continue;
            }
            let meta = fs::symlink_metadata(&path)?;
            if is_root && meta.uid() != 0 {
                return Err(tree_error(&path));
            }
            if meta.is_dir() && meta.mode() & 0o7022 == 0 && dirs.remove(&path) {
                stack.push(path);
                continue;
            }
            let file = files.remove(&path).ok_or_else(|| tree_error(&path))?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.mode() & 0o7777 != file.mode
                || meta.len() != file.bytes
                || sha256_hex(&fs::read(&path)?) != file.sha256
            {
                return Err(tree_error(&path));
            }
        }
    }
    if !files.is_empty() || !dirs.is_empty() {
        return Err(tree_error(root));
    }
    Ok(manifest)
}

fn ensure_safe_extract_dir(dir: &Path, root_owned: bool) -> Result<()> {
    if !dir.exists() {
        if let Some(parent) = dir.parent() {
            ensure_safe_extract_dir(parent, root_owned)?;
        }
        fs::create_dir(dir)
            .map_err(|e| LifecycleError::io(format!("mkdir {}", dir.display()), e))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
            .map_err(|e| LifecycleError::io(format!("chmod {}", dir.display()), e))?;
        if root_owned {
            chown(dir, Some(0), Some(0))
                .map_err(|e| LifecycleError::io(format!("chown {}", dir.display()), e))?;
        }
    }
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| LifecycleError::io(format!("lstat {}", dir.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(LifecycleError::prerequisite(
            "UNSAFE_TREE",
            format!("extract path {} is not a real directory", dir.display()),
        ));
    }
    if root_owned && (meta.uid() != 0 || (meta.mode() & 0o022) != 0) {
        return Err(LifecycleError::prerequisite(
            "UNSAFE_TREE",
            format!("extract directory {} is not root-owned/safe", dir.display()),
        ));
    }
    Ok(())
}

pub fn extract_authenticated_release(verified: &VerifiedArchive, dest: &Path) -> Result<()> {
    if dest.as_os_str().is_empty() || dest.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(LifecycleError::usage(
            "OPTIONS",
            "destination path must not be empty or contain '..'",
        ));
    }
    let is_root = geteuid().as_raw() == 0;
    if is_root
        && dest.is_absolute()
        && let Some(parent) = dest.parent()
        && parent.exists()
    {
        verify_trusted_dir(parent)?;
    }
    ensure_safe_extract_dir(dest, is_root)?;

    let mut created_dirs = BTreeSet::new();
    for entry in &verified.entries {
        if !is_valid_archive_rel_path(&entry.path) {
            return Err(LifecycleError::prerequisite(
                "UNSAFE_PATH",
                "invalid verified entry path",
            ));
        }
        let target = dest.join(&entry.path);
        if let Some(parent) = target.parent()
            && created_dirs.insert(parent.to_path_buf())
        {
            ensure_safe_extract_dir(parent, is_root)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(entry.mode)
            .open(&target)
            .map_err(|e| LifecycleError::io(format!("create {}", target.display()), e))?;
        file.write_all(&entry.bytes)
            .map_err(|e| LifecycleError::io(format!("write {}", target.display()), e))?;
        file.set_permissions(fs::Permissions::from_mode(entry.mode))
            .map_err(|e| LifecycleError::io(format!("chmod {}", target.display()), e))?;
        // The panel's agent runs under another group, and the retention removes only root's own.
        if is_root {
            fchown(&file, Some(0), Some(0))
                .map_err(|e| LifecycleError::io(format!("chown {}", target.display()), e))?;
        }
        file.sync_all()
            .map_err(|e| LifecycleError::io(format!("fsync {}", target.display()), e))?;
    }

    // Write verified release-manifest.json at dest root as well.
    let manifest_target = dest.join("release-manifest.json");
    let mut manifest_bytes = serde_json::to_vec_pretty(&verified.manifest)
        .map_err(|e| LifecycleError::json("serialize extracted release-manifest.json", e))?;
    manifest_bytes.push(b'\n');
    let mut mf = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o644)
        .open(&manifest_target)
        .map_err(|e| LifecycleError::io("create release-manifest.json", e))?;
    mf.write_all(&manifest_bytes)
        .map_err(|e| LifecycleError::io("write release-manifest.json", e))?;
    mf.set_permissions(fs::Permissions::from_mode(0o644))
        .map_err(|e| LifecycleError::io("chmod release-manifest.json", e))?;
    mf.sync_all()
        .map_err(|e| LifecycleError::io("fsync release-manifest.json", e))?;

    if let Ok(dir_file) = File::open(dest) {
        let _ = dir_file.sync_all();
    }

    Ok(())
}

/// Puts a verified release at `dest`, true, or finds that release there already, as after a
/// rollback, false. A folder that holds anything else stays as it is.
pub fn place_release(verified: &VerifiedArchive, dest: &Path, key_path: &Path) -> Result<bool> {
    let empty = match fs::read_dir(dest) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(LifecycleError::io(format!("read {}", dest.display()), e)),
    };
    if empty {
        extract_authenticated_release(verified, dest)?;
        return Ok(true);
    }
    verify_release_tree(dest, Some(&verified.manifest), key_path).map_err(|e| {
        LifecycleError::prerequisite(
            "RELEASE_FOLDER_DIFFERS",
            format!(
                "{} is there already and does not hold release {} as this archive has it; \
                 nothing was changed: {}",
                dest.display(),
                verified.manifest.version,
                e.message()
            ),
        )
    })?;
    Ok(false)
}

// =================================================================================================
// Release Retention (`scripts/release-retention.mjs` faithful port)
// =================================================================================================

#[derive(Debug, Clone)]
pub struct RetentionHost {
    pub root: PathBuf,
    pub uid: u32,
    pub gid: u32,
    pub now_ms: i64,
    pub process_releases: Option<Vec<String>>,
    pub mounts: Option<Vec<String>>,
}

impl RetentionHost {
    pub fn native_linux_root() -> Result<Self> {
        if !cfg!(target_os = "linux") || getuid().as_raw() != 0 || geteuid().as_raw() != 0 {
            return Err(LifecycleError::prerequisite(
                "RELEASE_RETENTION_ROOT_REQUIRED",
                "release retention requires Linux root",
            ));
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Ok(Self {
            root: PathBuf::from("/"),
            uid: 0,
            gid: 0,
            now_ms,
            process_releases: None,
            mounts: None,
        })
    }

    fn at(&self, rel: &str) -> PathBuf {
        let trimmed = rel.trim_start_matches('/');
        if trimmed.is_empty() {
            self.root.clone()
        } else {
            self.root.join(trimmed)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionFact {
    pub id: String,
    pub phase: String,
    pub selected: Option<String>,
    pub previous: String,
    pub target: String,
    /// The file name of the copy it made of the control database.
    pub database: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedFact {
    pub name: String,
    pub version: String,
    pub complete: bool,
    pub marker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingFact {
    pub name: String,
    pub changed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionFacts {
    pub current: String,
    pub transitions: Vec<TransitionFact>,
    pub helper: Option<String>,
    pub prepared: Vec<PreparedFact>,
    pub units: Vec<String>,
    pub processes: Vec<String>,
    pub releases: Vec<String>,
    pub staging: Vec<StagingFact>,
    /// The copies updates made of the control database, by file name.
    pub databases: Vec<String>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptItem {
    pub kind: String,
    pub name: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveItem {
    pub kind: String,
    pub name: String,
    pub version: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPlan {
    pub current: String,
    pub kept: Vec<KeptItem>,
    pub remove: Vec<RemoveItem>,
}

pub(crate) fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> (u64, u64, u64) {
        let mut it = s.split('.');
        let x = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let y = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let z = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        (x, y, z)
    };
    parse(a).cmp(&parse(b))
}

fn version_of_release_root(raw: &str) -> Option<String> {
    let ver = raw.strip_prefix("/opt/xpanel/releases/")?;
    if is_valid_semver_strict(ver) {
        Some(ver.to_string())
    } else {
        None
    }
}

fn extract_release_references(text: &str, out: &mut BTreeSet<String>) {
    let prefix = "/opt/xpanel/releases/";
    let mut rest = text;
    while let Some(idx) = rest.find(prefix) {
        rest = &rest[idx + prefix.len()..];
        let mut dot_count = 0usize;
        let mut end = 0usize;
        for (i, ch) in rest.char_indices() {
            if ch.is_ascii_digit() {
                end = i + 1;
            } else if ch == '.' && dot_count < 2 {
                dot_count += 1;
                end = i + 1;
            } else {
                break;
            }
        }
        let candidate = &rest[..end];
        if is_valid_semver_strict(candidate) {
            out.insert(candidate.to_string());
        }
    }
}

fn read_retention_record(
    host: &RetentionHost,
    rel_path: &str,
    max_bytes: u64,
) -> Result<Option<Value>> {
    let abs = host.at(rel_path);
    let meta = match fs::symlink_metadata(&abs) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                format!("cannot inspect record {rel_path}"),
            ));
        }
    };
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || meta.uid() != host.uid
        || meta.nlink() != 1
        || (meta.mode() & 0o022) != 0
        || meta.size() > max_bytes
    {
        return Err(LifecycleError::attention(
            "RELEASE_RETENTION_RECORD_UNVERIFIED",
            format!("record {rel_path} failed ownership/mode verification"),
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&abs)
        .map_err(|_| {
            LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                format!("failed to open {rel_path}"),
            )
        })?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                format!("failed to read {rel_path}"),
            )
        })?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|_| {
        LifecycleError::attention(
            "RELEASE_RETENTION_RECORD_UNVERIFIED",
            format!("invalid JSON in {rel_path}"),
        )
    })?;
    Ok(Some(val))
}

fn sorted_dir_names(host: &RetentionHost, rel_path: &str) -> Result<Vec<String>> {
    let abs = host.at(rel_path);
    let entries = match fs::read_dir(&abs) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LifecycleError::io(format!("readdir {rel_path}"), e)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|e| LifecycleError::io(format!("readdir entry {rel_path}"), e))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// Where an update keeps the copy it makes of the control database before it switches.
const DATABASE_COPIES: &str = "/var/lib/xpanel-lifecycle/backups";

fn assert_retention_ancestry(host: &RetentionHost) -> Result<()> {
    let dirs = [
        "/",
        "/opt",
        "/opt/xpanel",
        "/opt/xpanel/releases",
        "/var",
        "/var/lib",
        "/var/lib/xpanel-lifecycle",
        "/opt/xpanel/staging",
        "/var/lib/xpanel-lifecycle/prepared",
        "/var/lib/xpanel-lifecycle/installation-transitions",
        "/var/lib/xpanel-lifecycle/release-retention",
        DATABASE_COPIES,
    ];
    for (idx, rel) in dirs.iter().enumerate() {
        let abs = host.at(rel);
        let meta = match fs::symlink_metadata(&abs) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && idx >= 7 => continue,
            Err(_) => {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_ANCESTRY_UNSAFE",
                    format!("missing required retention directory {rel}"),
                ));
            }
        };
        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || meta.uid() != host.uid
            || (meta.mode() & 0o022) != 0
        {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_ANCESTRY_UNSAFE",
                format!("unsafe directory ancestry at {rel}"),
            ));
        }
    }
    Ok(())
}

fn observe_process_releases() -> Result<Vec<String>> {
    let mut versions = BTreeSet::new();
    let entries = fs::read_dir("/proc").map_err(|e| LifecycleError::io("readdir /proc", e))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_string_lossy();
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(cwd) = fs::read_link(format!("/proc/{pid}/cwd")) {
            extract_release_references(&cwd.to_string_lossy(), &mut versions);
        }
        if let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe")) {
            extract_release_references(&exe.to_string_lossy(), &mut versions);
        }
        if let Ok(cmd) = fs::read(format!("/proc/{pid}/cmdline")) {
            let text = String::from_utf8_lossy(&cmd).replace('\0', " ");
            extract_release_references(&text, &mut versions);
        }
    }
    Ok(versions.into_iter().collect())
}

pub fn observe_release_retention(host: &RetentionHost) -> Result<RetentionFacts> {
    assert_retention_ancestry(host)?;
    if fs::symlink_metadata(host.at("/var/lib/xpanel-lifecycle/writer-barrier.json")).is_ok() {
        return Err(LifecycleError::lock_busy(
            "RELEASE_RETENTION_OPERATION_OPEN",
            "writer-barrier.json is present",
        ));
    }
    let head = read_retention_record(host, "/var/lib/xpanel-lifecycle/HEAD", 16 * 1024)?
        .ok_or_else(|| {
            LifecycleError::attention("RELEASE_RETENTION_RECORD_UNVERIFIED", "HEAD missing")
        })?;
    let head_schema = head.get("schemaVersion").and_then(Value::as_u64);
    if !matches!(head_schema, Some(1 | 2)) {
        return Err(LifecycleError::attention(
            "RELEASE_RETENTION_RECORD_UNVERIFIED",
            "HEAD schemaVersion invalid",
        ));
    }
    let head_phase = head.get("phase").and_then(Value::as_str).unwrap_or("");
    if !matches!(head_phase, "idle" | "retired") {
        return Err(LifecycleError::lock_busy(
            "RELEASE_RETENTION_OPERATION_OPEN",
            format!("HEAD phase is {head_phase}"),
        ));
    }

    for name in sorted_dir_names(host, "/var/lib/xpanel-lifecycle")? {
        if name.starts_with("coordinator-rotation-")
            && name.ends_with(".json")
            && let Some(rot) = read_retention_record(
                host,
                &format!("/var/lib/xpanel-lifecycle/{name}"),
                1024 * 1024,
            )?
        {
            if rot.get("kind").and_then(Value::as_str) != Some("xpanel-coordinator-rotation") {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    "invalid coordinator rotation record",
                ));
            }
            let phase = rot.get("phase").and_then(Value::as_str).unwrap_or("");
            if !matches!(phase, "complete" | "rolled_back") {
                return Err(LifecycleError::lock_busy(
                    "RELEASE_RETENTION_OPERATION_OPEN",
                    format!("coordinator rotation open: {phase}"),
                ));
            }
        }
    }

    let current_link = fs::read_link(host.at("/opt/xpanel/current")).map_err(|_| {
        LifecycleError::attention(
            "RELEASE_RETENTION_CURRENT_UNVERIFIED",
            "/opt/xpanel/current symlink unreadable",
        )
    })?;
    let link_str = current_link.to_string_lossy();
    let root_prefix = if host.root == Path::new("/") {
        String::new()
    } else {
        host.root
            .to_string_lossy()
            .trim_end_matches('/')
            .to_string()
    };
    let normalized_link = if !root_prefix.is_empty() && link_str.starts_with(&root_prefix) {
        &link_str[root_prefix.len()..]
    } else {
        link_str.as_ref()
    };
    let current = version_of_release_root(normalized_link).ok_or_else(|| {
        LifecycleError::attention(
            "RELEASE_RETENTION_CURRENT_UNVERIFIED",
            "/opt/xpanel/current does not point to a valid release version",
        )
    })?;
    let current_dir = host.at(&format!("/opt/xpanel/releases/{current}"));
    if !current_dir.is_dir()
        || fs::canonicalize(host.at("/opt/xpanel/current")).ok()
            != fs::canonicalize(&current_dir).ok()
    {
        return Err(LifecycleError::attention(
            "RELEASE_RETENTION_CURRENT_UNVERIFIED",
            "current symlink target mismatch",
        ));
    }

    let installed = read_retention_record(
        host,
        "/var/lib/xpanel-lifecycle/installation.json",
        64 * 1024,
    )?
    .ok_or_else(|| {
        LifecycleError::attention(
            "RELEASE_RETENTION_CURRENT_UNVERIFIED",
            "installation.json missing",
        )
    })?;
    let bootstrap =
        read_retention_record(host, "/var/lib/xpanel-lifecycle/bootstrap.json", 64 * 1024)?
            .ok_or_else(|| {
                LifecycleError::attention(
                    "RELEASE_RETENTION_CURRENT_UNVERIFIED",
                    "bootstrap.json missing",
                )
            })?;
    if installed.get("status").and_then(Value::as_str) != Some("active")
        || installed
            .get("source")
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str)
            != Some(current.as_str())
        || bootstrap.get("version").and_then(Value::as_str) != Some(current.as_str())
        || bootstrap.get("releaseRoot").and_then(Value::as_str)
            != Some(format!("/opt/xpanel/releases/{current}").as_str())
    {
        return Err(LifecycleError::attention(
            "RELEASE_RETENTION_CURRENT_UNVERIFIED",
            "installation.json/bootstrap.json disagree with current symlink",
        ));
    }

    let mut transitions = Vec::new();
    for name in sorted_dir_names(host, "/var/lib/xpanel-lifecycle/installation-transitions")? {
        if name.ends_with(".tmp") {
            continue;
        }
        let Some(id) = name.strip_suffix(".json") else {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                "unexpected file in installation-transitions",
            ));
        };
        if Uuid::parse_str(id).is_err() {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                "non-UUID transition filename",
            ));
        }
        let val = read_retention_record(
            host,
            &format!("/var/lib/xpanel-lifecycle/installation-transitions/{name}"),
            1024 * 1024,
        )?
        .ok_or_else(|| {
            LifecycleError::attention("RELEASE_RETENTION_RECORD_UNVERIFIED", "missing transition")
        })?;
        let previous = val
            .get("previousTarget")
            .and_then(Value::as_str)
            .and_then(version_of_release_root)
            .ok_or_else(|| {
                LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    "bad previousTarget",
                )
            })?;
        // Only the journal the upgrade writes (crate::transition::TransitionJournal) is read.
        if val.get("schemaVersion").and_then(Value::as_u64) != Some(2) {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                format!("transition {name} is not a schema 2 journal"),
            ));
        }
        let target = val
            .get("targetRoot")
            .and_then(Value::as_str)
            .and_then(version_of_release_root)
            .ok_or_else(|| {
                LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    format!("transition {name} has a bad targetRoot"),
                )
            })?;
        let phase = val
            .get("phase")
            .and_then(Value::as_str)
            .filter(|p| {
                matches!(
                    *p,
                    "prepared" | "selecting" | "selected" | "publishing" | "published"
                )
            })
            .ok_or_else(|| {
                LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    "bad transition phase",
                )
            })?
            .to_string();
        let selected = match val.get("selected") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) if matches!(s.as_str(), "target" | "previous") => {
                Some(s.clone())
            }
            _ => {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    "bad transition selected",
                ));
            }
        };
        transitions.push(TransitionFact {
            id: id.to_string(),
            phase,
            selected,
            previous,
            target,
            database: val
                .get("dbBackupPath")
                .and_then(Value::as_str)
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned()),
        });
    }

    if let Some(published_id) = bootstrap
        .get("installationTransition")
        .and_then(|t| t.get("operationId"))
        .and_then(Value::as_str)
    {
        let found = transitions.iter().find(|t| t.id == published_id);
        let ok = found.is_some_and(|t| {
            t.phase == "published"
                && match t.selected.as_deref() {
                    Some("target") => t.target == current,
                    Some("previous") => t.previous == current,
                    _ => false,
                }
        });
        if !ok {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_CURRENT_UNVERIFIED",
                "bootstrap transition does not match current release",
            ));
        }
    }

    let coordinator = read_retention_record(
        host,
        "/var/lib/xpanel-lifecycle/coordinator.json",
        32 * 1024,
    )?;
    let helper = match coordinator {
        None => None,
        Some(val) => {
            let root = val
                .get("helper")
                .and_then(|h| h.get("releaseRoot"))
                .and_then(Value::as_str)
                .and_then(version_of_release_root)
                .ok_or_else(|| {
                    LifecycleError::attention(
                        "RELEASE_RETENTION_RECORD_UNVERIFIED",
                        "invalid coordinator.json",
                    )
                })?;
            Some(root)
        }
    };

    let mut prepared = Vec::new();
    for name in sorted_dir_names(host, "/var/lib/xpanel-lifecycle/prepared")? {
        if let Some(ver) = name.strip_prefix("version-")
            && is_valid_semver_strict(ver)
        {
            let version = ver.to_string();
            prepared.push(PreparedFact {
                name,
                version,
                complete: true,
                marker: true,
            });
            continue;
        }
        if !is_lower_hex_64(&name) {
            return Err(LifecycleError::attention(
                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                format!("unexpected entry in prepared: {name}"),
            ));
        }
        let prep_rec = read_retention_record(
            host,
            &format!("/var/lib/xpanel-lifecycle/prepared/{name}/prepared.json"),
            16 * 1024,
        )?;
        let (rec, complete) = match prep_rec {
            Some(v) => (v, true),
            None => (
                read_retention_record(
                    host,
                    &format!("/var/lib/xpanel-lifecycle/prepared/{name}/intent.json"),
                    16 * 1024,
                )?
                .ok_or_else(|| {
                    LifecycleError::attention(
                        "RELEASE_RETENTION_RECORD_UNVERIFIED",
                        "prepared entry missing prepared.json and intent.json",
                    )
                })?,
                false,
            ),
        };
        let ver = rec
            .get("releaseRoot")
            .and_then(Value::as_str)
            .and_then(version_of_release_root)
            .ok_or_else(|| {
                LifecycleError::attention(
                    "RELEASE_RETENTION_RECORD_UNVERIFIED",
                    "prepared record missing valid releaseRoot",
                )
            })?;
        prepared.push(PreparedFact {
            name,
            version: ver,
            complete,
            marker: false,
        });
    }

    let mut units = BTreeSet::new();
    let mut unit_files = 0usize;
    for dir_rel in [
        "/etc/systemd/system",
        "/run/systemd/system",
        "/run/systemd/transient",
    ] {
        for name in sorted_dir_names(host, dir_rel)? {
            let sub_rel = format!("{dir_rel}/{name}");
            let abs = host.at(&sub_rel);
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                continue;
            };
            if meta.is_dir() && name.ends_with(".d") {
                for drop_name in sorted_dir_names(host, &sub_rel)? {
                    let drop_abs = host.at(&format!("{sub_rel}/{drop_name}"));
                    let Ok(dm) = fs::symlink_metadata(&drop_abs) else {
                        continue;
                    };
                    if dm.is_file() {
                        unit_files += 1;
                        if unit_files > RETENTION_UNIT_FILE_LIMIT || dm.size() > 256 * 1024 {
                            return Err(LifecycleError::attention(
                                "RELEASE_RETENTION_RECORD_UNVERIFIED",
                                "systemd unit scan limit exceeded",
                            ));
                        }
                        if let Ok(text) = fs::read_to_string(&drop_abs) {
                            extract_release_references(&text, &mut units);
                        }
                    }
                }
            } else if meta.is_file() {
                unit_files += 1;
                if unit_files > RETENTION_UNIT_FILE_LIMIT || meta.size() > 256 * 1024 {
                    return Err(LifecycleError::attention(
                        "RELEASE_RETENTION_RECORD_UNVERIFIED",
                        "systemd unit scan limit exceeded",
                    ));
                }
                if let Ok(text) = fs::read_to_string(&abs) {
                    extract_release_references(&text, &mut units);
                }
            }
        }
    }

    let releases: Vec<String> = sorted_dir_names(host, "/opt/xpanel/releases")?
        .into_iter()
        .filter(|n| is_valid_semver_strict(n))
        .collect();

    let mut staging = Vec::new();
    for name in sorted_dir_names(host, "/opt/xpanel/staging")? {
        if !is_valid_key_id(&name) {
            continue;
        }
        let abs = host.at(&format!("/opt/xpanel/staging/{name}"));
        let meta = fs::symlink_metadata(&abs)
            .map_err(|e| LifecycleError::io(format!("lstat staging/{name}"), e))?;
        let changed_ms = meta.mtime().max(meta.ctime()) * 1000;
        staging.push(StagingFact { name, changed_ms });
    }

    let mut databases = sorted_dir_names(host, DATABASE_COPIES)?;
    databases.retain(|name| name.starts_with("pre-") && name.ends_with(".db"));

    let processes = match &host.process_releases {
        Some(p) => p.clone(),
        None => observe_process_releases()?,
    };

    Ok(RetentionFacts {
        current,
        transitions,
        helper,
        prepared,
        units: units.into_iter().collect(),
        processes,
        releases,
        staging,
        databases,
        now_ms: host.now_ms,
    })
}

pub fn plan_release_retention(facts: &RetentionFacts) -> RetentionPlan {
    let mut reasons: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut keep = |version: &str, reason: &str| {
        if version.is_empty() {
            return;
        }
        let entry = reasons.entry(version.to_string()).or_default();
        if !entry.iter().any(|r| r == reason) {
            entry.push(reason.to_string());
        }
    };

    // The update that made the release that runs now.
    let current_made_by = |t: &TransitionFact| {
        t.phase == "published"
            && t.selected.as_deref() == Some("target")
            && t.target == facts.current
    };
    keep(&facts.current, "current");
    for t in &facts.transitions {
        if current_made_by(t) {
            keep(&t.previous, "previous");
        }
        if t.phase != "published" {
            keep(&t.previous, "transition");
            keep(&t.target, "transition");
        }
    }
    if let Some(helper) = &facts.helper {
        keep(helper, "coordinator");
    }
    for p in &facts.prepared {
        if !p.complete {
            keep(&p.version, "preparation-open");
        } else if !p.marker && compare_semver(&p.version, &facts.current).is_gt() {
            keep(&p.version, "prepared");
        }
    }
    for ver in &facts.releases {
        if compare_semver(ver, &facts.current).is_gt()
            && !facts.transitions.iter().any(|t| t.target == *ver)
        {
            keep(ver, "staged");
        }
    }
    for u in &facts.units {
        keep(u, "unit");
    }
    for proc_ver in &facts.processes {
        keep(proc_ver, "process");
    }

    let mut sorted_releases = facts.releases.clone();
    sorted_releases.sort_by(|a, b| compare_semver(b, a));
    let opening = facts.prepared.iter().any(|p| !p.complete);

    let mut kept = Vec::new();
    let mut remove = Vec::new();
    for ver in sorted_releases {
        if let Some(rs) = reasons.get(&ver) {
            kept.push(KeptItem {
                kind: "release".to_string(),
                name: ver,
                reasons: rs.clone(),
            });
        } else {
            remove.push(RemoveItem {
                kind: "release".to_string(),
                name: ver.clone(),
                version: Some(ver.clone()),
                path: format!("/opt/xpanel/releases/{ver}"),
            });
        }
    }
    for p in &facts.prepared {
        if !reasons.contains_key(&p.version) {
            remove.push(RemoveItem {
                kind: "prepared".to_string(),
                name: p.name.clone(),
                version: Some(p.version.clone()),
                path: format!("/var/lib/xpanel-lifecycle/prepared/{}", p.name),
            });
        }
    }
    for s in &facts.staging {
        if opening {
            kept.push(KeptItem {
                kind: "staging".to_string(),
                name: s.name.clone(),
                reasons: vec!["preparation-open".to_string()],
            });
        } else if facts.now_ms - s.changed_ms < STAGING_GRACE_MS {
            kept.push(KeptItem {
                kind: "staging".to_string(),
                name: s.name.clone(),
                reasons: vec!["recent".to_string()],
            });
        } else {
            remove.push(RemoveItem {
                kind: "staging".to_string(),
                name: s.name.clone(),
                version: None,
                path: format!("/opt/xpanel/staging/{}", s.name),
            });
        }
    }

    for name in &facts.databases {
        let mut of_it = facts
            .transitions
            .iter()
            .filter(|t| t.database.as_ref() == Some(name));
        let reason = of_it.find_map(|t| match t.phase.as_str() {
            "published" => current_made_by(t).then_some("previous"),
            _ => Some("transition"),
        });
        match reason {
            Some(reason) => kept.push(KeptItem {
                kind: "database".to_string(),
                name: name.clone(),
                reasons: vec![reason.to_string()],
            }),
            None => remove.push(RemoveItem {
                kind: "database".to_string(),
                name: name.clone(),
                version: None,
                path: format!("{DATABASE_COPIES}/{name}"),
            }),
        }
    }

    RetentionPlan {
        current: facts.current.clone(),
        kept,
        remove,
    }
}

fn inspect_removal_tree(
    host: &RetentionHost,
    target: &RemoveItem,
    kept_identities: &BTreeSet<(u64, u64)>,
) -> Result<()> {
    let abs = host.at(&target.path);
    let info = fs::symlink_metadata(&abs).map_err(|_| {
        LifecycleError::attention(
            "RELEASE_RETENTION_TARGET_UNSAFE",
            "cannot inspect removal target",
        )
    })?;
    let parent = abs.parent().ok_or_else(|| {
        LifecycleError::attention("RELEASE_RETENTION_TARGET_UNSAFE", "target has no parent")
    })?;
    let parent_info = fs::symlink_metadata(parent).map_err(|_| {
        LifecycleError::attention("RELEASE_RETENTION_TARGET_UNSAFE", "cannot inspect parent")
    })?;
    let is_file = target.kind == "database";
    let right_type = if is_file {
        info.is_file() && info.nlink() == 1
    } else {
        info.is_dir()
    };
    if !right_type
        || info.uid() != host.uid
        || info.gid() != host.gid
        || info.dev() != parent_info.dev()
        || (info.mode() & 0o022) != 0
        || kept_identities.contains(&(info.dev(), info.ino()))
    {
        return Err(LifecycleError::attention(
            "RELEASE_RETENTION_TARGET_UNSAFE",
            format!("removal target {} failed safety checks", target.path),
        ));
    }

    if is_file {
        return Ok(());
    }

    let mut count = 0usize;
    let mut stack = vec![abs];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|_| {
            LifecycleError::attention("RELEASE_RETENTION_TARGET_UNSAFE", "readdir failed")
        })? {
            let entry = entry.map_err(|_| {
                LifecycleError::attention("RELEASE_RETENTION_TARGET_UNSAFE", "readdir entry failed")
            })?;
            count += 1;
            if count > RETENTION_TREE_LIMIT {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_TARGET_UNSAFE",
                    "removal tree exceeds entry limit",
                ));
            }
            let child = entry.path();
            let cm = fs::symlink_metadata(&child).map_err(|_| {
                LifecycleError::attention("RELEASE_RETENTION_TARGET_UNSAFE", "lstat child failed")
            })?;
            if cm.dev() != info.dev() || cm.uid() != host.uid {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_TARGET_UNSAFE",
                    "removal tree crosses filesystem or owner boundary",
                ));
            }
            if !cm.file_type().is_symlink()
                && (!cm.is_dir() && !cm.is_file() || (cm.mode() & 0o022) != 0)
            {
                return Err(LifecycleError::attention(
                    "RELEASE_RETENTION_TARGET_UNSAFE",
                    "removal tree has unsafe entry type or mode",
                ));
            }
            if cm.is_dir() && !cm.file_type().is_symlink() {
                stack.push(child);
            }
        }
    }
    Ok(())
}

pub fn prune_releases_with_host(
    host: &RetentionHost,
    dry_run: bool,
    trigger: &str,
) -> Result<Value> {
    if !matches!(trigger, "operator" | "upgrade") {
        return Err(LifecycleError::usage(
            "RELEASE_RETENTION_TRIGGER_INVALID",
            "trigger must be operator or upgrade",
        ));
    }
    let facts = observe_release_retention(host)?;
    let plan = plan_release_retention(&facts);

    let mut kept_identities = BTreeSet::new();
    for item in &plan.kept {
        if item.kind == "release" {
            let p = host.at(&format!("/opt/xpanel/releases/{}", item.name));
            if let Ok(m) = fs::symlink_metadata(&p) {
                kept_identities.insert((m.dev(), m.ino()));
            }
        }
    }
    for target in &plan.remove {
        inspect_removal_tree(host, target, &kept_identities)?;
    }

    if dry_run || plan.remove.is_empty() {
        let code = if dry_run {
            "RELEASE_RETENTION_PLANNED"
        } else {
            "RELEASE_RETENTION_PRUNED"
        };
        let outcome = if dry_run { "planned" } else { "committed" };
        let remove_public: Vec<Value> = if dry_run {
            plan.remove
                .iter()
                .map(|r| json!({ "kind": r.kind, "name": r.name, "version": r.version }))
                .collect()
        } else {
            Vec::new()
        };
        return Ok(json!({
            "exitCode": 0,
            "code": code,
            "outcome": outcome,
            "details": {
                "trigger": trigger,
                "dryRun": dry_run,
                "current": plan.current,
                "kept": plan.kept,
                "remove": remove_public,
                "removed": [],
                "resumed": [],
            }
        }));
    }

    // Production/host removal: quarantine under lifecycle lock, then delete.
    let lock_path = host.at("/var/lib/xpanel-lifecycle/writer.lock");
    let lock_file = crate::transition::open_writer_lock(&lock_path)?;
    // The API and agent hold the lock shared for each request: wait for them as other writers do.
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_secs(crate::transition::WRITER_LOCK_WAIT_SECS);
    let mut lock_file = lock_file;
    let _flock = loop {
        match Flock::lock(lock_file, FlockArg::LockExclusiveNonblock) {
            Ok(l) => break l,
            Err((returned, errno)) if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN => {
                if std::time::Instant::now() >= deadline {
                    return Err(LifecycleError::lock_busy(
                        "RELEASE_RETENTION_BUSY",
                        "lifecycle writer lock is held",
                    ));
                }
                lock_file = returned;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err((_, errno)) => {
                return Err(LifecycleError::prerequisite(
                    "RELEASE_RETENTION_BUSY",
                    format!("flock error: {errno}"),
                ));
            }
        }
    };

    let locked_facts = observe_release_retention(host)?;
    let locked_plan = plan_release_retention(&locked_facts);
    let locked_remove_paths: BTreeSet<&str> =
        locked_plan.remove.iter().map(|r| r.path.as_str()).collect();

    let op_id = Uuid::new_v4().to_string();
    let mut quarantine_pairs = Vec::new();
    for target in &plan.remove {
        if !locked_remove_paths.contains(target.path.as_str()) {
            continue;
        }
        let q_rel = format!(
            "{}/.retention-{op_id}/{}-{}",
            if matches!(target.kind.as_str(), "prepared" | "database") {
                "/var/lib/xpanel-lifecycle"
            } else {
                "/opt/xpanel"
            },
            target.kind,
            target.name
        );
        let q_abs = host.at(&q_rel);
        if let Some(q_parent) = q_abs.parent() {
            fs::create_dir_all(q_parent)
                .map_err(|e| LifecycleError::io("mkdir retention quarantine", e))?;
        }
        fs::rename(host.at(&target.path), &q_abs)
            .map_err(|e| LifecycleError::io(format!("quarantine {}", target.path), e))?;
        quarantine_pairs.push((target.clone(), q_abs));
    }

    drop(_flock);

    let mut removed = Vec::new();
    for (target, q_abs) in &quarantine_pairs {
        let purged = if target.kind == "database" {
            fs::remove_file(q_abs)
        } else {
            fs::remove_dir_all(q_abs)
        };
        purged
            .map_err(|e| LifecycleError::io(format!("purge quarantine {}", q_abs.display()), e))?;
        if let Some(q_parent) = q_abs.parent() {
            let _ = fs::remove_dir(q_parent);
        }
        removed.push(json!({
            "kind": target.kind,
            "name": target.name,
            "version": target.version,
        }));
    }

    let records_dir = host.at("/var/lib/xpanel-lifecycle/release-retention");
    let _ = fs::create_dir_all(&records_dir);
    let record_path = records_dir.join(format!("{op_id}.json"));
    let now_iso = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());
    let record_doc = json!({
        "schemaVersion": 1,
        "kind": "xpanel-release-retention",
        "operationId": op_id,
        "trigger": trigger,
        "phase": "complete",
        "current": locked_plan.current,
        "kept": locked_plan.kept,
        "removed": removed,
        "completedAt": now_iso,
    });
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600)
        .open(&record_path)
    {
        let _ = f.write_all(format!("{}\n", record_doc).as_bytes());
        let _ = f.sync_all();
    }

    Ok(json!({
        "exitCode": 0,
        "code": "RELEASE_RETENTION_PRUNED",
        "outcome": "committed",
        "details": {
            "trigger": trigger,
            "dryRun": false,
            "current": locked_plan.current,
            "kept": locked_plan.kept,
            "remove": [],
            "removed": removed,
            "resumed": [],
        }
    }))
}

pub fn prune_releases(dry_run: bool) -> Result<Value> {
    let host = RetentionHost::native_linux_root()?;
    prune_releases_with_host(&host, dry_run, "operator")
}

pub(crate) fn take_opt_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String> {
    if let Some((_, v)) = args[*idx].split_once('=') {
        return Ok(v.to_string());
    }
    *idx += 1;
    if *idx >= args.len() {
        return Err(LifecycleError::usage(
            "MISSING_OPTION_VALUE",
            format!("missing value for {flag}"),
        ));
    }
    Ok(args[*idx].clone())
}

pub fn run_release_command(args: &[String]) -> Result<Value> {
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();
    let Some((subcmd, rest)) = filtered.split_first() else {
        return Err(LifecycleError::usage(
            "USAGE_INVALID",
            "xpanel-ctl release requires a subcommand: package | index | verify | extract | prune",
        ));
    };

    match subcmd.as_str() {
        "package" => {
            let mut source_root = PathBuf::from(".");
            let mut output_dir: Option<PathBuf> = None;
            let mut version: Option<String> = None;
            let mut hmac_key_file: Option<PathBuf> = None;
            let mut hmac_key_id = DEFAULT_HMAC_KEY_ID.to_string();
            let mut ed25519_key_file: Option<PathBuf> = None;
            let mut ed25519_key_id: Option<String> = None;
            let mut allow_dirty = false;

            let mut i = 0;
            while i < rest.len() {
                let arg = &rest[i];
                let key = arg.split('=').next().unwrap_or("");
                match key {
                    "--source-root" => {
                        source_root = PathBuf::from(take_opt_val(rest, &mut i, "--source-root")?);
                    }
                    "--out" | "--output-dir" => {
                        output_dir = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?));
                    }
                    "--version" => {
                        version = Some(take_opt_val(rest, &mut i, "--version")?);
                    }
                    "--hmac-key-file" => {
                        hmac_key_file = Some(PathBuf::from(take_opt_val(
                            rest,
                            &mut i,
                            "--hmac-key-file",
                        )?));
                    }
                    "--hmac-key-id" => {
                        hmac_key_id = take_opt_val(rest, &mut i, "--hmac-key-id")?;
                    }
                    "--publisher-key-file" | "--ed25519-key-file" => {
                        ed25519_key_file = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?));
                    }
                    "--publisher-key-id" | "--ed25519-key-id" => {
                        ed25519_key_id = Some(take_opt_val(rest, &mut i, key)?);
                    }
                    "--allow-dirty" => allow_dirty = true,
                    other => {
                        return Err(LifecycleError::usage(
                            "UNKNOWN_OPTION",
                            format!("unknown release package option: {other}"),
                        ));
                    }
                }
                i += 1;
            }

            let opts = PackageReleaseOptions {
                source_root,
                output_dir: output_dir.ok_or_else(|| {
                    LifecycleError::usage("MISSING_OPTION_VALUE", "--out is required")
                })?,
                version: version.ok_or_else(|| {
                    LifecycleError::usage("MISSING_OPTION_VALUE", "--version is required")
                })?,
                hmac_key_file: hmac_key_file.ok_or_else(|| {
                    LifecycleError::usage("MISSING_OPTION_VALUE", "--hmac-key-file is required")
                })?,
                hmac_key_id,
                ed25519_key_file,
                ed25519_key_id,
                allow_dirty,
            };
            let receipt = package_release(&opts)?;
            serde_json::to_value(&receipt)
                .map_err(|e| LifecycleError::json("serialize package receipt", e))
        }
        "index" => crate::release_index::run(rest),
        "verify" | "extract" => {
            let mut archive: Option<PathBuf> = None;
            let mut manifest: Option<PathBuf> = None;
            let mut hmac_key_file: Option<PathBuf> = None;
            let mut keys_file: Option<PathBuf> = None;
            let mut expected_sha256: Option<String> = None;
            let mut dest: Option<PathBuf> = None;

            let mut i = 0;
            while i < rest.len() {
                let arg = &rest[i];
                let key = arg.split('=').next().unwrap_or("");
                match key {
                    "--archive" => archive = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?)),
                    "--manifest" => {
                        manifest = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?))
                    }
                    "--hmac-key-file" => {
                        hmac_key_file = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?));
                    }
                    "--keys-file" => {
                        keys_file = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?))
                    }
                    "--sha256" => expected_sha256 = Some(take_opt_val(rest, &mut i, key)?),
                    "--dest" if subcmd == "extract" => {
                        dest = Some(PathBuf::from(take_opt_val(rest, &mut i, key)?));
                    }
                    other => {
                        return Err(LifecycleError::usage(
                            "UNKNOWN_OPTION",
                            format!("unknown release {subcmd} option: {other}"),
                        ));
                    }
                }
                i += 1;
            }

            let archive = archive.ok_or_else(|| {
                LifecycleError::usage("MISSING_OPTION_VALUE", "--archive is required")
            })?;
            let manifest = manifest.ok_or_else(|| {
                LifecycleError::usage("MISSING_OPTION_VALUE", "--manifest is required")
            })?;
            let hmac_key_file = hmac_key_file.ok_or_else(|| {
                LifecycleError::usage("MISSING_OPTION_VALUE", "--hmac-key-file is required")
            })?;
            let keys_file = keys_file.ok_or_else(|| {
                LifecycleError::usage("MISSING_OPTION_VALUE", "--keys-file is required")
            })?;

            let verified = verify_release_archive(
                &archive,
                &manifest,
                &hmac_key_file,
                &keys_file,
                expected_sha256.as_deref(),
            )?;

            if subcmd == "extract" {
                let dest = dest.ok_or_else(|| {
                    LifecycleError::usage("MISSING_OPTION_VALUE", "--dest is required")
                })?;
                let extracted = place_release(&verified, &dest, &hmac_key_file)?;
                Ok(json!({
                    "ok": true,
                    "extracted": dest,
                    "alreadyThere": !extracted,
                    "version": verified.manifest.version,
                    "archiveSha256": verified.archive_sha256,
                    "filesCount": verified.manifest.files.len(),
                }))
            } else {
                Ok(json!({
                    "ok": true,
                    "version": verified.manifest.version,
                    "schemaVersion": verified.manifest.schema_version,
                    "runtime": verified.manifest.runtime,
                    "archiveSha256": verified.archive_sha256,
                    "manifestSha256": verified.manifest_sha256,
                    "filesCount": verified.manifest.files.len(),
                }))
            }
        }
        "prune" => {
            let mut dry_run = false;
            for arg in rest {
                match arg.as_str() {
                    "--dry-run" => dry_run = true,
                    "--apply" => dry_run = false,
                    other => {
                        return Err(LifecycleError::usage(
                            "UNKNOWN_OPTION",
                            format!("unknown release prune option: {other}"),
                        ));
                    }
                }
            }
            prune_releases(dry_run)
        }
        other => Err(LifecycleError::usage(
            "UNKNOWN_COMMAND",
            format!("unknown release subcommand: {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::scan_ui_asset_for_leaks;

    const ASSET: &str = "apps/ui/dist/assets/en.js";

    fn leak(rel_path: &str, text: &str) -> Option<String> {
        scan_ui_asset_for_leaks(rel_path, text.as_bytes())
            .err()
            .map(|e| e.code().to_owned())
    }

    #[test]
    fn a_paste_hint_naming_the_key_markers_is_not_a_leak() {
        let english = r#"{privateKeyPem:"Paste the whole private key, from -----BEGIN PRIVATE KEY----- to -----END PRIVATE KEY-----, and nothing else."}"#;
        let arabic = r#"{privateKeyPem:"الصق المفتاح الخاص كاملًا من -----BEGIN PRIVATE KEY----- إلى -----END PRIVATE KEY----- دون أي نص آخر."}"#;
        assert_eq!(leak(ASSET, english), None);
        assert_eq!(leak(ASSET, arabic), None);
    }

    #[test]
    fn a_private_key_block_in_a_ui_asset_is_a_leak_whatever_its_body() {
        // Made-up bodies, no real key: the shapes and lengths real ones have.
        let body = "QUJD".repeat(16);
        let raw =
            format!("-----BEGIN PRIVATE KEY-----\n{body}\n{body}\n-----END PRIVATE KEY-----\n");
        let escaped = format!(
            r#"k:"-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----""#
        );
        // An Ed25519 key in PKCS#8: exactly 64 characters, some of them `+` and `/`.
        let ed25519 = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            "Ab+/".repeat(16)
        );
        let headers = "Proc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,0011223344556677\n\nAAAA";
        let encrypted =
            format!("-----BEGIN EC PRIVATE KEY-----\n{headers}\n-----END EC PRIVATE KEY-----\n");
        let unterminated = format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{body}");
        for text in [
            raw.as_str(),
            escaped.as_str(),
            ed25519.as_str(),
            encrypted.as_str(),
            unterminated.as_str(),
        ] {
            assert_eq!(
                leak(ASSET, text).as_deref(),
                Some("SECRET_LEAK_DETECTED"),
                "{text}"
            );
        }
        assert_eq!(
            leak("apps/ui/src/en.js", &raw),
            None,
            "only the built assets are scanned"
        );
        assert_eq!(
            leak(ASSET, "a=\"XPANEL_AGENT_TOKEN=x\"").as_deref(),
            Some("SECRET_LEAK_DETECTED")
        );
    }

    #[test]
    fn migration_filename_parser_handles_multibyte_utf8_without_panicking() {
        use super::parse_migration_filename;

        assert_eq!(parse_migration_filename("0001_init.sql"), Some(1));
        assert_eq!(parse_migration_filename("abc\u{00e9}defgh.sql"), None);
        assert_eq!(
            parse_migration_filename("\u{0627}\u{0628}\u{062a}_init.sql"),
            None
        );
    }
}
