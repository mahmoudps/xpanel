//! Installation transition observation, journaled lifecycle state machine
//! (`acquire`, `rotate`, `upgrade`, `rollback`, `recover`, `install`, `adopt`,
//! `uninstall`, `verify_install_source`, `verify_install_ready`, `db_migrate`),
//! SQLite `VACUUM INTO` / `PRAGMA quick_check`, and participant fencing.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;
use xpanel_core::{ApacheMpm, Engine, msgid};
use xpanel_db::repos::official_references::initialize_operational_metadata_tx;
use xpanel_db::{Db, DbConfig, DurabilityMode, MigrateResult, OperationalMigrationMode};
use xpanel_os::{
    DefaultOsDetector, InstallOptions, NginxHttp2Style, OsDetector, install_configuration,
    profile_for_supported_os,
};
use xpanel_state::atomic::atomic_write_json;
use xpanel_state::layout_move::{move_state_layout, restore_backup};
use xpanel_state::lifecycle_admission::{LifecycleBarrier, parse_lifecycle_barrier};
use xpanel_state::types::{SecFloodPolicy, SecRecord};

use crate::error::{EXIT_OK, LifecycleError, Result};
use crate::kernel_quota;
use crate::release;
use crate::tls;
use crate::trust;
use crate::units;

pub const DEFAULT_OPT_ROOT: &str = "/opt/xpanel";
pub const DEFAULT_LIFECYCLE_ROOT: &str = "/var/lib/xpanel-lifecycle";
pub const DEFAULT_CONTROL_DB: &str = "/var/lib/xpanel/control.db";
pub const DEFAULT_RUNTIME_DIR: &str = "/run/xpanel";
pub const DEFAULT_LIFECYCLE_RUNTIME_DIR: &str = "/run/xpanel-lifecycle";
pub const DEFAULT_ETC_DIR: &str = "/etc/xpanel";
pub const DEFAULT_SYSTEMD_DIR: &str = "/etc/systemd/system";
pub const DEFAULT_NGINX_CONF_DIR: &str = "/etc/nginx/conf.d";
pub const DEFAULT_NGINX_MGMT_DIR: &str = "/etc/nginx/xpanel-management";
pub const DEFAULT_SIEVE_EXEC_DIR: &str = "/usr/local/sbin/xpanel-sieve-execute";
pub const DEFAULT_HOST_TASK_BIN: &str = "/usr/local/sbin/xpanel-host-task";
pub const DEFAULT_USR_LOCAL_BIN: &str = "/usr/local/bin";
pub const WRITER_LOCK_WAIT_SECS: u64 = 15;
/// How long a change of the release waits for a saved change the agent applies, such as the first
/// one after a start. Shorter than the ten minutes after which the agent calls a silent update cut.
const SWITCH_LOCK_WAIT_SECS: u64 = 300;
/// How long a started service may take to answer before the change of the release is undone. The
/// agent first clears what cut jobs left, and the coordinator must still have time to undo.
const START_ANSWER_SECS: u64 = 120;
const API_PORT: u16 = 12087;
const AGENT_SOCKET: &str = "/run/xpanel/agent.sock";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub const PARTICIPANT_FENCE_TIMEOUT_MS: u64 = 20_000;

pub const RUNTIME_MODE_RUST: &str = "rust-native";
pub const TARGET_LINUX_X64: &str = "linux-x64";

#[derive(Debug, Clone)]
pub struct LifecyclePaths {
    pub opt_root: PathBuf,
    pub lifecycle_root: PathBuf,
    pub control_db: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub lifecycle_runtime_dir: PathBuf,
    pub etc_dir: PathBuf,
    pub systemd_dir: PathBuf,
    pub nginx_conf_dir: PathBuf,
    pub nginx_mgmt_dir: PathBuf,
    pub sieve_exec_dir: PathBuf,
    pub host_task_bin: PathBuf,
    pub usr_local_bin: PathBuf,
    pub os_release_path: PathBuf,
    pub execute_host_commands: bool,
}

impl Default for LifecyclePaths {
    fn default() -> Self {
        Self {
            opt_root: PathBuf::from(DEFAULT_OPT_ROOT),
            lifecycle_root: PathBuf::from(DEFAULT_LIFECYCLE_ROOT),
            control_db: PathBuf::from(DEFAULT_CONTROL_DB),
            state_dir: PathBuf::from(xpanel_state::paths::STATE_ROOT),
            runtime_dir: PathBuf::from(DEFAULT_RUNTIME_DIR),
            lifecycle_runtime_dir: PathBuf::from(DEFAULT_LIFECYCLE_RUNTIME_DIR),
            etc_dir: PathBuf::from(DEFAULT_ETC_DIR),
            systemd_dir: PathBuf::from(DEFAULT_SYSTEMD_DIR),
            nginx_conf_dir: PathBuf::from(DEFAULT_NGINX_CONF_DIR),
            nginx_mgmt_dir: PathBuf::from(DEFAULT_NGINX_MGMT_DIR),
            sieve_exec_dir: PathBuf::from(DEFAULT_SIEVE_EXEC_DIR),
            host_task_bin: PathBuf::from(DEFAULT_HOST_TASK_BIN),
            usr_local_bin: PathBuf::from(DEFAULT_USR_LOCAL_BIN),
            os_release_path: PathBuf::from("/etc/os-release"),
            execute_host_commands: true,
        }
    }
}

impl LifecyclePaths {
    pub fn releases_dir(&self) -> PathBuf {
        self.opt_root.join("releases")
    }
    pub fn staging_dir(&self) -> PathBuf {
        self.opt_root.join("staging")
    }
    pub fn current_link(&self) -> PathBuf {
        self.opt_root.join("current")
    }
    pub fn bin_dir(&self) -> PathBuf {
        self.opt_root.join("bin")
    }
    pub fn head_path(&self) -> PathBuf {
        self.lifecycle_root.join("HEAD")
    }
    pub fn barrier_path(&self) -> PathBuf {
        self.lifecycle_root.join("writer-barrier.json")
    }
    pub fn writer_lock_path(&self) -> PathBuf {
        self.lifecycle_root.join("writer.lock")
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.lifecycle_root.join("backups")
    }
    pub fn prepared_dir(&self) -> PathBuf {
        self.lifecycle_root.join("prepared")
    }
    pub fn transitions_dir(&self) -> PathBuf {
        self.lifecycle_root.join("installation-transitions")
    }
    pub fn bootstrap_path(&self) -> PathBuf {
        self.lifecycle_root.join("bootstrap.json")
    }
    pub fn installation_path(&self) -> PathBuf {
        self.lifecycle_root.join("installation.json")
    }
    pub fn coordinator_path(&self) -> PathBuf {
        self.lifecycle_root.join("coordinator.json")
    }
    pub fn launcher_key_path(&self) -> PathBuf {
        self.etc_dir.join("lifecycle-launcher.key")
    }
    pub fn launcher_pub_path(&self) -> PathBuf {
        self.etc_dir.join("lifecycle-launcher.pub")
    }
    pub fn release_hmac_key_path(&self) -> PathBuf {
        self.etc_dir.join("release-hmac.key")
    }
    pub fn release_keys_path(&self) -> PathBuf {
        self.etc_dir.join("release-keys.json")
    }
    pub fn management_tls_path(&self) -> PathBuf {
        self.etc_dir.join("management-tls.json")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LifecycleMode {
    Read,
    Check,
    Plan,
    Apply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactInput {
    pub path: PathBuf,
    pub expected_archive_sha256: String,
    pub signing_key_path: PathBuf,
    pub key_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleOutcome {
    pub exit_code: i32,
    pub code: String,
    pub outcome: String,
    pub message: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub details: serde_json::Value,
}

impl LifecycleOutcome {
    pub fn ok(code: impl Into<String>, outcome: &str, details: serde_json::Value) -> Self {
        Self {
            exit_code: EXIT_OK,
            code: code.into(),
            outcome: outcome.to_string(),
            message: "Lifecycle command completed.".to_string(),
            details,
        }
    }

    pub fn from_error(err: &LifecycleError) -> Self {
        Self {
            exit_code: err.exit_code(),
            code: err.code().to_string(),
            outcome: err.outcome().to_string(),
            message: err.message(),
            details: serde_json::Value::Null,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RustRuntimeInfo {
    pub mode: String,
    pub target: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedFileEntry {
    pub path: String,
    pub kind: String,
    pub device: String,
    pub inode: String,
    pub size: u64,
    pub mode: u32,
    pub sha256: Option<String>,
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceMetadata {
    pub root: String,
    pub version: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub control_db_schema_version: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapReceipt {
    pub schema_version: u32,
    pub status: String,
    pub version: String,
    pub release_root: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
    pub control_db_schema_version: usize,
    pub runtime: RustRuntimeInfo,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationReceipt {
    pub schema_version: u32,
    pub product: String,
    pub status: String,
    pub official_reference: Option<String>,
    pub last_lifecycle_reference: Option<String>,
    pub created_at: String,
    pub source: SourceMetadata,
    pub runtime: RustRuntimeInfo,
    pub writer_protocol: String,
    pub units: Vec<String>,
    pub files: Vec<OwnedFileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorHelperInfo {
    pub version: String,
    pub release_root: String,
    pub archive_path: String,
    pub archive_sha256: String,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorReceipt {
    pub schema_version: u32,
    pub product: String,
    pub unit: String,
    pub created_at: String,
    pub runtime: RustRuntimeInfo,
    pub helper: CoordinatorHelperInfo,
    pub files: Vec<OwnedFileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleHead {
    pub schema_version: u32,
    pub issuer_id: String,
    pub sequence: u64,
    pub phase: String,
    pub operation_id: String,
    pub reference: Option<String>,
    pub kind: String,
    pub request_fingerprint: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryReceipts {
    pub bootstrap: BootstrapReceipt,
    pub installation: InstallationReceipt,
    pub coordinator: CoordinatorReceipt,
    pub head: LifecycleHead,
    pub state_backup: Option<PathBuf>,
    /// The flood limits as they were before their level was left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flood_limits: Option<SecRecord<SecFloodPolicy>>,
    pub target_mcp_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionJournal {
    pub schema_version: u32,
    pub kind: String,
    pub operation_id: String,
    pub phase: String,
    pub selected: Option<String>,
    pub previous_version: String,
    pub previous_target: String,
    pub target_version: String,
    pub target_root: String,
    pub target_archive_sha256: String,
    pub target_manifest_sha256: String,
    pub db_backup_path: String,
    pub db_backup_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryReceipts>,
    /// Why the change was undone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct InstallCommandOptions {
    pub mode: LifecycleMode,
    pub artifact: Option<ArtifactInput>,
    pub program_root: Option<String>,
    pub os_config_dir: Option<PathBuf>,
    pub apache_mpm: ApacheMpm,
    pub php_version: String,
    pub with_mail: bool,
    pub with_dns: bool,
    pub with_ftp: bool,
    pub with_mariadb: bool,
    pub with_modsecurity: bool,
    pub render_unit: Option<String>,
    pub run_quota_setup: bool,
}

impl Default for InstallCommandOptions {
    fn default() -> Self {
        Self {
            mode: LifecycleMode::Plan,
            artifact: None,
            program_root: None,
            os_config_dir: None,
            apache_mpm: ApacheMpm::Itk,
            php_version: "8.3".to_string(),
            with_mail: false,
            with_dns: false,
            with_ftp: false,
            with_mariadb: false,
            with_modsecurity: false,
            render_unit: None,
            run_quota_setup: false,
        }
    }
}

pub fn now_iso_utc() -> String {
    let fmt = time::macros::format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
    );
    OffsetDateTime::now_utc()
        .format(fmt)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_string())
}

pub fn now_compact_stamp() -> String {
    let fmt = time::macros::format_description!("[year][month][day]T[hour][minute][second]Z");
    OffsetDateTime::now_utc()
        .format(fmt)
        .unwrap_or_else(|_| "19700101T000000Z".to_string())
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)
        .map_err(|e| LifecycleError::io(format!("failed reading {}", path.display()), e))?;
    Ok(sha256_bytes(&bytes))
}

pub fn is_valid_semver(version: &str) -> bool {
    if version.is_empty() || version.len() > 64 {
        return false;
    }
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'))
    })
}

pub fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn ensure_dir_mode(path: &Path, mode: u32) -> Result<()> {
    if !path.exists() {
        fs::create_dir_all(path)
            .map_err(|e| LifecycleError::io(format!("create directory {}", path.display()), e))?;
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| LifecycleError::io(format!("stat directory {}", path.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_PATH_UNSAFE",
            format!("{} must be a real directory", path.display()),
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| LifecycleError::io(format!("chmod {}", path.display()), e))?;
    Ok(())
}

pub fn write_atomic_json<T: Serialize>(path: &Path, value: &T, mode: u32) -> Result<String> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| LifecycleError::json(format!("serialize {}", path.display()), e))?;
    bytes.push(b'\n');
    let digest = sha256_bytes(&bytes);
    trust::write_atomic_file(path, &bytes, mode)?;
    Ok(digest)
}

pub fn capture_owned_entry(path: &Path) -> Result<OwnedFileEntry> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| LifecycleError::io(format!("lstat {}", path.display()), e))?;
    let path_str = path.to_string_lossy().to_string();
    let mode = meta.mode() & 0o7777;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)
            .map_err(|e| LifecycleError::io(format!("readlink {}", path.display()), e))?;
        return Ok(OwnedFileEntry {
            path: path_str,
            kind: "symlink".to_string(),
            device: meta.dev().to_string(),
            inode: meta.ino().to_string(),
            size: meta.len(),
            mode,
            sha256: None,
            target: Some(target.to_string_lossy().to_string()),
        });
    }
    if !meta.is_file() {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_OWNED_FILE_INVALID",
            format!("{} is neither a regular file nor symlink", path.display()),
        ));
    }
    let digest = sha256_file(path)?;
    Ok(OwnedFileEntry {
        path: path_str,
        kind: "file".to_string(),
        device: meta.dev().to_string(),
        inode: meta.ino().to_string(),
        size: meta.len(),
        mode,
        sha256: Some(digest),
        target: None,
    })
}

pub fn replace_symlink_atomic(link_path: &Path, target: &Path) -> Result<()> {
    let parent = link_path.parent().ok_or_else(|| {
        LifecycleError::prerequisite("LIFECYCLE_PATH_INVALID", "symlink has no parent")
    })?;
    ensure_dir_mode(parent, 0o755)?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        link_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("link"),
        Uuid::new_v4()
    ));
    std::os::unix::fs::symlink(target, &tmp)
        .map_err(|e| LifecycleError::io(format!("symlink {}", tmp.display()), e))?;
    if let Err(err) = fs::rename(&tmp, link_path) {
        let _ = fs::remove_file(&tmp);
        return Err(LifecycleError::io(
            format!(
                "rename symlink {} -> {}",
                tmp.display(),
                link_path.display()
            ),
            err,
        ));
    }
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub(crate) fn manifest_path_for(archive_path: &Path) -> PathBuf {
    let raw = archive_path.to_string_lossy();
    if let Some(stem) = raw.strip_suffix(".tar.gz") {
        PathBuf::from(format!("{stem}.manifest.json"))
    } else {
        archive_path.with_extension("manifest.json")
    }
}

pub(crate) fn verify_artifact(
    paths: &LifecyclePaths,
    artifact: &ArtifactInput,
) -> Result<release::VerifiedArchive> {
    let manifest_path = manifest_path_for(&artifact.path);
    let keys_path = paths.release_keys_path();
    let verified = release::verify_release_archive(
        &artifact.path,
        &manifest_path,
        &artifact.signing_key_path,
        &keys_path,
        Some(&artifact.expected_archive_sha256),
    )?;
    if !artifact.key_id.is_empty()
        && verified.publisher.key_id != artifact.key_id
        && verified.manifest.signature.key_id != artifact.key_id
    {
        return Err(LifecycleError::prerequisite(
            "INSTALL_KEY_ID_MISMATCH",
            format!(
                "key_id '{}' does not match publisher '{}' or manifest '{}'",
                artifact.key_id, verified.publisher.key_id, verified.manifest.signature.key_id
            ),
        ));
    }
    Ok(verified)
}

fn extract_cert_gen_from_nginx(text: &str) -> Option<String> {
    let marker = "/etc/xpanel/management-certificates/";
    let idx = text.find(marker)?;
    let candidate = text[idx + marker.len()..].split('/').next()?;
    (candidate.len() == 64
        && candidate
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| candidate.to_string())
}

fn detect_http2_style(existing_conf: &str) -> NginxHttp2Style {
    if existing_conf.contains("http2 on;") {
        return NginxHttp2Style::Directive;
    }
    if existing_conf.contains(" ssl http2;") {
        return NginxHttp2Style::Listen;
    }
    if let Ok(out) = Command::new("/usr/sbin/nginx").arg("-V").output() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        if let Some(idx) = combined.find("nginx/") {
            let ver = combined[idx + 6..]
                .split(|c: char| !c.is_ascii_digit() && c != '.')
                .next()
                .unwrap_or("");
            let nums: Vec<u32> = ver.split('.').filter_map(|p| p.parse().ok()).collect();
            if nums.len() >= 2 {
                let maj = nums[0];
                let min = nums[1];
                let pat = nums.get(2).copied().unwrap_or(0);
                if (maj, min, pat) >= (1, 25, 1) {
                    return NginxHttp2Style::Directive;
                }
                return NginxHttp2Style::Listen;
            }
        }
    }
    NginxHttp2Style::Directive
}

/// What of the panel's own site was written anew.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SettledSite {
    /// nginx's site, which a reload brings in.
    nginx: bool,
    /// The addresses in the API's settings, which it reads when it starts.
    origins: bool,
}

/// Brings the panel's site and the addresses its API knows to the way of the release at `root`.
pub(crate) fn sync_management_site(paths: &LifecyclePaths, root: &Path) -> Result<SettledSite> {
    let tls_path = paths.management_tls_path();
    if !tls_path.exists() {
        return Ok(SettledSite::default());
    }
    let cfg_bytes =
        fs::read(&tls_path).map_err(|e| LifecycleError::io("read management-tls.json", e))?;
    let cfg_val: serde_json::Value = serde_json::from_slice(&cfg_bytes)
        .map_err(|e| LifecycleError::json("parse management-tls.json", e))?;
    let config = tls::validate_management_tls_config(&cfg_val)?;

    let access_path = paths.etc_dir.join("management-access.json");
    let mut access = if access_path.exists() {
        let ab = fs::read(&access_path)
            .map_err(|e| LifecycleError::io("read management-access.json", e))?;
        let av: serde_json::Value = serde_json::from_slice(&ab)
            .map_err(|e| LifecycleError::json("parse management-access.json", e))?;
        tls::validate_management_access(&av)?
    } else {
        tls::ManagementAccess::default()
    };
    let known = fs::read_to_string(root.join(xpanel_state::state_keys::RELEASE_FILE)).ok();
    if !xpanel_state::state_keys::takes_panels_on_one_name(known.as_deref()) {
        let hosts = &mut access.hosts;
        for (host, label) in [(&mut hosts.xwhm, "whm"), (&mut hosts.xmail, "mail")] {
            host.get_or_insert_with(|| format!("{label}.{}", config.hostname));
        }
    }

    // `tls apply` makes the site, with the files it includes, for the address of this server. The
    // settings alone may be another server's, brought back here from a backup.
    let ingress_path = paths.nginx_conf_dir.join("xpanel-management.conf");
    let Ok(existing_ingress) = fs::read_to_string(&ingress_path) else {
        return Ok(SettledSite::default());
    };
    let Some(certificate_generation) = extract_cert_gen_from_nginx(&existing_ingress) else {
        return Ok(SettledSite::default());
    };

    let state = tls::ManagementTlsState {
        config,
        access: Some(access),
        certificate_generation,
        http2: detect_http2_style(&existing_ingress),
        spa_listeners: vec![
            "xpanel".to_string(),
            "xwhm".to_string(),
            "xmail".to_string(),
        ],
    };
    let rendered = tls::render_management_nginx(&paths.current_link().to_string_lossy(), &state)?;
    let nginx = existing_ingress != rendered;
    if nginx {
        tls::write_site(&ingress_path, &rendered)?;
        // A reload does not say that an address cannot be bound; until the test passes, no site's
        // change is taken either.
        if paths.execute_host_commands
            && let Err(refused) = tls::test_nginx()
        {
            trust::write_atomic_file(&ingress_path, existing_ingress.as_bytes(), 0o644)?;
            return Err(refused);
        }
    }
    let points = tls::management_profiles(&state);
    let origins = tls::write_api_origins(&paths.etc_dir.join("api.env"), &points)?;
    Ok(SettledSite { nginx, origins })
}

/// Puts an email address back into the certificate settings of the panel for a release that does
/// not read them without one: its renewal would stop, and the certificate would end unseen. That
/// release renews with the account the certificate has, so the address goes nowhere.
fn restore_management_email(paths: &LifecyclePaths, target_root: &Path) -> Result<()> {
    let known = fs::read_to_string(target_root.join(xpanel_state::state_keys::RELEASE_FILE)).ok();
    if xpanel_state::state_keys::reads_certificate_without_email(known.as_deref()) {
        return Ok(());
    }
    let path = paths.management_tls_path();
    let saved = fs::read(&path).map_err(|e| LifecycleError::io("read management-tls.json", e))?;
    let mut settings: serde_json::Value = serde_json::from_slice(&saved)
        .map_err(|e| LifecycleError::json("parse management-tls.json", e))?;
    let hostname = tls::validate_management_tls_config(&settings)?.hostname;
    if settings.get(tls::SAVED_EMAIL).is_some() {
        return Ok(());
    }
    // That release takes only letters after the last dot, and a name may end in punycode there.
    let letters = hostname
        .rsplit('.')
        .next()
        .is_some_and(|end| end.len() > 1 && end.bytes().all(|b| b.is_ascii_alphabetic()));
    let domain = if letters {
        &hostname
    } else {
        "localhost.localdomain"
    };
    settings[tls::SAVED_EMAIL] = format!("root@{domain}").into();
    write_atomic_json(&path, &settings, 0o600)?;
    Ok(())
}

/// Puts the switch of the credit line back into the branding for a release that must find it. The
/// releases without it pass over it, so it can stay when a later step fails.
fn restore_branding_switch(paths: &LifecyclePaths, target_root: &Path) -> Result<()> {
    use xpanel_state::state_keys::{BRANDING_FILE, BRANDING_SWITCH};
    let known = fs::read_to_string(target_root.join(xpanel_state::state_keys::RELEASE_FILE)).ok();
    if xpanel_state::state_keys::reads_branding_without_switch(known.as_deref()) {
        return Ok(());
    }
    let path = paths.state_dir.join(BRANDING_FILE);
    let saved = match fs::read(&path) {
        Ok(saved) => saved,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(LifecycleError::io("read the branding", e)),
    };
    let mut branding: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&saved)
            .map_err(|e| LifecycleError::json("parse the branding", e))?;
    if branding.contains_key(BRANDING_SWITCH) {
        return Ok(());
    }
    branding.insert(BRANDING_SWITCH.to_owned(), false.into());
    atomic_write_json(&path, &branding, 0o600, None)
        .map_err(|e| LifecycleError::attention("LIFECYCLE_BRANDING_NOT_WRITTEN", e.message))
}

/// Writes the flood limits without their level for a release that knows none: it would refuse the
/// whole record. The record as it was goes to the journal first, for the case that a step fails.
fn leave_out_flood_level(
    paths: &LifecyclePaths,
    target_root: &Path,
    journal_path: &Path,
    journal: &mut TransitionJournal,
) -> Result<()> {
    let known = fs::read_to_string(target_root.join(xpanel_state::state_keys::RELEASE_FILE)).ok();
    if xpanel_state::state_keys::reads_flood_level(known.as_deref()) {
        return Ok(());
    }
    let path = paths.state_dir.join(xpanel_state::state_keys::FLOOD_FILE);
    let saved = match fs::read(&path) {
        Ok(saved) => saved,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(LifecycleError::io("read the flood limits", e)),
    };
    let record: SecRecord<SecFloodPolicy> = serde_json::from_slice(&saved)
        .map_err(|e| LifecycleError::json("parse the flood limits", e))?;
    let policy = record.policy.without_level();
    if policy == record.policy {
        return Ok(());
    }
    let older = SecRecord {
        policy,
        ..record.clone()
    };
    journal.recovery.as_mut().unwrap().flood_limits = Some(record);
    write_atomic_json(journal_path, journal, 0o600)?;
    write_flood_limits(paths, &older)
}

fn write_flood_limits(paths: &LifecyclePaths, record: &SecRecord<SecFloodPolicy>) -> Result<()> {
    let path = paths.state_dir.join(xpanel_state::state_keys::FLOOD_FILE);
    atomic_write_json(&path, record, 0o600, None)
        .map_err(|e| LifecycleError::attention("LIFECYCLE_FLOOD_LIMITS_NOT_WRITTEN", e.message))
}

/// Verify SQLite integrity via `PRAGMA quick_check` in read-only mode.
pub fn db_quick_check(db_path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(db_path)
        .map_err(|e| LifecycleError::io(format!("stat {}", db_path.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_DATABASE_UNSAFE",
            format!("{} must be a single-link regular file", db_path.display()),
        ));
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_DATABASE_UNAVAILABLE",
            format!("failed opening {}: {e}", db_path.display()),
        )
    })?;
    let mut stmt = conn.prepare("PRAGMA quick_check").map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_DATABASE_CHECK_FAILED",
            format!("PRAGMA quick_check prepare failed: {e}"),
        )
    })?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| {
            LifecycleError::prerequisite(
                "LIFECYCLE_DATABASE_CHECK_FAILED",
                format!("PRAGMA quick_check query failed: {e}"),
            )
        })?;
    let mut results = Vec::new();
    for r in rows {
        results.push(r.map_err(|e| {
            LifecycleError::prerequisite(
                "LIFECYCLE_DATABASE_CHECK_FAILED",
                format!("PRAGMA quick_check row failed: {e}"),
            )
        })?);
    }
    if results.len() == 1 && results[0] == "ok" {
        Ok("ok".to_string())
    } else {
        Err(LifecycleError::attention(
            "LIFECYCLE_DATABASE_CORRUPT",
            format!("PRAGMA quick_check returned: {}", results.join("; ")),
        ))
    }
}

