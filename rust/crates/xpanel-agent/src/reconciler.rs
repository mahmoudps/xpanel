//! Host reconciler (`POST /reconcile`, `POST /state/apply`), drift detection (`GET /host/drift`),
//! durable generation journal, staging verification, automatic rollback, and generation restore.

use crate::Reconciler;
use crate::crypto_util::{base64url_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{ConfigTestSpec, HostAction, LinuxHostExecutor};
use crate::ports::{
    AgentDbPort, ConfigGenerationRecord, LiveEvent, LiveEventScope, StateSnapshot, now_iso_utc,
};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, broadcast};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, OsFamily, Result};
use xpanel_db::NewAuditEntry;
use xpanel_os::SupportedOs;
use xpanel_state::DesiredStateStore;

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
    pub items: Vec<DriftItem>,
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
    pub previous_manifest: Option<GenerationManifest>,
    pub diff: ManifestDiff,
    pub previous_files_backup: Vec<PreviousFileBackup>,
    pub completed_pre_actions: usize,
    pub switched_file_paths: Vec<String>,
    pub removed_file_paths: Vec<String>,
    pub stopped_obsolete_units: Vec<String>,
    pub completed_post_actions: usize,
    pub reloaded_units: Vec<String>,
    pub verified_units: Vec<String>,
    pub error: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_generation_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_test: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_required: Option<bool>,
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

    pub fn read_generation_journal(&self, gen_id: u64) -> Result<Option<ReconcileJournalRecord>> {
        read_json_if_exists(&self.history_journal_path(gen_id))
    }

    pub fn save_journal(&self, record: &mut ReconcileJournalRecord) -> Result<()> {
        record.updated_at = now_iso_utc();
        atomic_write_json(
            &self.history_journal_path(record.generation_id),
            record,
            0o600,
        )?;
        if matches!(
            record.phase.as_str(),
            "committed" | "rolled_back" | "failed"
        ) {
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
            crate::state_store::atomic_write_bytes(&staged, f.content.as_bytes(), 0o600)?;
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
            .filter(|name| name.starts_with("xpanel-php-fpm-") && name.ends_with(".service"))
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
    if path.ends_with(".zone") || path == "/etc/powerdns/named.conf.xpanel-zones" {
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
    let pre_hashes: BTreeSet<String> = pre_actions
        .iter()
        .map(|a| sha256_hex(serde_json::to_string(a).unwrap_or_default().as_bytes()))
        .collect();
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
            if !cand_set.contains(prev_entry.path.as_str()) {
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
    diff.affected_services = services.into_iter().collect();
    diff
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
            items: Vec::new(),
        });
    };
    let mut items = Vec::new();
    for entry in &manifest.files {
        let expected_meta = DriftMeta {
            mode: entry.mode,
            owner: entry.owner.clone(),
            group: entry.group.clone(),
        };
        let content = executor.read_file(&entry.path).await?;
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
        items,
    })
}

pub struct CompiledGeneration {
    pub files: Vec<RenderedConfigFile>,
    pub tests: Vec<ConfigTestSpec>,
    pub pre_actions: Vec<HostAction>,
    pub post_actions: Vec<HostAction>,
}

pub fn compile_desired_generation(
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    quota_filesystem: Option<&str>,
) -> Result<CompiledGeneration> {
    compile_desired_generation_for_root(
        snapshot,
        os,
        quota_filesystem,
        None,
        resolve_host_bin_dir().as_deref(),
    )
}

pub fn compile_desired_generation_for_root(
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    quota_filesystem: Option<&str>,
    state_root: Option<&Path>,
    bin_dir: Option<&Path>,
) -> Result<CompiledGeneration> {
    crate::compiler::compile_full_generation(snapshot, os, quota_filesystem, state_root, bin_dir)
}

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
) {
    if let Some(src_bin_dir) = bin_dir {
        append_host_binary_install_actions(src_bin_dir, pre_actions);
    }
    append_boxtrapper_generation(root, snapshot, files, pre_actions, post_actions);
    append_list_gate_generation(root, snapshot, files, pre_actions, post_actions);
    if append_host_tasks_generation(root, snapshot, os, files, pre_actions, post_actions) {
        *needs_daemon_reload = true;
    }
}

pub const HOST_TASK_DIR: &str = "/etc/xpanel/tasks";
pub const HOST_TASK_PROGRAM: &str = "/usr/local/sbin/xpanel-host-task";
pub const HOST_TASK_BACKUP_DIR: &str = "/var/lib/xpanel/task-backups";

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

