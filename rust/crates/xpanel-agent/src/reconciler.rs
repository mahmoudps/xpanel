//! Host reconciler (`POST /reconcile`, `POST /state/apply`), drift detection (`GET /host/drift`),
//! durable generation journal, staging verification, automatic rollback, and generation restore.

use crate::Reconciler;
use crate::account_pools::Pool;
use crate::account_units::{
    AccountUnitFailures, HomeFailures, PHP_POOL, UnitFailure, account_unit,
};
use crate::crypto_util::{base64url_encode, sha256_hex};
use crate::db_adapter::run_blocking;
use crate::disk_limits::DiskLimitGap;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{ConfigTestSpec, HostAction, LinuxHostExecutor};
use crate::ports::{
    AgentDbPort, ConfigGenerationRecord, LiveEvent, LiveEventScope, StateSnapshot, now_iso_utc,
};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use crate::unit_states::{UnitStates, enabled_units};
use crate::waiting::{apply_databases, is_database_step};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Instant;
use tokio::sync::{Mutex, broadcast};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, OsFamily, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_lifecycle::safe_path::in_account_folder;
use xpanel_os::SupportedOs;
use xpanel_os::account_config::{self, Part};
use xpanel_state::lifecycle_hooks::HOOKS_DIRECTORY;
use xpanel_state::{DesiredStateStore, GenerationStatus};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedConfigFile {
    pub path: String,
    pub content: String,
    pub mode: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedFileEntry {
    pub path: String,
    pub sha256: String,
    pub mode: u32,
    pub owner: String,
    pub group: String,
    pub size_bytes: usize,
    pub logical_owner: String,
    pub service: String,
    pub dependent_units: Vec<String>,
}

fn rename_owner_in(manifest: &mut GenerationManifest, from: &str, to: &str) {
    for file in &mut manifest.files {
        for name in [&mut file.owner, &mut file.group] {
            if name == from {
                *name = to.to_owned();
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedConfigTestResult {
    pub name: String,
    pub argv: Vec<String>,
    pub ok: bool,
    pub code: i32,
    pub tested_config_checksum: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationManifest {
    pub schema_version: u32,
    pub generation_id: u64,
    pub state_checksum: String,
    pub files_checksum: String,
    pub created_at: String,
    pub actor: String,
    pub files: Vec<OwnedFileEntry>,
    pub managed_units: Vec<String>,
    pub test_results: Vec<RecordedConfigTestResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_action_hashes: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousFileBackup {
    pub path: String,
    pub existed: bool,
    pub content: Option<String>,
    pub sha256: Option<String>,
    pub mode: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestDiff {
    pub added: Vec<OwnedFileEntry>,
    pub updated: Vec<OwnedFileEntry>,
    pub unchanged: Vec<OwnedFileEntry>,
    pub removed: Vec<OwnedFileEntry>,
    pub removed_units: Vec<String>,
    pub affected_services: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftMeta {
    pub mode: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftItem {
    pub path: String,
    pub reason: String,
    pub expected_sha256: String,
    pub observed_sha256: Option<String>,
    pub expected_meta: DriftMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_meta: Option<DriftMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftReport {
    pub has_drift: bool,
    pub manifest_missing: bool,
    pub generation_id: Option<u64>,
    /// The files the active generation manages.
    #[serde(default)]
    pub managed_files: usize,
    pub items: Vec<DriftItem>,
    /// Why the last saved change is not on the server, when it was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_applied: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MissingConfig {
    pub generation: u64,
    pub revision: u64,
}

impl MissingConfig {
    fn matches(
        self,
        drift: &DriftReport,
        revision: u64,
        file: &RenderedConfigFile,
        checksum: &str,
    ) -> bool {
        self.revision == revision
            && drift.generation_id == Some(self.generation)
            && !drift.manifest_missing
            && matches!(drift.items.as_slice(), [item]
                if item.reason == "missing" && item.path == file.path
                && item.expected_sha256 == checksum
                && item.expected_meta.mode == file.mode && item.expected_meta.owner == file.owner
                && item.expected_meta.group == file.group)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileJournalRecord {
    pub schema_version: u32,
    pub journal_id: String,
    pub generation_id: u64,
    pub previous_active_generation_id: Option<u64>,
    pub actor: String,
    pub state_checksum: String,
    pub files_checksum: String,
    pub phase: String,
    pub started_at: String,
    pub updated_at: String,
    pub candidate_manifest: GenerationManifest,
    pub diff: ManifestDiff,
    pub previous_files_backup: Vec<PreviousFileBackup>,
    pub completed_pre_actions: usize,
    pub switched_file_paths: Vec<String>,
    pub removed_file_paths: Vec<String>,
    pub completed_post_actions: usize,
    pub reloaded_units: Vec<String>,
    pub verified_units: Vec<String>,
    pub error: Option<String>,
    /// Set while host prerequisites the previous generation never ran are running: restoring
    /// files cannot prove what an interrupted one left, so an operator verifies the host.
    #[serde(default)]
    pub pre_actions_need_verification: bool,
    /// The steps that bring back the units the activation ends, as they were before it.
    #[serde(default)]
    pub units_back: Vec<HostAction>,
    /// The activation's systemd post-actions and the web backends running before them, so an
    /// interrupted activation rolls back the units the way a failed one does.
    #[serde(default)]
    pub post_systemd_actions: Vec<HostAction>,
    #[serde(default)]
    pub engines_running: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileOutcome {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<ConfigGenerationRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_files_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired_drift_count: Option<usize>,
    /// Units of single accounts that did not start; the change was applied without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_unit_failures: Vec<UnitFailure>,
    /// How many PHP pools of accounts restart with the applied configuration only after the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pools_waiting: Option<usize>,
    /// Disk limits of plans that are not in force.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disk_limit_gaps: Vec<DiskLimitGap>,
    /// Why MariaDB did not take the saved databases; they are sent again once it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub databases_waiting: Option<String>,
}

/// The answer to a change the host refused: why, and whether the configuration that ran before
/// it is back.
fn refused_change(why: &str, restored: bool) -> XpanelError {
    let mut err = xpanel_err_detail(
        ErrorCode::ConfigTestFailed,
        why,
        &[("rolledBack", serde_json::json!(restored))],
    );
    if !restored {
        err.detail
            .insert("verificationRequired".to_owned(), serde_json::json!(true));
    }
    err
}

pub struct ReconcilerJournal {
    pub base_dir: PathBuf,
}

impl ReconcilerJournal {
    pub fn new(state_root: &Path) -> Self {
        Self {
            base_dir: state_root.join("generations"),
        }
    }

    fn active_journal_path(&self) -> PathBuf {
        self.base_dir.join("journal").join("active-journal.json")
    }

    fn history_journal_path(&self, gen_id: u64) -> PathBuf {
        self.base_dir
            .join("journal")
            .join(format!("gen-{gen_id}.json"))
    }

    fn manifest_path(&self, gen_id: u64) -> PathBuf {
        self.base_dir
            .join("manifests")
            .join(format!("gen-{gen_id}.json"))
    }

    pub fn staging_dir_for(&self, gen_id: u64) -> PathBuf {
        self.base_dir.join("staging").join(format!("gen-{gen_id}"))
    }

    pub fn staged_file_path(&self, gen_id: u64, host_path: &str) -> PathBuf {
        self.staging_dir_for(gen_id)
            .join(base64url_encode(host_path.as_bytes()))
    }

    pub fn read_manifest(&self, gen_id: u64) -> Result<Option<GenerationManifest>> {
        read_json_if_exists(&self.manifest_path(gen_id))
    }

    pub fn write_manifest(&self, manifest: &GenerationManifest) -> Result<()> {
        atomic_write_json(&self.manifest_path(manifest.generation_id), manifest, 0o600)
    }

    pub fn read_active_journal(&self) -> Result<Option<ReconcileJournalRecord>> {
        read_json_if_exists(&self.active_journal_path())
    }

    pub fn save_journal(&self, record: &mut ReconcileJournalRecord) -> Result<()> {
        record.updated_at = now_iso_utc();
        let ended = matches!(
            record.phase.as_str(),
            "committed" | "rolled_back" | "failed"
        );
        if ended {
            // What undoes a generation is of no use after its end, and it is the previous
            // generation's: the files of an account this one removed would stay in it.
            record.diff = ManifestDiff::default();
            record.previous_files_backup.clear();
            record.removed_file_paths.clear();
            record.units_back.clear();
        }
        atomic_write_json(
            &self.history_journal_path(record.generation_id),
            record,
            0o600,
        )?;
        if ended {
            let _ = fs::remove_file(self.active_journal_path());
        } else {
            atomic_write_json(&self.active_journal_path(), record, 0o600)?;
        }
        Ok(())
    }

    pub fn stage_candidate_files(
        &self,
        gen_id: u64,
        files: &[RenderedConfigFile],
        manifest: &GenerationManifest,
    ) -> Result<()> {
        let dir = self.staging_dir_for(gen_id);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed creating staging dir {}: {e}", dir.display()),
            )
        })?;
        for f in files {
            let staged = self.staged_file_path(gen_id, &f.path);
            // Nothing reads the folder after a crash, so its files need no sync to the disk.
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staged)
                .and_then(|mut file| file.write_all(f.content.as_bytes()))
                .map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed writing staged file: {e}"),
                    )
                })?;
        }
        self.verify_staged_integrity(gen_id, manifest)?;
        Ok(())
    }

    pub fn verify_staged_integrity(
        &self,
        gen_id: u64,
        manifest: &GenerationManifest,
    ) -> Result<Vec<RenderedConfigFile>> {
        let mut verified = Vec::with_capacity(manifest.files.len());
        for entry in &manifest.files {
            let staged = self.staged_file_path(gen_id, &entry.path);
            let content = fs::read_to_string(&staged).map_err(|_| {
                xpanel_err(
                    ErrorCode::ConfigTestFailed,
                    format!("staged candidate file missing for {}", entry.path),
                )
            })?;
            let actual = sha256_hex(content.as_bytes());
            if actual != entry.sha256 {
                return Err(xpanel_err_detail(
                    ErrorCode::ConfigTestFailed,
                    format!("staged candidate integrity mismatch for {}", entry.path),
                    &[
                        ("path", serde_json::json!(entry.path)),
                        ("expectedSha256", serde_json::json!(entry.sha256)),
                        ("actualSha256", serde_json::json!(actual)),
                    ],
                ));
            }
            verified.push(RenderedConfigFile {
                path: entry.path.clone(),
                content,
                mode: entry.mode,
                owner: entry.owner.clone(),
                group: entry.group.clone(),
            });
        }
        let checksum = compute_files_checksum(&verified);
        if checksum != manifest.files_checksum {
            return Err(xpanel_err_detail(
                ErrorCode::ConfigTestFailed,
                "staged candidate filesChecksum mismatch before activation",
                &[
                    ("expected", serde_json::json!(manifest.files_checksum)),
                    ("actual", serde_json::json!(checksum)),
                ],
            ));
        }
        Ok(verified)
    }

    pub fn cleanup_staging_dir(&self, gen_id: u64) {
        let _ = fs::remove_dir_all(self.staging_dir_for(gen_id));
    }
}

pub fn compute_files_checksum(files: &[RenderedConfigFile]) -> String {
    let mut sorted = files.to_vec();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut hasher = crate::crypto_util::Sha256::new();
    for f in &sorted {
        hasher.update(f.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(f.mode.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(f.owner.as_bytes());
        hasher.update(b"\0");
        hasher.update(f.group.as_bytes());
        hasher.update(b"\0");
        hasher.update(f.content.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize_hex()
}

fn infer_file_service_and_owner(path: &str, os: &SupportedOs) -> (String, String, Vec<String>) {
    let apache_unit = if os.family == OsFamily::Debian {
        "apache2.service"
    } else {
        "httpd.service"
    };
    if let Some((_, part)) = account_config::owner_of(path) {
        let (service, owner, units) = match part {
            Part::Nginx => ("nginx", "server".to_string(), vec!["nginx.service"]),
            Part::Apache => ("apache", format!("vhost:{path}"), vec![apache_unit]),
            Part::PhpFpm => ("php-fpm", format!("fpm:{path}"), Vec::new()),
            Part::Runtime | Part::Cron => ("system", "server".to_string(), Vec::new()),
        };
        return (
            service.to_string(),
            owner,
            units.into_iter().map(str::to_string).collect(),
        );
    }
    if path.starts_with("/usr/local/lsws/") {
        return (
            "openlitespeed".to_string(),
            if path.ends_with("/httpd_config.conf") {
                "server".to_string()
            } else {
                format!("ols:{path}")
            },
            vec!["lshttpd.service".to_string()],
        );
    }
    if path.contains("/nginx/") {
        return (
            "nginx".to_string(),
            "server".to_string(),
            vec!["nginx.service".to_string()],
        );
    }
    if path.contains("/apache2/") || path.contains("/httpd/") {
        return (
            "apache".to_string(),
            format!("vhost:{path}"),
            vec![apache_unit.to_string()],
        );
    }
    if path.contains("/php/") || path.contains("php-fpm") {
        let unit = path
            .rsplit('/')
            .next()
            .filter(|name| name.starts_with("xpanel-php-fpm-") && is_unit_file(path))
            .map(str::to_string);
        return (
            "php-fpm".to_string(),
            format!("fpm:{path}"),
            unit.into_iter().collect(),
        );
    }
    if path.ends_with("nftables.conf") {
        return (
            "nftables".to_string(),
            "server:firewall".to_string(),
            vec!["nftables.service".to_string()],
        );
    }
    if path.contains("/ssh/") {
        return (
            "sshd".to_string(),
            "server:sshd".to_string(),
            vec![if os.family == OsFamily::Debian {
                "ssh.service".to_string()
            } else {
                "sshd.service".to_string()
            }],
        );
    }
    if path.contains("/pure-ftpd/") {
        return (
            "pure-ftpd".to_string(),
            "server:ftp".to_string(),
            vec!["pure-ftpd.service".to_string()],
        );
    }
    if path.contains("/dovecot/") {
        return (
            "dovecot".to_string(),
            format!("mail:{path}"),
            vec!["dovecot.service".to_string()],
        );
    }
    if path.contains("/postfix/") {
        return (
            "postfix".to_string(),
            "server:postfix".to_string(),
            vec!["postfix.service".to_string()],
        );
    }
    if path.ends_with(".zone")
        || path == "/etc/powerdns/named.conf.xpanel-zones"
        || path.ends_with(crate::dns_transfer::DROP_IN)
    {
        return (
            "powerdns".to_string(),
            format!("dns:{path}"),
            vec!["pdns.service".to_string()],
        );
    }
    if path.contains("/systemd/") {
        let unit_name = path.rsplit('/').next().unwrap_or(path);
        let deps = if unit_name.starts_with("xpanel-")
            && (unit_name.ends_with(".service")
                || unit_name.ends_with(".socket")
                || unit_name.ends_with(".slice")
                || unit_name.ends_with(".timer"))
        {
            vec![unit_name.to_string()]
        } else {
            Vec::new()
        };
        return ("systemd".to_string(), format!("systemd:{unit_name}"), deps);
    }
    ("system".to_string(), "server".to_string(), Vec::new())
}

#[allow(clippy::too_many_arguments)]
pub fn build_generation_manifest(
    gen_id: u64,
    state_checksum: &str,
    files_checksum: &str,
    effects_checksum: &str,
    actor: &str,
    files: &[RenderedConfigFile],
    pre_actions: &[HostAction],
    post_actions: &[HostAction],
    os: &SupportedOs,
) -> GenerationManifest {
    let mut sorted = files.to_vec();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut entries = Vec::with_capacity(sorted.len());
    let mut managed_units = BTreeSet::new();
    for f in &sorted {
        let (service, logical_owner, dependent_units) = infer_file_service_and_owner(&f.path, os);
        for u in &dependent_units {
            if u.starts_with("xpanel-") {
                managed_units.insert(u.clone());
            }
        }
        entries.push(OwnedFileEntry {
            path: f.path.clone(),
            sha256: sha256_hex(f.content.as_bytes()),
            mode: f.mode,
            owner: f.owner.clone(),
            group: f.group.clone(),
            size_bytes: f.content.len(),
            logical_owner,
            service,
            dependent_units,
        });
    }
    for action in post_actions {
        if let HostAction::Systemd { verb, unit } = action
            && (verb == "enable" || verb == "start")
        {
            managed_units.insert(unit.clone());
        }
    }
    let pre_hashes: BTreeSet<String> = pre_actions.iter().map(action_hash).collect();
    GenerationManifest {
        schema_version: 1,
        generation_id: gen_id,
        state_checksum: state_checksum.to_string(),
        files_checksum: files_checksum.to_string(),
        created_at: now_iso_utc(),
        actor: actor.to_string(),
        files: entries,
        managed_units: managed_units.into_iter().collect(),
        test_results: Vec::new(),
        effects_checksum: Some(effects_checksum.to_string()),
        pre_action_hashes: Some(pre_hashes.into_iter().collect()),
    }
}

/// Whether systemd takes the file in only when it reloads: a unit file or a drop-in, and the SSH
/// settings, from which a generator of Ubuntu 24.04 makes the ports of `ssh.socket`.
fn needs_manager_reload(path: &str) -> bool {
    is_unit_file(path) || path.starts_with("/etc/ssh/")
}

/// A systemd unit file or a drop-in of one.
fn is_unit_file(path: &str) -> bool {
    (path.starts_with("/etc/systemd/") || path.starts_with("/run/systemd/"))
        && [
            ".service", ".socket", ".timer", ".slice", ".mount", ".path", ".target", ".conf",
        ]
        .iter()
        .any(|ext| path.ends_with(ext))
}

const UNIT_SUFFIXES: [&str; 7] = [
    ".service", ".socket", ".timer", ".slice", ".mount", ".path", ".target",
];

/// The units a generation renders a file or a drop-in for, or acts on, by their manager names.
/// A template is left out: the manager loads it through its instances, which the actions name.
fn generation_units<'a>(paths: impl Iterator<Item = &'a str>, post: &[HostAction]) -> Vec<String> {
    let mut units = BTreeSet::new();
    for path in paths.filter(|p| is_unit_file(p)).map(Path::new) {
        let drop_in = path
            .parent()
            .and_then(|dir| dir.file_name())
            .and_then(|dir| dir.to_str())
            .and_then(|dir| dir.strip_suffix(".d"));
        let Some(name) = drop_in.or_else(|| path.file_name().and_then(|n| n.to_str())) else {
            continue;
        };
        if UNIT_SUFFIXES.iter().any(|s| name.ends_with(s)) && !name.contains("@.") {
            units.insert(name.to_owned());
        }
    }
    for action in post {
        if let HostAction::Systemd { unit, .. } | HostAction::RestartOnChange { unit, .. } = action
        {
            units.insert(unit.clone());
        }
    }
    units.into_iter().collect()
}

fn action_hash(action: &HostAction) -> String {
    sha256_hex(serde_json::to_string(action).unwrap_or_default().as_bytes())
}

/// The files whose live content is not the candidate's: what the generation changes, and what
/// was edited or removed on the host since the last one.
fn changed_files<'a>(diff: &'a ManifestDiff, backups: &[PreviousFileBackup]) -> BTreeSet<&'a str> {
    let live: BTreeMap<_, _> = backups
        .iter()
        .map(|file| (file.path.as_str(), file.sha256.as_deref()))
        .collect();
    diff.added
        .iter()
        .chain(&diff.updated)
        .chain(&diff.removed)
        .chain(diff.unchanged.iter().filter(|file| {
            live.get(file.path.as_str()).copied().flatten() != Some(file.sha256.as_str())
        }))
        .map(|file| file.path.as_str())
        .collect()
}

/// Folders of the account configuration tree the candidate leaves without a file or a folder
/// it ensures: a removed account's whole folder, or one service's folder it no longer uses.
fn emptied_account_dirs(
    removed: &[OwnedFileEntry],
    kept: &[OwnedFileEntry],
    pre_actions: &[HostAction],
) -> Vec<String> {
    let kept: Vec<&str> = kept
        .iter()
        .map(|f| f.path.as_str())
        .chain(pre_actions.iter().filter_map(|a| match a {
            HostAction::EnsureDir { path, .. } => Some(path.as_str()),
            _ => None,
        }))
        .collect();
    let holds = |dir: &str| {
        kept.iter()
            .any(|p| *p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
    };
    let mut out = BTreeSet::new();
    for f in removed {
        let Some((user, part)) = account_config::owner_of(&f.path) else {
            continue;
        };
        let account = account_config::account_dir(user);
        let part = account_config::part_dir(user, part);
        if !holds(&account) {
            out.insert(account);
        } else if !holds(&part) {
            out.insert(part);
        }
    }
    out.into_iter().collect()
}

/// A unit the previous generation started and this one no longer has is stopped and disabled
/// only when xPanel owns its name: its own services and the FTP bind views.
/// A stop that fails (a unit already gone) never fails the generation.
fn stops_when_obsolete(unit: &str) -> bool {
    unit.starts_with("xpanel-") || (unit.starts_with("run-xpanelftp-") && unit.ends_with(".mount"))
}

/// The unit of a PHP pool of one account, or its socket.
fn is_php_pool(unit: &str) -> bool {
    account_unit(unit).is_some_and(|u| u.family == PHP_POOL)
}

fn is_php_pool_file(path: &str) -> bool {
    path.strip_prefix("/etc/systemd/system/")
        .is_some_and(is_php_pool)
        || account_config::owner_of(path).is_some_and(|(_, part)| part == Part::PhpFpm)
}

/// The pools a change adds for accounts that had one before: their sites leave a pool that runs.
fn replacing_pools<'a>(
    previous: Option<&GenerationManifest>,
    diff: &'a ManifestDiff,
) -> BTreeSet<&'a str> {
    let had: BTreeSet<&str> = previous
        .iter()
        .flat_map(|m| &m.managed_units)
        .filter_map(|unit| account_unit(unit).filter(|u| u.family == PHP_POOL))
        .map(|u| u.username)
        .collect();
    diff.added
        .iter()
        .filter_map(|f| f.path.strip_prefix("/etc/systemd/system/"))
        .filter(|unit| {
            account_unit(unit).is_some_and(|u| u.family == PHP_POOL && had.contains(u.username))
        })
        .collect()
}

/// Files that also hold lines of the distribution or the administrator: a generation that leaves
/// one out does not delete it. Postfix's two are left out only while Postfix is not installed, and
/// keep the panel's block: a Postfix that comes back without it would take mail by the
/// distribution's rules alone, without the holds and the recipients of this server.
fn holds_lines_of_others(path: &str) -> bool {
    [
        "/etc/postfix/main.cf",
        "/etc/postfix/master.cf",
        "/etc/hosts",
        xpanel_os::mail::SYSTEM_ALIASES_PATH,
    ]
    .contains(&path)
        || path.starts_with(crate::compiler::CLOUD_INIT_TEMPLATES)
}

pub fn diff_manifests(
    previous: Option<&GenerationManifest>,
    candidate: &GenerationManifest,
) -> ManifestDiff {
    let prev_map: BTreeMap<&str, &OwnedFileEntry> = previous
        .map(|m| m.files.iter().map(|f| (f.path.as_str(), f)).collect())
        .unwrap_or_default();
    let cand_set: BTreeSet<&str> = candidate.files.iter().map(|f| f.path.as_str()).collect();
    let mut diff = ManifestDiff::default();
    let mut services = BTreeSet::new();

    for entry in &candidate.files {
        match prev_map.get(entry.path.as_str()) {
            None => {
                services.insert(entry.service.clone());
                diff.added.push(entry.clone());
            }
            Some(prev) => {
                if prev.sha256 != entry.sha256
                    || prev.mode != entry.mode
                    || prev.owner != entry.owner
                    || prev.group != entry.group
                {
                    services.insert(entry.service.clone());
                    diff.updated.push(entry.clone());
                } else {
                    diff.unchanged.push(entry.clone());
                }
            }
        }
    }
    if let Some(prev) = previous {
        for prev_entry in &prev.files {
            let path = prev_entry.path.as_str();
            if !cand_set.contains(path) && !holds_lines_of_others(path) {
                services.insert(prev_entry.service.clone());
                diff.removed.push(prev_entry.clone());
            }
        }
    }
    let cand_units: BTreeSet<&str> = candidate.managed_units.iter().map(String::as_str).collect();
    if let Some(prev) = previous {
        for u in &prev.managed_units {
            if !cand_units.contains(u.as_str()) {
                diff.removed_units.push(u.clone());
            }
        }
    }
    // Sockets first: a visitor would start the service of an open one again.
    diff.removed_units.sort_by_key(|u| !u.ends_with(".socket"));
    diff.affected_services = services.into_iter().collect();
    diff
}

/// The files in the accounts' tree that a web server reads though neither generation has them, such
/// as those that came with the `/etc/xpanel` of a lost server. One that names a certificate that is
/// gone stops every site.
fn strays(
    mut found: Vec<String>,
    previous: Option<&GenerationManifest>,
    files: &[RenderedConfigFile],
) -> Vec<String> {
    let known: BTreeSet<&str> = previous
        .iter()
        .flat_map(|m| m.files.iter().map(|f| f.path.as_str()))
        .chain(files.iter().map(|f| f.path.as_str()))
        .collect();
    found.retain(|path| !known.contains(path.as_str()));
    found
}

/// The generation removes `strays` as it removes files of its own, so a refused one puts them back.
fn remove_strays(diff: &mut ManifestDiff, strays: Vec<String>, os: &SupportedOs) {
    for path in strays {
        let (service, logical_owner, dependent_units) = infer_file_service_and_owner(&path, os);
        if !diff.affected_services.contains(&service) {
            diff.affected_services.push(service.clone());
        }
        diff.removed.push(OwnedFileEntry {
            path,
            sha256: String::new(),
            mode: 0o600,
            owner: "root".to_string(),
            group: "root".to_string(),
            size_bytes: 0,
            logical_owner,
            service,
            dependent_units,
        });
    }
}

/// A `php` that someone put in the place of the panel's is not xPanel's to read or remove.
fn leave_own_php(removed: &mut Vec<OwnedFileEntry>, at: &Path) {
    if crate::compiler::php_command_taken(at) {
        removed.retain(|f| Path::new(&f.path) != at);
    }
}

/// Resolve reloads after computing the desired effects checksum, before the journal records
/// the actions it may have to undo. A forced apply also repairs missing or edited live files
/// whose desired contents have not changed since the previous generation.
fn select_service_reloads(
    actions: &mut Vec<HostAction>,
    diff: &ManifestDiff,
    backups: &[PreviousFileBackup],
    os: &xpanel_os::types::XpanelOsProfile,
) {
    use xpanel_os::types::ServiceRole;

    let live: BTreeMap<_, _> = backups
        .iter()
        .map(|file| (file.path.as_str(), file.sha256.as_deref()))
        .collect();
    let changed = |service: &str| {
        diff.affected_services.iter().any(|name| name == service)
            || diff.unchanged.iter().any(|file| {
                file.service == service
                    && live.get(file.path.as_str()).copied().flatten() != Some(file.sha256.as_str())
            })
    };
    let apache_changed = changed("apache");
    let dovecot_changed = changed("dovecot");
    let filter_files: Vec<&str> = changed_files(diff, backups)
        .into_iter()
        .filter(|path| path.starts_with("/etc/rspamd/"))
        .collect();
    actions.retain_mut(|action| {
        let HostAction::Systemd { unit, verb } = action else {
            return true;
        };
        // Apache already has a separate start action. Dovecot still needs to start if stopped.
        if unit == os.service_unit(ServiceRole::Apache) && verb == "reload" {
            return apache_changed;
        }
        // The spam filter reads its rules again for seconds, so only for new ones, and only its
        // startup settings end it.
        if unit == "rspamd.service" && verb.starts_with("try-") {
            if !filter_files.contains(&xpanel_os::mail_policy::RSPAMD_WORKER) {
                *verb = "try-reload-or-restart".to_owned();
            }
            return !filter_files.is_empty();
        }
        if unit == os.service_unit(ServiceRole::Dovecot)
            && verb == "reload-or-restart"
            && !dovecot_changed
        {
            *verb = "start".to_owned();
        }
        true
    });
}

pub async fn detect_host_drift(
    executor: &LinuxHostExecutor,
    manifest: Option<&GenerationManifest>,
) -> Result<DriftReport> {
    let Some(manifest) = manifest else {
        return Ok(DriftReport {
            has_drift: true,
            manifest_missing: true,
            generation_id: None,
            managed_files: 0,
            items: Vec::new(),
            not_applied: None,
        });
    };
    let mut items = Vec::new();
    for entry in &manifest.files {
        let expected_meta = DriftMeta {
            mode: entry.mode,
            owner: entry.owner.clone(),
            group: entry.group.clone(),
        };
        let content = executor.read_managed(&entry.path).await?;
        let Some(text) = content else {
            items.push(DriftItem {
                path: entry.path.clone(),
                reason: "missing".to_string(),
                expected_sha256: entry.sha256.clone(),
                observed_sha256: None,
                expected_meta,
                observed_meta: None,
            });
            continue;
        };
        let observed_sha = sha256_hex(text.as_bytes());
        if observed_sha != entry.sha256 {
            items.push(DriftItem {
                path: entry.path.clone(),
                reason: "content_mismatch".to_string(),
                expected_sha256: entry.sha256.clone(),
                observed_sha256: Some(observed_sha),
                expected_meta,
                observed_meta: None,
            });
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&entry.path) {
            let obs_mode = meta.mode() & 0o7777;
            if obs_mode != entry.mode {
                items.push(DriftItem {
                    path: entry.path.clone(),
                    reason: "metadata_mismatch".to_string(),
                    expected_sha256: entry.sha256.clone(),
                    observed_sha256: Some(observed_sha),
                    expected_meta,
                    observed_meta: Some(DriftMeta {
                        mode: obs_mode,
                        owner: meta.uid().to_string(),
                        group: meta.gid().to_string(),
                    }),
                });
            }
        }
    }
    Ok(DriftReport {
        has_drift: !items.is_empty(),
        manifest_missing: false,
        generation_id: Some(manifest.generation_id),
        managed_files: manifest.files.len(),
        items,
        not_applied: None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledGeneration {
    pub files: Vec<RenderedConfigFile>,
    pub tests: Vec<ConfigTestSpec>,
    pub pre_actions: Vec<HostAction>,
    pub post_actions: Vec<HostAction>,
    /// Parts of single accounts left as they are on the host.
    pub part_failures: crate::account_parts::PartFailures,
}

pub fn compile_desired_generation_for_root(
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    state_root: Option<&Path>,
    bin_dir: Option<&Path>,
) -> Result<CompiledGeneration> {
    crate::compiler::compile_full_generation(snapshot, os, state_root, bin_dir)
}

/// Returns whether a BoxTrapper script runs an external program during delivery; list gates
/// are rendered with the mail stack (`compile_mail_stack`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_extended_host_generation(
    root: &Path,
    bin_dir: Option<&Path>,
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
    needs_daemon_reload: &mut bool,
) -> Result<bool> {
    if let Some(src_bin_dir) = bin_dir {
        append_host_binary_install_actions(src_bin_dir, pre_actions);
    }
    // Each level by name: a folder made on the way would take the service's umask, which the
    // review of a hook program refuses.
    let network = crate::ctr_policy::render_network_conf(os).is_some();
    let storage = crate::ctr_policy::render_storage_conf(os, None).is_some();
    let container_settings = [
        (network || storage).then_some("/etc/containers"),
        network.then_some(crate::ctr_policy::CONTAINERS_CONF_DIR),
    ];
    for path in [
        "/usr/local/libexec",
        "/usr/local/libexec/xpanel",
        HOOKS_DIRECTORY,
    ]
    .into_iter()
    .chain(container_settings.into_iter().flatten())
    {
        pre_actions.push(HostAction::EnsureDir {
            path: path.to_owned(),
            mode: 0o755,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        });
    }
    let boxtrapper = append_boxtrapper_generation(root, snapshot, files, pre_actions, post_actions);
    if append_host_tasks_generation(root, snapshot, os, files, pre_actions, post_actions)? {
        *needs_daemon_reload = true;
    }
    if crate::host_daemons::append_generation(root, snapshot, files, post_actions)? {
        *needs_daemon_reload = true;
    }
    let os_prof = xpanel_os::profile_for_supported_os(os)?;
    if crate::frp::append_generation(root, &os_prof, files, pre_actions, post_actions)? {
        *needs_daemon_reload = true;
    }
    Ok(boxtrapper)
}

/// Every host command already ends within its own timeout; this bounds the whole activation, so
/// a step that never returns rolls the generation back instead of holding the journal open.
pub const ACTIVATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);
/// How long one change waits for MariaDB, whose databases every generation holds.
const DATABASES_TIME: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a reading of the host waits for an apply to end.
const DRIFT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub const HOST_TASK_DIR: &str = "/etc/xpanel/tasks";
pub const HOST_TASK_PROGRAM: &str = "/usr/local/sbin/xpanel-host-task";

pub fn resolve_host_bin_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("XPANEL_HOST_BIN_DIR") {
        let p = PathBuf::from(raw.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && (dir.join("xpanel-boxtrapper").is_file()
            || dir.join("xpanel-list-gate").is_file()
            || dir.join("xpanel-host-task").is_file())
    {
        return Some(dir.to_path_buf());
    }
    for candidate in ["/opt/xpanel/current/rust/bin", "/opt/xpanel/bin"] {
        let p = PathBuf::from(candidate);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn append_host_binary_install_actions(src_bin_dir: &Path, pre_actions: &mut Vec<HostAction>) {
    let binaries = [
        (
            "xpanel-boxtrapper",
            "/usr/local/sbin/xpanel-sieve-execute",
            crate::mail_ops::BOXTRAPPER_PROGRAM,
        ),
        (
            "xpanel-list-gate",
            "/usr/local/sbin/xpanel-sieve-execute",
            crate::mail_ops::LIST_GATE_PROGRAM,
        ),
        ("xpanel-host-task", "/usr/local/sbin", HOST_TASK_PROGRAM),
    ];
    let mut ensured_dirs = BTreeSet::new();
    for (name, dst_dir, dst_path) in binaries {
        let src_path = src_bin_dir.join(name);
        if !src_path.is_file() {
            continue;
        }
        if ensured_dirs.insert("/usr/local/sbin") {
            pre_actions.push(HostAction::EnsureDir {
                path: "/usr/local/sbin".to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        }
        if ensured_dirs.insert(dst_dir) {
            pre_actions.push(HostAction::EnsureDir {
                path: dst_dir.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        }
        pre_actions.push(HostAction::CopyFile {
            src: src_path.to_string_lossy().to_string(),
            path: dst_path.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }
}

fn append_boxtrapper_generation(
    state_root: &Path,
    snapshot: &StateSnapshot,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> bool {
    // Each mailbox's saved settings, in its account's folder; one mailbox once.
    let mut entries: BTreeMap<String, (PathBuf, &crate::ports::AccountRecord)> = BTreeMap::new();
    for su in snapshot.service_users.iter().filter(|u| u.services.email) {
        let mailbox = su.login.to_ascii_lowercase();
        let Some((_, domain)) = mailbox.split_once('@') else {
            continue;
        };
        let Some(acc) = snapshot.accounts.iter().find(|a| {
            a.account.id == su.account_id && a.account.status != AccountStatus::Terminating
        }) else {
            continue;
        };
        let path = state_root.join(xpanel_state::paths::account_mailbox_boxtrapper(
            &acc.account.username,
            domain,
            &mailbox,
        ));
        if path.is_file() {
            entries.entry(mailbox).or_insert((path, acc));
        }
    }
    if entries.is_empty() {
        return false;
    }

    let sievec_ready = crate::mail_ops::sieve_execute_host_ready();
    let mut domain_groups: BTreeMap<String, String> = BTreeMap::new();
    let mut added_any = false;

    for (login, (path, acc)) in entries {
        let Ok(Some(doc)) = read_json_if_exists::<serde_json::Value>(&path) else {
            continue;
        };
        if doc.get("enabled").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let Some(mailbox) = doc
            .get("mailbox")
            .and_then(|v| v.as_str())
            .filter(|m| m.eq_ignore_ascii_case(&login))
        else {
            continue;
        };
        let Some((local_part, domain)) = mailbox.split_once('@') else {
            continue;
        };
        if !added_any {
            pre_actions.push(HostAction::EnsureDir {
                path: crate::mail_ops::MAILX_SIEVE_DIR.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            added_any = true;
        }
        domain_groups
            .entry(domain.to_string())
            .or_insert_with(|| acc.account.username.clone());

        let rules_path = format!(
            "{}/{}/{}.boxtrapper.json",
            crate::mail_ops::MAILX_SIEVE_DIR,
            domain,
            local_part
        );
        let script_path = crate::mail_ops::boxtrapper_script_path(domain, local_part);
        let svbin_path = format!(
            "{}/{}/{}.boxtrapper.svbin",
            crate::mail_ops::MAILX_SIEVE_DIR,
            domain,
            local_part
        );
        let store_path =
            crate::mail_ops::boxtrapper_store_path(&acc.account.home, domain, local_part);
        let forward: Vec<String> = doc
            .get("forward")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        let rules_json = crate::mail_ops::boxtrapper_rules(mailbox, &store_path, &doc);
        let mut req_exts = vec![
            xpanel_os::mail_sieve::sieve_quote("vnd.dovecot.execute"),
            xpanel_os::mail_sieve::sieve_quote("variables"),
        ];
        if !forward.is_empty() {
            req_exts.push(xpanel_os::mail_sieve::sieve_quote("copy"));
        }
        let mut script_lines = vec![
            "# managed by xPanel: BoxTrapper, after the mailbox spam policy and before the mailbox's own filters".to_string(),
            format!("require [{}];", req_exts.join(", ")),
            format!(
                "if execute :pipe :output \"boxtrapper\" \"xpanel-boxtrapper\" [\"filter\", {}] {{",
                xpanel_os::mail_sieve::sieve_quote(&rules_path)
            ),
            "  if string :is \"${boxtrapper}\" \"hold\" {".to_string(),
            "    discard;".to_string(),
            "    stop;".to_string(),
            "  }".to_string(),
        ];
        if !forward.is_empty() {
            script_lines.push("  if string :is \"${boxtrapper}\" \"allow\" {".to_string());
            for addr in &forward {
                script_lines.push(format!(
                    "    redirect :copy {};",
                    xpanel_os::mail_sieve::sieve_quote(addr)
                ));
            }
            script_lines.push("  }".to_string());
        }
        script_lines.push("}".to_string());

        files.push(RenderedConfigFile {
            path: rules_path,
            content: rules_json.to_string(),
            mode: 0o640,
            owner: "root".to_string(),
            group: acc.account.username.clone(),
        });
        files.push(RenderedConfigFile {
            path: script_path.clone(),
            content: format!("{}\n", script_lines.join("\n")),
            mode: 0o640,
            owner: "root".to_string(),
            group: acc.account.username.clone(),
        });
        if sievec_ready {
            post_actions.push(HostAction::Exec {
                argv: vec![
                    "/usr/bin/sievec".to_string(),
                    "-P".to_string(),
                    "sieve_extprograms".to_string(),
                    "-x".to_string(),
                    "+vnd.dovecot.execute".to_string(),
                    script_path,
                ],
                run_as_user: None,
            });
            post_actions.push(HostAction::Exec {
                argv: vec![
                    "/usr/bin/chown".to_string(),
                    format!("root:{}", acc.account.username),
                    svbin_path.clone(),
                ],
                run_as_user: None,
            });
            post_actions.push(HostAction::Exec {
                argv: vec!["/usr/bin/chmod".to_string(), "0640".to_string(), svbin_path],
                run_as_user: None,
            });
        }
    }
    for (domain, group) in domain_groups {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{}/{}", crate::mail_ops::MAILX_SIEVE_DIR, domain),
            mode: 0o750,
            owner: "root".to_string(),
            group,
        });
    }
    added_any
}

/// The units of the scheduled tasks, library scripts and inbound webhooks. A file that cannot be
/// read stops the generation, so the running schedule stays as it is.
fn append_host_tasks_generation(
    state_root: &Path,
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> Result<bool> {
    use xpanel_os::systemd::{HostScheduler, HostTasksRenderInput, render_host_tasks};
    let path = state_root.join("server").join("host-scheduler.json");
    let Some(scheduler) = read_json_if_exists::<HostScheduler>(&path)? else {
        return Ok(false);
    };
    let bundle = render_host_tasks(
        &scheduler,
        &HostTasksRenderInput {
            family: os.family,
            domains: snapshot
                .domains
                .iter()
                .map(|d| (d.name.clone(), d.doc_root.clone()))
                .collect(),
        },
    )?;
    if bundle.files.is_empty() {
        return Ok(false);
    }
    pre_actions.push(HostAction::EnsureDir {
        path: HOST_TASK_DIR.to_string(),
        mode: 0o700,
        owner: "root".to_string(),
        group: "root".to_string(),
    });
    files.extend(bundle.files.into_iter().map(|file| RenderedConfigFile {
        path: file.path,
        content: file.content,
        mode: file.mode,
        owner: "root".to_string(),
        group: "root".to_string(),
    }));
    post_actions.extend(
        bundle
            .timers
            .into_iter()
            .flat_map(|(unit, enabled)| switch_unit(unit, enabled)),
    );
    Ok(true)
}

/// Starts and enables a unit, or stops and disables it.
pub(crate) fn switch_unit(unit: String, on: bool) -> [HostAction; 2] {
    let verbs = if on {
        ["enable", "start"]
    } else {
        ["stop", "disable"]
    };
    verbs.map(|verb| HostAction::Systemd {
        verb: verb.to_string(),
        unit: unit.clone(),
    })
}

/// Domains that send mail: every hosted domain and the domain of every mailbox.
pub(crate) fn mail_domains(snapshot: &StateSnapshot) -> Vec<String> {
    snapshot
        .domains
        .iter()
        .map(|d| d.name.to_ascii_lowercase())
        .chain(
            snapshot
                .service_users
                .iter()
                .filter(|u| u.services.email)
                .filter_map(|u| {
                    u.login
                        .rsplit_once('@')
                        .map(|(_, d)| d.to_ascii_lowercase())
                }),
        )
        .collect()
}

pub struct HostReconciler {
    pub store: Arc<FileDesiredStateStore>,
    pub db: Arc<dyn AgentDbPort>,
    pub executor: Arc<LinuxHostExecutor>,
    pub os: SupportedOs,
    pub journal: ReconcilerJournal,
    pub events_tx: broadcast::Sender<LiveEvent>,
    /// What `host_observer` samples; the API listens only while a browser is connected.
    pub host_changes: broadcast::Sender<LiveEvent>,
    /// What an applied change left for later.
    pub(crate) waiting: crate::waiting::WaitingRecord,
    lock: Mutex<()>,
}

impl HostReconciler {
    pub fn new(
        store: Arc<FileDesiredStateStore>,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
        os: SupportedOs,
    ) -> Self {
        let journal = ReconcilerJournal::new(store.root_dir());
        let (events_tx, _) = broadcast::channel(256);
        let waiting = crate::waiting::WaitingRecord::open(store.root_dir());
        Self {
            store,
            db,
            executor,
            os,
            journal,
            events_tx,
            host_changes: broadcast::channel(64).0,
            waiting,
            lock: Mutex::new(()),
        }
    }

    /// Holds back every generation while the caller changes what one may render or create.
    pub(crate) async fn hold_applies(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    /// [`Self::recover_interrupted`] for a caller that holds the applies.
    pub(crate) async fn recover_held(
        &self,
        _held: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<Option<ReconcileJournalRecord>> {
        self.recover_interrupted_locked().await
    }

    /// Records the files of the active generation under the new name of their owner, whose ids
    /// stay: an apply that is taken back writes them again by name.
    pub(crate) async fn rename_owner(
        &self,
        _held: &tokio::sync::MutexGuard<'_, ()>,
        from: &str,
        to: &str,
    ) -> Result<()> {
        let Some(active) = self.db.latest_active_generation().await? else {
            return Ok(());
        };
        let Some(mut manifest) = self.journal.read_manifest(active.id)? else {
            return Ok(());
        };
        rename_owner_in(&mut manifest, from, to);
        self.journal.write_manifest(&manifest)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.events_tx.subscribe()
    }

    pub fn emit_event(&self, event: LiveEvent) {
        let _ = self.events_tx.send(event);
    }

    fn emit_stage(
        &self,
        gen_id: u64,
        stage: &str,
        status: &str,
        scope: &LiveEventScope,
        message: Option<&str>,
    ) {
        self.emit_event(LiveEvent {
            id: uuid::Uuid::new_v4().to_string(),
            at: now_iso_utc(),
            kind: "reconcile.stage".to_string(),
            scope: scope.clone(),
            data: serde_json::json!({
                "generationId": gen_id,
                "stage": stage,
                "status": status,
                "message": message,
            }),
        });
    }

    /// Restores one drifted managed file to the active generation's content. The desired state
    /// must still render exactly that content (`expected_sha256`, from the generation manifest),
    /// so a pending change is never applied through this path. The previous file is put back
    /// when a configuration test fails afterwards.
    pub(crate) async fn restore_managed_file(
        &self,
        path: &str,
        expected_sha256: &str,
        missing: Option<MissingConfig>,
    ) -> Result<()> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.read_snapshot()?;
        let compiled = compile_desired_generation_for_root(
            &snapshot,
            &self.os,
            Some(self.store.root_dir()),
            resolve_host_bin_dir().as_deref(),
        )?;
        let file = compiled
            .files
            .iter()
            .find(|f| f.path == path && sha256_hex(f.content.as_bytes()) == expected_sha256)
            .ok_or_else(|| {
                xpanel_err_detail(
                    ErrorCode::PreconditionFailed,
                    "the saved settings no longer render the active generation's copy of this file; apply the pending changes instead",
                    &[("reason", serde_json::json!("pending_changes")), ("stateChanged", serde_json::json!(false))],
                )
            })?;
        let (created, previous) = if let Some(guard) = missing {
            // A reconcile could have finished while waiting for the lock. Never switch
            // to a replacement repair if that happened, even for the same path.
            if !guard.matches(
                &self.check_drift().await?,
                snapshot.revision,
                file,
                expected_sha256,
            ) {
                return Err(xpanel_err_detail(
                    ErrorCode::Conflict,
                    "the configuration changed since it was read; read it again",
                    &[("stateChanged", serde_json::json!(false))],
                ));
            }
            (Some(self.executor.create_missing_config(file).await?), None)
        } else {
            let previous = self.executor.read_managed(path).await?;
            self.executor
                .write_file(path, &file.content, file.mode, &file.owner, &file.group)
                .await?;
            (None, previous)
        };
        let repaired = BTreeSet::from([path]);
        for test in compiled.tests.iter().filter(|t| t.covers(&repaired)) {
            let res = self.executor.run_test(test).await;
            if res.as_ref().is_ok_and(|r| r.ok) {
                continue;
            }
            let restored = match (created, &previous) {
                (Some(guard), _) => guard.rollback().await,
                (None, Some(text)) => self
                    .executor
                    .write_file(path, text, file.mode, &file.owner, &file.group)
                    .await
                    .is_ok(),
                (None, None) => std::fs::remove_file(path).is_ok(),
            };
            return Err(xpanel_err_detail(
                ErrorCode::ConfigTestFailed,
                format!(
                    "the {} configuration test failed after the repair",
                    test.name
                ),
                &[
                    ("rolledBack", serde_json::json!(restored)),
                    ("stateChanged", serde_json::json!(!restored)),
                    ("verificationRequired", serde_json::json!(!restored)),
                ],
            ));
        }
        Ok(())
    }

    async fn check_drift(&self) -> Result<DriftReport> {
        let active = self.db.latest_active_generation().await?;
        let manifest = match active {
            Some(g) => self.journal.read_manifest(g.id)?,
            None => None,
        };
        let mut report = detect_host_drift(&self.executor, manifest.as_ref()).await?;
        report.not_applied = self.waiting.get().refused;
        Ok(report)
    }

    /// What differs on this host once no apply is running: the files an apply has switched differ
    /// from the generation before it until it ends.
    pub async fn settled_drift(&self) -> Result<DriftReport> {
        let report = self.check_drift().await?;
        if !report.has_drift {
            return Ok(report);
        }
        let Ok(_applies) = tokio::time::timeout(DRIFT_WAIT, self.lock.lock()).await else {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "another change is being applied; read the configuration again when it ends",
            ));
        };
        self.check_drift().await
    }

    pub async fn reconcile_async(
        &self,
        force: bool,
        actor: &str,
        scope: LiveEventScope,
    ) -> Result<ReconcileOutcome> {
        self.apply_with_restore(force, actor, scope, None, &[])
            .await
    }

    /// `group` holds the ids of accounts saved together, whose one apply this is: what the host
    /// does not take of any of them refuses it, as it refuses the change of the scope's account.
    pub(crate) async fn apply_with_restore(
        &self,
        force: bool,
        actor: &str,
        scope: LiveEventScope,
        restore: Option<&crate::ports::AccountRestore>,
        group: &[String],
    ) -> Result<ReconcileOutcome> {
        let held = self.hold_applies().await;
        let done = self
            .apply_held(&held, force, actor, scope, restore, group)
            .await;
        self.waiting
            .set_refused(done.as_ref().err().map(|e| e.message.clone()));
        done
    }

    /// Applies the state for a caller that saves a change, applies it and takes it back when the
    /// host refuses it. It holds the applies through all of that: another change would render
    /// what is still to be proven, and write the units that this one is then not judged by.
    pub(crate) async fn reconcile_held(
        &self,
        held: &tokio::sync::MutexGuard<'_, ()>,
        actor: &str,
        scope: LiveEventScope,
    ) -> Result<ReconcileOutcome> {
        let done = self
            .apply_held(held, false, actor, scope, None, &[])
            .await?;
        self.waiting.set_refused(None);
        Ok(done)
    }

    async fn apply_held(
        &self,
        _held: &tokio::sync::MutexGuard<'_, ()>,
        force: bool,
        actor: &str,
        scope: LiveEventScope,
        restore: Option<&crate::ports::AccountRestore>,
        group: &[String],
    ) -> Result<ReconcileOutcome> {
        let started = Instant::now();

        self.admit_reconcile().await?;

        let (mut snapshot, full) = self.store.snapshots_for_apply(restore)?;
        // nginx refuses the settings of every site when one names a file that is not there. A site
        // whose certificate is lost answers HTTPS with the server's own until it has a new one.
        snapshot.certificates.retain(|c| {
            let there = crate::autossl::pair_on_disk(&c.id);
            if !there {
                tracing::warn!(certificate = %c.id, "the files of a certificate are lost or damaged");
            }
            there
        });
        crate::autossl::ensure_default_certificate(&self.executor).await?;
        // The panel's site is another file that nginx reads with those of the sites.
        match tokio::task::spawn_blocking(xpanel_lifecycle::tls::mend_panel_certificate).await {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => {
                tracing::warn!("the files of the panel's certificate were lost or damaged");
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the files of the panel's certificate are not restored");
            }
            Err(e) => tracing::warn!(error = %e, "the panel's certificate was not checked"),
        }
        // signing keys exist before the compile publishes their DNS records
        crate::opendkim::ensure_signing(&self.executor, &mail_domains(&snapshot)).await?;
        // without the drop-in directory the generation leaves the transfer settings out, and the
        // DNS pages report them as not running
        if crate::dns_transfer::needed(self.store.root_dir())?
            && let Err(e) = crate::dns_transfer::ensure_include_dir(
                &self.executor,
                &xpanel_os::profile_for_supported_os(&self.os)?,
            )
            .await
        {
            tracing::warn!(error = %e.message, "PowerDNS transfer settings are not managed");
        }
        let current_gen = self.db.latest_active_generation().await?;
        let previous_manifest = match current_gen.as_ref() {
            Some(g) => self.journal.read_manifest(g.id)?,
            None => None,
        };

        let mut compiled = compile_desired_generation_for_root(
            &snapshot,
            &self.os,
            Some(self.store.root_dir()),
            resolve_host_bin_dir().as_deref(),
        )?;
        crate::compiler::skip_absent_ftp(
            &mut compiled.post_actions,
            &self.os,
            crate::mail_policy::service_installed,
        )?;
        crate::compiler::skip_absent_mail(&mut compiled, crate::mail_policy::service_installed);
        let changing: BTreeSet<&str> = (snapshot.accounts.iter())
            .map(|a| &a.account)
            .filter(|a| scope.account_id.as_ref() == Some(&a.id) || group.contains(&a.id))
            .map(|a| a.username.as_str())
            .collect();
        let recorded = crate::account_units::recorded(self.store.root_dir());
        let part_failures = std::mem::take(&mut compiled.part_failures);
        if let Some((username, why)) = part_failures.refusal(&changing, &recorded) {
            let why = crate::account_units::of_one(&changing, username, refused_change(why, true));
            return Err(why);
        }
        for entry in part_failures.kept(&compiled.files, previous_manifest.as_ref()) {
            if let Some(content) = self.executor.read_managed(&entry.path).await? {
                compiled.files.push(RenderedConfigFile {
                    path: entry.path.clone(),
                    content,
                    mode: entry.mode,
                    owner: entry.owner.clone(),
                    group: entry.group.clone(),
                });
            }
        }
        compiled.files.sort_by(|a, b| a.path.cmp(&b.path));
        let part_failures: Vec<UnitFailure> = part_failures.into_list().collect();
        let files_checksum = compute_files_checksum(&compiled.files);
        let all_actions: Vec<&HostAction> = compiled
            .pre_actions
            .iter()
            .chain(compiled.post_actions.iter())
            .collect();
        let effects_checksum = sha256_hex(
            serde_json::to_string(&all_actions)
                .unwrap_or_default()
                .as_bytes(),
        );

        let strays = strays(
            account_config::included_files(Path::new(account_config::ACCOUNTS_ROOT)),
            previous_manifest.as_ref(),
            &compiled.files,
        );
        let mut repaired_drift_count = 0usize;
        if !force
            && strays.is_empty()
            && let (Some(cur), Some(prev_m)) = (&current_gen, &previous_manifest)
            && cur.checksum == files_checksum
            && prev_m.effects_checksum.as_deref() == Some(effects_checksum.as_str())
        {
            let drift = detect_host_drift(&self.executor, Some(prev_m)).await?;
            let failed_before = recorded.iter().filter(|f| f.settings);
            // Another apply may have reached the host between the save of the group and this one:
            // what it went past is still to be answered for.
            let unanswered = (!group.is_empty())
                && (recorded.iter()).any(|f| changing.contains(f.username.as_str()));
            let retry = unanswered
                || !failed_before.eq(&part_failures)
                || crate::account_units::home_step_failed(self.store.root_dir())
                || self.waiting.get().databases.is_some();
            if !drift.has_drift && !drift.manifest_missing && !retry {
                // A socket file can be lost while its unit still listens, and a web folder made
                // again has no access list.
                for action in compiled.pre_actions.iter().chain(&compiled.post_actions) {
                    if matches!(
                        action,
                        HostAction::OpenSocket { .. } | HostAction::LetEngineRead { .. }
                    ) && let Err(e) = self.executor.run_action(action).await
                    {
                        tracing::warn!(error = %e.message, "a site was not opened again");
                    }
                }
                let disk_limit_gaps = self.settle(&snapshot).await;
                return Ok(ReconcileOutcome {
                    status: "noop".to_string(),
                    generation: Some(cur.clone()),
                    state_checksum: Some(snapshot.checksum),
                    files_count: None,
                    duration_ms: None,
                    removed_files_count: None,
                    repaired_drift_count: None,
                    account_unit_failures: Vec::new(),
                    pools_waiting: None,
                    disk_limit_gaps,
                    databases_waiting: None,
                });
            }
            repaired_drift_count = drift.items.len();
        }

        // A change that fails leaves its generation too, however often it is tried.
        self.apply_retention().await;
        let pending_gen = self.db.create_generation(&files_checksum, actor).await?;
        self.emit_stage(
            pending_gen.id,
            "render",
            "running",
            &scope,
            Some(&format!("Rendering {} files", compiled.files.len())),
        );
        if let Some(full) = &full {
            let root = self.store.root_dir();
            xpanel_state::save_generation_snapshot(root, pending_gen.id, full, None)?;
        }

        let mut candidate_manifest = build_generation_manifest(
            pending_gen.id,
            &snapshot.checksum,
            &files_checksum,
            &effects_checksum,
            actor,
            &compiled.files,
            &compiled.pre_actions,
            &compiled.post_actions,
            &self.os,
        );
        let mut diff = diff_manifests(previous_manifest.as_ref(), &candidate_manifest);
        remove_strays(&mut diff, strays, &self.os);
        // What the administrator put in the place of xPanel's file is not xPanel's to remove.
        if crate::ctr_policy::storage_conf_by_hand(
            crate::ctr_policy::live_storage_conf().as_deref(),
        ) {
            diff.removed
                .retain(|f| f.path != crate::ctr_policy::STORAGE_CONF);
        }
        leave_own_php(&mut diff.removed, Path::new(crate::compiler::PHP_COMMAND));

        let mut previous_files_backup = Vec::new();
        for f in &compiled.files {
            let prev = self.executor.read_managed(&f.path).await?;
            previous_files_backup.push(PreviousFileBackup {
                path: f.path.clone(),
                existed: prev.is_some(),
                sha256: prev.as_ref().map(|s| sha256_hex(s.as_bytes())),
                content: prev,
                mode: f.mode,
                owner: f.owner.clone(),
                group: f.group.clone(),
            });
        }
        for rem in &diff.removed {
            let prev = self.executor.read_managed(&rem.path).await?;
            previous_files_backup.push(PreviousFileBackup {
                path: rem.path.clone(),
                existed: prev.is_some(),
                sha256: prev.as_ref().map(|s| sha256_hex(s.as_bytes())),
                content: prev,
                mode: rem.mode,
                owner: rem.owner.clone(),
                group: rem.group.clone(),
            });
        }

        let os_prof = xpanel_os::profile_for_supported_os(&self.os)?;
        select_service_reloads(
            &mut compiled.post_actions,
            &diff,
            &previous_files_backup,
            &os_prof,
        );
        let changed = changed_files(&diff, &previous_files_backup);
        // The record is written several times: it holds the content only of the files it may have
        // to put back, and the unchanged ones by their checksum in the manifest.
        for backup in &mut previous_files_backup {
            if !changed.contains(backup.path.as_str()) {
                backup.content = None;
            }
        }
        let now = now_iso_utc();
        let mut journal_record = ReconcileJournalRecord {
            schema_version: 1,
            journal_id: uuid::Uuid::new_v4().to_string(),
            generation_id: pending_gen.id,
            previous_active_generation_id: current_gen.as_ref().map(|g| g.id),
            actor: actor.to_string(),
            state_checksum: snapshot.checksum.clone(),
            files_checksum: files_checksum.clone(),
            phase: "stage".to_string(),
            started_at: now.clone(),
            updated_at: now,
            candidate_manifest: candidate_manifest.clone(),
            diff: ManifestDiff {
                unchanged: Vec::new(),
                ..diff.clone()
            },
            previous_files_backup,
            completed_pre_actions: 0,
            switched_file_paths: Vec::new(),
            removed_file_paths: Vec::new(),
            completed_post_actions: 0,
            reloaded_units: Vec::new(),
            verified_units: Vec::new(),
            error: None,
            pre_actions_need_verification: false,
            units_back: Vec::new(),
            post_systemd_actions: compiled
                .post_actions
                .iter()
                .filter(|a| {
                    matches!(
                        a,
                        HostAction::Systemd { .. } | HostAction::RestartOnChange { .. }
                    )
                })
                .cloned()
                .collect(),
            engines_running: Vec::new(),
        };

        self.journal.save_journal(&mut journal_record)?;
        self.journal
            .stage_candidate_files(pending_gen.id, &compiled.files, &candidate_manifest)?;
        self.emit_stage(pending_gen.id, "render", "passed", &scope, None);

        // Stage 2: Verify staged file integrity before activation
        journal_record.phase = "test".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.emit_stage(
            pending_gen.id,
            "test",
            "running",
            &scope,
            Some(&format!("Verifying {} staged files", compiled.files.len())),
        );
        let staged_files = self
            .journal
            .verify_staged_integrity(pending_gen.id, &candidate_manifest)?;
        self.db.mark_tested(pending_gen.id).await?;
        self.emit_stage(pending_gen.id, "test", "passed", &scope, None);

        // Stage 3: Activate (pre-actions, switch files, stop obsolete units, validate configs, post-actions)
        let backends = [
            os_prof.service_unit(xpanel_os::types::ServiceRole::Apache),
            os_prof.service_unit(xpanel_os::types::ServiceRole::Openlitespeed),
        ];
        let engines_running = crate::web_engine::running_before(
            self.executor.as_ref(),
            &compiled.post_actions,
            &backends,
        )
        .await;
        let known_pre_actions = previous_manifest
            .as_ref()
            .and_then(|m| m.pre_action_hashes.as_ref());
        journal_record.pre_actions_need_verification = candidate_manifest
            .pre_action_hashes
            .iter()
            .flatten()
            .any(|h| !known_pre_actions.is_some_and(|known| known.contains(h)));
        journal_record.engines_running = engines_running.clone();
        journal_record.units_back = self
            .way_back(&diff.removed_units, &compiled.post_actions, &backends)
            .await;
        journal_record.phase = "activate".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.emit_stage(pending_gen.id, "switch", "running", &scope, None);

        let usernames = snapshot
            .accounts
            .iter()
            .map(|a| a.account.username.as_str());
        let mut unit_failures =
            AccountUnitFailures::new(usernames, changing.iter().copied(), &changed)
                .replacing(replacing_pools(previous_manifest.as_ref(), &diff));
        let homes = snapshot
            .accounts
            .iter()
            .map(|a| (a.account.home.as_str(), a.account.username.as_str()));
        let mut home_failures = HomeFailures::new(homes, changing.iter().copied(), actor);
        let home_step = self.executor.for_home_step();
        let mut post_started = false;
        let mut pools_left: Option<Vec<String>> = None;
        let pools_tried = std::sync::Mutex::new(BTreeSet::new());
        let activate_res: Result<()> = tokio::time::timeout(ACTIVATION_DEADLINE, async {
            for action in &compiled.pre_actions {
                match home_failures.path_of(action) {
                    None => self.executor.run_action(action).await?,
                    Some(path) if home_failures.leave(path) => {}
                    Some(path) => {
                        let began = Instant::now();
                        if let Err(err) = home_step.run_action(action).await {
                            // Labels and access lists follow the folders, which fail by themselves.
                            let new = !matches!(action, HostAction::LabelAccountDirs { .. } | HostAction::LetEngineRead { .. })
                                && !known_pre_actions
                                    .is_some_and(|known| known.contains(&action_hash(action)));
                            home_failures.pass(path, new, err, began.elapsed())?;
                        }
                    }
                }
                journal_record.completed_pre_actions += 1;
            }
            if journal_record.pre_actions_need_verification {
                journal_record.pre_actions_need_verification = false;
                self.journal.save_journal(&mut journal_record)?;
            }
            for f in &staged_files {
                let write =
                    self.executor
                        .write_file(&f.path, &f.content, f.mode, &f.owner, &f.group);
                if let Err(err) = write.await {
                    let mut new = diff.added.iter().chain(&diff.updated);
                    let new = new.any(|d| d.path == f.path);
                    home_failures.pass_file(&f.path, new, err)?;
                    continue;
                }
                if changed.contains(f.path.as_str()) {
                    journal_record.switched_file_paths.push(f.path.clone());
                }
            }
            // Its pages are still asked of a pool this change retires: that one ends last.
            let (pool_units, units): (Vec<_>, Vec<_>) =
                diff.removed_units.iter().partition(|unit| is_php_pool(unit));
            let (pool_files, files): (Vec<_>, Vec<_>) =
                diff.removed.iter().partition(|file| is_php_pool_file(&file.path));
            let gone = &mut journal_record.removed_file_paths;
            let stopped_any_unit = self.end_obsolete(&units, &files, gone).await?;
            // A change to the server's PHP tests the pool of every account. The tests only read,
            // so as many run at once as the server has processors.
            let at_once = std::thread::available_parallelism().map_or(1, usize::from);
            let due: Vec<_> = compiled
                .tests
                .iter()
                .filter(|t| t.covers(&changed))
                .collect();
            let runs: Vec<_> = due.iter().map(|t| self.executor.run_test(t)).collect();
            let runs = futures::stream::iter(runs).buffered(at_once);
            let mut results = futures::stream::iter(due).zip(runs);
            while let Some((test, res)) = results.next().await {
                let res = res?;
                candidate_manifest
                    .test_results
                    .push(RecordedConfigTestResult {
                        name: test.name.clone(),
                        argv: test.argv.clone(),
                        ok: res.ok,
                        code: res.code,
                        tested_config_checksum: files_checksum.clone(),
                        at: now_iso_utc(),
                    });
                if !res.ok {
                    let err_msg = format!(
                        "{} failed (exit {}): {}",
                        test.name,
                        res.code,
                        if res.stderr.is_empty() {
                            &res.stdout
                        } else {
                            &res.stderr
                        }
                    );
                    return Err(xpanel_err(ErrorCode::ConfigTestFailed, err_msg));
                }
            }
            if stopped_any_unit {
                let _ = self
                    .executor
                    .run_command(&[
                        "/usr/bin/systemctl".to_string(),
                        "daemon-reload".to_string(),
                    ])
                    .await;
            }
            post_started = true;
            let apache = os_prof.service_unit(xpanel_os::types::ServiceRole::Apache);
            let served = if pool_files.is_empty() {
                None
            } else {
                crate::web_status::serving(self.executor.as_ref(), self.os.family).await
            };
            let units = generation_units(
                diff.added
                    .iter()
                    .chain(&diff.updated)
                    .chain(&diff.unchanged)
                    .map(|f| f.path.as_str()),
                &compiled.post_actions,
            );
            // One manager reload covers every unit file this generation wrote, so enabling a
            // unit needs none of its own (each `systemctl enable` reloads the whole manager).
            let mut reloaded = false;
            if changed.iter().any(|p| needs_manager_reload(p)) {
                self.executor
                    .run_action(&HostAction::SystemdDaemonReload)
                    .await?;
                reloaded = true;
            }
            let mut states = if reloaded {
                self.unit_states_reloaded(&compiled.post_actions).await
            } else {
                self.unit_states(&units).await
            };
            // The rules an earlier release loaded may not let systemd make them.
            if (compiled.post_actions.iter()).any(crate::compiler::starts_mail_socket) {
                crate::selinux::allow_mail_sockets(&self.executor.for_unit_job()).await?;
            }
            // A step ran that can end units other than its own.
            let mut others_ended = false;
            let patient = self.executor.for_unit_job();
            for action in &compiled.post_actions {
                // They follow the activation, which does not depend on them.
                if is_database_step(action) {
                    journal_record.completed_post_actions += 1;
                    continue;
                }
                if others_ended
                    && matches!(
                        action,
                        HostAction::Systemd { .. } | HostAction::RestartOnChange { .. }
                    )
                {
                    let now = self.unit_activity().await;
                    states.refresh_activity(now.as_deref());
                    others_ended = false;
                }
                if unit_failures.changed_pool(action).is_some() {
                    if pools_left.is_none() {
                        let new_units: BTreeSet<&str> = diff
                            .added
                            .iter()
                            .filter_map(|f| f.path.strip_prefix("/etc/systemd/system/"))
                            .collect();
                        let pools = compiled
                            .post_actions
                            .iter()
                            .filter_map(|a| unit_failures.changed_pool(a))
                            .map(|pool| Pool {
                                tells: states.already("start", pool.unit)
                                    || new_units.contains(pool.unit),
                                ..pool
                            })
                            .collect();
                        let at_once = crate::account_pools::at_once();
                        let done = crate::account_pools::restart(pools, at_once, |pool| {
                            let (tried, failures) = (&pools_tried, &unit_failures);
                            async move {
                                tried
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .insert(pool.unit);
                                let ran = self.executor.run_action(pool.action).await;
                                ran.map_err(|err| failures.explained(pool.unit, err))
                            }
                        })
                        .await;
                        pools_left =
                            Some(done.left.iter().map(|p| p.unit.to_owned()).collect());
                        if let Some(err) = done.refused {
                            return Err(err);
                        }
                        for (pool, err, took) in done.failed {
                            unit_failures.pass(pool.action, err, took)?;
                        }
                    }
                    journal_record.completed_post_actions += 1;
                    continue;
                }
                if let HostAction::Systemd { verb, unit } = action
                    && verb == "stop"
                {
                    self.waiting.forget_pool(unit)?;
                }
                let began = Instant::now();
                let executor = if unit_failures.is_of_the_change(action) {
                    &patient
                } else {
                    self.executor.as_ref()
                };
                let ran: Result<()> = async {
                match action {
                    HostAction::Systemd { verb, unit } if states.already(verb, unit) => {}
                    // A reload that follows another with no file change between them reads
                    // nothing new.
                    HostAction::SystemdDaemonReload if reloaded => {}
                    // A generation that wrote no unit file reloads only for a unit the manager
                    // still runs from an older file (an activation stopped before its reload).
                    HostAction::SystemdDaemonReload => {
                        if states.any_stale() {
                            self.executor.run_action(action).await?;
                            states = self.unit_states_reloaded(&compiled.post_actions).await;
                        }
                        reloaded = true;
                    }
                    HostAction::Systemd { verb, unit } if verb == "enable" || verb == "disable" => {
                        // Enabling a unit with a SysV script runs update-rc.d, which reloads the
                        // whole manager whatever --no-reload says, so a unit already in the
                        // wanted state is left alone.
                        let enabled = self
                            .executor
                            .run_command(&[
                                "/usr/bin/systemctl".to_string(),
                                "is-enabled".to_string(),
                                "--quiet".to_string(),
                                "--".to_string(),
                                unit.clone(),
                            ])
                            .await
                            .is_ok_and(|r| r.ok);
                        if enabled == (verb == "enable") {
                            return Ok(());
                        }
                        let res = self
                            .executor
                            .run_command(&[
                                "/usr/bin/systemctl".to_string(),
                                verb.clone(),
                                "--no-reload".to_string(),
                                "--".to_string(),
                                unit.clone(),
                            ])
                            .await?;
                        if !res.ok {
                            return Err(xpanel_err(
                                ErrorCode::ConfigTestFailed,
                                format!("systemctl {verb} {unit} failed: {}", res.stderr.trim()),
                            ));
                        }
                    }
                    HostAction::RestartOnChange { unit, inputs } => {
                        let active = states.already("start", unit)
                            || self
                                .executor
                                .run_command(&[
                                    "/usr/bin/systemctl".to_string(),
                                    "is-active".to_string(),
                                    "--quiet".to_string(),
                                    "--".to_string(),
                                    unit.clone(),
                                ])
                                .await
                                .is_ok_and(|r| r.ok);
                        if !active && unit_failures.leave(action) {
                            return Ok(());
                        }
                        if !active
                            || (inputs.iter().any(|p| changed.contains(p.as_str()))
                                && !states.already("restart", unit))
                        {
                            executor.run_action(action).await?;
                        }
                    }
                    _ if unit_failures.leave(action) => {}
                    _ => {
                        if matches!(
                            action,
                            HostAction::WriteFile { .. }
                                | HostAction::CopyFile { .. }
                                | HostAction::RemovePath { .. }
                                | HostAction::Exec { .. }
                        ) {
                            reloaded = false;
                            states.files_changed();
                        }
                        // What failed was the unit as it was before this change, and systemd
                        // would still count those starts against the new one.
                        if let HostAction::Systemd { verb, unit } = action
                            && verb == "start"
                            && states.failed(unit)
                            && changed.contains(format!("/etc/systemd/system/{unit}").as_str())
                        {
                            let clear = HostAction::Systemd {
                                verb: "reset-failed".to_owned(),
                                unit: unit.clone(),
                            };
                            self.executor.run_action(&clear).await?;
                        }
                        executor.run_action(action).await?;
                        if let HostAction::Systemd { verb, unit } = action
                            && verb == "start"
                        {
                            states.started(unit);
                        }
                        others_ended |= matches!(action, HostAction::Exec { .. })
                            || matches!(action, HostAction::Systemd { verb, .. } if verb == "stop");
                    }
                }
                Ok(())
                }
                .await;
                if let Err(err) = ran {
                    let err = match action {
                        HostAction::RestartOnChange { unit, .. } => {
                            unit_failures.explained(unit, err)
                        }
                        _ => err,
                    };
                    unit_failures.pass(action, err, began.elapsed())?;
                }
                journal_record.completed_post_actions += 1;
            }
            if !pool_files.is_empty() {
                let run = self.executor.as_ref();
                if compiled.post_actions.iter().any(
                    |a| matches!(a, HostAction::Systemd { verb, unit } if verb == "reload" && unit == apache),
                ) {
                    crate::web_status::earlier_requests_end(run, self.os.family, served).await;
                }
                let gone = &mut journal_record.removed_file_paths;
                if self.end_obsolete(&pool_units, &pool_files, gone).await? {
                    run.run_action(&HostAction::SystemdDaemonReload).await?;
                }
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_| {
            Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!(
                    "the activation did not finish within {} s",
                    ACTIVATION_DEADLINE.as_secs()
                ),
            ))
        });

        if let Err(stage_err) = activate_res {
            let err_msg = stage_err.message.clone();
            self.emit_stage(pending_gen.id, "switch", "failed", &scope, Some(&err_msg));
            let touched_paths: BTreeSet<&str> = journal_record
                .switched_file_paths
                .iter()
                .chain(journal_record.removed_file_paths.iter())
                .map(String::as_str)
                .collect();
            let reached = if post_started {
                journal_record.completed_post_actions + 1
            } else {
                0
            };
            // The pools of a change restart together, whatever their place among the steps.
            let pools_tried = pools_tried
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner);
            let attempted: Vec<HostAction> = compiled
                .post_actions
                .iter()
                .enumerate()
                .filter(|(place, action)| match unit_failures.changed_pool(action) {
                    Some(pool) => pools_tried.contains(pool.unit),
                    None => *place < reached,
                })
                .map(|(_, action)| action.clone())
                .collect();
            let rb_ok = self
                .roll_back_activation(
                    &journal_record.previous_files_backup,
                    &touched_paths,
                    &journal_record.units_back,
                    &attempted,
                    &engines_running,
                )
                .await?;
            journal_record.phase = if rb_ok {
                "rolled_back".to_string()
            } else {
                "needs_attention".to_string()
            };
            journal_record.error = Some(err_msg.clone());
            let _ = self.journal.save_journal(&mut journal_record);
            self.db.mark_rolled_back(pending_gen.id).await?;
            return Err(refused_change(&err_msg, rb_ok));
        }

        self.emit_stage(pending_gen.id, "switch", "passed", &scope, None);

        let databases_waiting = apply_databases(&compiled.post_actions, DATABASES_TIME, |step| {
            self.executor.run_action(step)
        })
        .await;
        // Recorded first: a crash after the commit must not lose them.
        self.waiting.set_databases(databases_waiting.clone())?;
        let pools_waiting = pools_left.as_ref().map(Vec::len).filter(|n| *n > 0);
        self.waiting.add_pools(pools_left.unwrap_or_default())?;
        let applied_gen = self.db.activate_generation(pending_gen.id).await?;
        self.journal.write_manifest(&candidate_manifest)?;
        journal_record.phase = "committed".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.journal.cleanup_staging_dir(pending_gen.id);
        // Only now: a refused change puts its files back into these folders, whose owner and mode
        // the files do not tell.
        for dir in emptied_account_dirs(
            &diff.removed,
            &candidate_manifest.files,
            &compiled.pre_actions,
        ) {
            if let Err(err) = self.executor.remove_path(&dir).await {
                tracing::warn!(dir, error = %err.message, "a folder this change emptied was not removed");
            }
        }
        let mut account_unit_failures = unit_failures.into_list();
        account_unit_failures.extend(home_failures.into_list());
        account_unit_failures.extend(part_failures);
        crate::account_units::save(self.store.root_dir(), &account_unit_failures)?;
        let disk_limit_gaps = self.settle(&snapshot).await;
        self.db.reindex_from_state(&snapshot).await?;
        // nginx now writes only the logs of the sites this generation serves for each account.
        for acc in &snapshot.accounts {
            let live: BTreeSet<String> = snapshot
                .domains
                .iter()
                .filter(|d| d.account_id == acc.account.id)
                .map(|d| d.name.clone())
                .collect();
            let (pruned, unpruned) = crate::log_rotation::prune_site_logs(
                Path::new(&xpanel_os::account_logs::part_dir(
                    &acc.account.username,
                    xpanel_os::account_logs::Part::Nginx,
                )),
                &live,
            );
            if !pruned.is_empty() || !unpruned.is_empty() {
                tracing::info!(account = %acc.account.username, removed = ?pruned, failed = ?unpruned, "removed logs of sites no longer served");
            }
        }

        let duration_ms = started.elapsed().as_millis() as u64;
        let mut detail = BTreeMap::new();
        detail.insert("stateChecksum".into(), serde_json::json!(snapshot.checksum));
        detail.insert("filesCount".into(), serde_json::json!(compiled.files.len()));
        detail.insert(
            "removedFilesCount".into(),
            serde_json::json!(diff.removed.len()),
        );
        detail.insert(
            "repairedDriftCount".into(),
            serde_json::json!(repaired_drift_count),
        );
        detail.insert("durationMs".into(), serde_json::json!(duration_ms));
        if let Some(count) = pools_waiting {
            detail.insert("accountPoolsWaiting".into(), serde_json::json!(count));
        }
        if databases_waiting.is_some() {
            detail.insert("databasesWaiting".into(), serde_json::json!(true));
        }
        if !account_unit_failures.is_empty() {
            let (paths, units): (Vec<_>, Vec<_>) =
                account_unit_failures.iter().partition(|f| f.is_path());
            for (key, failed) in [
                ("accountUnitsNotStarted", units),
                ("accountPathsNotDone", paths),
            ] {
                let failed: Vec<&str> = failed.iter().map(|f| f.unit.as_str()).collect();
                if !failed.is_empty() {
                    detail.insert(key.into(), serde_json::json!(failed));
                }
            }
        }
        let audit = self
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "reconcile.applied".to_string(),
                target: format!("generation:{}", applied_gen.id),
                detail,
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await?;

        self.emit_event(LiveEvent {
            id: uuid::Uuid::new_v4().to_string(),
            at: now_iso_utc(),
            kind: "reconcile.applied".to_string(),
            scope: scope.clone(),
            data: serde_json::json!({
                "generationId": applied_gen.id,
                "stateChecksum": snapshot.checksum,
                "filesCount": compiled.files.len(),
                "durationMs": duration_ms,
            }),
        });
        let audit_data = serde_json::to_value(&audit).unwrap_or_default();
        self.emit_event(LiveEvent {
            id: uuid::Uuid::new_v4().to_string(),
            at: audit.at,
            kind: "audit.entry".to_string(),
            // Its detail names what failed in every account.
            scope: LiveEventScope::default(),
            data: audit_data,
        });

        Ok(ReconcileOutcome {
            status: "applied".to_string(),
            generation: Some(applied_gen),
            state_checksum: Some(snapshot.checksum),
            files_count: Some(compiled.files.len()),
            duration_ms: Some(duration_ms),
            removed_files_count: Some(diff.removed.len()),
            repaired_drift_count: Some(repaired_drift_count),
            account_unit_failures,
            pools_waiting,
            disk_limit_gaps,
            databases_waiting,
        })
    }

    /// Gives MariaDB the saved databases an earlier change left waiting. The files of the
    /// generation are in place, so this makes no new one.
    pub(crate) async fn apply_waiting_databases(&self) -> Result<()> {
        let _guard = self.lock.lock().await;
        let Some(before) = self.waiting.get().databases else {
            return Ok(());
        };
        let compiled = compile_desired_generation_for_root(
            &self.store.read_snapshot()?,
            &self.os,
            Some(self.store.root_dir()),
            resolve_host_bin_dir().as_deref(),
        )?;
        let failed = apply_databases(&compiled.post_actions, ACTIVATION_DEADLINE, |step| {
            self.executor.run_action(step)
        })
        .await;
        self.waiting.set_databases(failed.clone())?;
        if let Some(why) = failed {
            return Err(xpanel_err(ErrorCode::ServiceUnavailable, why));
        }
        self.db
            .append_audit(NewAuditEntry {
                actor: "agent".to_string(),
                action: "databases.applied".to_string(),
                target: "server".to_string(),
                detail: BTreeMap::from([(
                    "waitingSince".to_string(),
                    serde_json::json!(before.since),
                )]),
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await
            .map(|_| ())
    }

    /// Clears the IP release holds the generation just applied makes safe: the account that left
    /// a held address no longer uses it and every address it uses now is bound on the host. A
    /// failure leaves the holds for a later reconcile.
    /// The work that follows an applied generation and never undoes it.
    /// Answers the disk limits that are not in force.
    async fn settle(&self, snapshot: &StateSnapshot) -> Vec<DiskLimitGap> {
        let gaps = crate::disk_limits::apply(&self.executor, snapshot).await;
        self.release_verified_ips().await;
        self.apply_retention().await;
        gaps
    }

    /// Removes the old generations. A failure never fails the change it follows: the next one
    /// tries again.
    async fn apply_retention(&self) {
        match self.remove_old_generations().await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(generations = removed, "removed old generations"),
            Err(e) => {
                tracing::warn!(error = %e.message, "old generations were not all removed")
            }
        }
    }

    /// Removes the generations [`xpanel_state::kept_generations`] leaves out: from the list
    /// first, so one a crash leaves half on the disk is already gone for every reader.
    async fn remove_old_generations(&self) -> Result<usize> {
        let listed = self.db.generation_identities().await?;
        let root = self.store.root_dir().to_path_buf();
        let (listed, kept) = run_blocking(move || {
            let kept = xpanel_state::kept_generations(&root, &listed)?;
            Ok((listed, kept))
        })
        .await?;
        let Some(kept) = kept else {
            return Ok(0);
        };
        let mut old: Vec<u64> = listed.iter().map(|g| g.id).collect();
        old.retain(|id| kept.is_old(*id));
        if !old.is_empty() {
            self.db.remove_generations(old).await?;
        }
        let root = self.store.root_dir().to_path_buf();
        run_blocking(move || {
            let removed = xpanel_state::remove_old_generation_files(&root, &kept)?;
            if !kept.settled_accounts.is_empty() {
                xpanel_state::StateStore::from_root(&root)
                    .forget_removed_accounts(&kept.settled_accounts)?;
            }
            Ok(removed)
        })
        .await
    }

    async fn release_verified_ips(&self) {
        let store = xpanel_state::StateStore::new(xpanel_state::StateStoreConfig {
            root: self.store.root_dir().to_path_buf(),
            state_gid: None,
        });
        let Ok(pool) = store.get_ip_pool() else {
            return;
        };
        if !pool.iter().any(|e| e.releasing.is_some()) {
            return;
        }
        let bound: BTreeSet<String> = crate::host_info::read_interface_addresses(&self.executor)
            .await
            .into_iter()
            .filter_map(|a| {
                xpanel_state::account_moves::canonical_ip(&a.address)
                    .ok()
                    .map(|(c, _)| c)
            })
            .collect();
        if bound.is_empty() {
            return;
        }
        let released = store.list_stored_accounts(None).and_then(|accounts| {
            let holds = xpanel_state::account_moves::releasable_holds(&pool, &accounts, &bound);
            store.clear_ip_releasing(&holds, &xpanel_state::MutationOptions::default())
        });
        if let Err(err) = released {
            tracing::warn!(error = %err, "IP release check failed");
        }
    }

    /// What systemd holds of `units` now. A manager that cannot answer counts as stale: one
    /// reload too many costs less than a unit left running its old file.
    async fn unit_states(&self, units: &[String]) -> UnitStates {
        if units.is_empty() {
            return UnitStates::read(units, Some(""));
        }
        let answer = self
            .executor
            .run_command(&UnitStates::question(units))
            .await
            .ok()
            .filter(|res| res.ok);
        UnitStates::read(units, answer.as_ref().map(|res| res.stdout.as_str()))
    }

    /// The answer to `UnitStates::activity_question`.
    async fn unit_activity(&self) -> Option<String> {
        self.executor
            .run_command(&UnitStates::activity_question())
            .await
            .ok()
            .filter(|res| res.ok)
            .map(|res| res.stdout)
    }

    /// What systemd holds of the units of `post` right after a reload: nothing is stale then, and
    /// a question about each of them would cost seconds on a server with hundreds of accounts.
    async fn unit_states_reloaded(&self, post: &[HostAction]) -> UnitStates {
        let mut units = BTreeSet::new();
        let mut switched = BTreeSet::new();
        for action in post {
            if let HostAction::Systemd { verb, unit } = action
                && matches!(verb.as_str(), "enable" | "disable")
            {
                switched.insert(unit.as_str());
            }
            if let HostAction::Systemd { unit, .. } | HostAction::RestartOnChange { unit, .. } =
                action
            {
                units.insert(unit.as_str());
            }
        }
        let list = self.unit_activity().await.unwrap_or_default();
        let enabled = enabled_units(Path::new("/etc/systemd/system"));
        let (known, rest) = UnitStates::listed(&units, &switched, &list, &enabled);
        known.and(self.unit_states(&rest).await)
    }

    /// Stops obsolete units and removes the files of them and others. True when a unit was stopped.
    ///
    /// An obsolete unit stops while its files still exist: systemd reads the unit's environment
    /// file to run its stop command, and a stop it cannot run waits out the stop timeout and ends
    /// in SIGKILL.
    async fn end_obsolete(
        &self,
        units: &[&String],
        files: &[&OwnedFileEntry],
        gone: &mut Vec<String>,
    ) -> Result<bool> {
        let mut stopped_any = false;
        for unit in units {
            if !stops_when_obsolete(unit) {
                continue;
            }
            self.waiting.forget_pool(unit)?;
            // A unit that failed stays listed as failed after its file is gone, so its state is
            // cleared. The manager reloads once, after the files of all of them are gone.
            for verb in [
                &["stop"][..],
                &["disable", "--no-reload"],
                &["reset-failed"],
            ] {
                let argv = [&["/usr/bin/systemctl"][..], verb, &["--", unit.as_str()]].concat();
                let argv: Vec<String> = argv.into_iter().map(str::to_owned).collect();
                let _ = self.executor.run_command(&argv).await;
            }
            if let Some(dir) = xpanel_os::web_backend::fpm_socket_dir_of(unit)
                && let Err(err) = self.executor.remove_path(&dir).await
            {
                tracing::warn!(dir, error = %err.message, "the folder of a pool's socket was not removed");
            }
            stopped_any = true;
        }
        for rem in files {
            if let Err(err) = self.executor.remove_path(&rem.path).await {
                if !in_account_folder(Path::new(&rem.path)) {
                    return Err(err);
                }
                tracing::warn!(path = rem.path, error = %err.message, "a file in an account's folder was not removed");
                continue;
            }
            gone.push(rem.path.clone());
        }
        Ok(stopped_any)
    }

    /// The steps that bring back what the activation ends: the units of removed files and those
    /// its post-actions stop or disable. The web backends have a way back of their own.
    async fn way_back(
        &self,
        removed: &[String],
        post: &[HostAction],
        backends: &[&str],
    ) -> Vec<HostAction> {
        let ends: BTreeSet<&str> = removed
            .iter()
            .filter(|unit| stops_when_obsolete(unit))
            .chain(post.iter().filter_map(|action| match action {
                HostAction::Systemd { verb, unit }
                    if ["stop", "disable"].contains(&verb.as_str())
                        && !backends.contains(&unit.as_str()) =>
                {
                    Some(unit)
                }
                _ => None,
            }))
            .map(String::as_str)
            .collect();
        if ends.is_empty() {
            return Vec::new();
        }
        let list = self.unit_activity().await.unwrap_or_default();
        let enabled = enabled_units(Path::new("/etc/systemd/system"));
        crate::unit_states::way_back(&ends, &list, &enabled)
    }

    /// Puts the previous generation's files back over a failed or interrupted activation, brings
    /// back the units it ended and restores the web backends its post-actions touched. True when
    /// all of it took.
    async fn roll_back_activation(
        &self,
        backups: &[PreviousFileBackup],
        touched: &BTreeSet<&str>,
        units_back: &[HostAction],
        attempted_post: &[HostAction],
        engines_running: &[String],
    ) -> Result<bool> {
        let created_units = crate::web_engine::unit_names(
            backups
                .iter()
                .filter(|b| !b.existed && touched.contains(b.path.as_str()))
                .map(|b| b.path.as_str()),
        );
        let mut rb_ok =
            crate::web_engine::stop_created(self.executor.as_ref(), &created_units).await;
        for backup in backups {
            if !touched.contains(backup.path.as_str()) {
                continue;
            }
            // What the account does to its own files must not hold the server in a failed state.
            let in_account = in_account_folder(Path::new(&backup.path));
            if backup.existed {
                if let Some(ref content) = backup.content
                    && self
                        .executor
                        .write_file(
                            &backup.path,
                            content,
                            backup.mode,
                            &backup.owner,
                            &backup.group,
                        )
                        .await
                        .is_err()
                {
                    rb_ok &= in_account;
                }
            } else if self.executor.remove_path(&backup.path).await.is_err() {
                rb_ok &= in_account;
            }
        }
        // systemd still holds the files of the failed generation, drop-ins too.
        if !units_back.is_empty() || touched.iter().any(|p| needs_manager_reload(p)) {
            let _ = self
                .executor
                .run_action(&HostAction::SystemdDaemonReload)
                .await;
        }
        rb_ok &= crate::web_engine::bring_back(self.executor.as_ref(), units_back).await;
        let restored_units = crate::web_engine::unit_names(
            backups
                .iter()
                .filter(|b| b.existed && touched.contains(b.path.as_str()))
                .map(|b| b.path.as_str()),
        );
        if !crate::web_engine::restart_restored(
            self.executor.as_ref(),
            attempted_post,
            &restored_units,
        )
        .await
        {
            rb_ok = false;
        }
        // The processes the refused change reached run on with its files until they read again.
        let put_back: BTreeSet<&str> = backups
            .iter()
            .map(|b| b.path.as_str())
            .filter(|p| touched.contains(p))
            .collect();
        let services: BTreeSet<String> = put_back
            .iter()
            .flat_map(|p| infer_file_service_and_owner(p, &self.os).2)
            .filter(|unit| !restored_units.contains(unit))
            .collect();
        crate::web_engine::reload_restored(
            self.executor.as_ref(),
            attempted_post,
            &put_back,
            &services,
        )
        .await;
        let mut pools = crate::web_engine::pools_to_restart(attempted_post, &put_back);
        pools.retain(|unit| !created_units.contains(unit));
        if let Err(err) = self.waiting.add_pools(pools) {
            tracing::warn!(error = %err.message, "the PHP pools to restart after the rollback were not recorded");
        }
        let os_prof = xpanel_os::profile_for_supported_os(&self.os)?;
        let backends = [
            os_prof.service_unit(xpanel_os::types::ServiceRole::Apache),
            os_prof.service_unit(xpanel_os::types::ServiceRole::Openlitespeed),
        ];
        if !crate::web_engine::restore(
            self.executor.as_ref(),
            attempted_post,
            &backends,
            engines_running,
        )
        .await
        {
            rb_ok = false;
        }
        Ok(rb_ok)
    }

    /// Recovers a reconciliation that a crash, kill or dropped request left without an outcome,
    /// at agent start. Returns the journal as recovery left it, or `None` when there was none.
    pub async fn recover_interrupted(&self) -> Result<Option<ReconcileJournalRecord>> {
        let _guard = self.lock.lock().await;
        self.recover_interrupted_locked().await
    }

    /// The reconcile entry: an interrupted reconciliation is recovered first, and only one that
    /// needs an operator still blocks.
    async fn admit_reconcile(&self) -> Result<()> {
        let Some(record) = self.recover_interrupted_locked().await? else {
            return Ok(());
        };
        if record.phase != "needs_attention" {
            return Ok(());
        }
        Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            format!(
                "the reconciliation of generation {} needs operator attention: {}. Check the host, then resolve it with this command: xwhmapi generations resolve_failed id={}",
                record.generation_id,
                record
                    .error
                    .as_deref()
                    .unwrap_or("its rollback did not complete"),
                record.generation_id
            ),
            &[
                ("generationId", serde_json::json!(record.generation_id)),
                ("verificationRequired", serde_json::json!(true)),
                (
                    "preActionsNeedVerification",
                    serde_json::json!(record.pre_actions_need_verification),
                ),
            ],
        ))
    }

    /// Before activation the live host is untouched: the generation is marked failed. From
    /// activation on, the backed-up files are restored and the units restarted as after a failed
    /// switch, since the journal cannot tell how far it got. A generation the database already
    /// activated finished its switch and is committed.
    async fn recover_interrupted_locked(&self) -> Result<Option<ReconcileJournalRecord>> {
        let Some(mut record) = self.journal.read_active_journal()? else {
            return Ok(None);
        };
        if record.phase == "needs_attention" {
            return Ok(Some(record));
        }
        let gen_id = record.generation_id;
        let generation = self.db.get_generation(gen_id).await?;
        let status = generation.as_ref().map(|g| g.status);
        let interrupted = record.phase.clone();
        let reason = format!("recovered from interrupted reconciliation at phase '{interrupted}'");
        let mut restored_files = 0usize;
        if status == Some(GenerationStatus::Active) {
            self.journal.write_manifest(&record.candidate_manifest)?;
            record.phase = "committed".to_string();
        } else if matches!(interrupted.as_str(), "render" | "stage" | "test") {
            if matches!(
                status,
                Some(GenerationStatus::Pending | GenerationStatus::Tested)
            ) {
                self.db.mark_failed(gen_id, &reason).await?;
            }
            record.phase = "failed".to_string();
            record.error = Some(reason);
        } else {
            let touched: BTreeSet<&str> = record
                .previous_files_backup
                .iter()
                .filter(|b| b.content.is_some() || !b.existed)
                .map(|b| b.path.as_str())
                .collect();
            let rb_ok = self
                .roll_back_activation(
                    &record.previous_files_backup,
                    &touched,
                    &record.units_back,
                    &record.post_systemd_actions,
                    &record.engines_running,
                )
                .await?;
            restored_files = touched.len();
            if matches!(
                status,
                Some(GenerationStatus::Pending | GenerationStatus::Tested)
            ) {
                self.db.mark_rolled_back(gen_id).await?;
            }
            record.phase = if !rb_ok {
                record.error = Some(format!("{reason}; the rollback did not complete"));
                "needs_attention"
            } else if record.pre_actions_need_verification {
                record.error = Some(format!(
                    "{reason}; host prerequisites new to this host were running and need verification"
                ));
                "needs_attention"
            } else {
                record.error = Some(reason);
                "rolled_back"
            }
            .to_string();
        }
        self.journal.save_journal(&mut record)?;
        if record.phase != "needs_attention" {
            self.journal.cleanup_staging_dir(gen_id);
        }
        let mut detail = BTreeMap::new();
        detail.insert("interruptedPhase".into(), serde_json::json!(interrupted));
        detail.insert("outcome".into(), serde_json::json!(record.phase));
        detail.insert(
            "restoredGenerationId".into(),
            serde_json::json!(record.previous_active_generation_id),
        );
        detail.insert(
            "restoredFilesCount".into(),
            serde_json::json!(restored_files),
        );
        self.db
            .append_audit(NewAuditEntry {
                actor: record.actor.clone(),
                action: "reconcile.recovered".to_string(),
                target: format!("generation:{gen_id}"),
                detail,
                outcome: if record.phase == "committed" {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            })
            .await?;
        Ok(Some(record))
    }

    /// Clears a generation whose reconciliation waits in `needs_attention`, after the live files
    /// prove to be the previous generation's or the failed candidate's. Prerequisites new to the
    /// host that were running need the operator's audited attestation.
    pub async fn resolve_failed_generation(
        &self,
        gen_id: u64,
        actor: &str,
        attest_pre_actions: bool,
    ) -> Result<serde_json::Value> {
        let held = self.lock.lock().await;
        self.resolve_failed_held(&held, gen_id, actor, attest_pre_actions, "operator")
            .await
    }

    /// Clears what a change that holds the applies left in `needs_attention` itself: its next
    /// apply runs the same prerequisites again. Files that are neither the previous generation's
    /// nor the candidate's still wait for an operator.
    pub(crate) async fn go_on_held(
        &self,
        held: &tokio::sync::MutexGuard<'_, ()>,
        actor: &str,
    ) -> Result<()> {
        let record = self.recover_interrupted_locked().await?;
        if let Some(r) = record.filter(|r| r.phase == "needs_attention") {
            self.resolve_failed_held(held, r.generation_id, actor, true, "change")
                .await?;
        }
        Ok(())
    }

    async fn resolve_failed_held(
        &self,
        _held: &tokio::sync::MutexGuard<'_, ()>,
        gen_id: u64,
        actor: &str,
        attest_pre_actions: bool,
        by: &str,
    ) -> Result<serde_json::Value> {
        let refuse = |message: String, detail: &[(&str, serde_json::Value)]| {
            let mut fields = vec![("stateChanged", serde_json::json!(false))];
            fields.extend(detail.iter().cloned());
            Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                message,
                &fields,
            ))
        };
        let Some(mut record) = self
            .journal
            .read_active_journal()?
            .filter(|r| r.phase == "needs_attention")
        else {
            return refuse(
                "no failed reconciliation is waiting for operator attention".to_string(),
                &[],
            );
        };
        if record.generation_id != gen_id {
            return refuse(
                format!(
                    "failed generation {} is waiting, not {gen_id}",
                    record.generation_id
                ),
                &[
                    ("generationId", serde_json::json!(record.generation_id)),
                    ("requested", serde_json::json!(gen_id)),
                ],
            );
        }
        // None after the database of a lost server was put back: it knows neither the failed
        // change nor the one before it, and the files alone decide.
        let candidate = self.db.get_generation(gen_id).await?.map(|g| g.status);
        if let Some(status @ (GenerationStatus::Active | GenerationStatus::Superseded)) = candidate
        {
            return refuse(
                format!(
                    "generation {gen_id} is {} and cannot be cleared in place",
                    serde_json::json!(status).as_str().unwrap_or_default()
                ),
                &[("status", serde_json::json!(status))],
            );
        }
        let attestation_needed = record.pre_actions_need_verification;
        if attestation_needed && !attest_pre_actions {
            return refuse(
                format!(
                    "host prerequisites new to this host were running when the reconciliation stopped; verify their users, directories and quotas, then attest it: xwhmapi generations resolve_failed id={gen_id} attestPreActions:=true"
                ),
                &[("verificationRequired", serde_json::json!(true))],
            );
        }
        let active = self.db.latest_active_generation().await?.map(|g| g.id);
        if candidate.is_some() && active != record.previous_active_generation_id {
            return refuse(
                "the active generation does not match the journal backup".to_string(),
                &[
                    ("activeGenerationId", serde_json::json!(active)),
                    (
                        "previousGenerationId",
                        serde_json::json!(record.previous_active_generation_id),
                    ),
                ],
            );
        }
        let accounts = self.store.read_snapshot()?.accounts;
        let mut mismatches = Vec::new();
        for backup in &record.previous_files_backup {
            // An account may change what is in its home at any time.
            if (accounts.iter()).any(|a| Path::new(&backup.path).starts_with(&a.account.home)) {
                continue;
            }
            let live = self.executor.read_file(&backup.path).await?;
            let candidate_state = match &live {
                Some(text) => {
                    let sha = sha256_hex(text.as_bytes());
                    record
                        .candidate_manifest
                        .files
                        .iter()
                        .any(|f| f.path == backup.path && f.sha256 == sha)
                }
                None => record.diff.removed.iter().any(|r| r.path == backup.path),
            };
            if live != backup.content && !candidate_state {
                mismatches.push(backup.path.clone());
            }
        }
        if !mismatches.is_empty() {
            mismatches.truncate(20);
            return refuse(
                "on-disk state does not match the journal backup or the failed candidate"
                    .to_string(),
                &[
                    ("generationId", serde_json::json!(gen_id)),
                    ("paths", serde_json::json!(mismatches)),
                ],
            );
        }
        let reason = format!(
            "{by} resolved needs_attention after on-disk verification: {}",
            record.error.as_deref().unwrap_or("rollback failed")
        );
        if let Some(GenerationStatus::Pending | GenerationStatus::Tested) = candidate {
            self.db.mark_failed(gen_id, &reason).await?;
        }
        let checked_files = record.previous_files_backup.len();
        record.pre_actions_need_verification = false;
        record.phase = "failed".to_string();
        record.error = Some(reason);
        self.journal.save_journal(&mut record)?;
        self.journal.cleanup_staging_dir(gen_id);
        let mut detail = BTreeMap::new();
        detail.insert("generationId".into(), serde_json::json!(gen_id));
        detail.insert(
            "previousGenerationId".into(),
            serde_json::json!(record.previous_active_generation_id),
        );
        detail.insert("checkedFiles".into(), serde_json::json!(checked_files));
        if attestation_needed {
            detail.insert(
                "preActionsAttestedByOperator".into(),
                serde_json::json!(by == "operator"),
            );
        }
        self.db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "reconcile.attention_resolved".to_string(),
                target: format!("generation:{gen_id}"),
                detail,
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await?;
        Ok(serde_json::json!({
            "generationId": gen_id,
            "previousGenerationId": record.previous_active_generation_id,
            "checkedFiles": checked_files,
        }))
    }

    pub async fn rollback_to_generation(
        &self,
        gen_id: u64,
        actor: &str,
        expected_revision: Option<u64>,
    ) -> Result<ReconcileOutcome> {
        if self.db.get_generation(gen_id).await?.is_none() {
            return Err(xpanel_err_detail(
                ErrorCode::NotFound,
                format!("generation {gen_id} is no longer kept and cannot be restored"),
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        self.store.rollback_generation(
            &gen_id.to_string(),
            &xpanel_state::MutationOptions {
                expected_revision,
                ..xpanel_state::MutationOptions::default()
            },
        )?;
        self.reconcile_async(true, actor, LiveEventScope::default())
            .await
    }

    pub async fn collect_account_metrics(&self) -> Result<usize> {
        let snapshot = self.store.read_snapshot()?;
        let mut samples = Vec::new();
        for acc in snapshot.accounts {
            if acc.account.status == AccountStatus::Terminating {
                continue;
            }
            match self.executor.read_slice_metrics(acc.account.uid).await {
                Ok(Some(metrics)) => {
                    let sample = serde_json::to_value(&metrics).unwrap_or_default();
                    samples.push((acc.account.id, sample));
                }
                Ok(None) => {}
                // The slice went away while it was read; the other accounts are still sampled.
                Err(e) => tracing::warn!(
                    account = %acc.account.username, error = %e.message,
                    "usage of an account was not read"
                ),
            }
        }
        let count = samples.len();
        self.db
            .record_account_metrics(&now_iso_utc(), samples)
            .await?;
        Ok(count)
    }
}

impl Reconciler for HostReconciler {
    fn reconcile(&self, force: bool) -> Result<serde_json::Value> {
        let fut = self.reconcile_async(force, "agent", LiveEventScope::default());
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                let handle = scope.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            xpanel_err(
                                ErrorCode::ServiceUnavailable,
                                format!("tokio runtime error: {e}"),
                            )
                        })?;
                    rt.block_on(fut)
                });
                handle.join().map_err(|_| {
                    xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        "reconciler worker thread panicked",
                    )
                })?
            })?
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| {
                    xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        format!("tokio runtime error: {e}"),
                    )
                })?;
            rt.block_on(fut)?
        };
        serde_json::to_value(outcome).map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("serialize error: {e}"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GenerationManifest, HOST_TASK_PROGRAM, OwnedFileEntry, PreviousFileBackup,
        RenderedConfigFile, build_generation_manifest, compile_desired_generation_for_root,
        diff_manifests, emptied_account_dirs, generation_units, is_unit_file, refused_change,
        rename_owner_in, select_service_reloads, stops_when_obsolete,
    };
    use crate::executor::HostAction;
    use crate::ports::{AccountRecord, CronJobRecord, ExtendedAccountFields, StateSnapshot};
    use std::fs;
    use xpanel_core::{Account, AccountStatus, ErrorCode, OsFamily, ShellAccess};
    use xpanel_os::{SupportedOs, SupportedOsId};

    #[test]
    fn missing_config_rechecks_the_active_generation_and_metadata() {
        let file = super::RenderedConfigFile {
            path: "/etc/example.conf".into(),
            content: "setting".into(),
            mode: 0o640,
            owner: "root".into(),
            group: "root".into(),
        };
        let checksum = super::sha256_hex(file.content.as_bytes());
        let guard = super::MissingConfig {
            generation: 3,
            revision: 7,
        };
        let mut drift = super::DriftReport {
            has_drift: true,
            manifest_missing: false,
            generation_id: Some(3),
            managed_files: 1,
            not_applied: None,
            items: vec![super::DriftItem {
                path: file.path.clone(),
                reason: "missing".into(),
                expected_sha256: checksum.clone(),
                observed_sha256: None,
                expected_meta: super::DriftMeta {
                    mode: file.mode,
                    owner: file.owner.clone(),
                    group: file.group.clone(),
                },
                observed_meta: None,
            }],
        };
        assert!(guard.matches(&drift, 7, &file, &checksum));
        assert!(!guard.matches(&drift, 8, &file, &checksum));
        assert!(!guard.matches(&drift, 7, &file, "different"));
        drift.generation_id = Some(4);
        assert!(!guard.matches(&drift, 7, &file, &checksum));
        drift.generation_id = Some(3);
        drift.items[0].expected_meta.mode = 0o600;
        assert!(!guard.matches(&drift, 7, &file, &checksum));
        drift.items[0].expected_meta.mode = file.mode;
        drift.items[0].reason = "content_mismatch".into();
        assert!(!guard.matches(&drift, 7, &file, &checksum));
    }

    #[test]
    fn unit_files_are_told_apart_from_other_managed_files() {
        assert!(is_unit_file(
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service"
        ));
        assert!(is_unit_file("/etc/systemd/system/ssh.socket.d/xpanel.conf"));
        assert!(!is_unit_file(
            "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf"
        ));
        assert!(!is_unit_file("/etc/nginx/conf.d/xpanel.conf"));
    }

    #[test]
    fn the_ports_of_ssh_reach_the_manager_like_a_unit_file() {
        for path in [
            "/etc/ssh/sshd_config",
            "/etc/ssh/sshd_config.d/10-xpanel.conf",
            "/etc/systemd/system/nginx.service.d/90-xpanel-restart.conf",
        ] {
            assert!(super::needs_manager_reload(path), "{path}");
        }
        assert!(!super::needs_manager_reload("/etc/nginx/nginx.conf"));
    }

    #[test]
    fn a_generation_asks_the_manager_about_its_own_units_only() {
        let paths = [
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            "/etc/systemd/system/user-20005.slice.d/50-xpanel.conf",
            "/etc/systemd/system/xpanel-backup@.service",
            "/etc/systemd/journald.conf.d/xpanel.conf",
            "/etc/nginx/conf.d/xpanel.conf",
        ];
        let post = [
            HostAction::SystemdDaemonReload,
            HostAction::Systemd {
                verb: "enable".to_string(),
                unit: "xpanel-backup@daily.service".to_string(),
            },
            HostAction::RestartOnChange {
                unit: "nginx.service".to_string(),
                inputs: vec![],
            },
        ];
        assert_eq!(
            generation_units(paths.into_iter(), &post),
            [
                "nginx.service",
                "user-20005.slice",
                "xpanel-backup@daily.service",
                "xpanel-php-fpm-alice-8.3.service",
            ]
        );
        assert!(generation_units(std::iter::empty(), &[]).is_empty());
    }

    #[test]
    fn a_change_the_host_refused_is_an_error_with_its_reason() {
        let err = refused_change("sievec failed (exit 1): line 3: error", true);
        assert_eq!(err.code, ErrorCode::ConfigTestFailed);
        assert!(err.message.contains("sievec failed"));
        assert_eq!(err.detail["rolledBack"], serde_json::json!(true));
        assert!(!err.detail.contains_key("verificationRequired"));
        let left = refused_change("nginx failed (exit 1)", false);
        assert_eq!(left.detail["rolledBack"], serde_json::json!(false));
        assert_eq!(left.detail["verificationRequired"], serde_json::json!(true));
    }

    #[test]
    fn every_requested_reload_is_gated_by_the_managers_own_answer() {
        let src = include_str!("reconciler.rs");
        let gate = src.find(concat!("if states.any_", "stale() {")).unwrap();
        let arm = src[..gate]
            .rfind("HostAction::SystemdDaemonReload => {")
            .unwrap();
        assert!(gate - arm < 250);
    }

    #[test]
    fn a_generation_changes_its_own_files_and_those_edited_on_the_host() {
        let entry = |path: &str, sha: &str| OwnedFileEntry {
            path: path.to_string(),
            sha256: sha.to_string(),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
            size_bytes: 0,
            logical_owner: String::new(),
            service: String::new(),
            dependent_units: Vec::new(),
        };
        let live = |path: &str, sha: Option<&str>| super::PreviousFileBackup {
            path: path.to_string(),
            existed: sha.is_some(),
            content: None,
            sha256: sha.map(str::to_string),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
        };
        let diff = super::ManifestDiff {
            added: vec![entry("/new", "1")],
            updated: vec![entry("/updated", "2")],
            unchanged: vec![
                entry("/same", "3"),
                entry("/edited", "4"),
                entry("/gone", "5"),
            ],
            removed: vec![entry("/removed", "6")],
            ..Default::default()
        };
        let backups = [
            live("/new", None),
            live("/updated", Some("old")),
            live("/same", Some("3")),
            live("/edited", Some("by hand")),
            live("/gone", None),
            live("/removed", Some("6")),
        ];
        assert_eq!(
            super::changed_files(&diff, &backups)
                .into_iter()
                .collect::<Vec<_>>(),
            ["/edited", "/gone", "/new", "/removed", "/updated"]
        );
    }

    #[test]
    fn obsolete_units_stop_before_their_files_are_removed() {
        // The executor runs real commands, so the step order is checked in the source.
        let src = include_str!("reconciler.rs");
        let stop = src
            .find(concat!("for unit in units ", "{\n            if !stops"))
            .unwrap();
        let remove = src
            .find(concat!("remove_path(&rem.", "path).await {"))
            .unwrap();
        assert!(stop < remove);
        assert!(src[stop..remove].contains(concat!("\"reset-", "failed\"")));
    }

    #[test]
    fn a_retired_php_pool_ends_after_the_web_server_left_it() {
        let src = include_str!("reconciler.rs");
        let at = |step: &str| src.find(step).unwrap();
        let steps = [
            at(concat!("self.end_obsolete(&", "units, &files")),
            at(concat!("for action in &compiled.", "post_actions {")),
            at(concat!("web_status::earlier_", "requests_end(run")),
            at(concat!("self.end_obsolete(&", "pool_units, &pool_files")),
        ];
        assert!(steps.is_sorted(), "{steps:?}");

        for of_a_pool in [
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.socket",
            "/etc/xpanel/accounts/alice/php-fpm/8.3.conf",
        ] {
            assert!(super::is_php_pool_file(of_a_pool), "{of_a_pool}");
        }
        for other in [
            "/etc/systemd/system/xpanel-redis-alice.service",
            "/etc/systemd/system/xpanel-phpmyadmin-fpm.service",
            "/etc/xpanel/accounts/alice/apache/site-a.test.conf",
        ] {
            assert!(!super::is_php_pool_file(other), "{other}");
        }
    }

    #[test]
    fn a_pool_replaces_one_only_for_an_account_that_had_a_pool() {
        let os = test_os();
        let unit = |user: &str, version: &str| RenderedConfigFile {
            path: format!("/etc/systemd/system/xpanel-php-fpm-{user}-{version}.service"),
            content: String::new(),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
        };
        let manifest = |files: &[RenderedConfigFile]| {
            super::build_generation_manifest(1, "", "", "", "test", files, &[], &[], &os)
        };
        let before = manifest(&[unit("alice", "8.3")]);
        let after = manifest(&[unit("alice", "7.4"), unit("bob", "7.4")]);
        let diff = diff_manifests(Some(&before), &after);
        assert_eq!(
            super::replacing_pools(Some(&before), &diff),
            std::collections::BTreeSet::from(["xpanel-php-fpm-alice-7.4.service"])
        );
    }

    /// What the change to a generation without any file removes of `paths`.
    fn removed_of(paths: &[&str]) -> Vec<String> {
        let files: Vec<RenderedConfigFile> = paths
            .iter()
            .map(|path| RenderedConfigFile {
                path: path.to_string(),
                content: String::new(),
                mode: 0o644,
                owner: "root".to_string(),
                group: "root".to_string(),
            })
            .collect();
        let manifest = |files: &[RenderedConfigFile]| {
            super::build_generation_manifest(1, "", "", "", "test", files, &[], &[], &test_os())
        };
        let diff = diff_manifests(Some(&manifest(&files)), &manifest(&[]));
        diff.removed.into_iter().map(|f| f.path).collect()
    }

    #[test]
    fn the_system_aliases_stay_without_saved_forwards() {
        let own = "/etc/postfix/xpanel/virtual_aliases";
        assert_eq!(removed_of(&["/etc/aliases", own]), [own]);
    }

    #[test]
    fn the_hosts_file_and_its_cloud_init_template_stay() {
        let own = "/etc/sysctl.d/90-xpanel-forward.conf";
        let template = "/etc/cloud/templates/hosts.debian.tmpl";
        assert_eq!(removed_of(&["/etc/hosts", template, own]), [own]);
    }

    #[test]
    fn the_files_of_a_renamed_account_keep_their_owner_and_no_other_name_changes() {
        let file = |owner: &str, group: &str| OwnedFileEntry {
            path: "/etc/xpanel/accounts/x".to_string(),
            sha256: String::new(),
            mode: 0o640,
            owner: owner.to_string(),
            group: group.to_string(),
            size_bytes: 0,
            logical_owner: "server".to_string(),
            service: "nginx".to_string(),
            dependent_units: Vec::new(),
        };
        let manifest = |files: Vec<OwnedFileEntry>| GenerationManifest {
            schema_version: 1,
            generation_id: 7,
            state_checksum: String::new(),
            files_checksum: String::new(),
            created_at: String::new(),
            actor: String::new(),
            files,
            managed_units: Vec::new(),
            test_results: Vec::new(),
            effects_checksum: None,
            pre_action_hashes: None,
        };
        let before = manifest(vec![file("root", "alice"), file("alice", "alicebob")]);
        let mut changed = before.clone();
        rename_owner_in(&mut changed, "alice", "zoe");
        let after = manifest(vec![file("root", "zoe"), file("zoe", "alicebob")]);
        assert_eq!(changed, after);
        rename_owner_in(&mut changed, "zoe", "alice");
        assert_eq!(changed, before);
    }

    #[test]
    fn a_folder_a_change_empties_goes_only_once_the_change_is_applied() {
        let src = include_str!("reconciler.rs");
        let at = |step: &str| src.find(step).unwrap();
        let refused = at(concat!("return Err(refused_", "change("));
        let emptied = at(concat!("for dir in emptied_", "account_dirs("));
        assert!(refused < emptied);
    }

    #[test]
    fn a_removed_account_leaves_no_folder_and_an_unused_part_folder_goes() {
        let entry = |path: &str| OwnedFileEntry {
            path: path.to_string(),
            sha256: String::new(),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
            size_bytes: 0,
            logical_owner: "server".to_string(),
            service: "nginx".to_string(),
            dependent_units: Vec::new(),
        };
        let ensure = |path: &str| HostAction::EnsureDir {
            path: path.to_string(),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        };
        let removed = [
            entry("/etc/xpanel/accounts/bob/nginx/site.conf"),
            entry("/etc/xpanel/accounts/bob/php-fpm/8.3.conf"),
            entry("/etc/xpanel/accounts/alice/apache/site-a.test.conf"),
            entry("/etc/xpanel/accounts/carol/runtime/caldav.conf"),
            entry("/etc/nginx/conf.d/xpanel-other.conf"),
        ];
        let kept = [entry("/etc/xpanel/accounts/alice/nginx/site.conf")];
        // carol is inactive: her runtime folder is still ensured, so it stays.
        let pre = [
            ensure("/etc/xpanel/accounts"),
            ensure("/etc/xpanel/accounts/carol/runtime"),
        ];
        assert_eq!(
            emptied_account_dirs(&removed, &kept, &pre),
            [
                "/etc/xpanel/accounts/alice/apache",
                "/etc/xpanel/accounts/bob",
            ]
        );
    }

    #[test]
    fn a_file_no_generation_has_is_removed_when_a_web_server_would_read_it() {
        let os = test_os();
        let file = |path: &str| RenderedConfigFile {
            path: path.to_string(),
            content: String::new(),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
        };
        let manifest = |files: &[RenderedConfigFile]| {
            super::build_generation_manifest(1, "", "", "", "test", files, &[], &[], &os)
        };
        let (site, dav, old) = (
            "/etc/xpanel/accounts/alice/nginx/site.conf",
            "/etc/xpanel/accounts/alice/nginx/dav.conf",
            "/etc/xpanel/accounts/gone/apache/site-a.test.conf",
        );
        let found = || vec![site.to_string(), dav.to_string(), old.to_string()];
        let files = [file(site)];
        let previous = manifest(&[file(dav)]);
        // The file only the last generation had is removed as its own.
        assert_eq!(super::strays(found(), Some(&previous), &files), [old]);
        let left = super::strays(found(), None, &files);
        assert_eq!(left, [dav, old]);
        let mut diff = super::diff_manifests(None, &manifest(&files));
        super::remove_strays(&mut diff, left, &os);
        let removed: Vec<&str> = diff.removed.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(removed, [dav, old]);
        assert_eq!(diff.affected_services, ["nginx", "apache"]);
        assert_eq!(
            emptied_account_dirs(&diff.removed, &diff.added, &[]),
            ["/etc/xpanel/accounts/gone"]
        );
    }

    #[test]
    fn a_php_of_the_administrators_own_is_neither_read_nor_removed() {
        let dir = crate::test_dir::TestDir::new("xpanel-own-php");
        let at = dir.join("php");
        let removed = || {
            let mut diff = super::ManifestDiff::default();
            let left = vec![at.display().to_string(), "/etc/xpanel/other".to_owned()];
            super::remove_strays(&mut diff, left, &test_os());
            super::leave_own_php(&mut diff.removed, &at);
            diff.removed.len()
        };
        assert_eq!(removed(), 2, "nothing there");
        std::os::unix::fs::symlink("/usr/bin/php8.3", &at).unwrap();
        assert_eq!(removed(), 1);
    }

    #[test]
    fn obsolete_units_are_stopped_sockets_first() {
        let manifest = |units: &[&str]| GenerationManifest {
            schema_version: 1,
            generation_id: 1,
            state_checksum: String::new(),
            files_checksum: String::new(),
            created_at: String::new(),
            actor: String::new(),
            files: Vec::new(),
            managed_units: units.iter().map(|u| (*u).to_string()).collect(),
            test_results: Vec::new(),
            effects_checksum: None,
            pre_action_hashes: None,
        };
        let on = manifest(&[
            "run-xpanelftp-rw-home.mount",
            "xpanel-ftp-anonymous-auth.service",
            "pure-ftpd.service",
            "xpanel-php-fpm-alice-8.3.service",
            "xpanel-php-fpm-alice-8.3.socket",
        ]);
        let diff = diff_manifests(Some(&on), &manifest(&["pure-ftpd.service"]));
        let stopped: Vec<&str> = diff
            .removed_units
            .iter()
            .map(String::as_str)
            .filter(|u| stops_when_obsolete(u))
            .collect();
        assert_eq!(
            stopped,
            [
                "xpanel-php-fpm-alice-8.3.socket",
                "run-xpanelftp-rw-home.mount",
                "xpanel-ftp-anonymous-auth.service",
                "xpanel-php-fpm-alice-8.3.service"
            ]
        );
        assert!(!stops_when_obsolete("home.mount"));
        assert!(!stops_when_obsolete("run-xpanelftp-rw-home.service"));
    }

    fn test_os() -> SupportedOs {
        SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        }
    }

    #[test]
    fn change_driven_reloads_keep_startup_and_only_reload_affected_services() {
        use xpanel_os::types::ServiceRole;

        let rocky = SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Rocky,
            version_id: "9.5".into(),
            major: 9,
            codename: String::new(),
        };
        for os in [test_os(), rocky] {
            let profile = xpanel_os::profile_for_supported_os(&os).unwrap();
            let apache = profile.service_unit(ServiceRole::Apache);
            let dovecot = profile.service_unit(ServiceRole::Dovecot);
            let file = |path: &str| RenderedConfigFile {
                path: path.into(),
                content: "config".into(),
                mode: 0o640,
                owner: "root".into(),
                group: "root".into(),
            };
            let mut files = vec![
                file("/etc/xpanel/accounts/alice/apache/site-a.test.conf"),
                file("/etc/dovecot/conf.d/90-xpanel.conf"),
                file("/etc/nginx/xpanel.conf"),
            ];
            let manifest = |files: &[RenderedConfigFile]| {
                build_generation_manifest(1, "", "", "", "test", files, &[], &[], &os)
            };
            let previous = manifest(&files);
            let systemd = |verb: &str, unit: &str| HostAction::Systemd {
                verb: verb.to_owned(),
                unit: unit.to_owned(),
            };
            let actions = |apache_changed: bool, mail_changed: bool| {
                let mut actions = vec![systemd("enable", apache), systemd("start", apache)];
                if apache_changed {
                    actions.push(systemd("reload", apache));
                }
                actions.extend([
                    systemd("enable", dovecot),
                    systemd(
                        if mail_changed {
                            "reload-or-restart"
                        } else {
                            "start"
                        },
                        dovecot,
                    ),
                    systemd("reload-or-restart", "postfix"),
                    systemd("reload", "lshttpd"),
                    systemd("stop", apache),
                ]);
                actions
            };
            let mut backups: Vec<_> = previous
                .files
                .iter()
                .map(|file| PreviousFileBackup {
                    path: file.path.clone(),
                    sha256: Some(file.sha256.clone()),
                    existed: true,
                    content: None,
                    mode: file.mode,
                    owner: file.owner.clone(),
                    group: file.group.clone(),
                })
                .collect();
            let selected = |before: Option<&GenerationManifest>,
                            files: &[RenderedConfigFile],
                            backups: &[PreviousFileBackup]| {
                let mut plan = actions(true, true);
                select_service_reloads(
                    &mut plan,
                    &diff_manifests(before, &manifest(files)),
                    backups,
                    &profile,
                );
                plan
            };
            assert_eq!(selected(None, &files, &backups), actions(true, true));
            let before = Some(&previous);
            assert_eq!(selected(before, &files, &backups), actions(false, false));
            files[2].content.push('a');
            assert_eq!(selected(before, &files, &backups), actions(false, false));
            files[1].content.push('b');
            assert_eq!(selected(before, &files, &backups), actions(false, true));
            files[1].content.pop();
            assert_eq!(
                selected(before, &files[1..], &backups),
                actions(true, false)
            );
            let mail = backups
                .iter_mut()
                .find(|f| f.path == files[1].path)
                .unwrap();
            mail.existed = false;
            mail.sha256 = None;
            assert_eq!(selected(before, &files, &backups), actions(false, true));
            backups
                .iter_mut()
                .find(|f| f.path == files[0].path)
                .unwrap()
                .sha256 = Some("edited".into());
            assert_eq!(selected(before, &files, &backups), actions(true, true));
        }
    }

    #[test]
    fn the_spam_filter_reloads_for_its_own_files_and_restarts_for_its_startup_settings() {
        let os = test_os();
        let profile = xpanel_os::profile_for_supported_os(&os).unwrap();
        let file = |path: &str, content: &str| RenderedConfigFile {
            path: path.into(),
            content: content.into(),
            mode: 0o644,
            owner: "root".into(),
            group: "root".into(),
        };
        let files = |rules: &str, workers: &str, zone: &str| {
            [
                file(xpanel_os::mail_policy::RSPAMD_SETTINGS, rules),
                file(xpanel_os::mail_policy::RSPAMD_WORKER, workers),
                file("/etc/nginx/xpanel.conf", zone),
            ]
        };
        let manifest = |files: &[RenderedConfigFile]| {
            build_generation_manifest(1, "", "", "", "test", files, &[], &[], &os)
        };
        let before = manifest(&files("a", "a", "a"));
        let verb_for = |now: [RenderedConfigFile; 3]| {
            let candidate = manifest(&now);
            let live: Vec<_> = before
                .files
                .iter()
                .map(|f| PreviousFileBackup {
                    path: f.path.clone(),
                    sha256: Some(f.sha256.clone()),
                    existed: true,
                    content: None,
                    mode: f.mode,
                    owner: f.owner.clone(),
                    group: f.group.clone(),
                })
                .collect();
            let mut plan = vec![HostAction::Systemd {
                verb: "try-restart".into(),
                unit: "rspamd.service".into(),
            }];
            let diff = diff_manifests(Some(&before), &candidate);
            select_service_reloads(&mut plan, &diff, &live, &profile);
            plan.pop().map(|action| match action {
                HostAction::Systemd { verb, .. } => verb,
                other => panic!("{other:?}"),
            })
        };
        assert_eq!(verb_for(files("a", "a", "b")), None);
        assert_eq!(
            verb_for(files("b", "a", "a")).as_deref(),
            Some("try-reload-or-restart")
        );
        assert_eq!(
            verb_for(files("a", "b", "a")).as_deref(),
            Some("try-restart")
        );
    }

    #[test]
    fn compile_generation_renders_cron_and_copies_rust_host_binaries() {
        let dir = crate::test_dir::TestDir::new("xpanel-rec-test");
        let bin_dir = dir.join("bin");
        let state_root = dir.join("state");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&state_root).unwrap();
        fs::write(bin_dir.join("xpanel-boxtrapper"), b"\x7fELF").unwrap();
        fs::write(bin_dir.join("xpanel-list-gate"), b"\x7fELF").unwrap();
        fs::write(bin_dir.join("xpanel-host-task"), b"\x7fELF").unwrap();
        let mailto = state_root.join("server/cron/mailto");
        fs::create_dir_all(&mailto).unwrap();
        fs::write(
            mailto.join("11111111-1111-4111-8111-111111111111.json"),
            r#"{"mailto":"ops@example.test","mode":"always"}"#,
        )
        .unwrap();

        let snap = StateSnapshot {
            accounts: vec![AccountRecord {
                account: Account {
                    id: "11111111-1111-4111-8111-111111111111".to_string(),
                    username: "alice".to_string(),
                    uid: 1001,
                    gid: 1001,
                    home: "/home/alice".to_string(),
                    primary_domain: "alice.example.test".to_string(),
                    plan_id: "p1".to_string(),
                    owner_id: None,
                    status: AccountStatus::Active,
                    suspend_reason: None,
                    contact_email: "alice@example.test".to_string(),
                    ipv4: "192.0.2.10".to_string(),
                    ipv6: None,
                    shell: ShellAccess::None,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                },
                extra: ExtendedAccountFields::default(),
            }],
            cron_jobs: vec![CronJobRecord {
                id: "22222222-2222-4222-8222-222222222222".to_string(),
                account_id: "11111111-1111-4111-8111-111111111111".to_string(),
                schedule: "0 * * * *".to_string(),
                command: "/usr/bin/true".to_string(),
                comment: String::new(),
                enabled: true,
                max_runtime_sec: None,
            }],
            ..Default::default()
        };

        let compiled = compile_desired_generation_for_root(
            &snap,
            &test_os(),
            Some(&state_root),
            Some(&bin_dir),
        )
        .expect("compile_desired_generation_for_root");
        assert!(compiled.pre_actions.iter().any(|a| matches!(
            a,
            HostAction::EnsureDir { path, mode: 0o755, owner, .. }
                if path == super::HOOKS_DIRECTORY && owner == "root"
        )));
        let service = compiled
            .files
            .iter()
            .find(|f| {
                f.path == "/etc/systemd/system/xpanel-cron-alice-22222222-2222-4222-8222-222222222222.service"
            })
            .unwrap();
        // A job runs in the account's own slice and sees no other home.
        for line in [
            "Slice=xpanel-1001.slice",
            "ProtectHome=tmpfs",
            "PrivateTmp=yes",
        ] {
            assert!(service.content.lines().any(|l| l == line), "{line}");
        }
        assert!(!service.content.contains("/usr/bin/true"));
        let command = compiled
            .files
            .iter()
            .find(|f| {
                f.path
                    .ends_with("/accounts/alice/cron/22222222-2222-4222-8222-222222222222.command")
            })
            .unwrap();
        assert_eq!((command.mode, command.group.as_str()), (0o640, "alice"));
        // The address stays in a file only root reads, beside the unit that mails the run.
        assert!(service.content.contains(
            "\nOnSuccess=xpanel-cron-notify@alice:22222222-2222-4222-8222-222222222222.service\n"
        ));
        assert!(!service.content.contains("ops@example.test"));
        assert!(compiled.files.iter().any(|f| {
            f.path == "/etc/xpanel/accounts/alice/runtime/cron-mail.conf"
                && f.content == "MAILTO=ops@example.test\n"
                && f.mode == 0o600
        }));
        assert!(
            compiled
                .files
                .iter()
                .any(|f| f.path == "/etc/systemd/system/xpanel-cron-notify@.service")
        );
        assert!(compiled.files.iter().any(|f| {
            f.path == "/etc/systemd/system/xpanel-cron-alice-22222222-2222-4222-8222-222222222222.timer"
        }));
        assert!(compiled.pre_actions.iter().any(|a| matches!(
            a,
            HostAction::CopyFile { path, mode, owner, group, .. }
            if path == HOST_TASK_PROGRAM && *mode == 0o755 && owner == "root" && group == "root"
        )));
        assert!(compiled.pre_actions.iter().any(|a| matches!(
            a,
            HostAction::CopyFile { path, mode, .. }
            if path == crate::mail_ops::BOXTRAPPER_PROGRAM && *mode == 0o755
        )));
        assert!(compiled.pre_actions.iter().any(|a| matches!(
            a,
            HostAction::CopyFile { path, mode, .. }
            if path == crate::mail_ops::LIST_GATE_PROGRAM && *mode == 0o755
        )));

        // A suspension ends the run that is under way; switching the job off lets it finish.
        let unit = "xpanel-cron-alice-22222222-2222-4222-8222-222222222222.service";
        let ends_the_run = |status: AccountStatus, enabled: bool| {
            let mut snap = snap.clone();
            snap.accounts[0].account.status = status;
            snap.cron_jobs[0].enabled = enabled;
            compile_desired_generation_for_root(&snap, &test_os(), None, Some(&bin_dir))
                .unwrap()
                .post_actions
                .iter()
                .any(|a| matches!(a, HostAction::Systemd { verb, unit: u } if verb == "stop" && u == unit))
        };
        assert!(ends_the_run(AccountStatus::Suspended, true));
        assert!(!ends_the_run(AccountStatus::Active, false));
        assert!(!ends_the_run(AccountStatus::Active, true));

        // A task starts on its timer, but not while the account waits for its files.
        let starts = || {
            let bin = Some(bin_dir.as_path());
            compile_desired_generation_for_root(&snap, &test_os(), Some(&state_root), bin)
                .unwrap()
                .post_actions
                .iter()
                .any(|a| matches!(a, HostAction::Systemd { verb, unit } if verb == "start" && unit.starts_with("xpanel-cron-alice-")))
        };
        assert!(starts());
        let store = xpanel_state::StateStore::from_root(&state_root);
        let waits = xpanel_state::paths::account_setting(
            "alice",
            xpanel_state::paths::AccountSetting::AwaitsFiles,
        );
        fs::create_dir_all(state_root.join(&waits).parent().unwrap()).unwrap();
        fs::write(state_root.join(&waits), "{}").unwrap();
        assert!(!starts());
        assert!(store.release_tasks("alice").unwrap());
        assert!(!store.release_tasks("alice").unwrap());
        assert!(starts());
    }

    #[test]
    fn a_backend_port_the_panel_uses_is_refused_not_left_out() {
        let compile = |port: u16| {
            let snap: StateSnapshot = serde_json::from_value(serde_json::json!({
                "server": { "settings": {
                    "hostname": "srv.example.test", "engine": "apache", "apacheMpm": "itk", "backendPort": port,
                } },
            }))
            .unwrap();
            compile_desired_generation_for_root(&snap, &test_os(), None, None)
        };
        let base = "/etc/apache2/sites-enabled/000-xpanel-base.conf";
        let files = compile(8080).unwrap().files;
        let base = files.iter().find(|f| f.path == base).unwrap();
        assert!(base.content.contains("\nListen 127.0.0.1:8080\n"));
        let refused = compile(12083).expect_err("refused");
        assert!(refused.message.contains("collides"), "{}", refused.message);
    }

    #[test]
    fn compile_full_generation_produces_web_fpm_mail_ftp_dns_db_dav_and_hardening() {
        use crate::ports::{
            CertificateRecord, DatabaseGrantEntry, DatabaseRecord, DatabaseUserRecord,
            DnsRecordEntry, DnsZoneRecord, DomainPhpConfig, DomainRecord, FeatureListRecord,
            PlanRecord, ServerRecord, ServerSettingsRecord, ServiceCapabilities, ServiceUserRecord,
        };
        use std::collections::BTreeMap;
        use xpanel_core::{
            ApacheMpm, DomainKind, Engine, Limit, PhpHandler, PlanCaps, ResourceLimits, SiteType,
        };
        use xpanel_os::CertificateSource;

        let acc_a_id = "11111111-1111-4111-8111-111111111111".to_string();
        let acc_b_id = "22222222-2222-4222-8222-222222222222".to_string();
        let plan_id = "33333333-3333-4333-8333-333333333333".to_string();
        let fl_id = "44444444-4444-4444-8444-444444444444".to_string();
        let dom_a_id = "55555555-5555-4555-8555-555555555555".to_string();
        let dom_b_id = "66666666-6666-4666-8666-666666666666".to_string();
        let cert_id = "77777777-7777-4777-8777-777777777777".to_string();
        let db_id = "88888888-8888-4888-8888-888888888888".to_string();

        let make_account =
            |id: &str, user: &str, uid: u32, dom: &str, owner: Option<&str>| AccountRecord {
                account: Account {
                    id: id.to_string(),
                    username: user.to_string(),
                    uid,
                    gid: uid,
                    home: format!("/home/{user}"),
                    primary_domain: dom.to_string(),
                    plan_id: plan_id.clone(),
                    owner_id: owner.map(str::to_string),
                    status: AccountStatus::Active,
                    suspend_reason: None,
                    contact_email: format!("{user}@{dom}"),
                    ipv4: "192.0.2.10".to_string(),
                    ipv6: None,
                    shell: ShellAccess::Jailed,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                },
                extra: ExtendedAccountFields::default(),
            };

        let acc_a_id_routing = acc_a_id.clone();
        let snap = StateSnapshot {
            server: Some(ServerRecord {
                settings: ServerSettingsRecord {
                    hostname: "srv.example.test".to_string(),
                    nameservers: vec![
                        "ns1.example.test".to_string(),
                        "ns2.example.test".to_string(),
                    ],
                    admin_email: Some("ops@example.test".to_string()),
                    engine: Engine::Apache,
                    apache_mpm: ApacheMpm::Itk,
                    panel_port: 2087,
                    ssh_port: 22,
                    nginx: None,
                    apache: None,
                    backend_port: 8080,
                    backend_tls_port: 8443,
                    default_site: None,
                    default_php_version: Some("8.3".to_string()),
                    php_function_exceptions: Vec::new(),
                    php_ini: BTreeMap::from([(
                        "8.3".to_string(),
                        BTreeMap::from([("memory_limit".to_string(), "256M".to_string())]),
                    )]),
                    php_pool_defaults: Some(xpanel_os::FpmSettings {
                        mode: xpanel_core::FpmMode::Dynamic,
                        max_children: 8,
                        start_servers: 2,
                        min_spare_servers: 1,
                        max_spare_servers: 4,
                        max_requests: 1000,
                        process_idle_timeout_sec: 20,
                    }),
                    web: Some(xpanel_os::ServerWebSettings {
                        client_max_body_mb: 64,
                        ..Default::default()
                    }),
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                    host_tuning: None,
                },
            }),
            plans: vec![PlanRecord {
                id: plan_id.clone(),
                name: "Standard".to_string(),
                owner_id: None,
                feature_list_id: fl_id.clone(),
                resources: ResourceLimits {
                    disk_mb: Limit::Bounded(4096),
                    bandwidth_mb_month: Limit::Bounded(40960),
                    io_read_bps: Limit::Unlimited,
                    io_write_bps: Limit::Unlimited,
                    io_read_iops: Limit::Unlimited,
                    io_write_iops: Limit::Unlimited,
                    memory_mb: Limit::Bounded(1024),
                    max_processes: Limit::Bounded(64),
                    cpu_percent: Limit::Bounded(200),
                },
                caps: PlanCaps {
                    addon_domains: Limit::Bounded(5),
                    alias_domains: Limit::Bounded(5),
                    subdomains: Limit::Bounded(10),
                    mailboxes: Limit::Bounded(10),
                    forwarders: Limit::Bounded(10),
                    mailing_lists: Limit::Bounded(2),
                    ftp_accounts: Limit::Bounded(5),
                    databases: Limit::Bounded(5),
                    php_workers: Limit::Bounded(4),
                },
                enforce_bandwidth: true,
                shell: Some(ShellAccess::Jailed),
            }],
            feature_lists: vec![FeatureListRecord {
                id: fl_id,
                name: "default".to_string(),
                owner_id: None,
                disabled: Vec::new(),
            }],
            accounts: vec![
                make_account(&acc_a_id, "alice", 20003, "alice.example.test", None),
                AccountRecord {
                    extra: ExtendedAccountFields {
                        limits: serde_json::from_value(serde_json::json!({ "caps": { "phpWorkers": 6 } }))
                            .expect("limits"),
                        ..Default::default()
                    },
                    ..make_account(
                        &acc_b_id,
                        "bob",
                        20004,
                        "bob.example.test",
                        Some("99999999-9999-4999-8999-999999999999"),
                    )
                },
            ],
            domains: vec![
                DomainRecord {
                    id: dom_a_id,
                    account_id: acc_a_id.clone(),
                    name: "alice.example.test".to_string(),
                    kind: DomainKind::Primary,
                    parent_id: None,
                    doc_root: "/home/alice/public_html".to_string(),
                    site_type: SiteType::Php,
                    upstream: None,
                    redirect: None,
                    php: Some(DomainPhpConfig {
                        handler: PhpHandler::Fpm,
                        version: "8.3".to_string(),
                        fpm: xpanel_os::FpmSettings::default(),
                        ini: BTreeMap::from([(
                            "upload_max_filesize".to_string(),
                            "32M".to_string(),
                        )]),
                        disabled_functions: Vec::new(),
                        slow_log_seconds: None,
                    }),
                    wildcard: false,
                    wildcard_doc_root: None,
                    certificate_id: Some(cert_id.clone()),
                    suspended: false,
                    expires_at: None,
                    path_quota_mb: None,
                    index_files: None,
                    ipv4: None,
                    ipv6: None,
                    proxy: None,
                    force_https: None,
                    site: None,
                },
                DomainRecord {
                    id: dom_b_id,
                    account_id: acc_b_id.clone(),
                    name: "bob.example.test".to_string(),
                    kind: DomainKind::Primary,
                    parent_id: None,
                    doc_root: "/home/bob/public_html".to_string(),
                    site_type: SiteType::Php,
                    upstream: None,
                    redirect: None,
                    php: Some(DomainPhpConfig {
                        handler: PhpHandler::Fpm,
                        version: "8.3".to_string(),
                        fpm: xpanel_os::FpmSettings::default(),
                        ini: BTreeMap::from([(
                            "post_max_size".to_string(),
                            "512M".to_string(),
                        )]),
                        disabled_functions: Vec::new(),
                        slow_log_seconds: None,
                    }),
                    wildcard: false,
                    wildcard_doc_root: None,
                    certificate_id: None,
                    suspended: false,
                    expires_at: None,
                    path_quota_mb: None,
                    index_files: None,
                    ipv4: None,
                    ipv6: None,
                    proxy: None,
                    force_https: None,
                    site: None,
                },
            ],
            certificates: vec![CertificateRecord {
                id: cert_id,
                account_id: Some(acc_a_id.clone()),
                names: vec!["alice.example.test".to_string()],
                source: None,
                challenge: None,
                not_after: "2027-01-01T00:00:00Z".to_string(),
                auto_renew: Some(true),
                cert_path: None,
                key_path: None,
                fingerprint_sha256: None,
            }],
            service_users: vec![ServiceUserRecord {
                mail_access: Default::default(),
                id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
                account_id: acc_a_id.clone(),
                login: "info@alice.example.test".to_string(),
                local_part: Some("info".to_string()),
                domain_id: None,
                services: ServiceCapabilities {
                    email: true,
                    ftp: true,
                    webdisk: true,
                },
                mail_quota_mb: Some(Limit::Bounded(512)),
                ftp_dir: Some("public_html".to_string()),
                webdisk_read_only: None,
                ftp_login: None,
                password_hash: Some(
                    "{ARGON2ID}$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_string(),
                ),
            }],
            databases: vec![DatabaseRecord {
                id: db_id.clone(),
                account_id: acc_a_id.clone(),
                name: "alice_app".to_string(),
                engine: "mariadb".to_string(),
                trashed_at: None,
                snapshot_schedule: None,
            }],
            database_users: vec![DatabaseUserRecord {
                id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".to_string(),
                account_id: acc_a_id,
                name: "alice_u".to_string(),
                engine: "mariadb".to_string(),
                auth_plugin: Some("mysql_native_password".to_string()),
                auth_string: Some("*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19".to_string()),
                grants: vec![DatabaseGrantEntry {
                    database_id: db_id,
                    privileges: vec!["ALL".to_string()],
                }],
            }],
            zones: vec![DnsZoneRecord {
                id: "cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_string(),
                account_id: None,
                name: "alice.example.test".to_string(),
                serial: 2026121501,
                records: vec![DnsRecordEntry {
                    id: None,
                    name: "@".to_string(),
                    record_type: "A".to_string(),
                    content: "192.0.2.10".to_string(),
                    ttl: 3600,
                    priority: None,
                }],
            }],
            mail_routing: Some(serde_json::json!({
                "forwarders": [
                    {"id": "f1", "accountId": acc_a_id_routing, "sourceAddress": "sales@alice.example.test", "destinations": ["x@remote.test"]},
                    {"id": "f2", "accountId": acc_a_id_routing, "sourceAddress": "spy@bob.example.test", "destinations": ["x@remote.test"]}
                ],
                "domainForwarders": [],
                "defaultAddresses": [{"accountId": acc_a_id_routing, "domain": "alice.example.test", "kind": "discard"}],
                "filters": [{"id": "flt", "accountId": acc_a_id_routing, "scope": "mailbox", "mailbox": "info@alice.example.test",
                    "name": "boss", "priority": 1, "enabled": true, "matchAll": true,
                    "conditions": [{"field": "from", "comparator": "is", "value": "boss@x.test"}],
                    "actions": [{"type": "fileinto", "target": "Boss"}]}],
                "vacations": [],
                "autoresponders": [{"id": "ar", "accountId": acc_a_id_routing, "address": "help@alice.example.test", "enabled": true,
                    "subject": "Thanks", "body": "We got it", "replyIntervalHours": 24}],
                "mailingLists": [
                    {"id": "l1", "accountId": acc_a_id_routing, "address": "team@alice.example.test", "domain": "alice.example.test",
                        "members": ["a@remote.test", "b@remote.test"], "moderation": "open"},
                    {"id": "l2", "accountId": acc_a_id_routing, "address": "board@alice.example.test", "domain": "alice.example.test",
                        "members": ["c@remote.test"], "moderation": "moderated", "policy": {"moderators": ["mod@remote.test"]}},
                    {"id": "l3", "accountId": acc_a_id_routing, "address": "spy@bob.example.test", "domain": "bob.example.test",
                        "members": ["x@remote.test"], "moderation": "open"}
                ],
                "spamPolicies": [
                    {"scope": "account", "accountId": acc_a_id_routing, "enabled": true, "rewriteSubjectScore": 6.0,
                        "addHeaderScore": 5.0, "greylistScore": 4.0, "rejectScore": 15.0, "spamBoxEnabled": true,
                        "autoDeleteSpam": false, "autoDeleteScore": 12.0, "allowlist": [], "blocklist": ["bad@x.test"]},
                    {"scope": "mailbox", "mailbox": "info@alice.example.test",
                        "ownerAuthority": {"accountId": acc_a_id_routing, "serviceUserId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"},
                        "inherit": false, "enabled": true, "addHeaderScore": 5, "spamBoxEnabled": false,
                        "autoDeleteScore": 10, "allowlist": [], "blocklist": []}
                ]
            })),
            runtimes: BTreeMap::from([(
                "11111111-1111-4111-8111-111111111111".to_string(),
                serde_json::from_value(serde_json::json!({
                    "apps": [
                        { "name": "blog", "runtime": "python", "root": "apps/blog", "startup": "app.py",
                          "domainId": "55555555-5555-4555-8555-555555555555", "path": "/blog", "env": {},
                          "enabled": true, "updatedAt": "2026-12-16T00:00:00Z" },
                        { "name": "api", "runtime": "go", "root": "srv", "startup": "api", "domainId": null,
                          "path": "/", "env": {}, "enabled": true, "updatedAt": "2026-12-16T00:00:00Z",
                          "project": { "port": 20005, "openPort": true, "jdk": null, "javaBinary": null, "command": null } }
                    ]
                }))
                .unwrap(),
            )]),
            ..Default::default()
        };

        // Alice's IP Blocker list is refused by her sites only.
        let state_root = crate::test_dir::TestDir::new("xpanel-edge-test");
        let extras = state_root.join(xpanel_state::paths::account_setting(
            "alice",
            xpanel_state::paths::AccountSetting::WebExtras,
        ));
        fs::create_dir_all(extras.parent().unwrap()).unwrap();
        fs::write(extras, r#"{"ipBlocker":["203.0.113.0/24","2001:db8::7"]}"#).unwrap();
        // The saved WAF: server lists and limits for every site, and Alice's ModSecurity switch.
        fs::create_dir_all(state_root.join("server")).unwrap();
        fs::write(
            state_root.join("server/sec-waf.json"),
            r#"{"version":1,"updatedAt":"2026-12-16T00:00:00Z","policy":{"requestsPerSecond":20,"burst":40,"deniedResponse":444,"denyIps":["198.51.100.0/24"],"denyPaths":["^/wp-login\\.php$"],"denyUserAgents":["sqlmap"],"modsecurity":true}}"#,
        )
        .unwrap();
        fs::write(
            state_root.join("server/sec-waf-sites.json"),
            r#"{"version":1,"updatedAt":"2026-12-16T00:00:00Z","policy":{"sites":{"alice.example.test":{"accountId":"11111111-1111-4111-8111-111111111111","modsecurity":false}}}}"#,
        )
        .unwrap();
        let compiled =
            compile_desired_generation_for_root(&snap, &test_os(), Some(&state_root), None);
        let compiled = compiled.expect("compile_desired_generation_for_root");
        let site = |user: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == format!("/etc/xpanel/accounts/{user}/nginx/site.conf"))
                .map(|f| f.content.clone())
                .unwrap_or_default()
        };
        assert!(
            site("alice").contains("deny 203.0.113.0/24;"),
            "{}",
            site("alice")
        );
        assert!(site("alice").contains("deny 2001:db8::7;"));
        assert!(!site("bob").is_empty() && !site("bob").contains("deny 203.0.113.0/24;"));
        // The WAF reaches nginx: lists in the main file, the deny response and limits per site.
        let main = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/nginx/nginx.conf")
            .expect("nginx main");
        assert!(main.content.contains("# xPanel WAF: server-wide lists"));
        // The http-level log (the management listeners) keeps the path, never the query.
        let main_lines: Vec<&str> = main.content.lines().map(str::trim).collect();
        assert!(main_lines.windows(2).any(|w| w
            == [
                "map $request_uri $xpanel_request_path {",
                "\"~^(?<xpanel_path>[^?]*)\" $xpanel_path;"
            ]));
        assert!(main.content.contains("\"uri\":\"$xpanel_request_path\""));
        assert!(
            main.content
                .contains("access_log /var/log/xpanel/nginx/access.log xpanel_panel;")
        );
        assert!(
            main.content
                .contains("error_log /var/log/xpanel/nginx/error.log warn;")
        );
        let default_site = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/nginx/conf.d/000-xpanel-default.conf")
            .expect("default site");
        assert!(
            default_site
                .content
                .contains("access_log /var/log/xpanel/nginx/default.access.log xpanel_metrics;")
        );
        // The server's own name is the default site's until an account hosts it.
        assert!(
            default_site
                .content
                .contains("server_name _ srv.example.test;")
        );
        let mut own_name = snap.clone();
        own_name.server.as_mut().unwrap().settings.hostname = "alice.example.test".to_owned();
        let compiled_own =
            compile_desired_generation_for_root(&own_name, &test_os(), Some(&state_root), None)
                .expect("a site named as the server");
        let content = |path: &str| {
            compiled_own
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.clone())
                .unwrap_or_default()
        };
        let default = content("/etc/nginx/conf.d/000-xpanel-default.conf");
        assert!(default.contains("server_name _;"), "{default}");
        // A site an in-place conversion has not brought yet is asked for again later.
        assert!(
            default.contains(
                "if (-f /etc/nginx/xpanel-converting) { set $xpanel_retry 120; return 503; }"
            ) && default.contains("add_header Retry-After $xpanel_retry always;"),
            "{default}"
        );
        assert!(
            content("/etc/xpanel/accounts/alice/nginx/site.conf")
                .contains("server_name alice.example.test")
        );
        // mpm-itk lets each child drop to Apache's own user before it serves an account.
        let mpm = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/apache2/sites-enabled/000-xpanel-mpm.conf")
            .expect("mpm file");
        match xpanel_state::lookup_passwd_owner("www-data") {
            Some((uid, gid)) => {
                assert!(mpm.content.contains(&format!("LimitUIDRange {uid} 60000")));
                assert!(mpm.content.contains(&format!("LimitGIDRange {gid} 60000")));
            }
            None => assert!(!mpm.content.contains("LimitUIDRange")),
        }
        // Apache reloads with each release, so it runs the panel's module of that release.
        let release = format!("# Release {}\n", xpanel_os::panel_release::version());
        assert!(
            compiled
                .files
                .iter()
                .any(|f| f.path.starts_with("/etc/apache2/") && f.content.contains(&release))
        );
        assert!(main.content.contains("198.51.100.0/24 1;"));
        assert!(main.content.contains("sqlmap"));
        // The place that takes a sign-in form has a limit of its own, which is no upload limit.
        let limits_uploads = |text: &str| {
            (text.replace("client_max_body_size 1k;", "")).contains("client_max_body_size")
        };
        for user in ["alice", "bob"] {
            assert!(site(user).contains("if ($xpanel_waf_deny_ip) { return 444; }"));
            assert!(!limits_uploads(&site(user)));
            assert!(site(user).contains("burst=40 nodelay;"));
        }
        assert!(
            compiled
                .tests
                .iter()
                .any(|t| t.argv.iter().any(|a| a == "-t") && t.argv[0].ends_with("nginx"))
        );
        // One upload limit: nginx holds it once, and every pool both PHP sizes within it.
        assert_eq!(main.content.matches("client_max_body_size").count(), 1);
        assert!(main.content.contains("client_max_body_size 64m;"));
        let elsewhere = compiled.files.iter().filter(|f| {
            f.path != main.path && f.path.contains("nginx") && limits_uploads(&f.content)
        });
        assert_eq!(
            elsewhere.map(|f| &f.path).collect::<Vec<_>>(),
            Vec::<&String>::new()
        );
        for (user, upload, post) in [("alice", "32M", "64M"), ("bob", "64M", "64M")] {
            let path = format!("/etc/xpanel/accounts/{user}/php-fpm/8.3.pool.conf");
            let pool = &compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .unwrap()
                .content;
            for (key, value) in [("upload_max_filesize", upload), ("post_max_size", post)] {
                assert_eq!(pool.matches(key).count(), 1, "{pool}");
                assert!(
                    pool.contains(&format!("php_value[{key}] = {value}\n")),
                    "{pool}"
                );
            }
        }
        // ModSecurity is rendered only where the nginx module and an engine config exist.
        let paths = crate::waf::modsec_paths(xpanel_core::OsFamily::Debian);
        let present = |p: &str| std::path::Path::new(p).is_file();
        let engine = paths.engine_conf.iter().any(|p| present(p));
        let gated = !(present(paths.nginx_module) && engine);
        assert_eq!(main.content.contains("modsecurity_rules_file"), !gated);
        assert_eq!(
            compiled
                .files
                .iter()
                .any(|f| f.path == xpanel_os::web::MODSEC_MAIN_PATH),
            !gated
        );
        assert!(!site("alice").contains("modsecurity on;"));
        assert_eq!(site("bob").contains("modsecurity on;"), !gated);
        // The server pool defaults and php.ini values reach every pool that inherits them.
        let pool = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf")
            .expect("alice pool");
        // The plan caps PHP workers at 4, below the server default of 8.
        assert!(pool.content.contains("pm = dynamic\npm.max_children = 4\n"));
        // Bob's own limit of 6 stands over the plan's.
        let bob = "/etc/xpanel/accounts/bob/php-fpm/8.3.pool.conf";
        let bob = compiled.files.iter().find(|f| f.path == bob);
        let bob = &bob.expect("bob pool").content;
        assert!(bob.contains("pm.max_children = 6\n"), "{bob}");
        assert!(pool.content.contains("pm.max_requests = 1000\n"));
        assert!(pool.content.contains("php_value[memory_limit] = 256M\n"));
        assert!(compiled.tests.iter().any(|t| {
            t.argv.starts_with(&[
                "/usr/sbin/runuser".to_string(),
                "-u".to_string(),
                "alice".to_string(),
                "--".to_string(),
                "/usr/sbin/php-fpm8.3".to_string(),
            ]) && t.argv.iter().any(|a| a == "--test")
                && t.argv
                    .iter()
                    .any(|a| a == "/etc/xpanel/accounts/alice/php-fpm/8.3.conf")
        }));
        let map = |name: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == format!("/etc/postfix/xpanel/{name}"))
                .map(|f| f.content.clone())
                .unwrap_or_default()
        };
        // A forwarder reaches Postfix; one for another account's domain never does.
        assert!(map("virtual_aliases").contains("sales@alice.example.test\tx@remote.test"));
        assert!(!map("virtual_aliases").contains("spy@bob.example.test"));
        // The discard default keeps the mailbox reachable and sends unknown addresses nowhere.
        assert!(
            map("virtual_aliases").contains("info@alice.example.test\tinfo@alice.example.test")
        );
        assert!(
            map("virtual_aliases").contains("@alice.example.test\tdiscard@xpanel-discard.invalid")
        );
        assert!(map("transport").contains("xpanel-discard.invalid\tdiscard:default-address"));
        assert!(!map("recipient_access").contains("alice.example.test\t550"));
        // The mailbox's filters become its active Sieve script, owned by the account and checked by sievec.
        let sieve = compiled
            .files
            .iter()
            .find(|f| f.path == "/home/alice/mail/alice.example.test/info/.dovecot.sieve")
            .expect("mailbox sieve script");
        assert!(
            sieve.content.contains("fileinto :create \"Boss\"")
                && sieve.owner == "alice"
                && sieve.mode == 0o600
        );
        // sievec compiles a root-owned copy in a root-only directory, never the account's file
        let copy = compiled
            .files
            .iter()
            .find(|f| f.path == "/var/lib/xpanel/sieve-check/info@alice.example.test.sieve")
            .expect("root-owned script copy");
        assert!(copy.owner == "root" && copy.content == sieve.content);
        assert!(compiled.tests.iter().any(|t| {
            t.argv.last().map(String::as_str) == Some("/var/lib/xpanel/sieve-check")
                && !t
                    .argv
                    .iter()
                    .any(|a| a.starts_with("/home") || a == "/dev/null")
        }));
        // The address autoresponder answers through a hidden user that takes no mail from outside.
        let target = map("virtual_aliases")
            .lines()
            .find_map(|l| {
                l.strip_prefix("help@alice.example.test\t")
                    .map(str::to_owned)
            })
            .expect("autoresponder alias");
        let (local, domain) = target.split_once('@').unwrap();
        assert!(domain.ends_with(".autoreply.xpanel.invalid"));
        assert!(map("virtual_mailboxes").contains(&format!("{target}\tOK")));
        assert!(map("recipient_access").contains(&format!("{domain}\t550")));
        let hidden = compiled
            .files
            .iter()
            .find(|f| f.path == format!("/home/alice/mail/{domain}/{local}/.dovecot.sieve"))
            .expect("hidden user script");
        assert!(
            hidden.content.contains("vacation") && hidden.content.trim_end().ends_with("discard;")
        );
        assert!(compiled.files.iter().any(|f| f.path
            == format!("/etc/dovecot/xpanel/domains/{domain}.passwd")
            && f.content.contains("nologin")));
        // An open list fans out through the alias map; a list of another account's domain never
        // reaches Postfix, and a moderated list is left out while this host cannot run its gate.
        assert!(
            map("virtual_aliases").contains("team@alice.example.test\ta@remote.test,b@remote.test")
        );
        assert!(map("sender_logins").contains("team@alice.example.test\tinfo@alice.example.test"));
        assert!(!map("virtual_aliases").contains("spy@bob.example.test"));
        if !crate::mail_ops::sieve_execute_host_ready() {
            assert!(!map("virtual_aliases").contains("board@alice.example.test"));
        }

        // The mailbox spam policy runs before the mailbox's own filters, readable by its account
        // only, and is compiled into the root-owned tree.
        let policy = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/dovecot/xpanel/sieve/alice.example.test/info.sieve")
            .expect("mailbox spam policy script");
        assert_eq!(
            (policy.owner.as_str(), policy.group.as_str(), policy.mode),
            ("root", "alice", 0o640)
        );
        assert!(
            policy
                .content
                .contains("if address :all :is \"from\" [\"bad@x.test\"] {")
        );
        assert!(
            policy
                .content
                .contains("if header :contains \"X-Spam-Level\" \"**********\" {")
        );
        assert!(
            !policy.content.contains("X-Spam-Flag"),
            "{}",
            policy.content
        );
        assert!(compiled.post_actions.iter().any(|a| matches!(a, HostAction::Exec { argv, .. }
            if argv == &["/usr/bin/sievec", "/etc/dovecot/xpanel/sieve/alice.example.test/info.sieve"])));

        // Plus addressing saved by the mailbox joins its policy after the spam rules; settings
        // saved under another service user of the same address stay out.
        let root = crate::test_dir::TestDir::new("xpanel-plus-test");
        let settings =
            crate::mail_ops::mailbox_state_dir(&root, &acc_a_id_routing, "info@alice.example.test");
        if settings.starts_with(&root) {
            std::fs::create_dir_all(&settings).unwrap();
            let save = |service_user: &str| {
                std::fs::write(
                    settings.join("mailbox-settings.json"),
                    serde_json::json!({ "plusFolders": "existing",
                        "ownerAuthority": { "accountId": acc_a_id_routing, "serviceUserId": service_user } })
                    .to_string(),
                )
                .unwrap();
            };
            let os_prof = xpanel_os::profiles::profile_for_supported_os(&test_os()).unwrap();
            let files_with = |root: &std::path::Path| {
                let (mut files, mut pre, mut post, mut tests) =
                    (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                crate::compiler::compile_mail_stack(
                    &snap,
                    Some(root),
                    None,
                    &os_prof,
                    false,
                    false,
                    false,
                    &mut files,
                    &mut pre,
                    &mut post,
                    &mut tests,
                    &[],
                )
                .unwrap();
                files
            };
            let text = |files: &[crate::reconciler::RenderedConfigFile], path: &str| {
                files
                    .iter()
                    .find(|f| f.path == path)
                    .unwrap()
                    .content
                    .clone()
            };
            let policy_with = |root: &std::path::Path| {
                text(
                    &files_with(root),
                    "/etc/dovecot/xpanel/sieve/alice.example.test/info.sieve",
                )
            };
            save("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
            let plus = policy_with(&root);
            let tag = plus
                .find("if envelope :detail :regex \"to\"")
                .expect("plus addressing rule");
            assert!(
                plus.contains("\"subaddress\"") && plus.contains("if mailboxexists \"${tag}\" {")
            );
            assert!(plus.find("bad@x.test").unwrap() < tag);
            save("dddddddd-dddd-4ddd-8ddd-dddddddddddd");
            assert!(!policy_with(&root).contains("subaddress"));

            // A domain whose mail another server keeps: this one delivers none of it, and its
            // mailboxes sign in and send as before.
            let routed = root
                .join("server")
                .join(xpanel_os::mail_policy::section_path("routing"));
            std::fs::create_dir_all(routed.parent().unwrap()).unwrap();
            for mode in ["remote", "backup"] {
                std::fs::write(
                    &routed,
                    serde_json::json!({ "section": "routing", "policy": { "domains": [
                        { "domain": "alice.example.test", "mode": mode }] } })
                    .to_string(),
                )
                .unwrap();
                let files = files_with(&root);
                let map = |name: &str| text(&files, &format!("/etc/postfix/xpanel/{name}"));
                assert!(
                    !map("virtual_domains").contains("alice.example.test"),
                    "{mode}"
                );
                assert!(!map("virtual_alias_domains").contains("alice.example.test"));
                assert!(!map("virtual_aliases").contains("@alice.example.test\t"));
                assert!(map("sender_logins").contains("info@alice.example.test"));
                assert!(
                    text(
                        &files,
                        "/etc/dovecot/xpanel/domains/alice.example.test.passwd"
                    )
                    .contains("info@alice.example.test:")
                );
            }
        }

        // With Sieve execute on the host, the moderated list reaches its hidden gate user, which
        // shares the account's autoresponder passwd file, and its posting check is compiled.
        let os_prof = xpanel_os::profiles::profile_for_supported_os(&test_os()).unwrap();
        let (mut files, mut pre, mut post, mut tests) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        crate::compiler::compile_mail_stack(
            &snap,
            None,
            None,
            &os_prof,
            false,
            true,
            false,
            &mut files,
            &mut pre,
            &mut post,
            &mut tests,
            &[],
        )
        .unwrap();
        let file = |path: &str| files.iter().find(|f| f.path == path).cloned();
        let aliases = file("/etc/postfix/xpanel/virtual_aliases").unwrap().content;
        let gate = crate::mail_ops::list_gate_address(
            &snap.accounts[0].account.id,
            "board@alice.example.test",
        );
        assert!(aliases.contains(&format!("board@alice.example.test\t{gate}\n")));
        let (gate_local, gate_domain) = gate.split_once('@').unwrap();
        assert_eq!(
            gate_domain, domain,
            "list gates share the autoresponder domain"
        );
        let passwd = file(&format!("/etc/dovecot/xpanel/domains/{domain}.passwd")).unwrap();
        assert!(
            passwd
                .content
                .contains(&format!("{local}@{domain}:*LOCKED*"))
        );
        assert!(passwd.content.contains(&format!(
            "{gate}:*LOCKED*:20003:20003::/home/alice::userdb_mail=maildir:~/mail/{domain}/{gate_local} userdb_quota_rule=*:storage=256M nologin"
        )));
        let rules = file(&format!(
            "/etc/dovecot/xpanel/sieve/{domain}/{gate_local}.list.json"
        ))
        .unwrap();
        assert_eq!(
            (rules.owner.as_str(), rules.group.as_str(), rules.mode),
            ("root", "alice", 0o640)
        );
        let rules: serde_json::Value = serde_json::from_str(&rules.content).unwrap();
        assert_eq!(rules["address"], "board@alice.example.test");
        assert_eq!(
            rules["store"],
            "/home/alice/mail/alice.example.test/board/listgate"
        );
        assert_eq!(rules["members"], serde_json::json!(["c@remote.test"]));
        assert_eq!(rules["moderators"], serde_json::json!(["mod@remote.test"]));
        assert_eq!(rules["posting"], "moderated");
        assert_eq!(rules["retentionDays"], 14);
        assert!(rules.get("blockAutomated").is_none());
        let script_path = format!("/etc/dovecot/xpanel/sieve/{domain}/{gate_local}.sieve");
        let script = file(&script_path).unwrap();
        assert!(script.content.contains(&format!(
            "if execute :pipe \"xpanel-list-gate\" [\"filter\", \"/etc/dovecot/xpanel/sieve/{domain}/{gate_local}.list.json\"] {{"
        )));
        assert!(
            post.iter()
                .any(|a| matches!(a, HostAction::Exec { argv, .. }
            if argv[0] == "/usr/bin/sievec" && argv.contains(&"+vnd.dovecot.execute".to_string())
                && argv.last() == Some(&script_path)))
        );
        assert!(pre.iter().any(
            |a| matches!(a, HostAction::EnsureDir { path, mode: 0o750, group, .. }
            if *path == format!("/etc/dovecot/xpanel/sieve/{domain}") && group == "alice")
        ));
        let sieve_conf = files
            .iter()
            .find(|f| f.path.ends_with("95-xpanel-sieve.conf"))
            .unwrap();
        assert!(
            sieve_conf.content.contains("vnd.dovecot.execute"),
            "{}",
            sieve_conf.content
        );
        let paths: std::collections::BTreeSet<&str> =
            compiled.files.iter().map(|f| f.path.as_str()).collect();
        for required in [
            "/etc/sysctl.d/90-xpanel-symlink-protection.conf",
            "/opt/xpanel/bin/jailshell",
            "/etc/hostname",
            "/etc/hosts",
            "/etc/logrotate.d/xpanel",
            "/etc/profile.d/xpanel.sh",
            "/etc/nftables.conf",
            "/etc/ssh/sshd_config.d/00-xpanel.conf",
            "/etc/nginx/nginx.conf",
            "/etc/nginx/conf.d/000-xpanel-default.conf",
            "/etc/nginx/conf.d/xpanel-accounts.conf",
            "/etc/xpanel/accounts/alice/nginx/site.conf",
            "/etc/xpanel/accounts/bob/nginx/site.conf",
            "/etc/apache2/sites-enabled/000-xpanel-base.conf",
            "/etc/apache2/sites-enabled/000-xpanel-mpm.conf",
            "/etc/apache2/sites-enabled/xpanel-accounts.conf",
            "/etc/xpanel/accounts/alice/apache/site-alice.example.test.conf",
            "/etc/xpanel/accounts/bob/apache/site-bob.example.test.conf",
            "/etc/xpanel/accounts/alice/php-fpm/8.3.conf",
            "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf",
            "/etc/xpanel/accounts/bob/php-fpm/8.3.conf",
            "/etc/xpanel/accounts/bob/php-fpm/8.3.pool.conf",
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            "/etc/systemd/system/xpanel-php-fpm-bob-8.3.service",
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.socket",
            "/etc/systemd/system/xpanel-20003.slice",
            "/etc/systemd/system/xpanel-20004.slice",
            "/etc/systemd/system/user-20003.slice.d/50-xpanel.conf",
            "/etc/systemd/system/user-20004.slice.d/50-xpanel.conf",
            "/etc/xpanel/account-probe/probe.php",
            "/etc/tmpfiles.d/xpanel-account-probe.conf",
            "/usr/share/xpanel/default/index.html",
            "/usr/share/xpanel/suspended/index.html",
            "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf",
            "/etc/dovecot/conf.d/95-xpanel-sieve.conf",
            "/etc/dovecot/xpanel/domains/alice.example.test.passwd",
            "/etc/dovecot/conf.d/10-auth.conf",
            "/etc/dovecot/conf.d/15-mailboxes.conf",
            "/etc/dovecot/conf.d/99-xpanel-quota.conf",
            "/etc/postfix/main.cf",
            "/etc/postfix/master.cf",
            "/etc/postfix/xpanel/virtual_domains",
            "/etc/postfix/xpanel/virtual_mailboxes",
            "/etc/pure-ftpd/pureftpd.passwd",
            "/etc/pure-ftpd/conf/ChrootEveryone",
            "/etc/powerdns/named.conf.xpanel-zones",
            "/var/lib/powerdns/zones/alice.example.test.zone",
            "/etc/xpanel/runtime/dav-radicale.py",
            "/etc/xpanel/accounts/alice/runtime/caldav.conf",
            "/etc/systemd/system/xpanel-caldav-alice.service",
            "/etc/systemd/system/xpanel-caldav-alice.socket",
        ] {
            assert!(
                paths.contains(required),
                "missing compiled path: {required}"
            );
        }
        // `/run` is empty after a restart of the server.
        let at_start = &(compiled.files.iter())
            .find(|f| f.path == "/etc/tmpfiles.d/xpanel-account-probe.conf")
            .unwrap()
            .content;
        assert!(at_start.contains("\nd /run/xpanel-account-probe 0711 root root -\n"));
        // systemd mounts as root and follows links, so no mount starts or ends below a home.
        for unit in (compiled.files.iter()).filter(|f| f.path.contains("/systemd/")) {
            for mount in (unit.content.lines()).filter_map(|l| {
                l.strip_prefix("BindPaths=")
                    .or_else(|| l.strip_prefix("BindReadOnlyPaths="))
            }) {
                for end in mount.split(':').filter(|end| end.starts_with("/home/")) {
                    assert_eq!(end.matches('/').count(), 2, "{}: {end}", unit.path);
                }
            }
        }
        // Every unit that runs as an account starts under the TCP bind guard, which holds
        // where systemd ignores SocketBindDeny (built without BPF).
        let account_units: Vec<_> = compiled
            .files
            .iter()
            .filter(|f| f.content.contains("\nSocketBindDeny=any\n"))
            .collect();
        assert!(
            account_units
                .iter()
                .any(|f| f.path == "/etc/systemd/system/xpanel-caldav-alice.service")
        );
        // A project unit may bind its own port, and only there; every other unit no TCP port.
        for unit in account_units {
            let guard = match unit
                .content
                .lines()
                .find_map(|l| l.strip_prefix("SocketBindAllow=tcp:"))
            {
                Some(port) => {
                    format!(
                        "ExecStart=/opt/xpanel/current/rust/bin/xpanel-bind-guard --allow-tcp {port} -- "
                    )
                }
                None => "ExecStart=/opt/xpanel/current/rust/bin/xpanel-bind-guard -- ".to_owned(),
            };
            assert!(
                unit.content
                    .lines()
                    .filter(|l| l.starts_with("ExecStart="))
                    .all(|l| l.starts_with(&guard)),
                "{}",
                unit.path
            );
        }
        assert!(
            compiled
                .pre_actions
                .iter()
                .any(|a| matches!(a, HostAction::EnsureUser { name, .. } if name == "alice"))
        );
        assert!(
            compiled
                .pre_actions
                .iter()
                .any(|a| matches!(a, HostAction::EnsureUser { name, .. } if name == "bob"))
        );
        assert!(compiled.post_actions.iter().any(|a| matches!(a, HostAction::Sql { engine, statements } if engine == "mariadb" && statements.iter().any(|s| s.contains("alice_app")) && statements.iter().any(|s| s.contains("alice_u")))));
        // Grants are synced exactly (so narrowing revokes), and active databases carry no trash mark.
        assert!(compiled.post_actions.iter().any(|a| matches!(a, HostAction::MariadbGrants { users } if users.iter().any(|u| u.user == "alice_u" && u.grants.contains_key("alice\\_app")))));
        assert!(compiled.post_actions.iter().any(|a| matches!(a, HostAction::Sql { statements, .. } if statements.iter().any(|s| s == "ALTER DATABASE `alice_app` COMMENT = '';"))));
        let mut held = snap.clone();
        let alice = held
            .accounts
            .iter_mut()
            .find(|a| a.account.username == "alice")
            .unwrap();
        alice.account.status = xpanel_core::AccountStatus::Suspended;
        alice.extra.trash = Some(xpanel_state::AccountTrash {
            restoring_revision: None,
            moved_at: "2026-01-01T10:00:00Z".into(),
            was_suspended: false,
        });
        assert!(crate::backups::assert_backup_account_target(alice).is_err());
        let restricted =
            compile_desired_generation_for_root(&held, &test_os(), Some(&state_root), None)
                .unwrap();
        assert!(restricted.post_actions.iter().any(|a| matches!(a, HostAction::MariadbGrants { users } if users.iter().any(|u| u.user == "alice_u" && u.grants.is_empty()))));
        assert_eq!(held.database_users, snap.database_users);
        let alice = held
            .accounts
            .iter_mut()
            .find(|a| a.account.username == "alice")
            .unwrap();
        let request = crate::ports::AccountRestore {
            account_id: alice.account.id.clone(),
            revision: 3,
        };
        assert!(
            request
                .project(&mut alice.account.status, &mut alice.extra.trash)
                .is_err()
        );
        alice.extra.trash.as_mut().unwrap().restoring_revision = Some(3);
        request
            .project(&mut alice.account.status, &mut alice.extra.trash)
            .unwrap();
        assert_eq!(alice.account.status, xpanel_core::AccountStatus::Active);
        assert!(alice.extra.trash.is_none());
        assert!(
            request
                .project(&mut alice.account.status, &mut alice.extra.trash)
                .is_err()
        );
        // A stored password hash must be set on the existing user, not only on first create.
        assert!(compiled.post_actions.iter().any(|a| matches!(a, HostAction::Sql { statements, .. } if statements.iter().any(|s| s.starts_with("SET PASSWORD FOR 'alice_u'")))));
        for test in &compiled.tests {
            crate::executor::LinuxHostExecutor::validate_argv(&test.argv).unwrap_or_else(|e| {
                panic!(
                    "compiled config test {} has invalid argv {:?}: {e}",
                    test.name, test.argv
                )
            });
        }
        for action in compiled
            .pre_actions
            .iter()
            .chain(compiled.post_actions.iter())
        {
            if let HostAction::Exec { argv, .. } = action {
                crate::executor::LinuxHostExecutor::validate_argv(argv).unwrap_or_else(|e| {
                    panic!("compiled HostAction::Exec has invalid argv {argv:?}: {e}")
                });
            }
        }
        let manifest = build_generation_manifest(
            1,
            "s",
            "f",
            "e",
            "root",
            &compiled.files,
            &compiled.pre_actions,
            &compiled.post_actions,
            &test_os(),
        );
        // A pool whose socket file is gone gets it back with any change.
        let reopened = HostAction::OpenSocket {
            socket: "xpanel-php-fpm-alice-8.3.socket".into(),
            service: "xpanel-php-fpm-alice-8.3.service".into(),
            path: "/run/xpanel-fpm/alice-8.3/php-fpm.sock".into(),
        };
        assert!(compiled.post_actions.contains(&reopened));
        // A pool restarts only when one of its own three files changes, so another account's
        // change never interrupts it.
        let pool = compiled
            .post_actions
            .iter()
            .find_map(|a| match a {
                HostAction::RestartOnChange { unit, inputs }
                    if unit == "xpanel-php-fpm-alice-8.3.service" =>
                {
                    Some(inputs.clone())
                }
                _ => None,
            })
            .expect("alice's pool restarts on change");
        assert_eq!(
            pool,
            [
                "/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf",
                "/etc/xpanel/accounts/alice/php-fpm/8.3.conf",
                "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            ]
        );
        // Every account file sits in its own folder of the account tree, loaded by one include
        // per service; Apache's default host loads first, before every account's hosts.
        let content = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.clone())
                .unwrap_or_else(|| panic!("missing {path}"))
        };
        assert!(
            content("/etc/nginx/conf.d/xpanel-accounts.conf")
                .contains("\ninclude /etc/xpanel/accounts/*/nginx/*.conf;\n")
        );
        let apache_status = "/etc/apache2/sites-enabled/000-xpanel-status.conf";
        let status = content(apache_status);
        assert!(status.contains("ExtendedStatus On\nScoreBoardFile /run/httpd-xpanel-status"));
        assert!(!status.contains("SetHandler"));
        assert!(compiled.post_actions.iter().any(|a| matches!(a,
            HostAction::RestartOnChange { unit, inputs }
            if unit == "apache2.service" && inputs.len() == 1 && inputs[0] == apache_status
        )));
        // The sites a conversion has not brought yet come after the accounts' own.
        let main = content("/etc/nginx/nginx.conf");
        let accounts = main.find("\n    include /etc/nginx/conf.d/*.conf;\n");
        let later = main.find("\n    include /etc/nginx/xpanel-converting.d/*.conf;\n");
        assert!(accounts.is_some() && accounts < later, "{main}");
        let edge_status = content("/etc/nginx/conf.d/000-xpanel-status.conf");
        assert!(edge_status.contains("listen unix:/run/nginx-xpanel-status/status.sock;"));
        assert!(edge_status.contains("stub_status;"));
        assert!(compiled.pre_actions.iter().any(|a| matches!(a,
            HostAction::EnsureDir { path, mode: 0o700, owner, group }
            if path == "/run/nginx-xpanel-status" && owner == "root" && group == "root"
        )));
        assert!(
            content(xpanel_os::web::NGINX_LIMITS_DROPIN)
                .contains("RuntimeDirectory=nginx-xpanel-status\nRuntimeDirectoryMode=0700")
        );
        for (unit, after) in [
            ("nginx", 2),
            ("apache2", 2),
            ("mariadb", 30),
            ("postgresql@", 30),
        ] {
            assert!(
                content(&format!(
                    "/etc/systemd/system/{unit}.service.d/90-xpanel-restart.conf"
                ))
                .ends_with(&format!("Restart=on-failure\nRestartSec={after}\n"))
            );
        }
        for unit in [
            "systemd-quotacheck",
            "systemd-quotacheck-root",
            "systemd-quotacheck@",
        ] {
            assert!(
                content(&format!(
                    "/etc/systemd/system/{unit}.service.d/90-xpanel.conf"
                ))
                .contains("ExecCondition=/bin/sh -c \"! grep -Eq ^[^#].*usrjquota= /etc/fstab\"")
            );
        }
        assert!(
            content("/etc/systemd/system/nftables.service.d/90-xpanel.conf").ends_with(
                "/usr/sbin/nft -f \"$$f\"; done'\nExecStop=\nExecStop=/usr/sbin/nft \"add table inet xpanel; delete table inet xpanel\"\n"
            )
        );
        let apache_include = content("/etc/apache2/sites-enabled/xpanel-accounts.conf");
        let includes: Vec<&str> = apache_include
            .lines()
            .filter(|l| l.starts_with("IncludeOptional "))
            .collect();
        assert_eq!(
            includes,
            [
                "IncludeOptional /etc/xpanel/accounts/*/apache/site-*.conf",
                "IncludeOptional /etc/xpanel/accounts/*/apache/wild-*.conf",
            ]
        );
        assert!(
            content("/etc/apache2/sites-enabled/000-xpanel-base.conf").contains("<VirtualHost ")
        );
        // The home opens the site's files and takes .htaccess, so what a folder above the
        // document root asks for holds: the site's own folder has no `Require` to replace it.
        let alice_site = content("/etc/xpanel/accounts/alice/apache/site-alice.example.test.conf");
        let home = alice_site
            .find("<Directory \"/home/alice\">\n        AllowOverride All\n        Require all granted\n    </Directory>")
            .unwrap_or_else(|| panic!("{alice_site}"));
        let (_, own) = alice_site.split_once("<Directory \"/home/alice/").unwrap();
        assert!(home < alice_site.len() - own.len());
        let own = own.split("</Directory>").next().unwrap();
        assert!(!own.contains("Require") && own.contains("Options -Indexes"));
        let mut load_order: Vec<&str> = compiled
            .files
            .iter()
            .filter_map(|f| f.path.strip_prefix("/etc/apache2/sites-enabled/"))
            .collect();
        load_order.sort_unstable();
        let at = |name: &str| load_order.iter().position(|n| *n == name).unwrap();
        assert!(at("000-xpanel-base.conf") < at("xpanel-accounts.conf"));
        assert!(
            !compiled
                .files
                .iter()
                .any(|f| f.path.starts_with("/etc/apache2/")
                    && f.content.contains("<VirtualHost ")
                    && !f.path.ends_with("/000-xpanel-base.conf"))
        );
        assert!(
            content("/etc/systemd/system/xpanel-php-fpm-alice-8.3.service").contains(
                " --nodaemonize --fpm-config /etc/xpanel/accounts/alice/php-fpm/8.3.conf\n"
            )
        );
        assert!(
            content("/etc/xpanel/accounts/alice/php-fpm/8.3.conf")
                .contains("include = /etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf\n")
        );
        assert!(
            content("/etc/systemd/system/xpanel-caldav-alice.service").contains(
                "\nLoadCredential=caldav.conf:/etc/xpanel/accounts/alice/runtime/caldav.conf\n"
            )
        );
        let ensured = |path: &str| {
            compiled.pre_actions.iter().find_map(|a| match a {
                HostAction::EnsureDir {
                    path: p,
                    mode,
                    owner,
                    group,
                } if p == path => Some((*mode, owner.as_str(), group.as_str())),
                _ => None,
            })
        };
        assert_eq!(
            ensured("/etc/xpanel/accounts"),
            Some((0o711, "root", "root"))
        );
        assert_eq!(
            ensured("/etc/xpanel/accounts/alice"),
            Some((0o711, "root", "root"))
        );
        for (dir, access) in [
            ("nginx", (0o755, "root", "root")),
            ("apache", (0o755, "root", "root")),
            ("php-fpm", (0o750, "root", "alice")),
            ("runtime", (0o700, "root", "root")),
        ] {
            assert_eq!(
                ensured(&format!("/etc/xpanel/accounts/alice/{dir}")),
                Some(access),
                "{dir}"
            );
        }
        let entry = |path: &str| {
            manifest
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| (f.service.as_str(), f.dependent_units.clone()))
                .unwrap()
        };
        assert_eq!(
            entry("/etc/xpanel/accounts/alice/nginx/site.conf"),
            ("nginx", vec!["nginx.service".to_string()])
        );
        assert_eq!(
            entry("/etc/xpanel/accounts/alice/apache/site-alice.example.test.conf"),
            ("apache", vec!["apache2.service".to_string()])
        );
        assert_eq!(
            entry("/etc/xpanel/accounts/alice/php-fpm/8.3.pool.conf"),
            ("php-fpm", Vec::new())
        );
        assert_eq!(
            entry("/etc/xpanel/accounts/alice/runtime/caldav.conf"),
            ("system", Vec::new())
        );
        assert!(!compiled.post_actions.iter().any(|a| matches!(a,
            HostAction::Systemd { verb, unit } if verb == "restart" && unit.starts_with("xpanel-php-fpm-"))));
        for unit in [
            "apache2",
            "dovecot",
            "nftables",
            "nginx",
            "pure-ftpd",
            "xpanel-20003.slice",
            "xpanel-20004.slice",
            "xpanel-caldav-alice.service",
            "xpanel-caldav-alice.socket",
            "xpanel-php-fpm-alice-8.3.service",
            "xpanel-php-fpm-alice-8.3.socket",
            "xpanel-php-fpm-bob-8.3.service",
        ] {
            assert!(
                manifest.managed_units.iter().any(|u| u == unit),
                "missing managed unit {unit} in {:?}",
                manifest.managed_units
            );
        }

        // The certificate bound to the domain reaches nginx by its file paths; the compiler
        // never renders key material itself.
        let file = |compiled: &super::CompiledGeneration, path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.clone())
                .unwrap_or_default()
        };
        let nginx = file(&compiled, "/etc/xpanel/accounts/alice/nginx/site.conf");
        // Saved applications reach the site, the firewall and their units.
        assert!(nginx.contains("http://unix:/run/xpanel-app-proxy/alice-blog.sock:"));
        let nft = file(&compiled, "/etc/nftables.conf");
        assert!(nft.contains("tcp dport 20005 accept comment \"xpanel: app port\""));
        assert!(
            nft.contains("oif \"lo\" tcp dport 20005 meta skuid != 20003 reject with tcp reset")
        );
        // Of the local programs only nginx and root connect to the web server behind nginx.
        assert!(nft.contains(
            "oif \"lo\" tcp dport 8080 meta skuid != { \"root\", \"nginx\" } reject with tcp reset"
        ));
        assert!(
            file(
                &compiled,
                "/etc/systemd/system/xpanel-app-alice-api.service"
            )
            .contains("\"HOST=0.0.0.0\"")
        );
        let bound = "/etc/xpanel/ssl/77777777-7777-4777-8777-777777777777";
        assert!(nginx.contains(&format!("ssl_certificate {bound}/fullchain.pem;")));
        assert!(nginx.contains(&format!("ssl_certificate_key {bound}/privkey.pem;")));
        assert!(
            !compiled
                .files
                .iter()
                .any(|f| f.path.starts_with("/etc/xpanel/ssl/"))
        );
        // A site without a certificate answers HTTPS with the server's own.
        assert!(
            file(&compiled, "/etc/xpanel/accounts/bob/nginx/site.conf")
                .contains("ssl_certificate /etc/xpanel/ssl/default/fullchain.pem;")
        );

        // Without the hostname certificate's files on disk mail keeps the distribution's TLS and
        // client submission stays on loopback for webmail, even when its record is saved.
        let dovecot = "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf";
        let mut with_host = snap.clone();
        with_host.certificates.push(CertificateRecord {
            id: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".to_string(),
            account_id: None,
            names: vec!["srv.example.test".to_string()],
            source: Some(CertificateSource::Upload),
            challenge: None,
            not_after: "2099-01-01T00:00:00.000Z".to_string(),
            auto_renew: Some(false),
            cert_path: None,
            key_path: None,
            fingerprint_sha256: None,
        });
        for snapshot in [&snap, &with_host] {
            let mut out = compile_desired_generation_for_root(snapshot, &test_os(), None, None)
                .expect("compile");
            // A server installed without mail keeps the saved mailbox and applies the rest.
            let whole = out.clone();
            crate::compiler::skip_absent_mail(&mut out, |_| true);
            assert_eq!(out, whole);
            crate::compiler::skip_absent_mail(&mut out, |_| false);
            let left = serde_json::to_string(&(&out.pre_actions, &out.post_actions)).unwrap();
            assert!(
                !left.contains("dovecot") && !left.contains("postfix"),
                "{left}"
            );
            assert!(out.files.iter().all(|f| {
                !["dovecot", "postfix"].contains(&f.group.as_str())
                    && !f.path.contains("/etc/dovecot/")
                    && !f.path.contains("/etc/postfix/")
            }));
            assert!(!out.files.is_empty());
            // The panel's own tables go with Postfix, the distribution's two files stay.
            let manifest = |files| {
                super::build_generation_manifest(1, "", "", "", "test", files, &[], &[], &test_os())
            };
            let diff = diff_manifests(Some(&manifest(&whole.files)), &manifest(&out.files));
            let gone = |path: &str| diff.removed.iter().any(|f| f.path == path);
            for (path, goes) in [
                ("/etc/postfix/xpanel/virtual_domains", true),
                ("/etc/postfix/main.cf", false),
                ("/etc/postfix/master.cf", false),
            ] {
                assert!(whole.files.iter().any(|f| f.path == path), "{path}");
                assert_eq!(gone(path), goes, "{path}");
            }
            let out = whole;
            assert!(!file(&out, dovecot).contains("ssl_cert"));
            let master_cf = file(&out, "/etc/postfix/master.cf");
            assert!(master_cf.contains("127.0.0.1:587 inet n - n - - smtpd\n"));
            assert!(!master_cf.contains("\n465 inet"));
            assert!(!file(&out, "/etc/postfix/main.cf").contains("smtpd_tls_cert_file"));
        }
    }

    /// Plugin lists as Dovecot reads conf.d: files in name order, `$mail_plugins` expanded when
    /// its line is read. Returns the global list, each protocol's list, and whether a global line
    /// came after a protocol line (Dovecot then warns the filter keeps its earlier value).
    fn dovecot_mail_plugins(
        files: &[super::RenderedConfigFile],
    ) -> (String, std::collections::BTreeMap<String, String>, bool) {
        let mut conf: Vec<&super::RenderedConfigFile> = files
            .iter()
            .filter(|f| f.path.starts_with("/etc/dovecot/conf.d/"))
            .collect();
        conf.sort_by(|a, b| a.path.cmp(&b.path));
        let mut global = String::new();
        let mut protocols = std::collections::BTreeMap::new();
        let mut global_after_filter = false;
        for f in conf {
            let mut sections: Vec<String> = Vec::new();
            for line in f.content.lines().map(str::trim) {
                if line.starts_with('#') {
                    continue;
                }
                if let Some(head) = line.strip_suffix('{') {
                    sections.push(head.trim().to_string());
                } else if line == "}" {
                    sections.pop();
                } else if let Some(value) = line.strip_prefix("mail_plugins =") {
                    match sections.as_slice() {
                        [] => {
                            global_after_filter |= !protocols.is_empty();
                            global = value.trim().replace("$mail_plugins", &global);
                        }
                        [p] if p.starts_with("protocol ") => {
                            let base = protocols.get(p).cloned().unwrap_or_else(|| global.clone());
                            protocols
                                .insert(p.clone(), value.trim().replace("$mail_plugins", &base));
                        }
                        _ => {}
                    }
                }
            }
        }
        (global, protocols, global_after_filter)
    }

    #[test]
    fn saved_mail_policy_and_system_forwards_reach_main_cf_maps_and_aliases() {
        let dir = crate::test_dir::TestDir::new("xpanel-mailx-test");
        let mailx = dir.join(xpanel_state::paths::SERVER_DIR).join("mailx");
        fs::create_dir_all(&mailx).unwrap();
        fs::create_dir_all(dir.join("server")).unwrap();
        fs::write(
            mailx.join("relay.json"),
            br#"{"section":"relay","policy":{"enabled":true,"host":"smtp.example.net","port":587,"username":"relay-user"},"secret":{"password":"s3cret","version":"v1"}}"#,
        )
        .unwrap();
        fs::write(
            mailx.join("marketing.json"),
            br#"{"section":"marketing","policy":{"messageRateLimit":100,"recipientRateLimit":0,"recipientsPerMessage":1000,"destinationRateDelay":0,"destinationConcurrency":20,"rateWindow":60}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("server").join("system-mail.json"),
            br#"{"root":"admin@example.net","nobody":null,"xpanel":null}"#,
        )
        .unwrap();
        let compiled = compile_desired_generation_for_root(
            &StateSnapshot::default(),
            &test_os(),
            Some(&dir),
            None,
        )
        .expect("compile with a saved mail policy");
        let file = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .unwrap_or_else(|| panic!("missing {path}"))
        };
        let main = &file("/etc/postfix/main.cf").content;
        assert_eq!(main.matches("\nrelayhost = ").count(), 1, "{main}");
        assert!(main.contains("\nrelayhost = [smtp.example.net]:587\n"));
        assert!(main.contains("\nsmtpd_client_message_rate_limit = 100\n"));
        let sasl = file("/etc/postfix/xpanel/mailx/relay_sasl");
        assert_eq!((sasl.mode, sasl.group.as_str()), (0o600, "root"));
        assert!(sasl.content.contains("relay-user:s3cret"));
        let aliases = &file("/etc/aliases").content;
        assert!(aliases.contains(
            "# xpanel-system-mail-begin\nroot: admin@example.net\n# xpanel-system-mail-end\n"
        ));
        if std::path::Path::new("/usr/sbin/postfix").exists() {
            assert!(
                compiled
                    .tests
                    .iter()
                    .any(|t| t.argv.first().is_some_and(|a| a.ends_with("postfix")))
            );
        }
    }

    #[test]
    fn owner_archive_and_routing_reach_the_bcc_and_relay_maps_of_the_generation() {
        use crate::ports::{DomainRecord, ServiceCapabilities, ServiceUserRecord};
        use xpanel_core::{DomainKind, Limit, SiteType};

        let acc_id = "11111111-1111-4111-8111-111111111111";
        let dir = crate::test_dir::TestDir::new("xpanel-archive-test");
        let mailx = dir.join(xpanel_state::paths::SERVER_DIR).join("mailx");
        fs::create_dir_all(&mailx).unwrap();
        let archive = dir.join(xpanel_state::paths::account_setting(
            "alice",
            xpanel_state::paths::AccountSetting::MailArchive,
        ));
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        // shop.example.test has no archive mailbox, so its row stays saved but is not served
        fs::write(
            archive,
            serde_json::json!({ "accountId": acc_id, "policy": { "domains": [
                { "domain": "alice.example.test", "mailbox": "info@alice.example.test", "incoming": true, "outgoing": false, "retentionDays": 30 },
                { "domain": "shop.example.test", "mailbox": "keep@shop.example.test", "incoming": true, "outgoing": true, "retentionDays": 0 },
            ] }, "updatedAt": "2026-12-16T00:00:00Z", "updatedBy": "alice" })
            .to_string(),
        )
        .unwrap();
        fs::write(
            mailx.join("routing.json"),
            br#"{"section":"routing","policy":{"domains":[{"domain":"shop.example.test","mode":"backup","auto":false}]}}"#,
        )
        .unwrap();
        let domain = |id: &str, name: &str| DomainRecord {
            id: id.to_string(),
            account_id: acc_id.to_string(),
            name: name.to_string(),
            kind: DomainKind::Primary,
            parent_id: None,
            doc_root: "/home/alice/public_html".to_string(),
            site_type: SiteType::Static,
            upstream: None,
            redirect: None,
            php: None,
            wildcard: false,
            wildcard_doc_root: None,
            certificate_id: None,
            suspended: false,
            expires_at: None,
            path_quota_mb: None,
            index_files: None,
            ipv4: None,
            ipv6: None,
            proxy: None,
            force_https: None,
            site: None,
        };
        let snap = StateSnapshot {
            accounts: vec![AccountRecord {
                account: Account {
                    id: acc_id.to_string(),
                    username: "alice".to_string(),
                    uid: 20003,
                    gid: 20003,
                    home: "/home/alice".to_string(),
                    primary_domain: "alice.example.test".to_string(),
                    plan_id: "p1".to_string(),
                    owner_id: None,
                    status: AccountStatus::Active,
                    suspend_reason: None,
                    contact_email: "alice@example.test".to_string(),
                    ipv4: "192.0.2.10".to_string(),
                    ipv6: None,
                    shell: ShellAccess::None,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                },
                extra: ExtendedAccountFields::default(),
            }],
            domains: vec![
                domain("55555555-5555-4555-8555-555555555555", "alice.example.test"),
                domain("66666666-6666-4666-8666-666666666666", "shop.example.test"),
            ],
            service_users: vec![ServiceUserRecord {
                mail_access: Default::default(),
                id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
                account_id: acc_id.to_string(),
                login: "info@alice.example.test".to_string(),
                local_part: Some("info".to_string()),
                domain_id: None,
                services: ServiceCapabilities {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mail_quota_mb: Some(Limit::Bounded(512)),
                ftp_dir: None,
                webdisk_read_only: None,
                ftp_login: None,
                password_hash: Some(
                    "{ARGON2ID}$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_string(),
                ),
            }],
            ..Default::default()
        };
        let compiled = compile_desired_generation_for_root(&snap, &test_os(), Some(&dir), None)
            .expect("compile with an owner archive and routing");
        let file = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .unwrap_or_else(|| panic!("missing {path}"))
        };
        let recipient = file("/etc/postfix/xpanel/mailx/recipient_bcc");
        assert_eq!(
            (recipient.mode, recipient.group.as_str()),
            (0o640, "postfix")
        );
        assert!(
            recipient
                .content
                .ends_with("\n@alice.example.test info@alice.example.test\n"),
            "{}",
            recipient.content
        );
        assert!(!recipient.content.contains("shop.example.test"));
        let sender = &file("/etc/postfix/xpanel/mailx/sender_bcc").content;
        assert!(!sender.contains('@'), "{sender}");
        assert!(
            file("/etc/postfix/xpanel/mailx/relay_domains")
                .content
                .ends_with("\nshop.example.test OK\n")
        );
        let main = &file("/etc/postfix/main.cf").content;
        assert!(
            main.contains(
                "\nrecipient_bcc_maps = texthash:/etc/postfix/xpanel/mailx/recipient_bcc\n"
            )
        );
        assert!(
            main.contains("\nsender_bcc_maps = texthash:/etc/postfix/xpanel/mailx/sender_bcc\n")
        );
        assert!(
            main.contains("\nrelay_domains = texthash:/etc/postfix/xpanel/mailx/relay_domains\n")
        );
        assert!(
            !main.contains("always_bcc"),
            "an owner archive never sets always_bcc"
        );
    }

    #[test]
    fn compile_mail_stack_manages_dovecot_conf_d_and_the_postfix_blocks() {
        use crate::ports::{
            DomainRecord, IpPoolEntry, ServerRecord, ServerSettingsRecord, ServiceCapabilities,
            ServiceUserRecord,
        };
        use xpanel_core::{ApacheMpm, DomainKind, Engine, Limit, SiteType};
        use xpanel_state::types::{DomainMailIpOverride, MailIpConfig, MailOutboundMode};

        let dir = crate::test_dir::TestDir::new("xpanel-mail-test");
        let boxtrapper = dir.join(xpanel_state::paths::account_mailbox_boxtrapper(
            "alice",
            "alice.example.test",
            "info@alice.example.test",
        ));
        fs::create_dir_all(boxtrapper.parent().unwrap()).unwrap();
        fs::write(
            boxtrapper,
            br#"{"enabled": true, "mailbox": "info@alice.example.test"}"#,
        )
        .unwrap();

        let acc_id = "11111111-1111-4111-8111-111111111111".to_string();
        let domain = |id: &str, name: &str, ipv4: Option<&str>| DomainRecord {
            id: id.to_string(),
            account_id: acc_id.clone(),
            name: name.to_string(),
            kind: DomainKind::Primary,
            parent_id: None,
            doc_root: "/home/alice/public_html".to_string(),
            site_type: SiteType::Static,
            upstream: None,
            redirect: None,
            php: None,
            wildcard: false,
            wildcard_doc_root: None,
            certificate_id: None,
            suspended: false,
            expires_at: None,
            path_quota_mb: None,
            index_files: None,
            ipv4: ipv4.map(str::to_string),
            ipv6: None,
            proxy: None,
            force_https: None,
            site: None,
        };
        let snap = StateSnapshot {
            server: Some(ServerRecord {
                settings: ServerSettingsRecord {
                    hostname: "srv.example.test".to_string(),
                    nameservers: vec!["ns1.example.test".to_string()],
                    admin_email: Some("ops@example.test".to_string()),
                    engine: Engine::Apache,
                    apache_mpm: ApacheMpm::Itk,
                    panel_port: 2087,
                    ssh_port: 22,
                    nginx: None,
                    apache: None,
                    backend_port: 8080,
                    backend_tls_port: 8443,
                    default_site: None,
                    default_php_version: None,
                    php_function_exceptions: Vec::new(),
                    php_ini: Default::default(),
                    php_pool_defaults: None,
                    web: None,
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                    host_tuning: None,
                },
            }),
            accounts: vec![AccountRecord {
                account: Account {
                    id: acc_id.clone(),
                    username: "alice".to_string(),
                    uid: 20003,
                    gid: 20003,
                    home: "/home/alice".to_string(),
                    primary_domain: "alice.example.test".to_string(),
                    plan_id: "p1".to_string(),
                    owner_id: None,
                    status: AccountStatus::Active,
                    suspend_reason: None,
                    contact_email: "alice@example.test".to_string(),
                    ipv4: "192.0.2.10".to_string(),
                    ipv6: None,
                    shell: ShellAccess::None,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                },
                extra: ExtendedAccountFields::default(),
            }],
            domains: vec![
                domain(
                    "55555555-5555-4555-8555-555555555555",
                    "alice.example.test",
                    Some("192.0.2.30"),
                ),
                domain(
                    "66666666-6666-4666-8666-666666666666",
                    "shop.example.test",
                    None,
                ),
            ],
            service_users: vec![ServiceUserRecord {
                mail_access: Default::default(),
                id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
                account_id: acc_id.clone(),
                login: "info@alice.example.test".to_string(),
                local_part: Some("info".to_string()),
                domain_id: None,
                services: ServiceCapabilities {
                    email: true,
                    ftp: false,
                    webdisk: false,
                },
                mail_quota_mb: Some(Limit::Bounded(512)),
                ftp_dir: None,
                webdisk_read_only: None,
                ftp_login: None,
                password_hash: Some(
                    "{ARGON2ID}$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_string(),
                ),
            }],
            ip_pool: vec![IpPoolEntry {
                address: "192.0.2.1".to_string(),
                version: 4,
                is_primary: true,
                role: None,
                interface_name: None,
                public_address: None,
            }],
            mail_ip_config: Some(MailIpConfig {
                mode: MailOutboundMode::DomainIp,
                default_ipv4: None,
                default_ipv6: None,
                default_helo: None,
                domain_overrides: vec![DomainMailIpOverride {
                    domain_name: "shop.example.test".to_string(),
                    ipv4: None,
                    ipv6: None,
                    helo_hostname: Some("out.shop.example.test".to_string()),
                }],
            }),
            ..Default::default()
        };

        let compiled = compile_desired_generation_for_root(&snap, &test_os(), Some(&dir), None)
            .expect("compile_desired_generation_for_root");
        let file = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .unwrap_or_else(|| panic!("missing {path}"))
        };

        // The files the old release wrote at these paths are now owned by the generation.
        for path in [
            "/etc/dovecot/conf.d/10-auth.conf",
            "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf",
            "/etc/dovecot/conf.d/15-mailboxes.conf",
            "/etc/dovecot/conf.d/95-xpanel-sieve.conf",
            "/etc/dovecot/conf.d/99-xpanel-quota.conf",
            "/etc/postfix/main.cf",
            "/etc/postfix/master.cf",
            "/etc/postfix/xpanel_sender_transports",
            "/etc/postfix/xpanel_master_outbound.cf",
        ] {
            let f = file(path);
            assert_eq!(
                (f.mode, f.owner.as_str(), f.group.as_str()),
                (0o644, "root", "root"),
                "{path}"
            );
        }
        assert!(
            file("/etc/dovecot/conf.d/10-auth.conf")
                .content
                .contains("auth_mechanisms = plain login\n")
        );
        // Dovecot 2.4 is told to check an MD5-crypt hash only while a mailbox holds one.
        let trixie = SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Debian,
            version_id: "13".to_string(),
            major: 13,
            codename: "trixie".to_string(),
        };
        let mut old = snap.clone();
        for (hash, weak) in [
            ("{MD5-CRYPT}$1$abcdefgh$0123456789012345678901", true),
            ("{SHA512-CRYPT}$6$salt$hash", false),
        ] {
            old.service_users[0].password_hash = Some(hash.to_string());
            let compiled =
                compile_desired_generation_for_root(&old, &trixie, Some(&dir), None).unwrap();
            let text = |path: &str| {
                let file = compiled.files.iter().find(|f| f.path == path);
                file.unwrap().content.as_str()
            };
            assert_eq!(
                text("/etc/dovecot/conf.d/10-auth.conf")
                    .contains("auth_allow_weak_schemes = yes\n"),
                weak
            );
            assert!(
                text("/etc/dovecot/xpanel/domains/alice.example.test.passwd")
                    .contains(&format!("info@alice.example.test:{hash}:"))
            );
        }
        assert!(
            file("/etc/dovecot/conf.d/11-xpanel-mailboxes.conf")
                .content
                .contains("  postmaster_address = postmaster@srv.example.test\n")
        );
        assert!(
            file("/etc/dovecot/conf.d/15-mailboxes.conf")
                .content
                .contains(
                    "  mailbox Archive {\n    auto = subscribe\n    special_use = \\Archive\n  }\n"
                )
        );
        // An enabled BoxTrapper turns on the external programs of Pigeonhole.
        assert!(
            file("/etc/dovecot/conf.d/95-xpanel-sieve.conf")
                .content
                .contains("  sieve_plugins = sieve_extprograms\n")
        );
        assert!(
            !compiled
                .files
                .iter()
                .any(|f| f.path.ends_with(".cf.fragment"))
        );

        // LMTP delivery loads quota and sieve; no global plugin line comes after a protocol filter.
        let (global, protocols, global_after_filter) = dovecot_mail_plugins(&compiled.files);
        assert!(
            !global_after_filter,
            "global mail_plugins after a protocol filter"
        );
        let words = |list: &str| {
            list.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert!(words(&global).contains(&"quota".to_string()));
        let lmtp = words(&protocols["protocol lmtp"]);
        assert!(
            lmtp.contains(&"quota".to_string()) && lmtp.contains(&"sieve".to_string()),
            "{lmtp:?}"
        );
        let imap = words(&protocols["protocol imap"]);
        assert!(imap.contains(&"quota".to_string()) && imap.contains(&"imap_quota".to_string()));
        let quota = &file("/etc/dovecot/conf.d/99-xpanel-quota.conf").content;
        assert!(
            quota.find("mail_plugins = $mail_plugins quota").unwrap()
                < quota
                    .find("protocol lmtp {\n  mail_plugins = $mail_plugins sieve\n}")
                    .unwrap()
        );

        // systemd reads the order of the two services before either of them starts.
        for unit in ["postfix", "postfix@"] {
            let dir = format!("/etc/systemd/system/{unit}.service.d");
            assert!(
                file(&format!("{dir}/90-xpanel-order.conf"))
                    .content
                    .contains("After=dovecot")
            );
            assert!(compiled.pre_actions.iter().any(
                |a| matches!(a, HostAction::EnsureDir { path, mode: 0o755, .. } if *path == dir)
            ));
        }
        assert_eq!(compiled.post_actions[0], HostAction::SystemdDaemonReload);

        // Each domain sends from its own address; the override sets the HELO name.
        let senders = &file("/etc/postfix/xpanel_sender_transports").content;
        assert!(senders.contains("@alice.example.test  xpanel-smtp-192-0-2-30:\n"));
        assert!(senders.contains("@shop.example.test  xpanel-smtp-192-0-2-10:\n"));
        let main = &file("/etc/postfix/main.cf").content;
        let block = &main[main
            .find("# xpanel-managed-begin\n")
            .expect("main.cf block")..];
        assert!(block.contains("virtual_transport = lmtp:unix:private/dovecot-lmtp\n"));
        assert!(block.contains("smtpd_sasl_auth_enable = no\n"));
        assert!(block.contains(
            "sender_dependent_default_transport_maps = texthash:/etc/postfix/xpanel_sender_transports\n# xpanel-managed-end\n"
        ));
        let master = &file("/etc/postfix/master.cf").content;
        assert!(master.contains("# xpanel-managed-begin\n127.0.0.1:587 inet n - n - - smtpd\n"));
        assert!(master.contains(
            "xpanel-smtp-192-0-2-10 unix - - y - - smtp\n  -o smtp_bind_address=192.0.2.10\n  -o smtp_helo_name=out.shop.example.test\n"
        ));
        assert!(master.contains("  -o smtp_helo_name=mail.alice.example.test\n"));

        // Without a mailbox the sites still send mail, which is signed where the host can sign.
        let sites_only = StateSnapshot {
            service_users: Vec::new(),
            mail_ip_config: None,
            ..snap
        };
        let os_prof = xpanel_os::profiles::profile_for_supported_os(&test_os()).unwrap();
        let main_cf = |snap: &StateSnapshot, can_sign: bool| {
            let mut files = Vec::new();
            crate::compiler::compile_mail_stack(
                snap,
                None,
                None,
                &os_prof,
                false,
                false,
                can_sign,
                &mut files,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                &[],
            )
            .unwrap();
            let main = files.into_iter().find(|f| f.path == "/etc/postfix/main.cf");
            main.map(|f| f.content).unwrap_or_default()
        };
        let signed = main_cf(&sites_only, true);
        assert!(signed.contains("\nsmtpd_milters = local:opendkim/opendkim.sock\n"));
        assert!(signed.contains("\nnon_smtpd_milters = local:opendkim/opendkim.sock\n"));
        assert!(!main_cf(&sites_only, false).contains("milters"));
        assert!(!main_cf(&StateSnapshot::default(), true).contains("milters"));
    }

    fn firewall_snapshot(firewall: serde_json::Value) -> StateSnapshot {
        use crate::ports::{ServerRecord, ServerSettingsRecord};
        use xpanel_core::{ApacheMpm, Engine};
        StateSnapshot {
            server: Some(ServerRecord {
                settings: ServerSettingsRecord {
                    hostname: "srv.example.test".to_string(),
                    nameservers: vec!["ns1.example.test".to_string()],
                    admin_email: None,
                    engine: Engine::Apache,
                    apache_mpm: ApacheMpm::Itk,
                    panel_port: 2087,
                    ssh_port: 2222,
                    nginx: None,
                    apache: None,
                    backend_port: 8080,
                    backend_tls_port: 8443,
                    default_site: None,
                    default_php_version: None,
                    php_function_exceptions: Vec::new(),
                    php_ini: Default::default(),
                    php_pool_defaults: None,
                    web: None,
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                    host_tuning: None,
                },
            }),
            firewall: Some(firewall),
            ..Default::default()
        }
    }

    fn compile_firewall(
        firewall: serde_json::Value,
    ) -> xpanel_core::Result<super::CompiledGeneration> {
        let dir = crate::test_dir::TestDir::new("xpanel-fw-test");
        compile_desired_generation_for_root(
            &firewall_snapshot(firewall),
            &test_os(),
            Some(&dir),
            None,
        )
    }

    fn rule(id: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut base = serde_json::json!({
            "id": id, "kind": "port", "action": "accept", "protocol": "tcp", "port": null,
            "source": null, "forwardTo": null, "list": null, "comment": "", "enabled": true,
        });
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    fn panel_ports([panel, webmail]: [u16; 2], admin: &[u16]) -> crate::firewall_plan::PanelPorts {
        crate::firewall_plan::PanelPorts {
            admin: admin.iter().copied().collect(),
            panel: [panel].into(),
            webmail: [webmail].into(),
        }
    }

    #[test]
    fn a_moved_panel_binding_opens_and_bans_its_own_ports() {
        let snapshot = firewall_snapshot(
            serde_json::json!({ "enabled": true, "rules": [], "prefixLists": [] }),
        );
        let settings =
            crate::compiler::to_os_server_settings(&snapshot.server.as_ref().unwrap().settings);
        let os = xpanel_os::profile_for_supported_os(&test_os()).unwrap();
        // A trial: the new xWHM port 8443 beside the old 2087 kept open.
        let ports = panel_ports([2083, 2096], &[2087, 8443]);
        let (nft, _) = crate::compiler::render_nftables_file(
            &snapshot,
            &settings,
            &os,
            &[],
            &ports,
            &Default::default(),
            &[],
            Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        let c = &nft.content;
        assert!(
            c.contains("tcp dport { 2087, 8443 } accept comment \"xpanel: admin\""),
            "{c}"
        );
        assert!(
            c.contains("ip saddr @xpanel_banned tcp dport { 110, 143, 465, 587, 993, 995, 2083, 2087, 2096, 2222, 4190, 8443 } goto refuse_blocked"),
            "{c}"
        );
        assert!(c.contains(
            "oif \"lo\" tcp sport { 8080, 8443, 12083, 12087, 12096 } meta skuid { 1000-60000, 100000-4294967294 } drop"
        ));
        // After the trial only the confirmed ports remain; 2087 stays as the saved panel port.
        let ports = panel_ports([2083, 2096], &[8443]);
        let (nft, _) = crate::compiler::render_nftables_file(
            &snapshot,
            &settings,
            &os,
            &[],
            &ports,
            &Default::default(),
            &[],
            Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        assert!(
            nft.content
                .contains("ip6 saddr @xpanel_banned6 tcp dport { 110, 143, 465, 587, 993, 995, 2083, 2096, 2222, 4190, 8443 } goto refuse_blocked")
        );
    }

    #[test]
    fn the_own_ports_of_openlitespeed_are_closed_before_it_starts_and_without_it() {
        let compile = |engine| {
            let mut snapshot = firewall_snapshot(
                serde_json::json!({ "enabled": false, "rules": [], "prefixLists": [] }),
            );
            snapshot.server.as_mut().unwrap().settings.engine = engine;
            compile_desired_generation_for_root(&snapshot, &test_os(), None, None).unwrap()
        };
        let drops = |generation: &super::CompiledGeneration| {
            let mut files = generation.files.iter();
            let nft = files.find(|f| f.path.ends_with("nftables.conf")).unwrap();
            nft.content
                .contains("tcp dport { 8080, 8443, 12083, 12087, 12096, 7080, 8088 } drop")
        };
        assert!(drops(&compile(xpanel_core::Engine::Apache)));
        let generation = compile(xpanel_core::Engine::Openlitespeed);
        assert!(drops(&generation));
        // The configuration test needs the folder in memory, which a restart of the server removes.
        assert!(generation.pre_actions.iter().any(|a| matches!(a,
            HostAction::EnsureDir { path, owner, .. } if path == "/dev/shm/ols" && owner == "nobody")));
        let at = |found: &dyn Fn(&HostAction) -> bool| {
            generation.post_actions.iter().position(found).unwrap()
        };
        let closed = at(
            &|a| matches!(a, HostAction::Exec { argv, .. } if argv[0] == "/usr/sbin/nft" && argv[1] == "-f"),
        );
        let started = at(
            &|a| matches!(a, HostAction::Systemd { verb, unit } if verb == "start" && unit.starts_with("lshttpd")),
        );
        assert!(closed < started);
    }

    #[test]
    fn a_saved_smtp_restriction_refuses_remote_mail_ports_to_accounts_only() {
        let dir = crate::test_dir::TestDir::new("xpanel-smtp");
        let compile = || {
            let snapshot = firewall_snapshot(
                serde_json::json!({ "enabled": false, "rules": [], "prefixLists": [] }),
            );
            compile_desired_generation_for_root(&snapshot, &test_os(), Some(&dir), None)
        };
        let nft = |generation: super::CompiledGeneration| {
            let file = generation.files.into_iter();
            file.filter(|f| f.path.ends_with("nftables.conf"))
                .map(|f| f.content)
                .collect::<String>()
        };
        let rule = "tcp dport { 25, 465, 587 } reject with tcp reset";
        assert!(!nft(compile().unwrap()).contains(rule));
        let file = dir.join(xpanel_state::paths::server_file(
            "security-tools/smtp-restrictions.json",
        ));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"enabled":true}"#).unwrap();
        let text = nft(compile().unwrap());
        assert!(
            text.contains(rule) && text.contains("oif \"lo\" accept"),
            "{text}"
        );
        // A damaged file never opens the ports again.
        std::fs::write(&file, "{").unwrap();
        assert!(compile().is_err());
    }

    #[test]
    fn accounts_and_the_web_servers_never_reach_the_metadata_of_the_cloud() {
        let dir = crate::test_dir::TestDir::new("xpanel-metadata");
        let nft = || {
            let snapshot = firewall_snapshot(
                serde_json::json!({ "enabled": false, "rules": [], "prefixLists": [] }),
            );
            compile_desired_generation_for_root(&snapshot, &test_os(), Some(&dir), None).map(|g| {
                let file = g.files.into_iter();
                file.filter(|f| f.path.ends_with("nftables.conf"))
                    .map(|f| f.content)
                    .collect::<String>()
            })
        };
        // On without a saved choice; root and the services of the server are not named in it.
        let text = nft().unwrap();
        for (family, address) in [("ip", "169.254.169.254"), ("ip6", "fd00:ec2::254")] {
            let rule = text
                .lines()
                .find(|l| l.trim().starts_with(&format!("{family} daddr")) && l.contains(address))
                .unwrap_or_else(|| panic!("{family}: {text}"));
            assert!(
                rule.contains("20000-60000, 100000-4294967294, \"nginx\"")
                    && rule.contains("tcp dport != 53 reject with tcp reset")
                    && !rule.contains("root"),
                "{rule}"
            );
        }
        let file = dir.join(xpanel_state::paths::server_file(
            "security-tools/cloud-metadata.json",
        ));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"enabled":false}"#).unwrap();
        assert!(!nft().unwrap().contains("169.254.169.254"));
        std::fs::write(&file, "{").unwrap();
        assert!(nft().is_err());
    }

    #[test]
    fn an_ssh_port_move_listens_and_opens_both_ports_until_the_old_one_closes() {
        let snapshot = firewall_snapshot(
            serde_json::json!({ "enabled": true, "rules": [], "prefixLists": [] }),
        );
        let mut settings =
            crate::compiler::to_os_server_settings(&snapshot.server.as_ref().unwrap().settings);
        let os = xpanel_os::profile_for_supported_os(&test_os()).unwrap();
        let ssh = |previous_port| xpanel_os::ServerSshSettings {
            password_auth: false,
            pubkey_auth: true,
            root_login: "prohibit-password".to_string(),
            previous_port,
            login_alarm: false,
            jail: xpanel_os::types::ShellJailPolicy {
                private_tmp: false,
                hidden_homes: false,
                system_view: false,
                exceptions: vec![],
            },
        };
        settings.ssh_port = 4022;
        settings.ssh = Some(ssh(Some(2222)));
        let ports = panel_ports([2083, 2096], &[2087]);
        let (nft, _) = crate::compiler::render_nftables_file(
            &snapshot,
            &settings,
            &os,
            &[],
            &ports,
            &Default::default(),
            &[],
            Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        assert!(
            nft.content
                .contains("tcp dport { 4022, 2222 } accept comment \"xpanel: ssh\""),
            "{}",
            nft.content
        );
        let dropin = crate::compiler::render_sshd_dropin_file(&settings, &os);
        assert_eq!(dropin.path, "/etc/ssh/sshd_config.d/00-xpanel.conf");
        assert_eq!(dropin.mode, 0o600);
        assert!(
            dropin
                .content
                .contains("\nPort 4022\nPort 2222\nPubkeyAuthentication yes\n")
        );

        // Once the new port answered, only it stays.
        settings.ssh = Some(ssh(None));
        let (nft, _) = crate::compiler::render_nftables_file(
            &snapshot,
            &settings,
            &os,
            &[],
            &ports,
            &Default::default(),
            &[],
            Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        assert!(
            nft.content
                .contains("tcp dport { 4022 } accept comment \"xpanel: ssh\"")
        );
        let dropin = crate::compiler::render_sshd_dropin_file(&settings, &os);
        assert_eq!(dropin.content.matches("Port ").count(), 1);

        // Ubuntu 24.04 listens through ssh.socket: its ports come from a daemon-reload.
        let socket_actions: Vec<String> = crate::compiler::sshd_apply_actions(&os)
            .iter()
            .map(|a| format!("{a:?}"))
            .collect();
        assert_eq!(socket_actions.len(), 3);
        assert!(socket_actions[0].contains("SystemdDaemonReload"));
        assert!(
            socket_actions[1].contains("try-restart") && socket_actions[1].contains("ssh.socket")
        );
        assert!(socket_actions[2].contains("try-restart") && socket_actions[2].contains("\"ssh\""));
        let el = xpanel_os::profile_for_supported_os(&SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Almalinux,
            version_id: "9".to_string(),
            major: 9,
            codename: String::new(),
        })
        .unwrap();
        let actions = format!("{:?}", crate::compiler::sshd_apply_actions(&el));
        assert!(
            actions.contains("try-reload-or-restart") && actions.contains("\"sshd\""),
            "{actions}"
        );
    }

    #[test]
    fn firewall_rules_hold_on_every_port_once_they_are_saved_that_way() {
        let fw = |every_port: bool| {
            serde_json::json!({
                "enabled": true, "everyPort": every_port,
                "rules": [
                    rule("block-net", serde_json::json!({ "kind": "ip", "action": "drop", "protocol": null, "source": "198.51.100.0/24", "comment": "abuse" })),
                    rule("mysql-office", serde_json::json!({ "port": "3306", "source": "2001:db8::/32" })),
                    rule("office", serde_json::json!({ "kind": "prefix-list", "protocol": "both", "port": "9000-9100", "list": "office" })),
                    rule("fwd", serde_json::json!({ "kind": "forward", "port": "8022", "forwardTo": "192.0.2.50:22" })),
                    rule("off", serde_json::json!({ "port": "9999", "enabled": false })),
                ],
                "prefixLists": [{ "name": "office", "entries": ["203.0.113.0/24", "2001:db8:1::/48"] }],
            })
        };
        let text = |every_port: bool| {
            let compiled = compile_firewall(fw(every_port)).expect("firewall generation");
            let mut files = compiled.files.into_iter();
            files
                .find(|f| f.path == "/etc/nftables.conf")
                .expect("nftables file")
                .content
        };
        let at =
            |text: &str, line: &str| text.find(line).unwrap_or_else(|| panic!("{line}: {text}"));
        let refused = "ip saddr 198.51.100.0/24 goto refuse_blocked";
        let sites = "tcp dport { 80, 443 } accept comment \"xpanel: web\"";
        let ban = "ip saddr @xpanel_banned tcp dport";
        // Saved by an older version: bans, the websites and the panels, then the rules.
        let old = text(false);
        assert!(!old.contains("jump gate"), "{old}");
        assert!(at(&old, ban) < at(&old, sites) && at(&old, sites) < at(&old, refused));
        // Saved now: a blocked address meets its rule before any port is open to it.
        let new = text(true);
        let gate = new.split("chain gate {").nth(1).expect("the gate chain");
        assert!(gate[..gate.find('}').unwrap()].contains(refused), "{new}");
        assert!(at(&new, "jump gate") < at(&new, ban) && at(&new, "jump gate") < at(&new, sites));

        let compiled = compile_firewall(fw(true)).expect("firewall generation");
        let nft = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/nftables.conf")
            .expect("nftables file");
        assert_eq!(nft.mode, 0o600);
        let c = &nft.content;
        assert!(
            c.contains("type filter hook input priority filter; policy drop;"),
            "{c}"
        );
        assert!(c.contains("ip6 saddr 2001:db8::/32 tcp dport 3306 accept"));
        assert!(c.contains("set pl_office_v4 {\n    type ipv4_addr\n    flags interval\n    auto-merge\n    elements = { 203.0.113.0/24 }"));
        assert!(c.contains("ip saddr @pl_office_v4 tcp dport 9000-9100 accept"));
        assert!(c.contains("ip6 saddr @pl_office_v6 udp dport 9000-9100 accept"));
        assert!(c.contains("meta nfproto ipv4 tcp dport 8022 dnat ip to 192.0.2.50:22"));
        assert!(c.contains("ip daddr 192.0.2.50 tcp dport 22 ct status dnat accept"));
        assert!(c.contains("ip daddr 192.0.2.50 tcp dport 22 ct status dnat masquerade"));
        assert!(
            !c.contains("9999"),
            "a disabled rule never reaches the kernel"
        );
        assert!(c.starts_with("#!/usr/sbin/nft -f\n"));
        assert!(c.contains("table inet xpanel\ndelete table inet xpanel\n"));
        assert!(compiled.tests.iter().any(|t| t.name == "nftables"
            && t.argv == ["/usr/sbin/nft", "-c", "-f", "/etc/nftables.conf"]));
        assert!(compiled.post_actions.iter().any(|a| matches!(a,
            HostAction::Exec { argv, .. } if argv == &["/usr/sbin/nft", "-f", "/etc/nftables.conf"])));
        let sysctl = compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/sysctl.d/90-xpanel-forward.conf")
            .expect("forwarding sysctl");
        assert!(sysctl.content.contains("net.ipv4.ip_forward = 1"));
        assert!(!sysctl.content.contains("ipv6"));
    }

    #[test]
    fn a_firewall_swap_puts_running_auto_bans_back_right_after_nft_load() {
        let dir = crate::test_dir::TestDir::new("xpanel-fw-test");
        let tools = dir.join("server/security-tools");
        fs::create_dir_all(&tools).unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        fs::write(
            tools.join("ssh-autoban.json"),
            r#"{"enabled":true,"failures":5,"windowMin":10,"banMin":60}"#,
        )
        .unwrap();
        let ledger = serde_json::json!({ "bans": [
            { "address": "203.0.113.9", "since": now - 60, "until": now + 3000, "failures": 7 },
            { "address": "192.0.2.4", "since": now - 9000, "until": now - 10, "failures": 7 },
        ], "cutoffs": {} });
        fs::write(tools.join("ssh-autoban-bans.json"), ledger.to_string()).unwrap();
        let compiled = compile_desired_generation_for_root(
            &firewall_snapshot(
                serde_json::json!({ "enabled": true, "rules": [], "prefixLists": [] }),
            ),
            &test_os(),
            Some(&dir),
            None,
        )
        .unwrap();
        let execs: Vec<&Vec<String>> = compiled
            .post_actions
            .iter()
            .filter_map(|a| match a {
                HostAction::Exec { argv, .. } if argv[0] == "/usr/sbin/nft" => Some(argv),
                _ => None,
            })
            .collect();
        assert_eq!(execs[0], &["/usr/sbin/nft", "-f", "/etc/nftables.conf"]);
        // The counts of the last minute are written down before this command, and only this one.
        assert!(crate::firewall_hits::loads_table(execs[0]));
        assert!(!crate::firewall_hits::loads_table(execs[1]));
        assert_eq!(execs.len(), 2, "one restore for the one running IPv4 ban");
        assert_eq!(
            &execs[1][..6],
            [
                "/usr/sbin/nft",
                "add",
                "element",
                "inet",
                "xpanel",
                "xpanel_banned"
            ]
        );
        let element = &execs[1][6];
        assert!(element.starts_with("{ 203.0.113.9 timeout "), "{element}");
        assert!(
            !element.contains("192.0.2.4"),
            "an expired ban is not restored"
        );
    }

    #[test]
    fn firewall_off_keeps_policy_accept_and_loads_no_operator_rule() {
        let compiled = compile_firewall(serde_json::json!({
            "enabled": false,
            "rules": [rule("x", serde_json::json!({ "kind": "ip", "action": "drop", "protocol": null, "source": "198.51.100.7" }))],
            "prefixLists": [],
        }))
        .unwrap();
        let c = &compiled
            .files
            .iter()
            .find(|f| f.path == "/etc/nftables.conf")
            .unwrap()
            .content;
        assert!(c.contains("policy accept;"));
        assert!(!c.contains("198.51.100.7"));
        assert!(
            !compiled
                .files
                .iter()
                .any(|f| f.path.ends_with("90-xpanel-forward.conf"))
        );
    }

    #[test]
    fn firewall_refuses_bad_cidrs_comments_ports_and_backend_openings() {
        for bad in [
            rule(
                "a",
                serde_json::json!({ "kind": "ip", "protocol": null, "source": "10.0.0.1/8" }),
            ),
            rule(
                "b",
                serde_json::json!({ "kind": "ip", "protocol": null, "source": "300.1.1.1" }),
            ),
            rule(
                "c",
                serde_json::json!({ "port": "22", "comment": "x\" accept; #" }),
            ),
            rule("d", serde_json::json!({ "port": "22 accept" })),
            rule("e", serde_json::json!({ "port": "8080" })),
            rule(
                "f",
                serde_json::json!({ "kind": "forward", "port": "2083", "forwardTo": "192.0.2.50:22" }),
            ),
            rule(
                "g",
                serde_json::json!({ "kind": "forward", "port": "8022", "forwardTo": "127.0.0.1:22" }),
            ),
        ] {
            let err = compile_firewall(
                serde_json::json!({ "enabled": true, "rules": [bad.clone()], "prefixLists": [] }),
            );
            assert!(err.is_err(), "rule must be refused: {bad}");
        }
        // The backend opens from loopback only.
        compile_firewall(serde_json::json!({ "enabled": true, "prefixLists": [],
            "rules": [rule("lo", serde_json::json!({ "port": "8080", "source": "127.0.0.0/8" }))] }))
        .expect("loopback backend accept");
    }

    #[test]
    fn saved_whm_network_settings_reach_the_host_files_and_services() {
        use crate::ports::{ServerRecord, ServerSettingsRecord};
        use xpanel_core::{ApacheMpm, Engine};

        let dir = crate::test_dir::TestDir::new("xpanel-net-test");
        let server = dir.join("server");
        fs::create_dir_all(&server).unwrap();
        let write = |name: &str, body: &str| fs::write(server.join(name), body).unwrap();
        write(
            "panel-tls.json",
            r#"{"protocols":["TLSv1.3"],"ciphers":"HIGH:!aNULL"}"#,
        );
        write(
            "trusted-proxies-active.json",
            r#"{"version":1,"policy":{"cidrs":["203.0.113.0/24"],"header":"X-Forwarded-For"},"savedRevision":"x","appliedAt":"2026-12-16T00:00:00Z"}"#,
        );
        write(
            "service-roles.json",
            r#"{"profile":"dns-only","optional":[],"dnsServer":"powerdns","ftpServer":"pure-ftpd"}"#,
        );
        let snap = StateSnapshot {
            server: Some(ServerRecord {
                settings: ServerSettingsRecord {
                    hostname: "srv.example.test".to_string(),
                    nameservers: vec!["ns1.example.test".to_string()],
                    admin_email: None,
                    engine: Engine::Apache,
                    apache_mpm: ApacheMpm::Itk,
                    panel_port: 2087,
                    ssh_port: 22,
                    nginx: None,
                    apache: None,
                    backend_port: 8080,
                    backend_tls_port: 8443,
                    default_site: None,
                    default_php_version: None,
                    php_function_exceptions: Vec::new(),
                    php_ini: Default::default(),
                    php_pool_defaults: None,
                    web: None,
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                    host_tuning: None,
                },
            }),
            ..Default::default()
        };
        let compiled =
            compile_desired_generation_for_root(&snap, &test_os(), Some(&dir), None).unwrap();
        let file = |path: &str| {
            compiled
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.content.clone())
        };
        assert_eq!(
            file("/etc/nginx/xpanel-management/tls-policy.conf").unwrap(),
            format!(
                "{}ssl_protocols TLSv1.3;\nssl_ciphers HIGH:!aNULL;\n",
                xpanel_os::web::MANAGEMENT_MANAGED_MARKER
            )
        );
        let nginx = file("/etc/nginx/nginx.conf").unwrap();
        assert!(nginx.contains("set_real_ip_from 203.0.113.0/24;"));
        assert!(nginx.contains("real_ip_header X-Forwarded-For;"));
        // The DNS-only profile stops FTP.
        let ftp = |verb: &str| {
            compiled.post_actions.iter().any(|a| {
                matches!(a, HostAction::Systemd { verb: v, unit } if v == verb && unit == "pure-ftpd")
            })
        };
        assert!(ftp("stop") && ftp("disable") && !ftp("start"));

        // A saved file that fails its validator fails the generation instead of being skipped.
        write(
            "panel-tls.json",
            r#"{"protocols":["SSLv3"],"ciphers":"ALL"}"#,
        );
        assert!(compile_desired_generation_for_root(&snap, &test_os(), Some(&dir), None).is_err());
    }

    /// An account an in-place migration adopted: its user, home, mailbox and database were on
    /// the server before xPanel's state named them.
    #[test]
    fn an_adopted_accounts_reconcile_keeps_its_home_mail_and_databases_as_they_are() {
        use crate::ports::{
            DatabaseGrantEntry, DatabaseRecord, DatabaseUserRecord, DomainRecord,
            FeatureListRecord, PlanRecord, ServiceCapabilities, ServiceUserRecord,
        };
        use xpanel_core::{DomainKind, Limit, PlanCaps, ResourceLimits, SiteType};

        let home = "/srv/home/bob";
        let account_id = "11111111-1111-4111-8111-111111111111".to_string();
        let plan_id = "33333333-3333-4333-8333-333333333333".to_string();
        let db_id = "88888888-8888-4888-8888-888888888888".to_string();
        let mut snap = firewall_snapshot(serde_json::json!({}));
        snap.firewall = None;
        snap.feature_lists = vec![FeatureListRecord {
            id: "44444444-4444-4444-8444-444444444444".to_string(),
            name: "default".to_string(),
            owner_id: None,
            disabled: Vec::new(),
        }];
        let bounded = Limit::Bounded(10);
        snap.plans = vec![PlanRecord {
            id: plan_id.clone(),
            name: "default".to_string(),
            owner_id: None,
            feature_list_id: "44444444-4444-4444-8444-444444444444".to_string(),
            resources: ResourceLimits {
                disk_mb: Limit::Unlimited,
                bandwidth_mb_month: Limit::Unlimited,
                io_read_bps: Limit::Unlimited,
                io_write_bps: Limit::Unlimited,
                io_read_iops: Limit::Unlimited,
                io_write_iops: Limit::Unlimited,
                memory_mb: Limit::Unlimited,
                max_processes: Limit::Unlimited,
                cpu_percent: Limit::Unlimited,
            },
            caps: PlanCaps {
                addon_domains: bounded,
                alias_domains: bounded,
                subdomains: bounded,
                mailboxes: bounded,
                forwarders: bounded,
                mailing_lists: bounded,
                ftp_accounts: bounded,
                databases: bounded,
                php_workers: bounded,
            },
            enforce_bandwidth: false,
            shell: None,
        }];
        snap.accounts = vec![AccountRecord {
            account: Account {
                id: account_id.clone(),
                username: "bob".to_string(),
                uid: 45_678,
                gid: 45_678,
                home: home.to_string(),
                primary_domain: "bob.example.test".to_string(),
                plan_id,
                owner_id: None,
                status: AccountStatus::Active,
                suspend_reason: None,
                contact_email: "bob@bob.example.test".to_string(),
                ipv4: "192.0.2.10".to_string(),
                ipv6: None,
                shell: ShellAccess::None,
                created_at: "2026-12-21T00:00:00Z".to_string(),
            },
            extra: ExtendedAccountFields::default(),
        }];
        snap.domains = vec![DomainRecord {
            id: "55555555-5555-4555-8555-555555555555".to_string(),
            account_id: account_id.clone(),
            name: "bob.example.test".to_string(),
            kind: DomainKind::Primary,
            parent_id: None,
            doc_root: format!("{home}/public_html"),
            site_type: SiteType::Static,
            upstream: None,
            redirect: None,
            php: None,
            wildcard: true,
            wildcard_doc_root: Some(format!("{home}/wild")),
            certificate_id: None,
            suspended: false,
            expires_at: None,
            path_quota_mb: None,
            index_files: None,
            ipv4: None,
            ipv6: None,
            proxy: None,
            force_https: None,
            site: Some(xpanel_os::SiteOptions {
                run_directory: Some("public".to_string()),
                ..Default::default()
            }),
        }];
        snap.service_users = vec![ServiceUserRecord {
            mail_access: Default::default(),
            id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
            account_id: account_id.clone(),
            login: "info@bob.example.test".to_string(),
            local_part: Some("info".to_string()),
            domain_id: None,
            services: ServiceCapabilities {
                email: true,
                ftp: false,
                webdisk: false,
            },
            mail_quota_mb: Some(Limit::Bounded(512)),
            ftp_dir: None,
            webdisk_read_only: None,
            ftp_login: None,
            password_hash: Some("{ARGON2ID}$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_string()),
        }];
        snap.databases = vec![DatabaseRecord {
            id: db_id.clone(),
            account_id: account_id.clone(),
            name: "bob_wp".to_string(),
            engine: "mariadb".to_string(),
            trashed_at: None,
            snapshot_schedule: None,
        }];
        snap.database_users = vec![DatabaseUserRecord {
            id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".to_string(),
            account_id,
            name: "bob_wp".to_string(),
            engine: "mariadb".to_string(),
            auth_plugin: Some("mysql_native_password".to_string()),
            auth_string: Some("*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19".to_string()),
            grants: vec![DatabaseGrantEntry {
                database_id: db_id,
                privileges: vec!["ALL".to_string()],
            }],
        }];
        let state_root = crate::test_dir::TestDir::new("xpanel-adopted-reconcile");
        let compiled =
            compile_desired_generation_for_root(&snap, &test_os(), Some(&state_root), None)
                .unwrap();
        let actions: Vec<&HostAction> = compiled
            .pre_actions
            .iter()
            .chain(&compiled.post_actions)
            .collect();

        // The user it has is the one xPanel keeps: same uid, gid and home.
        assert!(actions.iter().any(|a| matches!(a,
            HostAction::EnsureUser { name, uid: 45_678, gid: 45_678, home: h, .. }
                if name == "bob" && h == home)));
        // In the home, only the folders xPanel names get their owner and mode, each one alone (a
        // mailbox's folder is Dovecot's); nothing is copied, written or removed there, and no
        // command walks the tree.
        let inside = |p: &str| p == home || p.starts_with(&format!("{home}/"));
        let mut folders = Vec::new();
        // A wildcard's own folder and a site's run directory are made by the account.
        for made in [format!("{home}/wild"), format!("{home}/public_html/public")] {
            assert!(
                actions
                    .iter()
                    .any(|a| matches!(a, HostAction::MakeAccountDir { path, .. } if *path == made)),
                "{made}"
            );
        }
        for a in &actions {
            match a {
                HostAction::EnsureDir {
                    path, owner, group, ..
                } if inside(path) => {
                    assert_eq!((owner.as_str(), group.as_str()), ("bob", "bob"), "{path}");
                    folders.push(path.as_str());
                }
                HostAction::WriteFile { path, .. }
                | HostAction::CopyFile { path, .. }
                | HostAction::RemovePath { path } => {
                    assert!(!inside(path), "{a:?}");
                }
                HostAction::Exec { argv, run_as_user } if argv.iter().any(|x| inside(x)) => {
                    panic!("{argv:?} as {run_as_user:?}");
                }
                HostAction::LabelAccountDirs { paths, user, .. } => {
                    assert!(
                        user != "bob" || paths.iter().all(|p| inside(p)),
                        "{paths:?}"
                    );
                }
                HostAction::MakeAccountDir { path, user } if inside(path) => {
                    assert_eq!(user, "bob", "{path}");
                }
                _ => {}
            }
        }
        folders.sort_unstable();
        folders.dedup();
        assert_eq!(
            folders,
            [
                "/srv/home/bob",
                "/srv/home/bob/logs",
                "/srv/home/bob/mail",
                "/srv/home/bob/public_html",
                "/srv/home/bob/tmp",
            ]
        );
        assert!(
            compiled.files.iter().all(|f| !inside(&f.path)),
            "a file in the home"
        );
        // The database and its user are made only when missing: nothing is dropped or emptied,
        // and the user keeps the hash it had.
        let sql: Vec<&String> = actions
            .iter()
            .filter_map(|a| match a {
                HostAction::Sql { statements, .. } => Some(statements),
                _ => None,
            })
            .flatten()
            .filter(|s| s.contains("bob_wp"))
            .collect();
        assert!(
            sql.iter()
                .any(|s| s.starts_with("CREATE DATABASE IF NOT EXISTS `bob_wp`")),
            "{sql:?}"
        );
        assert!(
            sql.iter()
                .any(|s| s.starts_with("CREATE USER IF NOT EXISTS")),
            "{sql:?}"
        );
        for s in &sql {
            let upper = s.to_ascii_uppercase();
            assert!(
                [
                    "CREATE DATABASE IF NOT EXISTS",
                    "CREATE USER IF NOT EXISTS",
                    "ALTER USER",
                    "SET PASSWORD",
                    "ALTER DATABASE"
                ]
                .iter()
                .any(|head| upper.starts_with(head)),
                "{s}"
            );
            assert!(
                !upper.contains("DROP") && !upper.contains("TRUNCATE"),
                "{s}"
            );
            if upper.contains("PASSWORD") || upper.starts_with("CREATE USER") {
                assert!(
                    s.contains("*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19"),
                    "{s}"
                );
            }
        }
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, HostAction::MariadbGrants { users }
            if users.iter().any(|u| u.user == "bob_wp" && u.grants.contains_key("bob\\_wp"))))
        );
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::{
        GenerationManifest, HostReconciler, ManifestDiff, OwnedFileEntry, PreviousFileBackup,
        ReconcileJournalRecord,
    };
    use crate::crypto_util::sha256_hex;
    use crate::db_adapter::SqliteAgentDb;
    use crate::executor::LinuxHostExecutor;
    use crate::ports::AgentDbPort;
    use crate::state_store::FileDesiredStateStore;
    use std::fs;
    use std::sync::Arc;
    use xpanel_core::{ErrorCode, OsFamily};
    use xpanel_db::Db;
    use xpanel_os::{SupportedOs, SupportedOsId};
    use xpanel_state::GenerationStatus;

    /// A previous generation `active`, a candidate after it, and two host files under a temp
    /// root: `a.conf` existed before the candidate (`old`), `b.conf` is new with it.
    struct Fixture {
        dir: crate::test_dir::TestDir,
        raw_db: Db,
        rec: HostReconciler,
        active: u64,
        candidate: u64,
    }

    impl Fixture {
        async fn new(candidate_tested: bool) -> Self {
            let dir = crate::test_dir::TestDir::new("xpanel-recovery");
            fs::create_dir_all(dir.join("host")).unwrap();
            let raw_db = Db::open_test().unwrap();
            let db: Arc<dyn AgentDbPort> = Arc::new(SqliteAgentDb::from_db(raw_db.clone(), None));
            let active = db
                .create_generation(&"a".repeat(64), "root")
                .await
                .unwrap()
                .id;
            db.mark_tested(active).await.unwrap();
            db.activate_generation(active).await.unwrap();
            let candidate = db
                .create_generation(&"b".repeat(64), "root")
                .await
                .unwrap()
                .id;
            if candidate_tested {
                db.mark_tested(candidate).await.unwrap();
            }
            let rec = HostReconciler::new(
                Arc::new(FileDesiredStateStore::new(dir.join("state"))),
                db,
                Arc::new(LinuxHostExecutor::default()),
                SupportedOs {
                    family: OsFamily::Debian,
                    id: SupportedOsId::Ubuntu,
                    version_id: "24.04".to_string(),
                    major: 24,
                    codename: "noble".to_string(),
                },
            );
            Self {
                dir,
                raw_db,
                rec,
                active,
                candidate,
            }
        }

        fn path(&self, name: &str) -> String {
            self.dir
                .join("host")
                .join(name)
                .to_string_lossy()
                .into_owned()
        }

        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.path(name)).ok()
        }

        fn write(&self, name: &str, content: &str) {
            fs::write(self.path(name), content).unwrap();
        }

        /// Writes the active journal a reconciliation of `gen_id` left at `phase`.
        fn journal(&self, gen_id: u64, phase: &str, pre_actions_unverified: bool) {
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            let entry = |name: &str, content: &str| OwnedFileEntry {
                path: self.path(name),
                sha256: sha256_hex(content.as_bytes()),
                mode: 0o640,
                owner: uid.to_string(),
                group: gid.to_string(),
                size_bytes: content.len(),
                logical_owner: "server".to_string(),
                service: "test".to_string(),
                dependent_units: Vec::new(),
            };
            let backup = |name: &str, content: Option<&str>| PreviousFileBackup {
                path: self.path(name),
                existed: content.is_some(),
                content: content.map(str::to_string),
                sha256: content.map(|c| sha256_hex(c.as_bytes())),
                mode: 0o640,
                owner: uid.to_string(),
                group: gid.to_string(),
            };
            let manifest = GenerationManifest {
                schema_version: 1,
                generation_id: gen_id,
                state_checksum: String::new(),
                files_checksum: String::new(),
                created_at: String::new(),
                actor: "root".to_string(),
                files: vec![entry("a.conf", "new"), entry("b.conf", "added")],
                managed_units: Vec::new(),
                test_results: Vec::new(),
                effects_checksum: None,
                pre_action_hashes: None,
            };
            let mut record = ReconcileJournalRecord {
                schema_version: 1,
                journal_id: "j".to_string(),
                generation_id: gen_id,
                previous_active_generation_id: Some(self.active),
                actor: "root".to_string(),
                state_checksum: String::new(),
                files_checksum: String::new(),
                phase: phase.to_string(),
                started_at: String::new(),
                updated_at: String::new(),
                candidate_manifest: manifest,
                diff: ManifestDiff::default(),
                previous_files_backup: vec![backup("a.conf", Some("old")), backup("b.conf", None)],
                completed_pre_actions: 0,
                switched_file_paths: Vec::new(),
                removed_file_paths: Vec::new(),
                units_back: Vec::new(),
                completed_post_actions: 0,
                reloaded_units: Vec::new(),
                verified_units: Vec::new(),
                error: None,
                pre_actions_need_verification: pre_actions_unverified,
                post_systemd_actions: Vec::new(),
                engines_running: Vec::new(),
            };
            self.rec.journal.save_journal(&mut record).unwrap();
        }

        async fn status(&self, gen_id: u64) -> GenerationStatus {
            self.rec
                .db
                .get_generation(gen_id)
                .await
                .unwrap()
                .unwrap()
                .status
        }

        fn audit_detail(&self, action: &str) -> serde_json::Value {
            let detail: String = self
                .raw_db
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT detail FROM audit_log WHERE action = ?1 ORDER BY id DESC LIMIT 1",
                        [action],
                        |r| r.get(0),
                    )
                    .map_err(|e| {
                        xpanel_core::XpanelError::new(ErrorCode::PreconditionFailed, e.to_string())
                    })
                })
                .unwrap();
            serde_json::from_str(&detail).unwrap()
        }
    }

    #[tokio::test]
    async fn no_other_change_is_applied_between_a_save_and_its_take_back() {
        let fx = Fixture::new(true).await;
        fx.journal(fx.candidate, "needs_attention", false);
        let wait = std::time::Duration::from_millis(50);
        let held = fx.rec.hold_applies().await;
        let other = fx.rec.reconcile_async(false, "root", Default::default());
        tokio::pin!(other);
        assert!(tokio::time::timeout(wait, &mut other).await.is_err());
        let own = fx.rec.reconcile_held(&held, "root", Default::default());
        assert!(own.await.is_err(), "the host refuses this change");
        assert_eq!(
            fx.rec.waiting.get().refused,
            None,
            "its caller takes it back"
        );
        assert!(tokio::time::timeout(wait, &mut other).await.is_err());
        drop(held);
        let why = other.await.unwrap_err().message;
        assert_eq!(fx.rec.settled_drift().await.unwrap().not_applied, Some(why));
    }

    #[tokio::test]
    async fn interrupted_render_or_test_marks_the_generation_failed_and_leaves_files() {
        for (phase, tested) in [("render", false), ("stage", false), ("test", true)] {
            let fx = Fixture::new(tested).await;
            fx.write("a.conf", "live");
            fx.journal(fx.candidate, phase, false);
            let staged = fx.rec.journal.staging_dir_for(fx.candidate);
            fs::create_dir_all(&staged).unwrap();

            let record = fx.rec.recover_interrupted().await.unwrap().unwrap();
            assert_eq!(record.phase, "failed", "{phase}");
            assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
            assert_eq!(fx.status(fx.candidate).await, GenerationStatus::Failed);
            assert_eq!(fx.status(fx.active).await, GenerationStatus::Active);
            assert_eq!(fx.read("a.conf").as_deref(), Some("live"), "{phase}");
            assert_eq!(fx.read("b.conf"), None);
            assert!(!staged.exists());
            assert_eq!(
                fx.audit_detail("reconcile.recovered")["interruptedPhase"],
                phase
            );
        }
    }

    #[tokio::test]
    async fn interrupted_activation_restores_the_backup_and_lets_reconcile_continue() {
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "new");
        fx.write("b.conf", "added");
        fx.journal(fx.candidate, "activate", false);

        let mut record = fx.rec.journal.read_active_journal().unwrap().unwrap();
        let pool = "xpanel-php-fpm-alice-8.3.service";
        record.post_systemd_actions = vec![crate::executor::HostAction::RestartOnChange {
            unit: pool.to_string(),
            inputs: vec![fx.path("a.conf")],
        }];
        fx.rec.journal.save_journal(&mut record).unwrap();

        // The reconcile entry recovers by itself instead of refusing.
        fx.rec.admit_reconcile().await.unwrap();
        assert_eq!(fx.read("a.conf").as_deref(), Some("old"));
        // The pool may run the file that is gone: it restarts, without holding the start.
        assert!(fx.rec.waiting.get().pools.contains(pool));
        assert_eq!(fx.read("b.conf"), None);
        assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
        let path = fx.rec.journal.history_journal_path(fx.candidate);
        let history: ReconcileJournalRecord = super::read_json_if_exists(&path).unwrap().unwrap();
        assert_eq!(history.phase, "rolled_back");
        // The files it backed up served the rollback; they are not kept for later.
        assert!(history.previous_files_backup.is_empty());
        assert_eq!(fx.status(fx.candidate).await, GenerationStatus::RolledBack);
        assert_eq!(fx.status(fx.active).await, GenerationStatus::Active);
        let audit = fx.audit_detail("reconcile.recovered");
        assert_eq!(audit["outcome"], "rolled_back");
        assert_eq!(audit["restoredFilesCount"], 2);
        fx.rec.admit_reconcile().await.unwrap();
    }

    #[tokio::test]
    async fn the_agent_does_not_wait_for_an_interrupted_activation_to_be_settled() {
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "new");
        fx.journal(fx.candidate, "activate", false);
        let rec = Arc::new(fx.rec);
        let restarting_units = rec.hold_applies().await;
        let admission = Arc::new(crate::LifecycleAdmissionController::new());
        let settling = crate::settle_interrupted_apply(rec.clone(), admission);
        assert!(rec.journal.read_active_journal().unwrap().is_some());
        drop(restarting_units);
        settling.await.unwrap();
        assert!(rec.journal.read_active_journal().unwrap().is_none());
        let restored = fs::read_to_string(fx.dir.join("host/a.conf")).unwrap();
        assert_eq!(restored, "old");
    }

    #[tokio::test]
    async fn activation_the_database_committed_is_finished_not_rolled_back() {
        let fx = Fixture::new(true).await;
        fx.rec.db.activate_generation(fx.candidate).await.unwrap();
        fx.write("a.conf", "new");
        fx.journal(fx.candidate, "activate", false);
        let record = fx.rec.recover_interrupted().await.unwrap().unwrap();
        assert_eq!(record.phase, "committed");
        assert_eq!(fx.read("a.conf").as_deref(), Some("new"));
        assert!(
            fx.rec
                .journal
                .read_manifest(fx.candidate)
                .unwrap()
                .is_some()
        );
        assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
    }

    #[tokio::test]
    async fn needs_attention_blocks_reconcile_until_resolved() {
        let fx = Fixture::new(true).await;
        fx.journal(fx.candidate, "needs_attention", false);
        let err = fx.rec.admit_reconcile().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(
            err.message.contains("needs operator attention"),
            "{}",
            err.message
        );
        assert_eq!(err.detail["generationId"], fx.candidate);
        assert!(fx.rec.journal.read_active_journal().unwrap().is_some());

        // An interrupted activation that was running prerequisites new to the host is restored
        // but still waits for an operator.
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "new");
        fx.journal(fx.candidate, "activate", true);
        let err = fx.rec.admit_reconcile().await.unwrap_err();
        assert_eq!(err.detail["preActionsNeedVerification"], true);
        assert_eq!(fx.read("a.conf").as_deref(), Some("old"));
        assert_eq!(
            fx.rec.journal.read_active_journal().unwrap().unwrap().phase,
            "needs_attention"
        );
    }

    #[tokio::test]
    async fn a_change_goes_on_after_its_own_failure_and_not_over_foreign_files() {
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "new");
        fx.journal(fx.candidate, "activate", true);
        let held = fx.rec.hold_applies().await;
        fx.rec.go_on_held(&held, "root").await.unwrap();
        assert_eq!(fx.read("a.conf").as_deref(), Some("old"));
        let audit = fx.audit_detail("reconcile.attention_resolved");
        assert_eq!(audit["preActionsAttestedByOperator"], false);
        fx.rec.admit_reconcile().await.unwrap();
        // Nothing to clear is fine too.
        fx.rec.go_on_held(&held, "root").await.unwrap();
        drop(held);

        let fx = Fixture::new(true).await;
        fx.journal(fx.candidate, "needs_attention", false);
        fx.write("a.conf", "edited");
        let held = fx.rec.hold_applies().await;
        assert!(fx.rec.go_on_held(&held, "root").await.is_err());
        drop(held);
        assert!(fx.rec.admit_reconcile().await.is_err());
    }

    #[tokio::test]
    async fn resolve_failed_checks_the_id_the_generation_and_the_disk() {
        let fx = Fixture::new(true).await;
        let none = fx
            .rec
            .resolve_failed_generation(fx.candidate, "root", false)
            .await
            .unwrap_err();
        assert!(
            none.message.contains("no failed reconciliation"),
            "{}",
            none.message
        );

        fx.journal(fx.candidate, "needs_attention", false);
        let wrong = fx
            .rec
            .resolve_failed_generation(fx.candidate + 9, "root", false)
            .await
            .unwrap_err();
        assert_eq!(wrong.code, ErrorCode::PreconditionFailed);
        assert_eq!(wrong.detail["generationId"], fx.candidate);

        fx.write("a.conf", "tampered");
        let mismatch = fx
            .rec
            .resolve_failed_generation(fx.candidate, "root", false)
            .await
            .unwrap_err();
        assert_eq!(
            mismatch.detail["paths"],
            serde_json::json!([fx.path("a.conf")])
        );
        assert!(fx.rec.journal.read_active_journal().unwrap().is_some());

        // The candidate's own bytes count as verified, like the backup's.
        fx.write("a.conf", "new");
        let res = fx
            .rec
            .resolve_failed_generation(fx.candidate, "root", false)
            .await
            .unwrap();
        assert_eq!(res["generationId"], fx.candidate);
        assert_eq!(res["previousGenerationId"], fx.active);
        assert_eq!(res["checkedFiles"], 2);
        assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
        assert_eq!(fx.status(fx.candidate).await, GenerationStatus::Failed);
        assert_eq!(
            fx.audit_detail("reconcile.attention_resolved")["checkedFiles"],
            2
        );
        fx.rec.admit_reconcile().await.unwrap();

        // The database of a lost server was put back: it does not know the failed change.
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "old");
        fx.journal(fx.candidate + 90, "needs_attention", false);
        fx.rec
            .resolve_failed_generation(fx.candidate + 90, "root", false)
            .await
            .unwrap();
        assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
        assert_eq!(fx.status(fx.active).await, GenerationStatus::Active);

        // The active generation is never cleared in place.
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "old");
        fx.journal(fx.active, "needs_attention", false);
        let active = fx
            .rec
            .resolve_failed_generation(fx.active, "root", false)
            .await
            .unwrap_err();
        assert!(
            active.message.contains("cannot be cleared in place"),
            "{}",
            active.message
        );
        assert_eq!(fx.status(fx.active).await, GenerationStatus::Active);
    }

    #[tokio::test]
    async fn unverified_prerequisites_need_an_audited_attestation() {
        let fx = Fixture::new(true).await;
        fx.write("a.conf", "old");
        fx.journal(fx.candidate, "needs_attention", true);
        let err = fx
            .rec
            .resolve_failed_generation(fx.candidate, "root", false)
            .await
            .unwrap_err();
        assert_eq!(err.detail["verificationRequired"], true);
        assert!(fx.rec.journal.read_active_journal().unwrap().is_some());

        fx.rec
            .resolve_failed_generation(fx.candidate, "root", true)
            .await
            .unwrap();
        assert!(fx.rec.journal.read_active_journal().unwrap().is_none());
        assert_eq!(
            fx.audit_detail("reconcile.attention_resolved")["preActionsAttestedByOperator"],
            true
        );
    }

    impl Fixture {
        /// Takes generations up to `last` live one after another, each stored whole, with
        /// `accounts` in the snapshots.
        async fn live_until(&self, last: u64, accounts: &[&str]) {
            let snapshot = serde_json::json!({
                "accounts": accounts.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>(),
            });
            let folder = self.dir.join("state/generations");
            fs::create_dir_all(folder.join("manifests")).unwrap();
            fs::create_dir_all(folder.join("journal")).unwrap();
            loop {
                let id = self
                    .rec
                    .db
                    .create_generation(&"c".repeat(64), "root")
                    .await
                    .unwrap()
                    .id;
                self.rec.db.mark_tested(id).await.unwrap();
                self.rec.db.activate_generation(id).await.unwrap();
                fs::write(folder.join(format!("{id}.json")), snapshot.to_string()).unwrap();
                for dir in ["manifests", "journal"] {
                    fs::write(folder.join(format!("{dir}/gen-{id}.json")), "{}").unwrap();
                }
                if id == last {
                    return;
                }
            }
        }

        async fn listed(&self) -> Vec<u64> {
            let mut ids: Vec<u64> = self
                .rec
                .db
                .generation_identities()
                .await
                .unwrap()
                .into_iter()
                .map(|g| g.id)
                .collect();
            ids.sort_unstable();
            ids
        }

        fn stored(&self) -> Vec<u64> {
            xpanel_state::list_generation_ids(&self.dir.join("state")).unwrap()
        }
    }

    #[tokio::test]
    async fn the_first_pass_over_hundreds_of_generations_keeps_the_newest_and_the_ids_go_on() {
        let fx = Fixture::new(true).await;
        fx.live_until(448, &[]).await;
        assert_eq!(fx.stored().len(), 446);
        fx.rec.apply_retention().await;
        let newest: Vec<u64> = (399..=448).collect();
        assert_eq!(fx.listed().await, newest);
        assert_eq!(fx.stored(), newest);

        let gone = fx
            .rec
            .rollback_to_generation(200, "root", None)
            .await
            .unwrap_err();
        assert_eq!(gone.code, ErrorCode::NotFound);
        assert_eq!(
            gone.message,
            "generation 200 is no longer kept and cannot be restored"
        );
        assert_eq!(gone.detail["stateChanged"], false);

        // Even with the newest one off the list, its id is not given again.
        for expected in [449, 450] {
            let next = fx.rec.db.create_generation(&"d".repeat(64), "root").await;
            assert_eq!(next.unwrap().id, expected);
            fx.rec.db.remove_generations(vec![expected]).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_removal_that_fails_leaves_the_change_alone_and_is_done_later() {
        if nix::unistd::geteuid().is_root() {
            return xpanel_core::testing::skip("root may write and read everywhere");
        }
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new(true).await;
        fx.live_until(60, &[]).await;
        let folder = fx.dir.join("state/generations");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
        fx.rec.apply_retention().await;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        // Off the list, so no reader sees one whose manifest is gone already.
        assert_eq!(fx.listed().await, (11..=60).collect::<Vec<_>>());
        assert_eq!(fx.stored().len(), 58);
        assert_eq!(fx.status(60).await, GenerationStatus::Active);
        fx.rec.apply_retention().await;
        assert_eq!(fx.stored(), (11..=60).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_deleted_account_leaves_the_list_and_the_disk_once_a_generation_without_it_is_live() {
        let fx = Fixture::new(true).await;
        fx.live_until(4, &["bob"]).await;
        fx.live_until(7, &["bob", "alice"]).await;
        let record = fx
            .dir
            .join("state")
            .join(xpanel_state::paths::REMOVED_ACCOUNTS_FILE);
        fs::write(&record, r#"["alice"]"#).unwrap();
        fx.rec.apply_retention().await;
        assert_eq!(fx.stored(), [3, 4, 5, 6, 7]);
        fx.live_until(8, &["bob"]).await;
        fx.rec.apply_retention().await;
        assert_eq!(fx.stored(), [3, 4, 8]);
        assert_eq!(fx.listed().await, [3, 4, 8]);
        assert_eq!(fs::read_to_string(&record).unwrap().trim(), "[]");
    }
}