pub(crate) fn restore_control_db_bytes(db_path: &Path, bytes: &[u8]) -> Result<()> {
    if !db_path.is_absolute()
        || !db_path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return Err(LifecycleError::usage(
            "LIFECYCLE_DATABASE_INVALID",
            format!(
                "database path {} must be canonical and absolute",
                db_path.display()
            ),
        ));
    }
    let file_name = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            LifecycleError::usage(
                "LIFECYCLE_DATABASE_INVALID",
                "database path missing file name",
            )
        })?;
    let parent = db_path.parent().ok_or_else(|| {
        LifecycleError::usage("LIFECYCLE_DATABASE_INVALID", "database path has no parent")
    })?;

    // Reject symlinked ancestors without requiring root-only/non-group-writable parent modes
    // because live hosts keep `/var/lib/xpanel` at `2770 xpanel:xpanel` for SQLite WAL/SHM.
    let mut prefix = PathBuf::from("/");
    for comp in parent.components() {
        if let Component::Normal(seg) = comp {
            prefix.push(seg);
            let meta = fs::symlink_metadata(&prefix).map_err(|e| {
                LifecycleError::prerequisite(
                    "UNTRUSTED_DIRECTORY",
                    format!("cannot inspect directory {}: {e}", prefix.display()),
                )
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(LifecycleError::prerequisite(
                    "UNTRUSTED_DIRECTORY",
                    format!(
                        "directory {} must be a real non-symlink directory",
                        prefix.display()
                    ),
                ));
            }
        }
    }

    let parent_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)
        .map_err(|e| {
            LifecycleError::prerequisite(
                "UNTRUSTED_DIRECTORY",
                format!("failed opening parent directory {}: {e}", parent.display()),
            )
        })?;
    let parent_meta = parent_file
        .metadata()
        .map_err(|e| LifecycleError::io(format!("stat {}", parent.display()), e))?;
    let parent_lstat = fs::symlink_metadata(parent)
        .map_err(|e| LifecycleError::io(format!("lstat {}", parent.display()), e))?;
    if parent_lstat.file_type().is_symlink()
        || !parent_meta.is_dir()
        || parent_meta.dev() != parent_lstat.dev()
        || parent_meta.ino() != parent_lstat.ino()
    {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_DIRECTORY",
            format!(
                "parent directory {} drifted or is a symlink",
                parent.display()
            ),
        ));
    }
    if (parent_meta.mode() & 0o002) != 0 {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_DIRECTORY",
            format!(
                "parent directory {} must not be world-writable (mode {:o})",
                parent.display(),
                parent_meta.mode() & 0o7777
            ),
        ));
    }

    let (target_uid, target_gid, existing_db_uid) = match fs::symlink_metadata(db_path) {
        Ok(m) => {
            if m.file_type().is_symlink() || !m.is_file() {
                return Err(LifecycleError::prerequisite(
                    "LIFECYCLE_DATABASE_UNSAFE",
                    format!("{} must be a regular non-symlink file", db_path.display()),
                ));
            }
            (m.uid(), m.gid(), Some(m.uid()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (parent_meta.uid(), parent_meta.gid(), None),
        Err(e) => {
            return Err(LifecycleError::io(
                format!("lstat {}", db_path.display()),
                e,
            ));
        }
    };

    let xpanel_uid = nix::unistd::User::from_name("xpanel")
        .ok()
        .flatten()
        .map(|u| u.uid.as_raw());
    let euid = unsafe { libc::geteuid() };
    let owner_ok = parent_meta.uid() == 0
        || Some(parent_meta.uid()) == existing_db_uid
        || Some(parent_meta.uid()) == xpanel_uid
        || (euid != 0 && parent_meta.uid() == euid);
    if !owner_ok {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_DIRECTORY",
            format!(
                "parent directory {} owner {} is not trusted",
                parent.display(),
                parent_meta.uid()
            ),
        ));
    }

    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
        match fs::symlink_metadata(&sidecar) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.is_file() {
                    return Err(LifecycleError::prerequisite(
                        "LIFECYCLE_DATABASE_UNSAFE",
                        format!("SQLite sidecar {} must not be a symlink", sidecar.display()),
                    ));
                }
                fs::remove_file(&sidecar)
                    .map_err(|e| LifecycleError::io(format!("remove {}", sidecar.display()), e))?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(LifecycleError::io(
                    format!("lstat {}", sidecar.display()),
                    e,
                ));
            }
        }
    }

    let tmp_path = parent.join(format!(".{file_name}.restore.{}.tmp", Uuid::new_v4()));
    let mut tmp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)
        .map_err(|e| LifecycleError::io(format!("create {}", tmp_path.display()), e))?;

    let write_res = (|| -> Result<()> {
        tmp_file
            .write_all(bytes)
            .map_err(|e| LifecycleError::io(format!("write {}", tmp_path.display()), e))?;
        tmp_file
            .sync_all()
            .map_err(|e| LifecycleError::io(format!("fsync {}", tmp_path.display()), e))?;
        if euid == 0 {
            let rc = unsafe {
                libc::fchown(
                    tmp_file.as_raw_fd(),
                    target_uid as libc::uid_t,
                    target_gid as libc::gid_t,
                )
            };
            if rc != 0 {
                return Err(LifecycleError::io(
                    format!("fchown {}", tmp_path.display()),
                    std::io::Error::last_os_error(),
                ));
            }
        }
        let rc = unsafe { libc::fchmod(tmp_file.as_raw_fd(), 0o660) };
        if rc != 0 {
            return Err(LifecycleError::io(
                format!("fchmod {}", tmp_path.display()),
                std::io::Error::last_os_error(),
            ));
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(tmp_file);

    if let Err(err) = fs::rename(&tmp_path, db_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(LifecycleError::io(
            format!("rename {} -> {}", tmp_path.display(), db_path.display()),
            err,
        ));
    }
    parent_file
        .sync_all()
        .map_err(|e| LifecycleError::io(format!("fsync {}", parent.display()), e))?;
    db_quick_check(db_path)?;
    Ok(())
}

/// Writes a checked `0600` copy of the control database and answers its sha256.
pub fn db_vacuum_into(db_path: &Path, backup_path: &Path) -> Result<String> {
    let parent = backup_path.parent().ok_or_else(|| {
        LifecycleError::prerequisite("LIFECYCLE_BACKUP_INVALID", "backup path has no parent")
    })?;
    ensure_dir_mode(parent, 0o700)?;
    if backup_path.exists() || fs::symlink_metadata(backup_path).is_ok() {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_BACKUP_EXISTS",
            format!("backup target already exists: {}", backup_path.display()),
        ));
    }
    xpanel_db::copy_database(db_path, backup_path)?;
    sha256_file(backup_path)
}