fn sieve_quote_str(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn append_boxtrapper_generation(
    state_root: &Path,
    snapshot: &StateSnapshot,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) {
    let dir = state_root
        .join("extended")
        .join("webmail")
        .join("boxtrapper");
    let Ok(rd) = fs::read_dir(&dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    entries.sort();
    if entries.is_empty() {
        return;
    }

    let sievec_ready = Path::new("/usr/bin/sievec").is_file()
        && (Path::new("/usr/lib/dovecot/modules/sieve/lib90_sieve_extprograms_plugin.so")
            .is_file()
            || Path::new("/usr/lib64/dovecot/sieve/lib90_sieve_extprograms_plugin.so").is_file());
    let mut domain_groups: BTreeMap<String, String> = BTreeMap::new();
    let mut added_any = false;

    for path in entries {
        let Ok(Some(doc)) = read_json_if_exists::<serde_json::Value>(&path) else {
            continue;
        };
        if doc.get("enabled").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let Some(mailbox) = doc.get("mailbox").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some((local_part, domain)) = mailbox.split_once('@') else {
            continue;
        };
        let Some(su) = snapshot
            .service_users
            .iter()
            .find(|u| u.services.email && u.login.eq_ignore_ascii_case(mailbox))
        else {
            continue;
        };
        let Some(acc) = snapshot.accounts.iter().find(|a| {
            a.account.id == su.account_id && a.account.status != AccountStatus::Terminating
        }) else {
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
        let extra_addresses = doc
            .get("extraAddresses")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let display_name = doc
            .get("displayName")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::String(String::new()));
        let retention_days = doc
            .get("retentionDays")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Number(15.into()));
        let spam_bypass = doc
            .get("spamBypass")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let auto_allow_sent = doc
            .get("autoAllowSent")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let allow_by_association = doc
            .get("allowByAssociation")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let templates = doc
            .get("templates")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
        let rules_json = serde_json::json!({
            "mailbox": mailbox,
            "store": store_path,
            "extraAddresses": extra_addresses,
            "displayName": display_name,
            "retentionDays": retention_days,
            "spamBypass": spam_bypass,
            "autoAllowSent": auto_allow_sent,
            "allowByAssociation": allow_by_association,
            "dailyNotices": 100,
            "templates": templates,
        });
        let mut req_exts = vec![
            sieve_quote_str("vnd.dovecot.execute"),
            sieve_quote_str("variables"),
        ];
        if !forward.is_empty() {
            req_exts.push(sieve_quote_str("copy"));
        }
        let mut script_lines = vec![
            "# managed by xPanel: BoxTrapper, after the mailbox spam policy and before the mailbox's own filters".to_string(),
            format!("require [{}];", req_exts.join(", ")),
            format!(
                "if execute :pipe :output \"boxtrapper\" \"xpanel-boxtrapper\" [\"filter\", {}] {{",
                sieve_quote_str(&rules_path)
            ),
            "  if string :is \"${boxtrapper}\" \"hold\" {".to_string(),
            "    discard;".to_string(),
            "    stop;".to_string(),
            "  }".to_string(),
        ];
        if !forward.is_empty() {
            script_lines.push("  if string :is \"${boxtrapper}\" \"allow\" {".to_string());
            for addr in &forward {
                script_lines.push(format!("    redirect :copy {};", sieve_quote_str(addr)));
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
}

fn append_list_gate_generation(
    state_root: &Path,
    snapshot: &StateSnapshot,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) {
    let path = state_root
        .join("extended")
        .join("mail")
        .join("mailing-lists.json");
    let Ok(Some(serde_json::Value::Array(lists))) = read_json_if_exists::<serde_json::Value>(&path)
    else {
        return;
    };
    if lists.is_empty() {
        return;
    }
    let sievec_ready = Path::new("/usr/bin/sievec").is_file()
        && (Path::new("/usr/lib/dovecot/modules/sieve/lib90_sieve_extprograms_plugin.so")
            .is_file()
            || Path::new("/usr/lib64/dovecot/sieve/lib90_sieve_extprograms_plugin.so").is_file());
    let mut gate_domains: BTreeMap<String, String> = BTreeMap::new();
    let mut ensured_root = false;

    for list in lists {
        let moderation = list
            .get("moderation")
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        if moderation == "none" {
            continue;
        }
        let Some(account_id) = list.get("accountId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(address) = list.get("address").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(acc) = snapshot
            .accounts
            .iter()
            .find(|a| a.account.id == account_id && a.account.status != AccountStatus::Terminating)
        else {
            continue;
        };
        let Some((local_part, domain)) = address.split_once('@') else {
            continue;
        };
        let gate = crate::mail_ops::list_gate_address(account_id, address);
        let Some((gate_local, gate_domain)) = gate.split_once('@') else {
            continue;
        };
        let Some(rules_path) = crate::mail_ops::list_gate_rules_path(&gate) else {
            continue;
        };
        if !ensured_root {
            pre_actions.push(HostAction::EnsureDir {
                path: crate::mail_ops::MAILX_SIEVE_DIR.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            ensured_root = true;
        }
        gate_domains
            .entry(gate_domain.to_string())
            .or_insert_with(|| acc.account.username.clone());
        let script_path = format!(
            "{}/{}/{}.sieve",
            crate::mail_ops::MAILX_SIEVE_DIR,
            gate_domain,
            gate_local
        );
        let svbin_path = format!(
            "{}/{}/{}.svbin",
            crate::mail_ops::MAILX_SIEVE_DIR,
            gate_domain,
            gate_local
        );
        let store_path =
            crate::mail_ops::list_gate_store_path(&acc.account.home, domain, local_part);
        let policy = list.get("policy").and_then(|v| v.as_object());
        let members = list
            .get("members")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let moderators = policy
            .and_then(|p| p.get("moderators"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let moderated_members = policy
            .and_then(|p| p.get("moderatedMembers"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let non_member_action = policy
            .and_then(|p| p.get("nonMemberAction"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::String("hold".to_string()));
        let member_action = policy
            .and_then(|p| p.get("memberAction"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::String("hold".to_string()));
        let accept_senders = policy
            .and_then(|p| p.get("acceptSenders"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let hold_senders = policy
            .and_then(|p| p.get("holdSenders"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let reject_senders = policy
            .and_then(|p| p.get("rejectSenders"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let discard_senders = policy
            .and_then(|p| p.get("discardSenders"))
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let max_message_kb = policy
            .and_then(|p| p.get("maxMessageKb"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let notify_moderators = policy
            .and_then(|p| p.get("notifyModerators"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let notify_sender = policy
            .and_then(|p| p.get("notifySender"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let retention_days = policy
            .and_then(|p| p.get("retentionDays"))
            .and_then(|v| v.as_u64())
            .unwrap_or(14);
        let rules_json = serde_json::json!({
            "address": address,
            "store": store_path,
            "members": members,
            "moderators": moderators,
            "moderatedMembers": moderated_members,
            "posting": moderation,
            "nonMemberAction": non_member_action,
            "memberAction": member_action,
            "acceptSenders": accept_senders,
            "holdSenders": hold_senders,
            "rejectSenders": reject_senders,
            "discardSenders": discard_senders,
            "maxMessageKb": max_message_kb,
            "notifyModerators": notify_moderators,
            "notifySender": notify_sender,
            "retentionDays": retention_days,
        });
        let script_content = format!(
            "# managed by xPanel: posting check of a mailing list\n\
             require [\"vnd.dovecot.execute\"];\n\
             if execute :pipe \"xpanel-list-gate\" [\"filter\", {}] {{\n\
             \x20 discard;\n\
             \x20 stop;\n\
             }}\n",
            sieve_quote_str(&rules_path)
        );
        files.push(RenderedConfigFile {
            path: rules_path,
            content: rules_json.to_string(),
            mode: 0o640,
            owner: "root".to_string(),
            group: acc.account.username.clone(),
        });
        files.push(RenderedConfigFile {
            path: script_path.clone(),
            content: script_content,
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
    for (domain, group) in gate_domains {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{}/{}", crate::mail_ops::MAILX_SIEVE_DIR, domain),
            mode: 0o750,
            owner: "root".to_string(),
            group,
        });
    }
}

fn append_host_tasks_generation(
    state_root: &Path,
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> bool {
    let scheduler_path = state_root
        .join("extended")
        .join("server")
        .join("host-scheduler.json");
    let Ok(Some(scheduler)) = read_json_if_exists::<serde_json::Value>(&scheduler_path) else {
        return false;
    };
    let scripts = scheduler
        .get("scripts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let hooks = scheduler
        .get("hooks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let tasks = scheduler
        .get("tasks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let triggers = scheduler
        .get("triggers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if scripts.is_empty() && hooks.is_empty() && tasks.is_empty() {
        return false;
    }

    pre_actions.push(HostAction::EnsureDir {
        path: HOST_TASK_DIR.to_string(),
        mode: 0o700,
        owner: "root".to_string(),
        group: "root".to_string(),
    });

    let domains: BTreeMap<&str, &str> = snapshot
        .domains
        .iter()
        .map(|d| (d.name.as_str(), d.doc_root.as_str()))
        .collect();
    let mut scripts_by_id: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for s in &scripts {
        if let Some(id) = s.get("id").and_then(|v| v.as_str()) {
            scripts_by_id.insert(id.to_string(), s.clone());
        }
    }

    let script_argv = |script_id: &str| -> Option<Vec<String>> {
        let s = scripts_by_id.get(script_id)?;
        let lang = s.get("language").and_then(|v| v.as_str()).unwrap_or("sh");
        let bin = match lang {
            "python" => "/usr/bin/python3",
            "php" => "/usr/bin/php",
            "bash" => "/bin/bash",
            _ => "/bin/sh",
        };
        let mut argv = vec![
            bin.to_string(),
            format!("{HOST_TASK_DIR}/{script_id}.script"),
        ];
        if let Some(args) = s.get("args").and_then(|v| v.as_str()) {
            for line in args.lines().map(str::trim).filter(|l| !l.is_empty()) {
                argv.push(line.to_string());
            }
        }
        Some(argv)
    };

    let push_spec_and_service =
        |files: &mut Vec<RenderedConfigFile>, id: &str, spec: serde_json::Value| {
            files.push(RenderedConfigFile {
                path: format!("{HOST_TASK_DIR}/{id}.json"),
                content: format!("{spec}\n"),
                mode: 0o600,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            let unit_content = format!(
                "# Managed by xPanel — host task {id}\n\
             [Unit]\n\
             Description=xPanel host task {id}\n\n\
             [Service]\n\
             Type=oneshot\n\
             ExecStart={HOST_TASK_PROGRAM} {id}\n\
             StandardInput=null\n\
             Nice=10\n\
             CPUWeight=50\n\
             IOSchedulingClass=best-effort\n\
             IOSchedulingPriority=7\n\
             TimeoutStartSec=6h\n"
            );
            files.push(RenderedConfigFile {
                path: format!("/etc/systemd/system/xpanel-task-{id}.service"),
                content: unit_content,
                mode: 0o644,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        };

    for s in &scripts {
        let Some(id) = s.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let name = s.get("name").and_then(|v| v.as_str()).unwrap_or(id);
        let raw_content = s.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let content = if raw_content.ends_with('\n') {
            raw_content.to_string()
        } else {
            format!("{raw_content}\n")
        };
        files.push(RenderedConfigFile {
            path: format!("{HOST_TASK_DIR}/{id}.script"),
            content,
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
        let argv = script_argv(id).unwrap_or_default();
        let spec = serde_json::json!({
            "id": id,
            "name": name,
            "steps": [{ "argv": argv }],
            "stamped": false,
            "returns": s.get("returns").cloned().unwrap_or_else(|| serde_json::json!("string")),
            "alert": false,
            "retention": serde_json::Value::Null,
            "triggers": [],
            "refuse": serde_json::Value::Null,
        });
        push_spec_and_service(files, id, spec);
    }

    for hook in &hooks {
        let Some(id) = hook.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(script_id) = hook.get("scriptId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(argv) = script_argv(script_id) else {
            continue;
        };
        let name = hook.get("name").and_then(|v| v.as_str()).unwrap_or(id);
        let returns = scripts_by_id
            .get(script_id)
            .and_then(|s| s.get("returns"))
            .cloned()
            .unwrap_or_else(|| serde_json::json!("string"));
        let spec = serde_json::json!({
            "id": id,
            "name": name,
            "steps": [{ "argv": argv }],
            "stamped": false,
            "returns": returns,
            "alert": false,
            "retention": serde_json::Value::Null,
            "triggers": [],
            "refuse": serde_json::Value::Null,
        });
        push_spec_and_service(files, id, spec);
    }

    for task in &tasks {
        let Some(id) = task.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let name = task.get("name").and_then(|v| v.as_str()).unwrap_or(id);
        let task_type = task.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let target = task.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let exclude: Vec<String> = task
            .get("exclude")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| format!("--exclude={l}"))
            .collect();
        let backup_dir = format!("{HOST_TASK_BACKUP_DIR}/{id}");
        let is_backup = matches!(
            task_type,
            "directory-backup" | "site-backup" | "database-backup"
        );
        let (steps, refuse) = match task_type {
            "command" => {
                let argv: Vec<String> = task
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                (
                    serde_json::json!([{ "argv": argv }]),
                    serde_json::Value::Null,
                )
            }
            "script" => {
                let sid = task.get("scriptId").and_then(|v| v.as_str()).unwrap_or("");
                let argv = script_argv(sid).unwrap_or_default();
                (
                    serde_json::json!([{ "argv": argv }]),
                    serde_json::Value::Null,
                )
            }
            "url" => (
                serde_json::json!([{ "url": target }]),
                serde_json::Value::Null,
            ),
            "log-rotation" => (
                serde_json::json!([{ "argv": ["/usr/sbin/logrotate", "--force", "/etc/logrotate.d/xpanel"] }]),
                serde_json::Value::Null,
            ),
            "memory-release" => (
                serde_json::json!([
                    { "argv": ["/usr/bin/sync"] },
                    { "argv": ["/usr/sbin/sysctl", "-w", "vm.drop_caches=3"] }
                ]),
                serde_json::Value::Null,
            ),
            "time-sync" => {
                let argv = if os.family == OsFamily::Rhel {
                    serde_json::json!(["/usr/bin/chronyc", "makestep"])
                } else {
                    serde_json::json!([
                        "/usr/bin/systemctl",
                        "restart",
                        "systemd-timesyncd.service"
                    ])
                };
                (
                    serde_json::json!([{ "argv": argv }]),
                    serde_json::Value::Null,
                )
            }
            "directory-backup" => {
                let mut argv = vec![
                    "/usr/bin/tar".to_string(),
                    "--create".to_string(),
                    "--zstd".to_string(),
                    format!("--file={backup_dir}/{{stamp}}.tar.zst"),
                ];
                argv.extend(exclude);
                argv.push(format!("--directory={target}"));
                argv.push("--".to_string());
                argv.push(".".to_string());
                (
                    serde_json::json!([{ "argv": argv }]),
                    serde_json::Value::Null,
                )
            }
            "site-backup" => {
                if let Some(doc_root) = domains.get(target) {
                    let mut argv = vec![
                        "/usr/bin/tar".to_string(),
                        "--create".to_string(),
                        "--zstd".to_string(),
                        format!("--file={backup_dir}/{{stamp}}.tar.zst"),
                    ];
                    argv.extend(exclude);
                    argv.push(format!("--directory={doc_root}"));
                    argv.push("--".to_string());
                    argv.push(".".to_string());
                    (
                        serde_json::json!([{ "argv": argv }]),
                        serde_json::Value::Null,
                    )
                } else {
                    (serde_json::json!([]), serde_json::json!("site_not_found"))
                }
            }
            "database-backup" => (
                serde_json::json!([
                    { "argv": ["/usr/bin/mariadb-dump", "--single-transaction", "--quick", format!("--result-file={backup_dir}/{{stamp}}.sql"), "--databases", target] },
                    { "argv": ["/usr/bin/zstd", "--rm", "--quiet", format!("{backup_dir}/{{stamp}}.sql")] }
                ]),
                serde_json::Value::Null,
            ),
            _ => (
                serde_json::json!([]),
                serde_json::json!("unsupported_task_type"),
            ),
        };
        let returns = if task_type == "script" {
            let sid = task.get("scriptId").and_then(|v| v.as_str()).unwrap_or("");
            scripts_by_id
                .get(sid)
                .and_then(|s| s.get("returns"))
                .cloned()
                .unwrap_or_else(|| serde_json::json!("string"))
        } else {
            serde_json::json!("string")
        };
        let task_triggers: Vec<serde_json::Value> = triggers
            .iter()
            .filter(|tr| tr.get("taskId").and_then(|v| v.as_str()) == Some(id))
            .filter_map(|tr| {
                let target_id = tr.get("targetId").and_then(|v| v.as_str())?;
                Some(serde_json::json!({
                    "id": tr.get("id"),
                    "name": tr.get("name"),
                    "match": tr.get("match"),
                    "value": tr.get("value"),
                    "target": format!("xpanel-task-{target_id}.service"),
                }))
            })
            .collect();
        let keep = task.get("keep").and_then(|v| v.as_u64()).unwrap_or(7);
        let spec = serde_json::json!({
            "id": id,
            "name": name,
            "steps": steps,
            "stamped": is_backup,
            "returns": returns,
            "alert": task.get("alert").and_then(|v| v.as_bool()).unwrap_or(false),
            "retention": if is_backup { serde_json::json!({ "dir": backup_dir, "keep": keep }) } else { serde_json::Value::Null },
            "triggers": task_triggers,
            "refuse": refuse,
        });
        push_spec_and_service(files, id, spec);

        let cycle = task
            .get("cycle")
            .and_then(|v| v.as_str())
            .unwrap_or("manual");
        if let Some(timer_lines) = render_host_task_timer_lines(cycle, task) {
            let timer_unit = format!("xpanel-task-{id}.timer");
            let timer_content = format!(
                "# Managed by xPanel — host task schedule {id}\n\
                 [Unit]\n\
                 Description=xPanel host task schedule {id}\n\n\
                 [Timer]\n\
                 {}\n\
                 AccuracySec=1s\n\
                 Persistent=false\n\
                 Unit=xpanel-task-{id}.service\n\n\
                 [Install]\n\
                 WantedBy=timers.target\n",
                timer_lines.join("\n")
            );
            files.push(RenderedConfigFile {
                path: format!("/etc/systemd/system/{timer_unit}"),
                content: timer_content,
                mode: 0o644,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            let enabled = task
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if enabled {
                post_actions.push(HostAction::Systemd {
                    verb: "enable".to_string(),
                    unit: timer_unit.clone(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: "start".to_string(),
                    unit: timer_unit,
                });
            } else {
                post_actions.push(HostAction::Systemd {
                    verb: "stop".to_string(),
                    unit: timer_unit.clone(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: "disable".to_string(),
                    unit: timer_unit,
                });
            }
        }
    }

    true
}

fn render_host_task_timer_lines(cycle: &str, task: &serde_json::Value) -> Option<Vec<String>> {
    let every = task
        .get("every")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let minute = task
        .get("minute")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(59);
    let hour = task
        .get("hour")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(23);
    let day = task
        .get("day")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 31);
    let weekday = task.get("weekday").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let clock = format!("{hour:02}:{minute:02}:00 UTC");
    match cycle {
        "manual" => None,
        "seconds" => Some(vec![
            format!("OnActiveSec={every}s"),
            format!("OnUnitActiveSec={every}s"),
        ]),
        "minutes" => Some(vec![format!("OnCalendar=*-*-* *:00/{every}:00 UTC")]),
        "hourly" => Some(vec![format!("OnCalendar=*-*-* *:{minute:02}:00 UTC")]),
        "hours" => Some(vec![format!(
            "OnCalendar=*-*-* 00/{every}:{minute:02}:00 UTC"
        )]),
        "daily" => Some(vec![format!("OnCalendar=*-*-* {clock}")]),
        "days" => Some(vec![format!("OnCalendar=*-*-01/{every} {clock}")]),
        "weekly" => {
            let wd = DAYS.get(weekday).copied().unwrap_or("Sun");
            Some(vec![format!("OnCalendar={wd} *-*-* {clock}")])
        }
        "monthly" => Some(vec![format!("OnCalendar=*-*-{day:02} {clock}")]),
        _ => None,
    }
}

pub struct HostReconciler {
    pub store: Arc<FileDesiredStateStore>,
    pub db: Arc<dyn AgentDbPort>,
    pub executor: Arc<LinuxHostExecutor>,
    pub os: SupportedOs,
    pub quota_filesystem: Option<String>,
    pub journal: ReconcilerJournal,
    pub events_tx: broadcast::Sender<LiveEvent>,
    lock: Mutex<()>,
}

impl HostReconciler {
    pub fn new(
        store: Arc<FileDesiredStateStore>,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
        os: SupportedOs,
        quota_filesystem: Option<String>,
    ) -> Self {
        let journal = ReconcilerJournal::new(store.root_dir());
        let (events_tx, _) = broadcast::channel(256);
        Self {
            store,
            db,
            executor,
            os,
            quota_filesystem,
            journal,
            events_tx,
            lock: Mutex::new(()),
        }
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

    pub async fn check_drift(&self) -> Result<DriftReport> {
        let active = self.db.latest_active_generation().await?;
        let manifest = match active {
            Some(g) => self.journal.read_manifest(g.id)?,
            None => None,
        };
        detect_host_drift(&self.executor, manifest.as_ref()).await
    }

    pub async fn reconcile_async(
        &self,
        force: bool,
        actor: &str,
        scope: LiveEventScope,
    ) -> Result<ReconcileOutcome> {
        let _guard = self.lock.lock().await;
        let started = Instant::now();

        if let Some(active_journal) = self.journal.read_active_journal()? {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                format!(
                    "an existing reconciliation journal for generation {} (phase {}) requires inspection before continuing",
                    active_journal.generation_id, active_journal.phase
                ),
                &[("stateChanged", serde_json::json!(false))],
            ));
        }

        let snapshot = self.store.read_snapshot()?;
        let current_gen = self.db.latest_active_generation().await?;
        let previous_manifest = match current_gen.as_ref() {
            Some(g) => self.journal.read_manifest(g.id)?,
            None => None,
        };

        let compiled = compile_desired_generation_for_root(
            &snapshot,
            &self.os,
            self.quota_filesystem.as_deref(),
            Some(self.store.root_dir()),
            resolve_host_bin_dir().as_deref(),
        )?;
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

        let mut repaired_drift_count = 0usize;
        if !force
            && let (Some(cur), Some(prev_m)) = (&current_gen, &previous_manifest)
            && cur.checksum == files_checksum
            && prev_m.effects_checksum.as_deref() == Some(effects_checksum.as_str())
        {
            let drift = detect_host_drift(&self.executor, Some(prev_m)).await?;
            if !drift.has_drift && !drift.manifest_missing {
                return Ok(ReconcileOutcome {
                    status: "noop".to_string(),
                    generation: Some(cur.clone()),
                    state_checksum: Some(snapshot.checksum),
                    files_count: None,
                    duration_ms: None,
                    removed_files_count: None,
                    repaired_drift_count: None,
                    rolled_back: None,
                    restored_generation_id: None,
                    failed_test: None,
                    error: None,
                    verification_required: None,
                });
            }
            repaired_drift_count = drift.items.len();
        }

        let pending_gen = self.db.create_generation(&files_checksum, actor).await?;
        self.emit_stage(
            pending_gen.id,
            "render",
            "running",
            &scope,
            Some(&format!("Rendering {} files", compiled.files.len())),
        );
        self.store
            .save_generation_snapshot(pending_gen.id, &snapshot)?;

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
        let diff = diff_manifests(previous_manifest.as_ref(), &candidate_manifest);

        let mut previous_files_backup = Vec::new();
        for f in &compiled.files {
            let prev = self.executor.read_file(&f.path).await?;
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
            let prev = self.executor.read_file(&rem.path).await?;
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
            previous_manifest: previous_manifest.clone(),
            diff: diff.clone(),
            previous_files_backup,
            completed_pre_actions: 0,
            switched_file_paths: Vec::new(),
            removed_file_paths: Vec::new(),
            stopped_obsolete_units: Vec::new(),
            completed_post_actions: 0,
            reloaded_units: Vec::new(),
            verified_units: Vec::new(),
            error: None,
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
        journal_record.phase = "activate".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.emit_stage(pending_gen.id, "switch", "running", &scope, None);

        let activate_res: Result<()> = async {
            for action in &compiled.pre_actions {
                self.executor.run_action(action).await?;
                journal_record.completed_pre_actions += 1;
            }
            for f in &staged_files {
                self.executor
                    .write_file(&f.path, &f.content, f.mode, &f.owner, &f.group)
                    .await?;
                journal_record.switched_file_paths.push(f.path.clone());
            }
            for rem in &diff.removed {
                self.executor.remove_path(&rem.path).await?;
                journal_record.removed_file_paths.push(rem.path.clone());
            }
            for test in &compiled.tests {
                let res = self.executor.run_test(test).await?;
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
            let mut stopped_any_unit = false;
            for unit in &diff.removed_units {
                if !unit.starts_with("xpanel-") {
                    continue;
                }
                let _ = self
                    .executor
                    .run_command(&[
                        "/usr/bin/systemctl".to_string(),
                        "stop".to_string(),
                        "--".to_string(),
                        unit.clone(),
                    ])
                    .await;
                let _ = self
                    .executor
                    .run_command(&[
                        "/usr/bin/systemctl".to_string(),
                        "disable".to_string(),
                        "--".to_string(),
                        unit.clone(),
                    ])
                    .await;
                journal_record.stopped_obsolete_units.push(unit.clone());
                stopped_any_unit = true;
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
            for action in &compiled.post_actions {
                self.executor.run_action(action).await?;
                journal_record.completed_post_actions += 1;
            }
            Ok(())
        }
        .await;

        if let Err(stage_err) = activate_res {
            let err_msg = stage_err.message.clone();
            self.emit_stage(pending_gen.id, "switch", "failed", &scope, Some(&err_msg));
            let touched_paths: std::collections::BTreeSet<&str> = journal_record
                .switched_file_paths
                .iter()
                .chain(journal_record.removed_file_paths.iter())
                .map(String::as_str)
                .collect();
            let mut rb_ok = true;
            for backup in &journal_record.previous_files_backup {
                if !touched_paths.contains(backup.path.as_str()) {
                    continue;
                }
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
                        rb_ok = false;
                    }
                } else if self.executor.remove_path(&backup.path).await.is_err() {
                    rb_ok = false;
                }
            }
            journal_record.phase = if rb_ok {
                "rolled_back".to_string()
            } else {
                "needs_attention".to_string()
            };
            journal_record.error = Some(err_msg.clone());
            let _ = self.journal.save_journal(&mut journal_record);
            let rb_gen = self.db.mark_rolled_back(pending_gen.id).await?;
            return Ok(ReconcileOutcome {
                status: "failed".to_string(),
                generation: Some(rb_gen),
                state_checksum: None,
                files_count: None,
                duration_ms: None,
                removed_files_count: None,
                repaired_drift_count: None,
                rolled_back: Some(rb_ok),
                restored_generation_id: current_gen.map(|g| g.id),
                failed_test: Some("switch".to_string()),
                error: Some(err_msg),
                verification_required: if rb_ok { None } else { Some(true) },
            });
        }

        self.emit_stage(pending_gen.id, "switch", "passed", &scope, None);

        let applied_gen = self.db.activate_generation(pending_gen.id).await?;
        self.journal.write_manifest(&candidate_manifest)?;
        journal_record.phase = "committed".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.journal.cleanup_staging_dir(pending_gen.id);
        self.db.reindex_from_state(&snapshot).await?;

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
            scope,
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
            rolled_back: None,
            restored_generation_id: None,
            failed_test: None,
            error: None,
            verification_required: None,
        })
    }

    pub async fn resolve_failed_generation(
        &self,
        gen_id: u64,
        actor: &str,
    ) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let Some(mut journal_record) = self.journal.read_generation_journal(gen_id)? else {
            return Err(xpanel_err(
                ErrorCode::NotFound,
                format!("generation journal {gen_id} not found"),
            ));
        };
        journal_record.phase = "failed".to_string();
        self.journal.cleanup_staging_dir(gen_id);
        self.journal.save_journal(&mut journal_record)?;
        let _ = self.db.mark_failed(gen_id, "resolved by operator").await;
        let _ = self
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "generation.failed_resolved".to_string(),
                target: format!("generation:{gen_id}"),
                detail: BTreeMap::new(),
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await;
        Ok(serde_json::json!({ "resolved": true, "generationId": gen_id }))
    }

    pub async fn rollback_admission(&self) -> Result<serde_json::Value> {
        let active = self.db.latest_active_generation().await?;
        let rev = self.store.get_revision()?;
        let pending_journal = self.journal.read_active_journal()?.is_some();
        let mut eligible = Vec::new();
        if let Some(ref act) = active {
            for candidate_id in (1..act.id).rev().take(10) {
                if let Ok(Some(gen_rec)) = self.db.get_generation(candidate_id).await
                    && self.store.read_generation_snapshot(candidate_id)?.is_some()
                {
                    eligible.push(serde_json::json!({
                        "generationId": gen_rec.id,
                        "checksum": gen_rec.checksum,
                        "createdAt": gen_rec.created_at,
                    }));
                }
            }
        }
        Ok(serde_json::json!({
            "canRollback": active.is_some() && !pending_journal && !eligible.is_empty(),
            "sourceRevision": rev,
            "activeGeneration": active,
            "eligibleTargets": eligible,
        }))
    }

    pub async fn rollback_to_generation(
        &self,
        gen_id: u64,
        actor: &str,
        expected_revision: Option<u64>,
    ) -> Result<ReconcileOutcome> {
        self.store.rollback_generation(
            &gen_id.to_string(),
            &xpanel_state::MutationOptions {
                expected_revision,
                fencing_token: None,
            },
        )?;
        self.reconcile_async(true, actor, LiveEventScope::default())
            .await
    }

    pub async fn collect_account_metrics(&self) -> Result<usize> {
        let snapshot = self.store.read_snapshot()?;
        let now = now_iso_utc();
        let mut count = 0usize;
        for acc in &snapshot.accounts {
            if acc.account.status == AccountStatus::Terminating {
                continue;
            }
            if let Some(metrics) = self.executor.read_slice_metrics(acc.account.uid).await? {
                let val = serde_json::to_value(&metrics).unwrap_or_default();
                self.db
                    .record_account_metrics(&acc.account.id, &now, &val)
                    .await?;
                count += 1;
            }
        }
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
    use super::{HOST_TASK_PROGRAM, compile_desired_generation_for_root};
    use crate::executor::HostAction;
    use crate::ports::{AccountRecord, CronJobRecord, ExtendedAccountFields, StateSnapshot};
    use std::fs;
    use xpanel_core::{Account, AccountStatus, OsFamily, ShellAccess};
    use xpanel_os::{SupportedOs, SupportedOsId};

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
    fn compile_generation_renders_cron_and_copies_rust_host_binaries() {
        let dir = std::env::temp_dir().join(format!("xpanel-rec-test-{}", uuid::Uuid::new_v4()));
        let bin_dir = dir.join("bin");
        let state_root = dir.join("state");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&state_root).unwrap();
        fs::write(bin_dir.join("xpanel-boxtrapper"), b"\x7fELF").unwrap();
        fs::write(bin_dir.join("xpanel-list-gate"), b"\x7fELF").unwrap();
        fs::write(bin_dir.join("xpanel-host-task"), b"\x7fELF").unwrap();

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
            None,
            Some(&state_root),
            Some(&bin_dir),
        )
        .expect("compile_desired_generation_for_root");
        assert!(compiled.files.iter().any(|f| {
            f.path == "/etc/systemd/system/xpanel-cron-alice-22222222-2222-4222-8222-222222222222.service"
        }));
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
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compile_full_generation_produces_web_fpm_mail_ftp_dns_db_dav_and_hardening() {
        use super::build_generation_manifest;
        use crate::ports::{
            CertificateRecord, DatabaseGrantEntry, DatabaseRecord, DatabaseUserRecord,
            DnsRecordEntry, DnsZoneRecord, DomainPhpConfig, DomainRecord, FeatureListRecord,
            PlanRecord, ServerRecord, ServerSettingsRecord, ServiceCapabilities, ServiceUserRecord,
        };
        use std::collections::BTreeMap;
        use xpanel_core::{
            ApacheMpm, DomainKind, Engine, Limit, PhpHandler, PlanCaps, ResourceLimits, SiteType,
        };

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
                    web: None,
                    ssh: None,
                    ftp: None,
                    edge: None,
                    default_ttl: None,
                },
            }),
            plans: vec![PlanRecord {
                id: plan_id.clone(),
                name: "Standard".to_string(),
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
                disabled: Vec::new(),
            }],
            accounts: vec![
                make_account(&acc_a_id, "alice", 20003, "alice.example.test", None),
                make_account(
                    &acc_b_id,
                    "bob",
                    20004,
                    "bob.example.test",
                    Some("99999999-9999-4999-8999-999999999999"),
                ),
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
                        ini: BTreeMap::new(),
                    }),
                    wildcard: false,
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
                        ini: BTreeMap::new(),
                    }),
                    wildcard: false,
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
                id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
                account_id: acc_a_id.clone(),
                login: "info@alice.example.test".to_string(),
                local_part: Some("info".to_string()),
                domain_id: None,
                services: ServiceCapabilities {
                    email: true,
                    ftp: true,
                    webdisk: false,
                },
                mail_quota_mb: Some(Limit::Bounded(512)),
                ftp_dir: Some("public_html".to_string()),
                webdisk_read_only: None,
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
            ..Default::default()
        };

        let compiled =
            compile_desired_generation_for_root(&snap, &test_os(), Some("/home"), None, None)
                .expect("compile_desired_generation_for_root");
        let paths: std::collections::BTreeSet<&str> =
            compiled.files.iter().map(|f| f.path.as_str()).collect();
        for required in [
            "/etc/sysctl.d/90-xpanel-symlink-protection.conf",
            "/opt/xpanel/bin/jailshell",
            "/etc/hostname",
            "/etc/hosts",
            "/etc/logrotate.d/xpanel",
            "/etc/nftables.conf",
            "/etc/ssh/sshd_config.d/00-xpanel.conf",
            "/etc/nginx/nginx.conf",
            "/etc/nginx/conf.d/000-xpanel-default.conf",
            "/etc/nginx/conf.d/xpanel-alice.conf",
            "/etc/nginx/conf.d/xpanel-bob.conf",
            "/etc/apache2/sites-enabled/000-xpanel-base.conf",
            "/etc/apache2/sites-enabled/000-xpanel-mpm.conf",
            "/etc/apache2/sites-enabled/xpanel-site-alice.example.test.conf",
            "/etc/apache2/sites-enabled/xpanel-site-bob.example.test.conf",
            "/etc/xpanel/php-fpm/8.3/alice.conf",
            "/etc/xpanel/php-fpm/8.3/alice.pool.conf",
            "/etc/xpanel/php-fpm/8.3/bob.conf",
            "/etc/xpanel/php-fpm/8.3/bob.pool.conf",
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            "/etc/systemd/system/xpanel-php-fpm-bob-8.3.service",
            "/etc/systemd/system/xpanel-20003.slice",
            "/etc/systemd/system/xpanel-20004.slice",
            "/etc/systemd/system/user-20003.slice.d/50-xpanel.conf",
            "/etc/systemd/system/user-20004.slice.d/50-xpanel.conf",
            "/etc/xpanel/account-probe/probe.php",
            "/usr/share/xpanel/default/index.html",
            "/usr/share/xpanel/suspended/index.html",
            "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf",
            "/etc/dovecot/conf.d/95-xpanel-sieve.conf",
            "/etc/dovecot/xpanel/domains/alice.example.test.passwd",
            "/etc/postfix/xpanel/main.cf.fragment",
            "/etc/postfix/xpanel/master.cf.fragment",
            "/etc/postfix/xpanel/virtual_domains",
            "/etc/postfix/xpanel/virtual_mailboxes",
            "/etc/pure-ftpd/pureftpd.passwd",
            "/etc/pure-ftpd/conf/ChrootEveryone",
            "/etc/powerdns/named.conf.xpanel-zones",
            "/var/lib/powerdns/zones/alice.example.test.zone",
            "/etc/xpanel/runtime/dav-radicale.py",
            "/etc/systemd/system/xpanel-caldav-alice.service",
            "/etc/systemd/system/xpanel-caldav-alice.socket",
        ] {
            assert!(
                paths.contains(required),
                "missing compiled path: {required}"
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
            "xpanel-php-fpm-bob-8.3.service",
        ] {
            assert!(
                manifest.managed_units.iter().any(|u| u == unit),
                "missing managed unit {unit} in {:?}",
                manifest.managed_units
            );
        }
    }
}