/// Run or check schema migrations on `db_path` via `xpanel_db::Db`.
pub fn db_migrate(db_path: &Path, check_only: bool) -> Result<LifecycleOutcome> {
    if !db_path.exists() && check_only {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_DATABASE_MISSING",
            format!("database {} does not exist", db_path.display()),
        ));
    }
    if db_path.exists() {
        db_quick_check(db_path)?;
    }
    let db = Db::open(DbConfig {
        path: db_path.to_path_buf(),
        durability: DurabilityMode::Strict,
        busy_timeout_ms: xpanel_db::client::BUSY_TIMEOUT_MS,
        wal: true,
        migrations: OperationalMigrationMode::PreMigration,
    })?;
    let embedded = xpanel_db::embedded_migrations()?;
    let target_version = xpanel_db::latest_schema_version(&embedded);
    let current_version = db.current_schema_version()?;
    if check_only {
        if current_version != target_version {
            return Err(LifecycleError::prerequisite(
                "LIFECYCLE_MIGRATIONS_PENDING",
                format!("schema version {current_version} differs from target {target_version}"),
            ));
        }
        return Ok(LifecycleOutcome::ok(
            "DB_MIGRATE_CURRENT",
            "read",
            serde_json::json!({
                "schemaVersion": current_version,
                "targetVersion": target_version,
                "pending": 0,
            }),
        ));
    }

    let result: MigrateResult = db.migrate()?;
    let quick = db_quick_check(db_path)?;
    Ok(LifecycleOutcome::ok(
        "DB_MIGRATED",
        "committed",
        serde_json::json!({
            "schemaVersion": result.version,
            "applied": result.applied,
            "alreadyApplied": result.already_applied,
            "unknownApplied": result.unknown_applied,
            "quickCheck": quick,
        }),
    ))
}

/// Opens `writer.lock`, made when it is missing. The API and the agent admit writes only through a
/// lock of mode 0644, and the mode a file is made with loses the bits of the caller's umask.
pub(crate) fn open_writer_lock(lock_path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lock_path)
        .map_err(|e| LifecycleError::io(format!("open {}", lock_path.display()), e))?;
    file.set_permissions(fs::Permissions::from_mode(0o644))
        .map_err(|e| LifecycleError::io(format!("set the mode of {}", lock_path.display()), e))?;
    Ok(file)
}

/// Acquire an exclusive `flock(LOCK_EX)` on `writer.lock` with bounded timeout.
pub fn acquire_exclusive_writer_lock(lock_path: &Path) -> Result<Flock<File>> {
    writer_lock_within(lock_path, Duration::from_secs(WRITER_LOCK_WAIT_SECS))
}

fn writer_lock_within(lock_path: &Path, wait: Duration) -> Result<Flock<File>> {
    let parent = lock_path.parent().ok_or_else(|| {
        LifecycleError::prerequisite("LIFECYCLE_LOCK_INVALID", "lock path has no parent")
    })?;
    ensure_dir_mode(parent, 0o755)?;
    let mut file = open_writer_lock(lock_path)?;
    let deadline = Instant::now() + wait;
    loop {
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(locked) => return Ok(locked),
            Err((returned, errno)) if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN => {
                if Instant::now() >= deadline {
                    return Err(LifecycleError::lock_busy(
                        "LIFECYCLE_WRITER_LOCK_BUSY",
                        "the server is still applying a saved change; nothing was started, try again when it has ended",
                    ));
                }
                file = returned;
                thread::sleep(Duration::from_millis(50));
            }
            Err((_, errno)) => {
                return Err(LifecycleError::prerequisite(
                    "LIFECYCLE_LOCK_FAILED",
                    format!("flock failed: {errno}"),
                ));
            }
        }
    }
}

/// Publish `/var/lib/xpanel-lifecycle/writer-barrier.json` atomically (`0644` so API user can read it).
pub fn write_writer_barrier(
    paths: &LifecyclePaths,
    operation_id: &str,
    reference: Option<&str>,
    kind: &str,
    request_fingerprint: &str,
    sequence: u64,
) -> Result<LifecycleBarrier> {
    ensure_dir_mode(&paths.lifecycle_root, 0o755)?;
    if paths.barrier_path().exists() {
        return Err(LifecycleError::attention(
            "LIFECYCLE_BARRIER_PRESENT",
            "An active writer barrier already exists; run recover first",
        ));
    }
    let barrier = LifecycleBarrier {
        schema_version: 1,
        operation_id: operation_id.to_string(),
        reference: reference.map(str::to_string),
        kind: kind.to_string(),
        phase: "pending".to_string(),
        request_fingerprint: request_fingerprint.to_string(),
        sequence: sequence.max(1),
        created_at: now_iso_utc(),
    };
    let val =
        serde_json::to_value(&barrier).map_err(|e| LifecycleError::json("serialize barrier", e))?;
    parse_lifecycle_barrier(&val)
        .map_err(|e| LifecycleError::usage("LIFECYCLE_BARRIER_INVALID", e.to_string()))?;
    write_atomic_json(&paths.barrier_path(), &barrier, 0o644)?;
    Ok(barrier)
}

pub fn clear_writer_barrier(paths: &LifecyclePaths) -> Result<()> {
    match fs::remove_file(paths.barrier_path()) {
        Ok(()) => {
            if let Ok(dir) = File::open(&paths.lifecycle_root) {
                let _ = dir.sync_all();
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(LifecycleError::io("remove writer-barrier.json", e)),
    }
}

/// Send the participant socket fence handshake (`lifecycle-{api,agent}/participant.sock`).
pub fn fence_participant_sockets(
    paths: &LifecyclePaths,
    operation_id: &str,
) -> Result<Vec<serde_json::Value>> {
    let mut fenced = Vec::new();
    for role in ["api", "agent"] {
        let sock_path = paths
            .runtime_dir
            .join(format!("lifecycle-{role}"))
            .join("participant.sock");
        if !sock_path.exists() {
            continue;
        }
        let mut stream = match UnixStream::connect(&sock_path) {
            Ok(s) => s,
            Err(e)
                if e.kind() == ErrorKind::ConnectionRefused || e.kind() == ErrorKind::NotFound =>
            {
                continue;
            }
            Err(e) => {
                return Err(LifecycleError::prerequisite(
                    "LIFECYCLE_PARTICIPANT_UNAVAILABLE",
                    format!("failed connecting to {}: {e}", sock_path.display()),
                ));
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(PARTICIPANT_FENCE_TIMEOUT_MS)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(5_000)));
        let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut req = serde_json::json!({
            "nonce": nonce,
            "operationId": operation_id,
        })
        .to_string();
        req.push('\n');
        stream
            .write_all(req.as_bytes())
            .map_err(|e| LifecycleError::io("write participant fence", e))?;
        stream
            .flush()
            .map_err(|e| LifecycleError::io("flush participant fence", e))?;
        let mut raw = String::new();
        stream
            .read_to_string(&mut raw)
            .map_err(|e| LifecycleError::io("read participant fence", e))?;
        let resp: serde_json::Value = serde_json::from_str(raw.trim())
            .map_err(|e| LifecycleError::json("parse participant response", e))?;
        if resp.get("nonce").and_then(|v| v.as_str()) != Some(nonce.as_str()) {
            return Err(LifecycleError::attention(
                "LIFECYCLE_PARTICIPANT_NONCE_MISMATCH",
                format!("participant {role} returned mismatched nonce"),
            ));
        }
        if let Some(refused) = resp.get("refused").and_then(|v| v.as_str()) {
            return Err(LifecycleError::lock_busy(
                refused,
                format!("participant {role} refused fence: {refused}"),
            ));
        }
        if resp.get("fenced").and_then(|v| v.as_bool()) != Some(true)
            || resp.get("activeWriters").and_then(|v| v.as_u64()) != Some(0)
        {
            return Err(LifecycleError::attention(
                "LIFECYCLE_PARTICIPANT_NOT_DRAINED",
                format!("participant {role} did not drain active writers"),
            ));
        }
        fenced.push(resp);
    }
    Ok(fenced)
}

pub fn read_lifecycle_head(paths: &LifecyclePaths) -> Result<Option<LifecycleHead>> {
    let head_path = paths.head_path();
    if !head_path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&head_path).map_err(|e| LifecycleError::io("read HEAD", e))?;
    let head: LifecycleHead =
        serde_json::from_slice(&bytes).map_err(|e| LifecycleError::json("parse HEAD", e))?;
    Ok(Some(head))
}

pub fn write_lifecycle_head(paths: &LifecyclePaths, head: &LifecycleHead) -> Result<String> {
    write_atomic_json(&paths.head_path(), head, 0o600)
}

pub fn ensure_launcher_keypair(paths: &LifecyclePaths) -> Result<(PathBuf, PathBuf)> {
    ensure_dir_mode(&paths.etc_dir, 0o751)?;
    let priv_path = paths.launcher_key_path();
    let pub_path = paths.launcher_pub_path();
    if priv_path.exists() && pub_path.exists() {
        return Ok((priv_path, pub_path));
    }
    let mut seed = [0u8; 32];
    seed[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    seed[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let signing_key = SigningKey::from_bytes(&seed);
    let priv_pem = signing_key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| LifecycleError::prerequisite("LIFECYCLE_KEYGEN_FAILED", e.to_string()))?;
    let pub_pem = signing_key
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| LifecycleError::prerequisite("LIFECYCLE_KEYGEN_FAILED", e.to_string()))?;
    trust::write_atomic_file(&priv_path, priv_pem.as_bytes(), 0o600)?;
    trust::write_atomic_file(&pub_path, pub_pem.as_bytes(), 0o644)?;
    Ok((priv_path, pub_path))
}

pub fn run_systemctl(paths: &LifecyclePaths, args: &[&str]) -> Result<String> {
    if !paths.execute_host_commands {
        return Ok(String::new());
    }
    let output = Command::new("/usr/bin/systemctl")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .env("SYSTEMD_PAGERSECURE", "1")
        .arg("--system")
        .arg("--no-ask-password")
        .arg("--no-pager")
        .args(args)
        .output()
        .map_err(|e| LifecycleError::io("execute systemctl", e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_SYSTEMCTL_FAILED",
            format!("systemctl {} failed: {}", args.join(" "), stderr.trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub fn verify_cgroups_empty(paths: &LifecyclePaths, unit_names: &[&str]) -> Result<()> {
    if !paths.execute_host_commands {
        return Ok(());
    }
    for unit in unit_names {
        let cg = PathBuf::from("/sys/fs/cgroup/system.slice").join(unit);
        if !cg.exists() {
            continue;
        }
        let procs_path = cg.join("cgroup.procs");
        if procs_path.exists() {
            let procs = fs::read_to_string(&procs_path)
                .map_err(|e| LifecycleError::io(format!("read {}", procs_path.display()), e))?;
            if !procs.trim().is_empty() {
                return Err(LifecycleError::attention(
                    "LIFECYCLE_CGROUP_NOT_QUIESCENT",
                    format!("unit {unit} still has active cgroup processes"),
                ));
            }
        }
    }
    Ok(())
}

const MCP: &str = "xpanel-mcp";
const CLI_LINKS: [&str; 4] = ["xpanel-ctl", MCP, "xuapi", "xwhmapi"];

fn check_binaries(root: &Path, with_mcp: bool) -> Result<()> {
    for name in release::REQUIRED_RUST_BINARIES {
        let path = root.join(name);
        if !with_mcp && path.ends_with(MCP) {
            continue;
        }
        if !fs::symlink_metadata(&path)
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.mode() & 0o7777 == 0o755)
        {
            return Err(LifecycleError::prerequisite(
                "LIFECYCLE_BINARY_MISSING",
                format!("missing or unsafe compiled binary {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn installed_release(paths: &LifecyclePaths, version: &str) -> Result<release::ReleaseManifest> {
    if !is_valid_semver(version) || version.contains('/') {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_CURRENT_INVALID",
            "invalid installed release version",
        ));
    }
    let root = paths.releases_dir().join(version);
    let manifest = release::verify_release_tree(&root, None, &paths.release_hmac_key_path())?;
    if manifest.version != version {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_CURRENT_INVALID",
            "installed manifest version does not match release directory",
        ));
    }
    Ok(manifest)
}

fn prepare_release(
    paths: &LifecyclePaths,
    report: &release::VerifiedArchive,
    root: &Path,
) -> Result<()> {
    if !root.try_exists()? {
        release::extract_authenticated_release(report, root)?;
    }
    release::verify_release_tree(root, Some(&report.manifest), &paths.release_hmac_key_path())?;
    Ok(())
}

/// Install the full inventory. Recovery uses the signed inventory of the previous release.
pub fn install_release_binaries(
    paths: &LifecyclePaths,
    release_root: &Path,
) -> Result<Vec<OwnedFileEntry>> {
    write_release_binaries(paths, release_root, true)
}

fn write_release_binaries(
    paths: &LifecyclePaths,
    release_root: &Path,
    with_mcp: bool,
) -> Result<Vec<OwnedFileEntry>> {
    check_binaries(release_root, with_mcp)?;
    let rust_bin = release_root.join("rust/bin");
    ensure_dir_mode(&paths.bin_dir(), 0o755)?;
    ensure_dir_mode(&paths.usr_local_bin, 0o755)?;
    ensure_dir_mode(&paths.sieve_exec_dir, 0o755)?;
    if let Some(parent) = paths.host_task_bin.parent() {
        ensure_dir_mode(parent, 0o755)?;
    }

    let mut installed = Vec::new();
    for name in [
        "xpanel-ctl",
        MCP,
        "xpanel-account-files",
        "xpanel-terminal-pty",
        "xuapi",
        "xwhmapi",
        "xpanel-boxtrapper",
        "xpanel-list-gate",
        "xpanel-host-task",
    ] {
        if name == MCP && !with_mcp {
            continue;
        }
        let src = rust_bin.join(match name {
            "xuapi" | "xwhmapi" => "xpanel-cli",
            _ => name,
        });
        let dst = match name {
            "xpanel-boxtrapper" | "xpanel-list-gate" => paths.sieve_exec_dir.join(name),
            "xpanel-host-task" => paths.host_task_bin.clone(),
            _ => paths.bin_dir().join(name),
        };
        let bytes =
            fs::read(&src).map_err(|e| LifecycleError::io(format!("read {}", src.display()), e))?;
        trust::write_atomic_file(&dst, &bytes, 0o755)?;
        installed.push(capture_owned_entry(&dst)?);
        if matches!(name, "xpanel-account-files" | "xpanel-terminal-pty") {
            let sha_path = paths.bin_dir().join(format!("{name}.sha256"));
            trust::write_atomic_file(
                &sha_path,
                format!("{}\n", sha256_bytes(&bytes)).as_bytes(),
                0o644,
            )?;
        }
    }
    for name in CLI_LINKS {
        if name == MCP && !with_mcp {
            continue;
        }
        let link = paths.usr_local_bin.join(name);
        replace_symlink_atomic(&link, &paths.bin_dir().join(name))?;
        installed.push(capture_owned_entry(&link)?);
    }
    Ok(installed)
}

fn installed_binaries_ok(paths: &LifecyclePaths, root: &Path, with_mcp: bool) -> bool {
    CLI_LINKS
        .into_iter()
        .chain(["xpanel-account-files", "xpanel-terminal-pty"])
        .filter(|name| with_mcp || *name != MCP)
        .all(|name| {
            let bin = paths.bin_dir().join(name);
            let source = if matches!(name, "xuapi" | "xwhmapi") {
                "xpanel-cli"
            } else {
                name
            };
            fs::symlink_metadata(&bin)
                .is_ok_and(|m| m.is_file() && m.mode() & 0o7777 == 0o755 && m.nlink() == 1)
                && (!CLI_LINKS.contains(&name)
                    || fs::read_link(paths.usr_local_bin.join(name)).is_ok_and(|link| link == bin))
                && sha256_file(&bin).is_ok_and(|digest| {
                    sha256_file(&root.join("rust/bin").join(source))
                        .is_ok_and(|expected| expected == digest)
                })
        })
}

fn managed_units(
    paths: &LifecyclePaths,
    program_root: &str,
) -> Result<(Vec<units::UnitImage>, Vec<units::UnitImage>)> {
    // The units name the installed place, wherever `paths` keeps the files.
    let installed = Path::new(program_root)
        .strip_prefix(&paths.opt_root)
        .map(|rel| {
            Path::new("/opt/xpanel")
                .join(rel)
                .to_string_lossy()
                .into_owned()
        });
    let program_root = installed.as_deref().unwrap_or(program_root);
    Ok((
        units::render_all_units(program_root, true)?,
        units::render_coordinator_units(program_root)?,
    ))
}

pub fn write_managed_units(
    paths: &LifecyclePaths,
    program_root: &str,
) -> Result<(Vec<OwnedFileEntry>, Vec<OwnedFileEntry>)> {
    ensure_dir_mode(&paths.systemd_dir, 0o755)?;
    let (panel_units, coord_units) = managed_units(paths, program_root)?;

    let mut panel_entries = Vec::new();
    for unit in panel_units {
        let dst = paths.systemd_dir.join(&unit.name);
        trust::write_atomic_file(&dst, unit.content.as_bytes(), 0o644)?;
        panel_entries.push(capture_owned_entry(&dst)?);
    }

    let mut coord_entries = Vec::new();
    for unit in coord_units {
        let dst = paths.systemd_dir.join(&unit.name);
        trust::write_atomic_file(&dst, unit.content.as_bytes(), 0o644)?;
        coord_entries.push(capture_owned_entry(&dst)?);
    }

    // Enable socket unit and remove legacy multi-user.target link for coordinator
    let sockets_wants = paths.systemd_dir.join("sockets.target.wants");
    ensure_dir_mode(&sockets_wants, 0o755)?;
    let socket_link = sockets_wants.join("xpanel-lifecycle.socket");
    let socket_target = paths.systemd_dir.join("xpanel-lifecycle.socket");
    replace_symlink_atomic(&socket_link, &socket_target)?;
    coord_entries.push(capture_owned_entry(&socket_link)?);

    let prior_coord_link = paths
        .systemd_dir
        .join("multi-user.target.wants")
        .join("xpanel-lifecycle.service");
    if fs::symlink_metadata(&prior_coord_link).is_ok() {
        let _ = fs::remove_file(&prior_coord_link);
    }

    let multi_wants = paths.systemd_dir.join("multi-user.target.wants");
    ensure_dir_mode(&multi_wants, 0o755)?;
    for svc in [
        "xpanel-api.service",
        "xpanel-agent.service",
        "xpanel-recover.service",
    ] {
        let link = multi_wants.join(svc);
        replace_symlink_atomic(&link, &paths.systemd_dir.join(svc))?;
        panel_entries.push(capture_owned_entry(&link)?);
    }
    let timers_wants = paths.systemd_dir.join("timers.target.wants");
    ensure_dir_mode(&timers_wants, 0o755)?;
    let timer_link = timers_wants.join("xpanel-management-tls.timer");
    replace_symlink_atomic(
        &timer_link,
        &paths.systemd_dir.join("xpanel-management-tls.timer"),
    )?;
    panel_entries.push(capture_owned_entry(&timer_link)?);

    Ok((panel_entries, coord_entries))
}

/// Writes the units and the panel's site as the running release has them: the coordinator of the
/// release before made the update, with its own text of both. True when a service has to start
/// again, for a unit or for the addresses of the panels. The caller holds the writer admission.
pub fn settle_host_files(paths: &LifecyclePaths) -> Result<bool> {
    let root = fs::read_link(paths.current_link())?;
    let site = sync_management_site(paths, &root)?;
    if site.nginx {
        reload_nginx(paths)?;
    }
    let root = root.to_string_lossy();

    let (panel, coordinator) = managed_units(paths, &root)?;
    if panel.iter().chain(&coordinator).all(|unit| {
        fs::read(paths.systemd_dir.join(&unit.name)).is_ok_and(|now| now == unit.content.as_bytes())
    }) {
        return Ok(site.origins);
    }
    let mut installation: InstallationReceipt = read_receipt(&paths.installation_path())?;
    let mut coordinator: CoordinatorReceipt = read_receipt(&paths.coordinator_path())?;
    let (panel_units, coordinator_units) = write_managed_units(paths, &root)?;
    // Before the receipts: a start that finds the files as they should be reloads nothing.
    run_systemctl(paths, &["daemon-reload"])?;
    for (files, written) in [
        (&mut installation.files, panel_units),
        (&mut coordinator.files, coordinator_units),
    ] {
        files.retain(|file| written.iter().all(|new| new.path != file.path));
        files.extend(written);
    }
    write_atomic_json(&paths.installation_path(), &installation, 0o600)?;
    write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600)?;
    Ok(true)
}

/// Emit `xpanel_os::install_configuration` files/actions cleanly for `install.sh` (zero Node).
pub fn write_os_configuration_bundle(
    output_dir: &Path,
    os_release_path: &Path,
    opts: &InstallCommandOptions,
) -> Result<String> {
    let raw = fs::read_to_string(os_release_path)
        .map_err(|e| LifecycleError::io(format!("read {}", os_release_path.display()), e))?;
    let detector = DefaultOsDetector;
    let rel = detector.parse_os_release(&raw)?;
    let supported = detector.classify_release(&rel)?;
    let profile = profile_for_supported_os(&supported)?;
    let install_opts = InstallOptions {
        engine: Engine::Apache,
        php_versions: vec![opts.php_version.clone()],
        with_mail: opts.with_mail,
        with_dns: opts.with_dns,
        with_ftp: opts.with_ftp,
        apache_mpm: Some(opts.apache_mpm),
        with_mod_security: Some(opts.with_modsecurity),
    };
    let (actions, files) = install_configuration(&profile, &install_opts, Some(opts.with_mariadb))?;
    ensure_dir_mode(output_dir, 0o700)?;

    let mut steps = Vec::new();
    for (n, file) in files.iter().enumerate() {
        let out_file = output_dir.join(format!("file-{n}"));
        trust::write_atomic_file(&out_file, file.content.as_bytes(), 0o600)?;
        steps.push(format!("file\t{n}\t{}\t{:04o}\troot", file.path, file.mode));
    }
    for (n, action) in actions.iter().enumerate() {
        match action {
            xpanel_os::HostAction::Exec { argv, creates, .. } => {
                let mut buf = Vec::new();
                for arg in argv {
                    buf.extend_from_slice(arg.as_bytes());
                    buf.push(0);
                }
                let out_exec = output_dir.join(format!("exec-{n}"));
                trust::write_atomic_file(&out_exec, &buf, 0o600)?;
                let creates_str = creates.as_deref().unwrap_or("-");
                steps.push(format!("exec\t{n}\t{creates_str}"));
            }
            xpanel_os::HostAction::Systemd { verb, unit } => {
                let verb_str = match verb {
                    xpanel_os::SystemdVerb::Enable => "enable",
                    xpanel_os::SystemdVerb::Disable => "disable",
                    xpanel_os::SystemdVerb::Start => "start",
                    xpanel_os::SystemdVerb::Stop => "stop",
                    xpanel_os::SystemdVerb::Restart => "restart",
                    xpanel_os::SystemdVerb::Reload => "reload",
                    xpanel_os::SystemdVerb::ResetFailed => "reset-failed",
                };
                steps.push(format!("systemd\t{verb_str}\t{unit}"));
            }
            _ => {}
        }
    }
    Ok(steps.join("\n") + if steps.is_empty() { "" } else { "\n" })
}

pub fn status(paths: &LifecyclePaths) -> Result<LifecycleOutcome> {
    let current_target = fs::read_link(paths.current_link())
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let current_version = current_target
        .as_deref()
        .and_then(|s| Path::new(s).file_name().and_then(|n| n.to_str()))
        .map(str::to_string);
    let head = read_lifecycle_head(paths)?;
    let barrier_present = paths.barrier_path().exists();
    let db_check = if paths.control_db.exists() {
        db_quick_check(&paths.control_db).ok()
    } else {
        None
    };
    let os_info = fs::read_to_string(&paths.os_release_path)
        .ok()
        .and_then(|raw| {
            let det = DefaultOsDetector;
            det.parse_os_release(&raw)
                .ok()
                .and_then(|r| det.classify_release(&r).ok())
        });

    let phase = if barrier_present {
        "attention"
    } else if current_version.is_some() && paths.installation_path().exists() {
        "installed"
    } else if paths.bootstrap_path().exists() {
        "bootstrap-pending"
    } else {
        "not-installed"
    };

    Ok(LifecycleOutcome::ok(
        "LIFECYCLE_STATUS",
        "read",
        serde_json::json!({
            "phase": phase,
            "currentVersion": current_version,
            "currentTarget": current_target,
            "barrierPresent": barrier_present,
            "head": head,
            "controlDbQuickCheck": db_check,
            "runtimeMode": RUNTIME_MODE_RUST,
            "os": os_info,
        }),
    ))
}

pub fn doctor(paths: &LifecyclePaths) -> Result<LifecycleOutcome> {
    let mut issues: Vec<String> = Vec::new();
    let os_ok = fs::read_to_string(&paths.os_release_path)
        .ok()
        .and_then(|raw| {
            let det = DefaultOsDetector;
            det.parse_os_release(&raw)
                .ok()
                .and_then(|r| det.classify_release(&r).ok())
        })
        .is_some();
    if !os_ok {
        issues.push("unsupported or unreadable OS release".to_string());
    }
    if paths.barrier_path().exists() {
        issues.push(
            "a change of the release was cut or still runs; when none runs, xpanel-ctl recover \
             shows how it ends and xpanel-ctl recover --apply --yes opens the panel again"
                .to_string(),
        );
    }
    if let Some(head) = read_lifecycle_head(paths)?
        && !matches!(head.phase.as_str(), "idle" | "retired")
    {
        issues.push(format!("HEAD phase '{}' requires attention", head.phase));
    }
    if paths.control_db.exists() {
        if let Err(err) = db_quick_check(&paths.control_db) {
            issues.push(format!("control.db quick_check failed: {err}"));
        }
    } else {
        issues.push("control.db not initialized".to_string());
    }
    let tls_ok = tls::verify_tls_readiness(false).is_ok();
    if !tls_ok {
        issues.push("management TLS readiness not verified".to_string());
    }
    let binaries_ok = fs::read_link(paths.current_link()).is_ok_and(|root| {
        check_binaries(&root, true).is_ok() && installed_binaries_ok(paths, &root, true)
    });
    if !binaries_ok {
        issues.push(
            "installed executables or links are missing, unsafe or differ from the active release"
                .to_string(),
        );
    }
    if issues.is_empty() {
        Ok(LifecycleOutcome::ok(
            "LIFECYCLE_DOCTOR_OK",
            "read",
            serde_json::json!({
                "healthy": true,
                "osSupported": os_ok,
                "tlsReady": tls_ok,
                "binariesPresent": binaries_ok,
                "runtimeMode": RUNTIME_MODE_RUST,
            }),
        ))
    } else {
        Err(LifecycleError::attention(
            "LIFECYCLE_DOCTOR_ATTENTION",
            issues.join("; "),
        ))
    }
}

pub fn verify_install_source(
    paths: &LifecyclePaths,
    artifact: &ArtifactInput,
    artifact_dir: &Path,
) -> Result<LifecycleOutcome> {
    let report = verify_artifact(paths, artifact)?;
    check_controller_schema(&report.manifest)?;
    release::verify_release_tree(
        artifact_dir,
        Some(&report.manifest),
        &paths.release_hmac_key_path(),
    )?;
    Ok(LifecycleOutcome::ok(
        "INSTALL_SOURCE_VERIFIED",
        "read",
        serde_json::json!({
            "sourceVerified": true,
            "version": report.manifest.version,
            "archiveSha256": report.archive_sha256,
            "manifestSha256": report.manifest_sha256,
            "runtimeMode": RUNTIME_MODE_RUST,
        }),
    ))
}

pub fn verify_install_ready(
    paths: &LifecyclePaths,
    artifact: &ArtifactInput,
    artifact_dir: &Path,
) -> Result<LifecycleOutcome> {
    let source = verify_install_source(paths, artifact, artifact_dir)?;
    let _ = db_quick_check(&paths.control_db)?;
    tls::verify_tls_readiness(false)?;
    if !paths.installation_path().exists() {
        return Err(LifecycleError::bootstrap_pending(
            "INSTALL_BOOTSTRAP_PENDING",
            "Installation receipt not yet finalized",
        ));
    }
    Ok(LifecycleOutcome::ok(
        "INSTALL_READY_VERIFIED",
        "read",
        serde_json::json!({
            "installReady": true,
            "source": source.details,
        }),
    ))
}

pub fn acquire(paths: &LifecyclePaths, artifact: &ArtifactInput) -> Result<LifecycleOutcome> {
    let report = verify_artifact(paths, artifact)?;
    let release_root = paths.releases_dir().join(&report.manifest.version);
    ensure_dir_mode(&paths.releases_dir(), 0o755)?;
    prepare_release(paths, &report, &release_root)?;
    let prepared_entry_dir = paths.prepared_dir().join(&report.archive_sha256);
    ensure_dir_mode(&paths.prepared_dir(), 0o700)?;
    ensure_dir_mode(&prepared_entry_dir, 0o700)?;
    let prepared_record = serde_json::json!({
        "schemaVersion": 2,
        "kind": "xpanel-prepared-release",
        "version": report.manifest.version,
        "releaseRoot": release_root.to_string_lossy(),
        "archivePath": artifact.path.to_string_lossy(),
        "archiveSha256": report.archive_sha256,
        "manifestSha256": report.manifest_sha256,
        "runtime": {
            "mode": RUNTIME_MODE_RUST,
            "target": TARGET_LINUX_X64,
        },
        "preparedAt": now_iso_utc(),
    });
    write_atomic_json(
        &prepared_entry_dir.join("prepared.json"),
        &prepared_record,
        0o600,
    )?;
    Ok(LifecycleOutcome::ok(
        "RELEASE_ACQUIRED",
        "committed",
        prepared_record,
    ))
}

pub fn rotate(
    paths: &LifecyclePaths,
    artifact: &ArtifactInput,
    operation_id: &str,
    mode: &str,
) -> Result<LifecycleOutcome> {
    if Uuid::parse_str(operation_id).is_err() {
        return Err(LifecycleError::usage(
            "COORDINATOR_ROTATION_INVALID_OPERATION_ID",
            "operation_id must be a valid UUID",
        ));
    }
    if !matches!(mode, "apply" | "recover" | "rollback") {
        return Err(LifecycleError::usage(
            "COORDINATOR_ROTATION_INVALID_MODE",
            "mode must be apply, recover, or rollback",
        ));
    }
    let report = verify_artifact(paths, artifact)?;
    let release_root = paths.releases_dir().join(&report.manifest.version);
    if !release_root.exists() {
        return Err(LifecycleError::prerequisite(
            "COORDINATOR_ROTATION_RELEASE_MISSING",
            format!("release {} is not extracted", release_root.display()),
        ));
    }
    let journal_path = paths
        .lifecycle_root
        .join(format!("coordinator-rotation-{operation_id}.json"));
    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    let previous_current = fs::read_link(paths.current_link())
        .ok()
        .map(|p| p.to_string_lossy().to_string());

    let selected_root = if mode == "rollback" {
        previous_current
            .clone()
            .unwrap_or_else(|| release_root.to_string_lossy().to_string())
    } else {
        release_root.to_string_lossy().to_string()
    };

    let journal = serde_json::json!({
        "schemaVersion": 2,
        "kind": "xpanel-coordinator-rotation",
        "operationId": operation_id,
        "mode": mode,
        "phase": "selecting",
        "selectedRoot": selected_root,
        "updatedAt": now_iso_utc(),
    });
    write_atomic_json(&journal_path, &journal, 0o600)?;

    let _ = run_systemctl(paths, &["stop", "xpanel-lifecycle.socket"]);
    let _ = run_systemctl(paths, &["stop", "xpanel-lifecycle.service"]);
    verify_cgroups_empty(paths, &["xpanel-lifecycle.service"])?;

    let coord_units = units::render_coordinator_units(&selected_root)?;
    let mut files = Vec::new();
    for unit in coord_units {
        let dst = paths.systemd_dir.join(&unit.name);
        trust::write_atomic_file(&dst, unit.content.as_bytes(), 0o644)?;
        files.push(capture_owned_entry(&dst)?);
    }
    let (priv_key, pub_key) = ensure_launcher_keypair(paths)?;
    files.push(capture_owned_entry(&priv_key)?);
    files.push(capture_owned_entry(&pub_key)?);

    let receipt = CoordinatorReceipt {
        schema_version: 2,
        product: "xpanel".to_string(),
        unit: "xpanel-lifecycle.service".to_string(),
        created_at: now_iso_utc(),
        runtime: RustRuntimeInfo {
            mode: RUNTIME_MODE_RUST.to_string(),
            target: TARGET_LINUX_X64.to_string(),
            version: report.manifest.version.clone(),
        },
        helper: CoordinatorHelperInfo {
            version: report.manifest.version.clone(),
            release_root: selected_root.clone(),
            archive_path: artifact.path.to_string_lossy().to_string(),
            archive_sha256: report.archive_sha256.clone(),
            manifest_sha256: report.manifest_sha256.clone(),
        },
        files,
    };
    write_atomic_json(&paths.coordinator_path(), &receipt, 0o600)?;

    run_systemctl(paths, &["daemon-reload"])?;
    run_systemctl(paths, &["start", "xpanel-lifecycle.socket"])?;

    let final_phase = if mode == "rollback" {
        "rolled_back"
    } else {
        "complete"
    };
    let done = serde_json::json!({
        "schemaVersion": 2,
        "kind": "xpanel-coordinator-rotation",
        "operationId": operation_id,
        "mode": mode,
        "phase": final_phase,
        "selectedRoot": selected_root,
        "completedAt": now_iso_utc(),
    });
    write_atomic_json(&journal_path, &done, 0o600)?;

    Ok(LifecycleOutcome::ok(
        "COORDINATOR_ROTATED",
        "committed",
        done,
    ))
}

pub fn install(paths: &LifecyclePaths, opts: &InstallCommandOptions) -> Result<LifecycleOutcome> {
    if let Some(unit_name) = &opts.render_unit {
        let root = opts
            .program_root
            .as_deref()
            .unwrap_or("/opt/xpanel/current");
        let mut all = units::render_all_units(root, true)?;
        all.extend(units::render_coordinator_units(root)?);
        let found = all
            .into_iter()
            .find(|u| u.name == *unit_name)
            .ok_or_else(|| {
                LifecycleError::usage(
                    "UNIT_UNKNOWN",
                    format!("unknown managed unit '{unit_name}'"),
                )
            })?;
        return Ok(LifecycleOutcome::ok(
            "UNIT_RENDERED",
            "read",
            serde_json::json!({
                "unit": found.name,
                "content": found.content,
                "sha256": found.sha256,
            }),
        ));
    }

    if let Some(os_cfg_dir) = &opts.os_config_dir {
        let steps = write_os_configuration_bundle(os_cfg_dir, &paths.os_release_path, opts)?;
        return Ok(LifecycleOutcome::ok(
            "OS_CONFIG_RENDERED",
            "committed",
            serde_json::json!({
                "steps": steps,
                "outputDir": os_cfg_dir.to_string_lossy(),
            }),
        ));
    }

    if opts.run_quota_setup {
        let quota_val = kernel_quota::run_quota_setup(&[
            "--apply".to_string(),
            "--yes".to_string(),
            "/home".to_string(),
        ])?;
        return Ok(LifecycleOutcome::ok(
            "QUOTA_SETUP_APPLIED",
            "committed",
            quota_val,
        ));
    }

    if opts.mode == LifecycleMode::Plan {
        let root = opts
            .program_root
            .as_deref()
            .unwrap_or("/opt/xpanel/current");
        let panel_units = units::render_all_units(root, true)?;
        let coord_units = units::render_coordinator_units(root)?;
        return Ok(LifecycleOutcome::ok(
            "INSTALL_PLANNED",
            "planned",
            serde_json::json!({
                "programRoot": root,
                "runtimeMode": RUNTIME_MODE_RUST,
                "managedUnits": panel_units.iter().map(|u| &u.name).collect::<Vec<_>>(),
                "coordinatorUnits": coord_units.iter().map(|u| &u.name).collect::<Vec<_>>(),
            }),
        ));
    }

    let artifact = opts.artifact.as_ref().ok_or_else(|| {
        LifecycleError::usage(
            "ARTIFACT_PROOF_REQUIRED",
            "install --apply requires --artifact, --sha256, --signing-key, and --key-id",
        )
    })?;
    let report = verify_artifact(paths, artifact)?;
    check_controller_schema(&report.manifest)?;

    ensure_dir_mode(&paths.opt_root, 0o755)?;
    ensure_dir_mode(&paths.releases_dir(), 0o755)?;
    ensure_dir_mode(&paths.lifecycle_root, 0o755)?;
    ensure_dir_mode(&paths.backups_dir(), 0o700)?;
    ensure_dir_mode(&paths.state_dir, 0o750)?;
    ensure_dir_mode(&paths.etc_dir, 0o751)?;

    let release_root = paths.releases_dir().join(&report.manifest.version);
    prepare_release(paths, &report, &release_root)?;

    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    let release_root_str = release_root.to_string_lossy().to_string();

    // Initialize and migrate SQLite control.db
    let db = Db::open(DbConfig {
        path: paths.control_db.clone(),
        durability: DurabilityMode::Strict,
        busy_timeout_ms: xpanel_db::client::BUSY_TIMEOUT_MS,
        wal: true,
        migrations: OperationalMigrationMode::PreMigration,
    })?;
    let migrate_res = db.migrate()?;
    let issuer_id = db.transaction(|tx| {
        let init = initialize_operational_metadata_tx(tx)?;
        Ok(init.issuer_id)
    })?;

    let mut owned_files = install_release_binaries(paths, &release_root)?;
    let (panel_unit_files, coord_unit_files) = write_managed_units(paths, &release_root_str)?;
    owned_files.extend(panel_unit_files);
    replace_symlink_atomic(&paths.current_link(), &release_root)?;
    crate::tls::ensure_ingress_include()?;

    let (priv_key, pub_key) = ensure_launcher_keypair(paths)?;
    let mut coord_files = coord_unit_files;
    coord_files.push(capture_owned_entry(&priv_key)?);
    coord_files.push(capture_owned_entry(&pub_key)?);

    let now = now_iso_utc();
    let runtime = RustRuntimeInfo {
        mode: RUNTIME_MODE_RUST.to_string(),
        target: TARGET_LINUX_X64.to_string(),
        version: report.manifest.version.clone(),
    };
    let bootstrap = BootstrapReceipt {
        schema_version: 2,
        status: "active".to_string(),
        version: report.manifest.version.clone(),
        release_root: release_root_str.clone(),
        archive_sha256: report.archive_sha256.clone(),
        manifest_sha256: report.manifest_sha256.clone(),
        control_db_schema_version: migrate_res.version,
        runtime: runtime.clone(),
        created_at: now.clone(),
    };
    write_atomic_json(&paths.bootstrap_path(), &bootstrap, 0o600)?;

    let installation = InstallationReceipt {
        schema_version: 2,
        product: "xpanel".to_string(),
        status: "active".to_string(),
        official_reference: None,
        last_lifecycle_reference: None,
        created_at: now.clone(),
        source: SourceMetadata {
            root: paths.opt_root.to_string_lossy().to_string(),
            version: report.manifest.version.clone(),
            archive_sha256: report.archive_sha256.clone(),
            manifest_sha256: report.manifest_sha256.clone(),
            control_db_schema_version: migrate_res.version,
        },
        runtime: runtime.clone(),
        writer_protocol: "lifecycle-admission-v1".to_string(),
        units: units::MANAGED_UNIT_NAMES
            .iter()
            .map(|u| (*u).to_string())
            .collect(),
        files: owned_files,
    };
    write_atomic_json(&paths.installation_path(), &installation, 0o600)?;

    let coordinator = CoordinatorReceipt {
        schema_version: 2,
        product: "xpanel".to_string(),
        unit: "xpanel-lifecycle.service".to_string(),
        created_at: now.clone(),
        runtime,
        helper: CoordinatorHelperInfo {
            version: report.manifest.version.clone(),
            release_root: release_root_str.clone(),
            archive_path: artifact.path.to_string_lossy().to_string(),
            archive_sha256: report.archive_sha256.clone(),
            manifest_sha256: report.manifest_sha256.clone(),
        },
        files: coord_files,
    };
    write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600)?;

    let head = LifecycleHead {
        schema_version: 2,
        issuer_id,
        sequence: 1,
        phase: "idle".to_string(),
        operation_id: Uuid::new_v4().to_string(),
        reference: None,
        kind: "upgrade".to_string(),
        request_fingerprint: sha256_bytes(report.archive_sha256.as_bytes()),
        updated_at: now,
    };
    write_lifecycle_head(paths, &head)?;

    run_systemctl(paths, &["daemon-reload"])?;
    run_systemctl(
        paths,
        &[
            "enable",
            "xpanel.slice",
            "xpanel-lifecycle.socket",
            "xpanel-agent.service",
            "xpanel-api.service",
        ],
    )?;

    Ok(LifecycleOutcome::ok(
        "INSTALL_FINALIZED",
        "committed",
        serde_json::json!({
            "version": report.manifest.version,
            "releaseRoot": release_root_str,
            "schemaVersion": migrate_res.version,
            "runtimeMode": RUNTIME_MODE_RUST,
        }),
    ))
}

pub fn adopt(
    paths: &LifecyclePaths,
    artifact: &ArtifactInput,
    apply: bool,
) -> Result<LifecycleOutcome> {
    if !paths.control_db.exists() {
        return Err(LifecycleError::prerequisite(
            "ADOPT_DATABASE_MISSING",
            format!("adopt requires existing {}", paths.control_db.display()),
        ));
    }
    db_quick_check(&paths.control_db)?;
    let report = verify_artifact(paths, artifact)?;
    if !apply {
        return Ok(LifecycleOutcome::ok(
            "ADOPT_PLANNED",
            "planned",
            serde_json::json!({
                "targetVersion": report.manifest.version,
                "preservesData": true,
                "runtimeMode": RUNTIME_MODE_RUST,
            }),
        ));
    }
    let opts = InstallCommandOptions {
        mode: LifecycleMode::Apply,
        artifact: Some(artifact.clone()),
        ..Default::default()
    };
    install(paths, &opts)
}

fn read_receipt<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > 1024 * 1024 {
        return Err(LifecycleError::attention(
            "LIFECYCLE_RECEIPT_INVALID",
            "unsafe lifecycle record",
        ));
    }
    serde_json::from_slice(&fs::read(path)?)
        .map_err(|e| LifecycleError::json("read lifecycle record", e))
}

/// The journals of the newest changes of the release, newest first. One that cannot be read is left
/// out here; `recover` and the retention of releases stop at it and name it.
pub fn newest_journals(paths: &LifecyclePaths, limit: usize) -> Vec<TransitionJournal> {
    let mut files: Vec<_> = fs::read_dir(paths.transitions_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.truncate(limit);
    files
        .iter()
        .filter_map(|(_, path)| read_receipt(path).ok())
        .collect()
}

fn open_database(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_DATABASE_UNAVAILABLE",
            format!("cannot open {}: {e}", path.display()),
        )
    })
}

fn database_schema(path: &Path) -> Result<usize> {
    Ok(xpanel_db::current_schema_version_conn(&open_database(
        path,
    )?)?)
}

fn check_schema(expected: u32, actual: usize) -> Result<()> {
    if expected as usize != actual {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_SCHEMA_MISMATCH",
            format!("release needs database schema {expected}, found {actual}"),
        ));
    }
    Ok(())
}

fn check_controller_schema(manifest: &release::ReleaseManifest) -> Result<()> {
    let migrations = xpanel_db::embedded_migrations()?;
    check_schema(
        manifest.control_db_schema_version,
        xpanel_db::latest_schema_version(&migrations),
    )?;
    if manifest.migrations.len() != migrations.len()
        || manifest
            .migrations
            .iter()
            .zip(&migrations)
            .any(|(file, embedded)| {
                file.version as usize != embedded.version
                    || file.name != embedded.name
                    || file.sha256 != embedded.checksum
            })
    {
        return Err(LifecycleError::prerequisite(
            "LIFECYCLE_SCHEMA_MISMATCH",
            "signed release migrations differ from this controller",
        ));
    }
    Ok(())
}

pub(crate) fn stop_participants(paths: &LifecyclePaths) -> Result<()> {
    run_systemctl(
        paths,
        &[
            "stop",
            "xpanel-management-tls.timer",
            "xpanel-api.service",
            "xpanel-agent.service",
        ],
    )?;
    verify_cgroups_empty(paths, &["xpanel-api.service", "xpanel-agent.service"])
}

pub(crate) fn start_participants(
    paths: &LifecyclePaths,
    root: &Path,
    with_mcp: bool,
) -> Result<()> {
    if !installed_binaries_ok(paths, root, with_mcp) {
        return Err(LifecycleError::attention(
            "LIFECYCLE_BINARY_DRIFT",
            "installed tools differ from the selected release",
        ));
    }
    for unit in [
        "xpanel-agent.service",
        "xpanel-api.service",
        "xpanel-management-tls.timer",
    ] {
        run_systemctl(paths, &["start", unit])?;
    }
    if paths.execute_host_commands {
        let limit = Duration::from_secs(START_ANSWER_SECS);
        await_answer("xpanel-agent.service", limit, || {
            UnixStream::connect(AGENT_SOCKET).is_ok_and(|s| {
                let _ = s.set_read_timeout(Some(PROBE_TIMEOUT));
                answers(s, "/health")
            })
        })?;
        await_answer("xpanel-api.service", limit, || {
            TcpStream::connect((Ipv4Addr::LOCALHOST, API_PORT)).is_ok_and(|s| {
                let _ = s.set_read_timeout(Some(PROBE_TIMEOUT));
                answers(s, "/api/health")
            })
        })?;
    }
    for unit in ["xpanel-agent.service", "xpanel-api.service"] {
        run_systemctl(paths, &["is-active", "--quiet", unit])?;
    }
    db_quick_check(&paths.control_db)?;
    Ok(())
}

/// Waits for a started service to answer. systemd calls a program that ends at once active for a
/// moment, and again at each of its restarts, so its word alone would commit a release that
/// cannot run.
/// shortcut: the API answers here before it is admitted, so a failure after that is not seen;
/// check again once the writer barrier is gone when a release needs it.
fn await_answer(unit: &str, limit: Duration, answering: impl Fn() -> bool) -> Result<()> {
    let end = Instant::now() + limit;
    while !answering() {
        if Instant::now() >= end {
            return Err(LifecycleError::prerequisite(
                "LIFECYCLE_START_UNANSWERED",
                format!(
                    "{unit} did not answer within {} seconds of its start",
                    limit.as_secs()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// Whether an HTTP request gets a reply. Any status will do: the agent refuses a caller without
/// its token.
fn answers(mut stream: impl Read + Write, path: &str) -> bool {
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut start = [0; 9];
    stream.write_all(request.as_bytes()).is_ok()
        && stream.read_exact(&mut start).is_ok()
        && start == *b"HTTP/1.1 "
}

fn has_mcp(manifest: &release::ReleaseManifest) -> bool {
    manifest
        .files
        .iter()
        .any(|file| file.path == "rust/bin/xpanel-mcp")
}

/// Only undo a tool introduced by this operation. Never unlink an existing local command.
fn check_new_tool(paths: &LifecyclePaths, installed_digest: Option<&str>) -> Result<()> {
    let bin = paths.bin_dir().join(MCP);
    let link = paths.usr_local_bin.join(MCP);
    for path in [&link, &bin] {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let owned = if let Some(digest) = installed_digest {
            if path == &link {
                meta.is_symlink() && fs::read_link(path)? == bin
            } else {
                meta.is_file() && meta.nlink() == 1 && sha256_file(path)? == digest
            }
        } else {
            false
        };
        if !owned {
            return Err(LifecycleError::attention(
                "LIFECYCLE_TOOL_CONFLICT",
                format!("unmanaged tool at {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn verified_backup(backup: &Path, expected_digest: &str) -> Result<Vec<u8>> {
    db_quick_check(backup)?;
    let bytes = fs::read(backup)?;
    if sha256_bytes(&bytes) != expected_digest {
        return Err(LifecycleError::attention(
            "LIFECYCLE_BACKUP_MISMATCH",
            "control database backup digest mismatch",
        ));
    }
    Ok(bytes)
}

fn restore_previous(
    paths: &LifecyclePaths,
    journal_path: &Path,
    journal: &mut TransitionJournal,
) -> Result<()> {
    let previous = installed_release(paths, &journal.previous_version)?;
    let root = paths.releases_dir().join(&journal.previous_version);
    let backup = Path::new(&journal.db_backup_path);
    if root != Path::new(&journal.previous_target)
        || backup.parent() != Some(paths.backups_dir().as_path())
    {
        return Err(LifecycleError::attention(
            "LIFECYCLE_RECOVERY_INVALID",
            "unexpected recovery paths",
        ));
    }
    let receipts = journal.recovery.as_ref().ok_or_else(|| {
        LifecycleError::attention(
            "LIFECYCLE_RECOVERY_INVALID",
            "missing previous installation receipts",
        )
    })?;
    let with_mcp = has_mcp(&previous);
    check_binaries(&root, with_mcp)?;
    if !with_mcp {
        check_new_tool(paths, Some(&receipts.target_mcp_sha256))?;
    }
    let bytes = verified_backup(backup, &journal.db_backup_sha256)?;
    check_schema(previous.control_db_schema_version, database_schema(backup)?)?;
    stop_participants(paths)?;
    restore_control_db_bytes(&paths.control_db, &bytes)?;
    check_schema(
        previous.control_db_schema_version,
        database_schema(&paths.control_db)?,
    )?;
    if let Some(state) = &receipts.state_backup {
        if state.parent() != paths.state_dir.parent() || !fs::symlink_metadata(state)?.is_dir() {
            return Err(LifecycleError::attention(
                "UPGRADE_STATE_LAYOUT_RESTORE_FAILED",
                "invalid state backup directory",
            ));
        }
        restore_backup(&paths.state_dir, state).map_err(|e| {
            LifecycleError::attention("UPGRADE_STATE_LAYOUT_RESTORE_FAILED", e.message)
        })?;
        journal.recovery.as_mut().unwrap().state_backup = None;
        write_atomic_json(journal_path, journal, 0o600)?;
    }
    let receipts = journal.recovery.as_ref().unwrap();
    if let Some(limits) = &receipts.flood_limits {
        write_flood_limits(paths, limits)?;
    }
    let mut installation = receipts.installation.clone();
    let mut coordinator = receipts.coordinator.clone();
    installation.files = write_release_binaries(paths, &root, with_mcp)?;
    if !with_mcp {
        for path in [paths.usr_local_bin.join(MCP), paths.bin_dir().join(MCP)] {
            trust::remove_atomic_if_exists(&path)?;
        }
    }
    let (panel, coord) = write_managed_units(paths, &journal.previous_target)?;
    installation.files.extend(panel);
    coordinator.files = coord;
    coordinator
        .files
        .push(capture_owned_entry(&paths.launcher_key_path())?);
    coordinator
        .files
        .push(capture_owned_entry(&paths.launcher_pub_path())?);
    replace_symlink_atomic(&paths.current_link(), &root)?;
    // The panel comes back also while nginx refuses its settings: it serves on with the ones it
    // has loaded, and the command line needs no nginx.
    if paths.management_tls_path().exists()
        && let Err(refused) = sync_management_site(paths, &root).and_then(|_| reload_nginx(paths))
    {
        eprintln!("nginx did not take its settings again: {refused}");
    }
    run_systemctl(paths, &["daemon-reload"])?;
    write_atomic_json(&paths.bootstrap_path(), &receipts.bootstrap, 0o600)?;
    write_atomic_json(&paths.installation_path(), &installation, 0o600)?;
    write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600)?;
    write_lifecycle_head(paths, &receipts.head)?;
    start_participants(paths, &root, with_mcp)?;
    journal.phase = "published".to_string();
    journal.selected = Some("previous".to_string());
    journal.updated_at = now_iso_utc();
    write_atomic_json(journal_path, journal, 0o600)?;
    Ok(())
}

/// The lifecycle head, when no other change of the release is open.
pub(crate) fn settled_head(paths: &LifecyclePaths) -> Result<Option<LifecycleHead>> {
    if paths.barrier_path().exists() {
        return Err(LifecycleError::attention(
            "LIFECYCLE_BARRIER_ACTIVE",
            "writer-barrier.json exists; run recover before another change of the release",
        ));
    }
    let head = read_lifecycle_head(paths)?;
    if let Some(ref h) = head
        && !matches!(h.phase.as_str(), "idle" | "retired")
    {
        return Err(LifecycleError::attention(
            "LIFECYCLE_HEAD_ATTENTION",
            format!("HEAD phase '{}' is not idle or retired", h.phase),
        ));
    }
    Ok(head)
}

/// Refuses a change of the release while a job runs that it would cut. A stopped agent runs none.
pub(crate) fn refuse_running_jobs(paths: &LifecyclePaths) -> Result<()> {
    if run_systemctl(paths, &["is-active", "--quiet", "xpanel-agent.service"]).is_err() {
        return Ok(());
    }
    let conn = open_database(&paths.control_db)?;
    match xpanel_db::repos::jobs::jobs_cut_by_a_restart(&conn)?.first() {
        Some(job) => Err(LifecycleError::prerequisite(
            "LIFECYCLE_JOB_RUNNING",
            format!(
                "\"{job}\" is running and a change of the release would cut it; wait until it \
                 ends, or cancel it in the panel"
            ),
        )),
        None => Ok(()),
    }
}

/// Refuses an update while nginx refuses its settings: the panel is served through it, so the
/// update would stop at its reload, after the panel was stopped.
pub(crate) fn refuse_broken_nginx(paths: &LifecyclePaths) -> Result<()> {
    if !paths.execute_host_commands || !paths.management_tls_path().exists() {
        return Ok(());
    }
    tls::test_nginx().map_err(|e| {
        LifecycleError::prerequisite(
            "LIFECYCLE_NGINX_REFUSED",
            format!(
                "nginx refuses its settings and the panel is served through it; repair them, then \
                 update again: {e}"
            ),
        )
    })
}

/// Has a running nginx read its settings again; one that is stopped reads them at its start.
fn reload_nginx(paths: &LifecyclePaths) -> Result<()> {
    run_systemctl(paths, &["try-reload-or-restart", "nginx.service"]).map(|_| ())
}

/// The version and folder `/opt/xpanel/current` selects.
pub(crate) fn running_release(paths: &LifecyclePaths) -> Result<(String, PathBuf)> {
    let target = fs::read_link(paths.current_link())
        .map_err(|e| LifecycleError::io("readlink /opt/xpanel/current", e))?;
    let version = target
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    match version {
        Some(version) if target == paths.releases_dir().join(&version) => Ok((version, target)),
        _ => Err(LifecycleError::prerequisite(
            "LIFECYCLE_CURRENT_INVALID",
            "current does not select an installed release",
        )),
    }
}

pub fn upgrade(
    paths: &LifecyclePaths,
    artifact: Option<&ArtifactInput>,
    target_version: Option<&str>,
    operation_id: Option<&str>,
    apply: bool,
) -> Result<LifecycleOutcome> {
    let head = settled_head(paths)?;
    let (previous_version, previous_target) = running_release(paths)?;

    let resolved = if let Some(art) = artifact {
        let rep = verify_artifact(paths, art)?;
        let root = paths.releases_dir().join(&rep.manifest.version);
        check_controller_schema(&rep.manifest)?;
        if apply {
            prepare_release(paths, &rep, &root)?;
        } else if root.try_exists()? {
            release::verify_release_tree(
                &root,
                Some(&rep.manifest),
                &paths.release_hmac_key_path(),
            )?;
        }
        (
            rep.manifest.version,
            root,
            rep.archive_sha256,
            rep.manifest_sha256,
            art.path.to_string_lossy().to_string(),
        )
    } else if let Some(ver) = target_version {
        if !is_valid_semver(ver) {
            return Err(LifecycleError::usage(
                "INVALID_VERSION",
                "target version must be semver",
            ));
        }
        let root = paths.releases_dir().join(ver);
        if !root.is_dir() {
            return Err(LifecycleError::prerequisite(
                "UPGRADE_STAGED_RELEASE_MISSING",
                format!("staged release {} not found", root.display()),
            ));
        }
        let manifest = installed_release(paths, ver)?;
        check_controller_schema(&manifest)?;
        check_binaries(&root, true)?;
        (
            ver.to_string(),
            root,
            sha256_bytes(ver.as_bytes()),
            sha256_bytes(ver.as_bytes()),
            String::new(),
        )
    } else {
        return Err(LifecycleError::usage(
            "UPGRADE_TARGET_REQUIRED",
            "upgrade requires --artifact proof or staged target version",
        ));
    };

    let (to_version, target_root, archive_sha, manifest_sha, archive_path_str) = resolved;
    if to_version == previous_version {
        return Err(LifecycleError::prerequisite(
            "UPGRADE_SAME_VERSION",
            format!("target version {to_version} is already active"),
        ));
    }
    let number = xpanel_state::update_policy::version;
    if number(&to_version) < number(&previous_version) {
        return Err(LifecycleError::prerequisite(
            "UPGRADE_OLDER_RELEASE",
            format!(
                "release {to_version} is older than {previous_version}, which runs now; \
                 only rollback-release goes back to an older release"
            ),
        ));
    }
    let previous = installed_release(paths, &previous_version)?;
    let with_mcp = has_mcp(&previous);
    check_binaries(&previous_target, with_mcp)?;
    if !with_mcp {
        check_new_tool(paths, None)?;
    }
    check_schema(
        previous.control_db_schema_version,
        database_schema(&paths.control_db)?,
    )?;
    db_quick_check(&paths.control_db)?;
    refuse_broken_nginx(paths)?;
    refuse_running_jobs(paths)?;

    if !apply {
        return Ok(LifecycleOutcome::ok(
            "UPGRADE_PLANNED",
            "planned",
            serde_json::json!({
                "currentVersion": previous_version,
                "targetVersion": to_version,
                "targetRoot": target_root.to_string_lossy(),
                "runtimeMode": RUNTIME_MODE_RUST,
            }),
        ));
    }

    let outcome = switch_release(
        paths,
        ReleaseSwitch {
            kind: "upgrade",
            operation_id: operation_id
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            head,
            previous_version,
            previous_target,
            to_version,
            target_root,
            archive_sha,
            manifest_sha,
            archive_path: archive_path_str,
        },
    )?;
    Ok(with_retention(paths, outcome))
}

/// Applies the retention of releases after a committed update. It never fails the update; its
/// result is reported.
fn with_retention(paths: &LifecyclePaths, mut outcome: LifecycleOutcome) -> LifecycleOutcome {
    if paths.execute_host_commands {
        let retention = release::RetentionHost::native_linux_root()
            .and_then(|host| release::prune_releases_with_host(&host, false, "upgrade"))
            .unwrap_or_else(|e| serde_json::json!({ "code": e.code(), "message": e.to_string() }));
        if let Some(details) = outcome.details.as_object_mut() {
            details.insert("releaseRetention".to_owned(), retention);
        }
    }
    outcome
}

/// A checked change of the running release, to a newer one or back to an older one.
struct ReleaseSwitch {
    /// `upgrade` or `rollback`, as the writer barrier and the lifecycle head record it.
    kind: &'static str,
    operation_id: String,
    head: Option<LifecycleHead>,
    previous_version: String,
    previous_target: PathBuf,
    to_version: String,
    target_root: PathBuf,
    archive_sha: String,
    manifest_sha: String,
    archive_path: String,
}

/// Changes the running release under a journal: a step that fails puts the release that ran
/// before back, with its control database, pages, units and receipts, and `recover` does the same
/// after a crash.
fn switch_release(paths: &LifecyclePaths, switch: ReleaseSwitch) -> Result<LifecycleOutcome> {
    let ReleaseSwitch {
        kind,
        operation_id: op_id,
        head,
        previous_version,
        previous_target,
        to_version,
        target_root,
        archive_sha,
        manifest_sha,
        archive_path: archive_path_str,
    } = switch;
    let req_fp = sha256_bytes(format!("{previous_version}:{to_version}:{op_id}").as_bytes());
    let next_seq = head.as_ref().map_or(1, |h| h.sequence + 1);
    let issuer_id = head
        .as_ref()
        .map(|h| h.issuer_id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let _writer_lock = writer_lock_within(
        &paths.writer_lock_path(),
        Duration::from_secs(SWITCH_LOCK_WAIT_SECS),
    )?;
    // One may have started during the wait.
    refuse_running_jobs(paths)?;
    if fs::read_link(paths.current_link())? != previous_target
        || read_lifecycle_head(paths)? != head
    {
        return Err(LifecycleError::attention(
            "LIFECYCLE_CURRENT_CHANGED",
            "active release changed during verification",
        ));
    }
    let recovery = RecoveryReceipts {
        bootstrap: read_receipt(&paths.bootstrap_path())?,
        installation: read_receipt(&paths.installation_path())?,
        coordinator: read_receipt(&paths.coordinator_path())?,
        head: read_receipt(&paths.head_path())?,
        state_backup: None,
        flood_limits: None,
        target_mcp_sha256: sha256_file(&target_root.join("rust/bin").join(MCP))?,
    };
    let journal_path = paths.transitions_dir().join(format!("{op_id}.json"));
    let mut pending = None;
    write_writer_barrier(paths, &op_id, None, kind, &req_fp, next_seq)?;
    let result = (|| -> Result<LifecycleOutcome> {
        fence_participant_sockets(paths, &op_id)?;

        // The control database as the running release leaves it.
        let stamp = now_compact_stamp();
        let backup_path = paths
            .backups_dir()
            .join(format!("pre-{to_version}-{stamp}-{op_id}.db"));
        let backup_sha = db_vacuum_into(&paths.control_db, &backup_path)?;

        // Journal transition before mutating units or current link
        ensure_dir_mode(&paths.transitions_dir(), 0o700)?;
        let journal = TransitionJournal {
            schema_version: 2,
            kind: "xpanel-installation-transition".to_string(),
            operation_id: op_id.clone(),
            phase: "selecting".to_string(),
            selected: Some("target".to_string()),
            previous_version: previous_version.clone(),
            previous_target: previous_target.to_string_lossy().to_string(),
            target_version: to_version.clone(),
            target_root: target_root.to_string_lossy().to_string(),
            target_archive_sha256: archive_sha.clone(),
            target_manifest_sha256: manifest_sha.clone(),
            db_backup_path: backup_path.to_string_lossy().to_string(),
            db_backup_sha256: backup_sha.clone(),
            recovery: Some(recovery),
            error: None,
            created_at: now_iso_utc(),
            updated_at: now_iso_utc(),
        };
        write_atomic_json(&journal_path, &journal, 0o600)?;

        let journal = pending.insert(journal);
        stop_participants(paths)?;

        // Migrate DB
        let migrate_out = db_migrate(&paths.control_db, false)?;
        let schema_ver = migrate_out
            .details
            .get("schemaVersion")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                LifecycleError::attention(
                    "LIFECYCLE_SCHEMA_MISSING",
                    "migration returned no schema version",
                )
            })? as usize;

        // Move desired state into the scoped tree before the new release reads it. The move
        // puts the old tree back itself when one of its steps fails.
        let layout = xpanel_db::repos::principals::user_principal_accounts(&paths.control_db)
            .and_then(|principals| move_state_layout(&paths.state_dir, &principals))
            .map_err(|e| LifecycleError::attention("UPGRADE_STATE_LAYOUT_FAILED", e.message))?;
        if let Some(moved) = &layout {
            journal.recovery.as_mut().unwrap().state_backup = Some(moved.backup.clone());
            write_atomic_json(&journal_path, journal, 0o600)?;
        }

        leave_out_flood_level(paths, &target_root, &journal_path, journal)?;
        restore_branding_switch(paths, &target_root)?;

        // Install binaries, units, NGINX, and flip current link
        let mut owned_files = install_release_binaries(paths, &target_root)?;
        let target_root_str = target_root.to_string_lossy().to_string();
        let (panel_units, coord_units) = write_managed_units(paths, &target_root_str)?;
        owned_files.extend(panel_units);

        if paths.management_tls_path().exists() {
            restore_management_email(paths, &target_root)?;
            sync_management_site(paths, &target_root)?;
            reload_nginx(paths)?;
        }

        replace_symlink_atomic(&paths.current_link(), &target_root)?;
        run_systemctl(paths, &["daemon-reload"])?;

        journal.phase = "publishing".to_string();
        journal.updated_at = now_iso_utc();
        write_atomic_json(&journal_path, journal, 0o600)?;

        let (priv_key, pub_key) = ensure_launcher_keypair(paths)?;
        let mut coord_files = coord_units;
        coord_files.push(capture_owned_entry(&priv_key)?);
        coord_files.push(capture_owned_entry(&pub_key)?);

        let now = now_iso_utc();
        let runtime = RustRuntimeInfo {
            mode: RUNTIME_MODE_RUST.to_string(),
            target: TARGET_LINUX_X64.to_string(),
            version: to_version.clone(),
        };
        let bootstrap = BootstrapReceipt {
            schema_version: 2,
            status: "active".to_string(),
            version: to_version.clone(),
            release_root: target_root_str.clone(),
            archive_sha256: archive_sha.clone(),
            manifest_sha256: manifest_sha.clone(),
            control_db_schema_version: schema_ver,
            runtime: runtime.clone(),
            created_at: now.clone(),
        };
        write_atomic_json(&paths.bootstrap_path(), &bootstrap, 0o600)?;

        let installation = InstallationReceipt {
            schema_version: 2,
            product: "xpanel".to_string(),
            status: "active".to_string(),
            official_reference: None,
            last_lifecycle_reference: None,
            created_at: now.clone(),
            source: SourceMetadata {
                root: paths.opt_root.to_string_lossy().to_string(),
                version: to_version.clone(),
                archive_sha256: archive_sha.clone(),
                manifest_sha256: manifest_sha.clone(),
                control_db_schema_version: schema_ver,
            },
            runtime: runtime.clone(),
            writer_protocol: "lifecycle-admission-v1".to_string(),
            units: units::MANAGED_UNIT_NAMES
                .iter()
                .map(|u| (*u).to_string())
                .collect(),
            files: owned_files,
        };
        write_atomic_json(&paths.installation_path(), &installation, 0o600)?;

        let coordinator = CoordinatorReceipt {
            schema_version: 2,
            product: "xpanel".to_string(),
            unit: "xpanel-lifecycle.service".to_string(),
            created_at: now.clone(),
            runtime,
            helper: CoordinatorHelperInfo {
                version: to_version.clone(),
                release_root: target_root_str.clone(),
                archive_path: archive_path_str,
                archive_sha256: archive_sha.clone(),
                manifest_sha256: manifest_sha.clone(),
            },
            files: coord_files,
        };
        write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600)?;

        let retired_head = LifecycleHead {
            schema_version: 2,
            issuer_id,
            sequence: next_seq,
            phase: "retired".to_string(),
            operation_id: op_id.clone(),
            reference: None,
            kind: kind.to_string(),
            request_fingerprint: req_fp,
            updated_at: now.clone(),
        };
        write_lifecycle_head(paths, &retired_head)?;

        start_participants(paths, &target_root, true)?;
        journal.phase = "published".to_string();
        journal.updated_at = now_iso_utc();
        write_atomic_json(&journal_path, journal, 0o600)?;

        Ok(LifecycleOutcome::ok(
            "LIFECYCLE_NATIVE_COMMITTED",
            "committed",
            serde_json::json!({
                "operationId": op_id,
                "previousVersion": previous_version,
                "currentVersion": to_version,
                "backupPath": backup_path.to_string_lossy(),
                "backupSha256": backup_sha,
                "schemaVersion": schema_ver,
                "runtimeMode": RUNTIME_MODE_RUST,
                "stateLayout": layout.as_ref().map(|m| serde_json::json!({
                    "backupPath": m.backup.to_string_lossy(),
                    "written": m.written.len(),
                    "retired": m.retired.len(),
                    "dropped": m.dropped,
                })),
            }),
        ))
    })();

    match result {
        Ok(outcome) => {
            clear_writer_barrier(paths)?;
            Ok(outcome)
        }
        Err(err) => {
            if let Some(mut journal) = pending {
                journal.error = Some(err.reason());
                // The way back saves it too; this keeps the reason when that is cut or fails.
                let _ = write_atomic_json(&journal_path, &journal, 0o600);
                restore_previous(paths, &journal_path, &mut journal).map_err(|restore| {
                    LifecycleError::attention(
                        "UPGRADE_RECOVERY_REQUIRED",
                        format!("{err}; restoring previous release failed: {restore}"),
                    )
                })?;
            }
            clear_writer_barrier(paths)?;
            Err(err)
        }
    }
}

/// Refuses a rollback while a record holds a value the older release does not take: one such record
/// would stop its lists of every account. `known` is the list packed in that release.
fn refuse_newer_values(
    paths: &LifecyclePaths,
    target_release: &str,
    known: Option<&str>,
) -> Result<()> {
    const SHOWN: usize = 20;
    let mut found = xpanel_state::state_keys::values_refused_by(&paths.state_dir, known)?;
    if found.is_empty() {
        return Ok(());
    }
    let more = found.len().saturating_sub(SHOWN);
    found.truncate(SHOWN);
    if more > 0 {
        found.push(format!("+{more}"));
    }
    Err(LifecycleError::prerequisite(
        "ROLLBACK_VALUES_REFUSED",
        format!(
            "release {target_release} does not take these saved values, and its lists would stop at \
             them for every account; in the panel, delete each such domain or address or give it \
             another name, rename each such database, make each such database user again under \
             another name, delete each such alert channel, and set default_charset where it is empty; then plan again: {}",
            found.join("; ")
        ),
    ))
}

pub fn rollback(
    paths: &LifecyclePaths,
    target_release: &str,
    apply: bool,
) -> Result<LifecycleOutcome> {
    if !is_valid_semver(target_release) {
        return Err(LifecycleError::usage(
            "INVALID_RELEASE",
            "rollback-release requires a valid semver target",
        ));
    }
    let target_root = paths.releases_dir().join(target_release);
    if !target_root.is_dir() {
        return Err(LifecycleError::prerequisite(
            "ROLLBACK_RELEASE_NOT_FOUND",
            format!("release {} does not exist", target_root.display()),
        ));
    }
    let head = settled_head(paths)?;
    let (previous_version, previous_target) = running_release(paths)?;
    let manifest = installed_release(paths, target_release)?;
    db_quick_check(&paths.control_db)?;
    check_schema(
        manifest.control_db_schema_version,
        database_schema(&paths.control_db)?,
    )?;
    check_binaries(&target_root, true)?;
    refuse_running_jobs(paths)?;
    let known = fs::read_to_string(target_root.join(xpanel_state::state_keys::RELEASE_FILE)).ok();
    refuse_newer_values(paths, target_release, known.as_deref())?;
    let dropped =
        xpanel_state::state_keys::settings_unknown_to(&paths.state_dir, known.as_deref())?;
    if !apply {
        return Ok(LifecycleOutcome::ok(
            "ROLLBACK_PLANNED",
            "planned",
            serde_json::json!({
                "currentVersion": previous_version,
                "targetVersion": target_release,
                "targetRoot": target_root.to_string_lossy(),
                "runtimeMode": RUNTIME_MODE_RUST,
                "settingsDropped": dropped,
            }),
        ));
    }

    let current_target = target_root.to_string_lossy().to_string();
    let digest = sha256_bytes(target_release.as_bytes());
    let mut outcome = switch_release(
        paths,
        ReleaseSwitch {
            kind: "rollback",
            operation_id: Uuid::new_v4().to_string(),
            head,
            previous_version,
            previous_target,
            to_version: target_release.to_string(),
            target_root,
            archive_sha: digest.clone(),
            manifest_sha: digest,
            archive_path: String::new(),
        },
    )?;
    outcome.code = "ROLLBACK_COMMITTED".to_string();
    if let Some(details) = outcome.details.as_object_mut() {
        details.insert("currentTarget".to_owned(), current_target.into());
        details.insert("settingsDropped".to_owned(), serde_json::json!(dropped));
    }
    Ok(outcome)
}

/// The head is written once the release is whole, and only the start of its services follows. A
/// change that was cut there is ended by that start; false when it is not such a one, or when the
/// services do not run.
fn finish_start(
    paths: &LifecyclePaths,
    journal_path: &Path,
    journal: &mut TransitionJournal,
) -> Result<bool> {
    let root = PathBuf::from(&journal.target_root);
    let whole = fs::read_link(paths.current_link()).is_ok_and(|now| now == root)
        && read_lifecycle_head(paths)?
            .is_some_and(|h| h.phase == "retired" && h.operation_id == journal.operation_id);
    if !whole || start_participants(paths, &root, true).is_err() {
        return Ok(false);
    }
    journal.phase = "published".to_string();
    journal.error = None;
    journal.updated_at = now_iso_utc();
    write_atomic_json(journal_path, journal, 0o600)?;
    Ok(true)
}

pub fn recover(paths: &LifecyclePaths, apply: bool) -> Result<LifecycleOutcome> {
    let _lock = if apply {
        Some(acquire_exclusive_writer_lock(&paths.writer_lock_path())?)
    } else {
        None
    };
    let barrier_present = paths.barrier_path().try_exists()?;
    let mut pending_journals = Vec::new();
    if paths.transitions_dir().try_exists()? {
        for entry in fs::read_dir(paths.transitions_dir())? {
            let path = entry?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let journal: TransitionJournal = read_receipt(&path)?;
            if journal.phase != "published" {
                pending_journals.push((path, journal));
            }
        }
    }

    if !apply {
        return Ok(LifecycleOutcome::ok(
            "RECOVER_PLANNED",
            "planned",
            serde_json::json!({
                "barrierPresent": barrier_present,
                "pendingTransitions": pending_journals.len(),
                "runtimeMode": RUNTIME_MODE_RUST,
            }),
        ));
    }

    let mut recovered_ids = Vec::new();
    if pending_journals.len() > 1 {
        return Err(LifecycleError::attention(
            "LIFECYCLE_RECOVERY_INVALID",
            "more than one unfinished change of the release",
        ));
    }
    for (path, mut journal) in pending_journals {
        let barrier: LifecycleBarrier = read_receipt(&paths.barrier_path())?;
        if journal.operation_id != barrier.operation_id
            || !matches!(barrier.kind.as_str(), "upgrade" | "rollback")
            || journal.schema_version != 2
            || path
                != paths
                    .transitions_dir()
                    .join(format!("{}.json", journal.operation_id))
        {
            return Err(LifecycleError::attention(
                "LIFECYCLE_RECOVERY_INVALID",
                "the unfinished change of the release does not match the active writer barrier",
            ));
        }
        if !finish_start(paths, &path, &mut journal)? {
            journal
                .error
                .get_or_insert_with(|| msgid("interrupted by restart").to_owned());
            restore_previous(paths, &path, &mut journal)?;
        }
        recovered_ids.push(journal.operation_id);
    }

    clear_writer_barrier(paths)?;
    if let Some(mut head) = read_lifecycle_head(paths)?
        && !matches!(head.phase.as_str(), "idle" | "retired")
    {
        head.phase = "retired".to_string();
        head.updated_at = now_iso_utc();
        write_lifecycle_head(paths, &head)?;
    }

    Ok(LifecycleOutcome::ok(
        "RECOVER_COMMITTED",
        "committed",
        serde_json::json!({
            "clearedBarrier": barrier_present,
            "recoveredOperations": recovered_ids,
            "runtimeMode": RUNTIME_MODE_RUST,
        }),
    ))
}

pub fn uninstall(paths: &LifecyclePaths, apply: bool) -> Result<LifecycleOutcome> {
    let mut removal = vec![
        paths.nginx_conf_dir.join("xpanel-management.conf"),
        paths
            .nginx_conf_dir
            .join("xpanel-management-challenge.conf"),
        paths.nginx_mgmt_dir.join("ingress-secret.conf"),
        paths.nginx_mgmt_dir.join("tls-policy.conf"),
    ];
    for name in CLI_LINKS {
        removal.push(paths.usr_local_bin.join(name));
        removal.push(paths.bin_dir().join(name));
    }
    for unit in units::MANAGED_UNIT_NAMES {
        removal.push(paths.systemd_dir.join(unit));
    }
    for coord in ["xpanel-lifecycle.service", "xpanel-lifecycle.socket"] {
        removal.push(paths.systemd_dir.join(coord));
    }
    let retain = vec![
        paths.opt_root.to_string_lossy().to_string(),
        paths.etc_dir.to_string_lossy().to_string(),
        "/var/lib/xpanel".to_string(),
        paths.lifecycle_root.to_string_lossy().to_string(),
        "/home".to_string(),
        "/var/mail".to_string(),
        "/var/vmail".to_string(),
    ];

    if !apply {
        return Ok(LifecycleOutcome::ok(
            "UNINSTALL_PLANNED",
            "planned",
            serde_json::json!({
                "preservedData": true,
                "stopUnits": units::MANAGED_UNIT_NAMES,
                "removal": removal.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
                "retain": retain,
            }),
        ));
    }

    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    for unit in [
        "xpanel-api.service",
        "xpanel-agent.service",
        "xpanel-management-tls.timer",
        "xpanel-management-tls.service",
        "xpanel-recover.service",
        "xpanel-lifecycle.socket",
        "xpanel-lifecycle.service",
    ] {
        let _ = run_systemctl(paths, &["stop", unit]);
        let _ = run_systemctl(paths, &["disable", unit]);
    }
    let mut removed = Vec::new();
    for p in &removal {
        if fs::symlink_metadata(p).is_ok() && fs::remove_file(p).is_ok() {
            removed.push(p.to_string_lossy().to_string());
        }
    }
    let _ = run_systemctl(paths, &["daemon-reload"]);
    Ok(LifecycleOutcome::ok(
        "UNINSTALL_COMMITTED",
        "committed",
        serde_json::json!({
            "preservedData": true,
            "removed": removed,
            "retain": retain,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_state::lifecycle_admission::LifecycleAdmissionController;

    fn temp_paths() -> (crate::test_dir::TestDir, LifecyclePaths) {
        let root = crate::test_dir::TestDir::new("xpanel-tr");
        let paths = LifecyclePaths {
            opt_root: root.join("opt/xpanel"),
            lifecycle_root: root.join("var/lib/xpanel-lifecycle"),
            control_db: root.join("var/lib/xpanel/control.db"),
            state_dir: root.join("var/lib/xpanel/state"),
            runtime_dir: root.join("run/xpanel"),
            lifecycle_runtime_dir: root.join("run/xpanel-lifecycle"),
            etc_dir: root.join("etc/xpanel"),
            systemd_dir: root.join("etc/systemd/system"),
            nginx_conf_dir: root.join("etc/nginx/conf.d"),
            nginx_mgmt_dir: root.join("etc/nginx/xpanel-management"),
            sieve_exec_dir: root.join("usr/local/sbin/xpanel-sieve-execute"),
            host_task_bin: root.join("usr/local/sbin/xpanel-host-task"),
            usr_local_bin: root.join("usr/local/bin"),
            os_release_path: root.join("etc/os-release"),
            execute_host_commands: false,
        };
        (root, paths)
    }

    #[test]
    fn a_running_job_holds_back_a_change_of_the_release() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(paths.control_db.parent().unwrap()).unwrap();
        let conn = Connection::open(&paths.control_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE jobs (kind, summary, status, created_at, updated_at);
             INSERT INTO jobs VALUES ('restore.home', 'Restore the home of alice', 'running', 1,
                                      strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));",
        )
        .unwrap();
        let refused = refuse_running_jobs(&paths).unwrap_err().to_string();
        assert!(refused.contains("Restore the home of alice"), "{refused}");
        conn.execute("UPDATE jobs SET status = 'failed'", [])
            .unwrap();
        refuse_running_jobs(&paths).unwrap();
    }

    #[test]
    fn a_rollback_waits_for_values_the_older_release_does_not_take() {
        let (_root, paths) = temp_paths();
        let dir = paths
            .state_dir
            .join("accounts/alice/databases/mariadb/users");
        fs::create_dir_all(&dir).unwrap();
        for n in 10..31 {
            let name = format!("my-shop{n}");
            let record = serde_json::json!({ "name": name }).to_string();
            fs::write(dir.join(format!("{name}.json")), record).unwrap();
        }
        let refused = refuse_newer_values(&paths, "0.1.9", None).unwrap_err();
        assert_eq!(refused.code(), "ROLLBACK_VALUES_REFUSED");
        let text = refused.to_string();
        assert!(text.contains("release 0.1.9 does not take"), "{text}");
        let one = "accounts/alice/databases/mariadb/users/my-shop1";
        assert_eq!(text.matches("name \"my-shop").count(), 20, "{text}");
        assert!(text.contains(one) && text.ends_with("; +1"), "{text}");
        let known = Some(xpanel_state::state_keys::STATE_KEYS);
        refuse_newer_values(&paths, "0.1.9", known).unwrap();
    }

    /// The API and the agent refuse a lock of any other mode, so one made under a strict umask kept
    /// a fresh install closed for good.
    #[test]
    fn the_writer_lock_is_readable_whatever_mode_it_was_made_with() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(&paths.lifecycle_root).unwrap();
        let lock = paths.writer_lock_path();
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        drop(acquire_exclusive_writer_lock(&lock).unwrap());
        assert_eq!(fs::metadata(&lock).unwrap().mode() & 0o7777, 0o644);
    }

    #[test]
    fn a_change_of_the_release_waits_for_the_change_the_server_applies() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(&paths.lifecycle_root).unwrap();
        let lock = paths.writer_lock_path();
        let applying = Flock::lock(
            open_writer_lock(&lock).unwrap(),
            FlockArg::LockSharedNonblock,
        )
        .unwrap();
        let busy = writer_lock_within(&lock, Duration::ZERO).unwrap_err();
        assert_eq!(busy.code(), "LIFECYCLE_WRITER_LOCK_BUSY");
        let waiting = thread::spawn(move || writer_lock_within(&lock, Duration::from_secs(10)));
        drop(applying);
        waiting.join().unwrap().unwrap();
    }

    #[test]
    fn a_release_brings_its_own_units_after_the_update_to_it() {
        let (_root, paths) = temp_paths();
        let release = paths.releases_dir().join("1.0.0");
        for dir in [&release, &paths.lifecycle_root, &paths.systemd_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        replace_symlink_atomic(&paths.current_link(), &release).unwrap();
        let (panel, coord) = write_managed_units(&paths, &release.to_string_lossy()).unwrap();
        let agent = paths.systemd_dir.join("xpanel-agent.service");
        let now = fs::read(&agent).unwrap();
        fs::write(&agent, "[Service]\nExecStart=/opt/xpanel/current/before\n").unwrap();

        let runtime = RustRuntimeInfo {
            mode: RUNTIME_MODE_RUST.to_owned(),
            target: TARGET_LINUX_X64.to_owned(),
            version: "1.0.0".to_owned(),
        };
        let text = String::new;
        let installation = InstallationReceipt {
            schema_version: 2,
            product: "xpanel".to_owned(),
            status: "active".to_owned(),
            official_reference: None,
            last_lifecycle_reference: None,
            created_at: text(),
            source: SourceMetadata {
                root: text(),
                version: "1.0.0".to_owned(),
                archive_sha256: text(),
                manifest_sha256: text(),
                control_db_schema_version: 1,
            },
            runtime: runtime.clone(),
            writer_protocol: text(),
            units: Vec::new(),
            files: panel
                .iter()
                .cloned()
                .map(|file| OwnedFileEntry { size: 0, ..file })
                .collect(),
        };
        write_atomic_json(&paths.installation_path(), &installation, 0o600).unwrap();
        let coordinator = CoordinatorReceipt {
            schema_version: 2,
            product: "xpanel".to_owned(),
            unit: text(),
            created_at: text(),
            runtime,
            helper: CoordinatorHelperInfo {
                version: text(),
                release_root: text(),
                archive_path: text(),
                archive_sha256: text(),
                manifest_sha256: text(),
            },
            files: coord,
        };
        write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600).unwrap();

        assert!(settle_host_files(&paths).unwrap());
        assert_eq!(fs::read(&agent).unwrap(), now);
        let saved: InstallationReceipt = read_receipt(&paths.installation_path()).unwrap();
        assert_eq!(saved.files.len(), panel.len());
        let entry = saved.files.iter().find(|f| Path::new(&f.path) == agent);
        assert_eq!(entry.unwrap().size, now.len() as u64);
        assert!(!settle_host_files(&paths).unwrap());
    }

    #[test]
    fn tools_are_preflighted_before_install_and_checked_against_their_source() {
        let (_root, paths) = temp_paths();
        let release = paths.releases_dir().join("1.0.0");
        let bin = release.join("rust/bin");
        fs::create_dir_all(&bin).unwrap();
        for name in release::REQUIRED_RUST_BINARIES {
            if name.ends_with(MCP) {
                continue;
            }
            let file = release.join(name);
            fs::write(&file, name.as_bytes()).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        check_binaries(&release, false).unwrap();
        assert!(install_release_binaries(&paths, &release).is_err());
        assert!(!paths.bin_dir().exists());
        write_release_binaries(&paths, &release, false).unwrap();
        assert!(installed_binaries_ok(&paths, &release, false));
        check_new_tool(&paths, None).unwrap();
        fs::write(bin.join(MCP), b"new tool").unwrap();
        fs::set_permissions(bin.join(MCP), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(
            bin.join("xpanel-host-task"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        fs::write(bin.join("xpanel-ctl"), b"new controller").unwrap();
        assert!(install_release_binaries(&paths, &release).is_err());
        assert_eq!(
            fs::read(paths.bin_dir().join("xpanel-ctl")).unwrap(),
            b"rust/bin/xpanel-ctl"
        );
        fs::set_permissions(
            bin.join("xpanel-host-task"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        install_release_binaries(&paths, &release).unwrap();
        assert!(installed_binaries_ok(&paths, &release, true));
        let digest = sha256_bytes(b"new tool");
        check_new_tool(&paths, Some(&digest)).unwrap();
        assert!(check_new_tool(&paths, None).is_err());
        let plan = uninstall(&paths, false).unwrap();
        let removal = plan.details["removal"].as_array().unwrap();
        for path in [paths.bin_dir().join(MCP), paths.usr_local_bin.join(MCP)] {
            assert!(removal.contains(&serde_json::json!(path)));
        }
        fs::write(paths.bin_dir().join(MCP), b"local modification").unwrap();
        assert!(!installed_binaries_ok(&paths, &release, true));
        assert!(check_new_tool(&paths, Some(&digest)).is_err());
        replace_symlink_atomic(&paths.usr_local_bin.join(MCP), &bin.join(MCP)).unwrap();
        assert!(check_new_tool(&paths, Some(&digest)).is_err());
    }

    #[test]
    fn a_change_that_only_lacked_its_start_is_ended_and_not_taken_back() {
        let (_root, paths) = temp_paths();
        let release = paths.releases_dir().join("1.0.0");
        fs::create_dir_all(release.join("rust/bin")).unwrap();
        for name in release::REQUIRED_RUST_BINARIES {
            let file = release.join(name);
            fs::write(&file, name.as_bytes()).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        install_release_binaries(&paths, &release).unwrap();
        replace_symlink_atomic(&paths.current_link(), &release).unwrap();
        fs::create_dir_all(paths.control_db.parent().unwrap()).unwrap();
        Db::open_pre_migration(&paths.control_db)
            .unwrap()
            .migrate()
            .unwrap();
        fs::create_dir_all(paths.transitions_dir()).unwrap();
        let (id, print) = (Uuid::new_v4().to_string(), "a".repeat(64));
        write_writer_barrier(&paths, &id, None, "upgrade", &print, 1).unwrap();
        let at = paths.transitions_dir().join(format!("{id}.json"));
        let mut journal = TransitionJournal {
            schema_version: 2,
            kind: "xpanel-installation-transition".to_owned(),
            operation_id: id.clone(),
            phase: "publishing".to_owned(),
            selected: Some("target".to_owned()),
            previous_version: "0.9.0".to_owned(),
            previous_target: String::new(),
            target_version: "1.0.0".to_owned(),
            target_root: release.to_string_lossy().into_owned(),
            target_archive_sha256: print.clone(),
            target_manifest_sha256: print.clone(),
            db_backup_path: String::new(),
            db_backup_sha256: String::new(),
            recovery: None,
            // A way back that was cut too left its reason; the change is ended all the same.
            error: Some("the panel did not start".to_owned()),
            created_at: now_iso_utc(),
            updated_at: now_iso_utc(),
        };
        write_atomic_json(&at, &journal, 0o600).unwrap();
        let mut head = LifecycleHead {
            schema_version: 2,
            issuer_id: Uuid::new_v4().to_string(),
            sequence: 1,
            phase: "retired".to_owned(),
            operation_id: Uuid::new_v4().to_string(),
            reference: None,
            kind: "upgrade".to_owned(),
            request_fingerprint: print,
            updated_at: now_iso_utc(),
        };
        // The head of the change before: this one was cut earlier, and goes back.
        write_lifecycle_head(&paths, &head).unwrap();
        assert!(!finish_start(&paths, &at, &mut journal).unwrap());
        head.operation_id = id.clone();
        write_lifecycle_head(&paths, &head).unwrap();
        let ended = recover(&paths, true).unwrap();
        assert_eq!(
            ended.details["recoveredOperations"],
            serde_json::json!([id])
        );
        assert!(!paths.barrier_path().exists());
        let saved: TransitionJournal = read_receipt(&at).unwrap();
        assert_eq!(
            (saved.phase.as_str(), saved.selected.as_deref()),
            ("published", Some("target"))
        );
        assert_eq!(saved.error, None);
    }

    #[test]
    fn recovery_preserves_the_barrier_on_an_unreadable_journal() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(paths.transitions_dir()).unwrap();
        let id = Uuid::new_v4().to_string();
        write_writer_barrier(&paths, &id, None, "upgrade", &"a".repeat(64), 1).unwrap();
        fs::write(paths.transitions_dir().join(format!("{id}.json")), b"{").unwrap();
        assert!(recover(&paths, true).is_err());
        assert!(paths.barrier_path().exists());
    }

    #[test]
    fn a_started_service_must_answer() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let ask = move || TcpStream::connect(address).is_ok_and(|s| answers(s, "/api/health"));
        // One that ends before it replies, as a crashing program does, then one that serves.
        let server = thread::spawn(move || {
            for reply in ["", "junk junk junk", "HTTP/1.1 403 Forbidden\r\n\r\n"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 512];
                let n = stream.read(&mut request).unwrap();
                assert!(request[..n].starts_with(b"GET /api/health HTTP/1.1\r\n"));
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        await_answer("xpanel-api.service", Duration::from_secs(20), ask).unwrap();
        server.join().unwrap();
        // Nothing listens any more.
        let error = await_answer("xpanel-api.service", Duration::ZERO, ask).unwrap_err();
        assert_eq!(error.code(), "LIFECYCLE_START_UNANSWERED");
        assert!(
            error
                .to_string()
                .contains("xpanel-api.service did not answer within 0 seconds")
        );
    }

    #[test]
    fn db_vacuum_into_and_quick_check_work() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(paths.control_db.parent().unwrap()).unwrap();
        let db = Db::open_pre_migration(&paths.control_db).unwrap();
        db.migrate().unwrap();
        let backup = paths.backups_dir().join("test-backup.db");
        let sha = db_vacuum_into(&paths.control_db, &backup).unwrap();
        assert!(is_lower_hex_64(&sha));
        assert_eq!(db_quick_check(&backup).unwrap(), "ok");
        let bytes = verified_backup(&backup, &sha).unwrap();
        assert!(verified_backup(&backup, &"0".repeat(64)).is_err());
        drop(db);
        restore_control_db_bytes(&paths.control_db, &bytes).unwrap();
        assert_eq!(db_quick_check(&paths.control_db).unwrap(), "ok");
        let version = Db::open_pre_migration(&paths.control_db)
            .unwrap()
            .current_schema_version()
            .unwrap();
        assert!(check_schema((version - 1) as u32, version).is_err());
    }

    #[test]
    fn writer_barrier_and_participant_fencing_work() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(&paths.lifecycle_root).unwrap();
        fs::create_dir_all(paths.runtime_dir.join("lifecycle-api")).unwrap();
        fs::set_permissions(
            paths.runtime_dir.join("lifecycle-api"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        File::create(paths.writer_lock_path()).unwrap();
        fs::set_permissions(paths.writer_lock_path(), fs::Permissions::from_mode(0o644)).unwrap();

        let ctrl = LifecycleAdmissionController::new_for_participant_test(
            &paths.lifecycle_root,
            paths.barrier_path(),
            paths.writer_lock_path(),
            &paths.runtime_dir,
        );
        let participant = ctrl.start_participant("api", None).unwrap();

        let op_id = Uuid::new_v4().to_string();
        let fp = "a".repeat(64);
        write_writer_barrier(&paths, &op_id, None, "upgrade", &fp, 1).unwrap();
        let fenced = fence_participant_sockets(&paths, &op_id).unwrap();
        assert_eq!(fenced.len(), 1);
        assert_eq!(fenced[0]["fenced"], serde_json::json!(true));
        assert_eq!(fenced[0]["activeWriters"], serde_json::json!(0));

        clear_writer_barrier(&paths).unwrap();
        assert!(!paths.barrier_path().exists());
        participant.close().unwrap();
    }

    #[test]
    fn os_configuration_bundle_renders_ubuntu_steps() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(paths.os_release_path.parent().unwrap()).unwrap();
        fs::write(
            &paths.os_release_path,
            "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
        )
        .unwrap();
        let out_dir = paths.opt_root.join("os-cfg");
        let opts = InstallCommandOptions::default();
        let steps = write_os_configuration_bundle(&out_dir, &paths.os_release_path, &opts).unwrap();
        assert!(steps.contains("file\t"));
        assert!(steps.contains("systemd\t"));
    }

    #[test]
    fn install_and_status_lifecycle_roundtrip() {
        let (_root, paths) = temp_paths();
        fs::create_dir_all(paths.os_release_path.parent().unwrap()).unwrap();
        fs::write(
            &paths.os_release_path,
            "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
        )
        .unwrap();
        let plan = install(&paths, &InstallCommandOptions::default()).unwrap();
        assert_eq!(plan.exit_code, 0);
        assert_eq!(plan.outcome, "planned");

        let st = status(&paths).unwrap();
        assert_eq!(st.details["phase"], serde_json::json!("not-installed"));
    }

    #[test]
    fn restore_control_db_bytes_allows_2770_parent_and_rejects_unsafe_parents() {
        let (_root, paths) = temp_paths();
        let root = paths
            .opt_root
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let db_dir = paths.control_db.parent().unwrap();
        fs::create_dir_all(db_dir).unwrap();
        fs::set_permissions(db_dir, fs::Permissions::from_mode(0o2770)).unwrap();

        let db = Db::open_pre_migration(&paths.control_db).unwrap();
        db.migrate().unwrap();
        let backup = paths.backups_dir().join("restore-test.db");
        db_vacuum_into(&paths.control_db, &backup).unwrap();
        let backup_bytes = fs::read(&backup).unwrap();

        // Seed stale WAL sidecar and overwrite DB with invalid content before restoring.
        let wal_path = PathBuf::from(format!("{}-wal", paths.control_db.display()));
        fs::write(&wal_path, b"stale-wal").unwrap();
        fs::write(&paths.control_db, b"corrupted").unwrap();
        fs::set_permissions(&paths.control_db, fs::Permissions::from_mode(0o660)).unwrap();

        restore_control_db_bytes(&paths.control_db, &backup_bytes).unwrap();
        assert!(!wal_path.exists());
        assert_eq!(
            fs::symlink_metadata(&paths.control_db).unwrap().mode() & 0o777,
            0o660
        );
        assert_eq!(db_quick_check(&paths.control_db).unwrap(), "ok");

        // World-writable parent directory (0777) must be rejected.
        let bad_dir = root.join("world-writable");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let err = restore_control_db_bytes(&bad_dir.join("control.db"), &backup_bytes).unwrap_err();
        assert_eq!(err.code(), "UNTRUSTED_DIRECTORY");

        // Symlinked parent directory must be rejected.
        let link_dir = root.join("symlink-parent");
        std::os::unix::fs::symlink(db_dir, &link_dir).unwrap();
        let err =
            restore_control_db_bytes(&link_dir.join("control.db"), &backup_bytes).unwrap_err();
        assert_eq!(err.code(), "UNTRUSTED_DIRECTORY");
    }
}
