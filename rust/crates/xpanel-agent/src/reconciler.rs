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
use xpanel_core::{AccountStatus, AuditOutcome, Engine, ErrorCode, Limit, OsFamily, Result};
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
        atomic_write_json(&self.history_journal_path(record.generation_id), record, 0o600)?;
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
        return (
            "systemd".to_string(),
            format!("systemd:{path}"),
            Vec::new(),
        );
    }
    ("system".to_string(), "server".to_string(), Vec::new())
}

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
        if let HostAction::Systemd { verb, unit } = action {
            if verb == "enable" || verb == "start" {
                managed_units.insert(unit.clone());
            }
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

fn format_limit_value(limit: Limit, scale: u64) -> String {
    match limit {
        Limit::Unlimited => "max".to_string(),
        Limit::Bounded(n) => n.saturating_mul(scale).to_string(),
    }
}

pub fn compile_desired_generation(
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    quota_filesystem: Option<&str>,
) -> CompiledGeneration {
    let mut files = Vec::new();
    let mut tests = Vec::new();
    let mut pre_actions = Vec::new();
    let mut post_actions = Vec::new();

    // Symlink protection sysctl (99-xpanel-symlink.conf)
    files.push(RenderedConfigFile {
        path: "/etc/sysctl.d/99-xpanel-symlink.conf".to_string(),
        content: "# Managed by xPanel\nfs.protected_hardlinks = 1\nfs.protected_symlinks = 1\n"
            .to_string(),
        mode: 0o644,
        owner: "root".to_string(),
        group: "root".to_string(),
    });

    if let Some(srv) = &snapshot.server {
        let nginx_bin = if Path::new("/usr/sbin/nginx").exists() {
            "/usr/sbin/nginx"
        } else {
            "/usr/bin/nginx"
        };
        tests.push(ConfigTestSpec {
            name: "nginx".to_string(),
            argv: vec![nginx_bin.to_string(), "-t".to_string()],
        });
        if srv.settings.engine == Engine::Apache {
            let apache_ctl = if os.family == OsFamily::Debian {
                "/usr/sbin/apache2ctl"
            } else {
                "/usr/sbin/apachectl"
            };
            tests.push(ConfigTestSpec {
                name: "apache".to_string(),
                argv: vec![apache_ctl.to_string(), "configtest".to_string()],
            });
        }
        post_actions.push(HostAction::Systemd {
            verb: "reload".to_string(),
            unit: "nginx.service".to_string(),
        });
    }

    let plans_by_id: BTreeMap<&str, &crate::ports::PlanRecord> =
        snapshot.plans.iter().map(|p| (p.id.as_str(), p)).collect();

    for acc_rec in &snapshot.accounts {
        let acc = &acc_rec.account;
        if acc.status == AccountStatus::Terminating {
            continue;
        }
        if let Some(plan) = plans_by_id.get(acc.plan_id.as_str()) {
            let res = acc_rec.effective_resources(plan);
            let slice_unit = format!("xpanel-{}.slice", acc.uid);
            let slice_path = format!("/etc/systemd/system/{slice_unit}");
            let cpu_quota = match res.cpu_percent {
                Limit::Unlimited => "infinity".to_string(),
                Limit::Bounded(p) => format!("{p}%"),
            };
            let mem_max = match res.memory_mb {
                Limit::Unlimited => "infinity".to_string(),
                Limit::Bounded(m) => format!("{m}M"),
            };
            let tasks_max = match res.max_processes {
                Limit::Unlimited => "infinity".to_string(),
                Limit::Bounded(n) => n.to_string(),
            };
            let slice_content = format!(
                "# Managed by xPanel for account {}\n[Unit]\nDescription=xPanel Slice for {}\n\n[Slice]\nSlice=xpanel.slice\nCPUAccounting=yes\nMemoryAccounting=yes\nIOAccounting=yes\nTasksAccounting=yes\nCPUQuota={}\nMemoryMax={}\nTasksMax={}\n",
                acc.username, acc.username, cpu_quota, mem_max, tasks_max
            );
            files.push(RenderedConfigFile {
                path: slice_path,
                content: slice_content,
                mode: 0o644,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            let _ = format_limit_value(res.memory_mb, 1024 * 1024);

            if let Some(fs_mount) = quota_filesystem {
                if let Limit::Bounded(disk_mb) = res.disk_mb {
                    let kb = disk_mb.saturating_mul(1024);
                    pre_actions.push(HostAction::SetQuota {
                        user: acc.username.clone(),
                        filesystem: fs_mount.to_string(),
                        block_soft_kb: kb,
                        block_hard_kb: kb,
                    });
                }
            }
        }
    }

    // PowerDNS zone catalog when zones exist
    if !snapshot.zones.is_empty() {
        let mut catalog_lines = vec!["// Managed by xPanel: PowerDNS BIND zone catalog".to_string()];
        for z in &snapshot.zones {
            let zone_path = format!("/var/lib/powerdns/zones/{}.zone", z.name);
            catalog_lines.push(format!(
                "zone \"{}\" {{ type master; file \"{zone_path}\"; }};",
                z.name
            ));
            let mut zone_body = format!("$ORIGIN {}.\n$TTL 3600\n", z.name);
            for r in &z.records {
                if let Some(prio) = r.priority {
                    zone_body.push_str(&format!(
                        "{} {} IN {} {} {}\n",
                        r.name, r.ttl, r.record_type, prio, r.content
                    ));
                } else {
                    zone_body.push_str(&format!(
                        "{} {} IN {} {}\n",
                        r.name, r.ttl, r.record_type, r.content
                    ));
                }
            }
            files.push(RenderedConfigFile {
                path: zone_path,
                content: zone_body,
                mode: 0o644,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        }
        files.push(RenderedConfigFile {
            path: "/etc/powerdns/named.conf.xpanel-zones".to_string(),
            content: format!("{}\n", catalog_lines.join("\n")),
            mode: 0o644,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }

    CompiledGeneration {
        files,
        tests,
        pre_actions,
        post_actions,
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

        let compiled = compile_desired_generation(
            &snapshot,
            &self.os,
            self.quota_filesystem.as_deref(),
        );
        let files_checksum = compute_files_checksum(&compiled.files);
        let all_actions: Vec<&HostAction> = compiled
            .pre_actions
            .iter()
            .chain(compiled.post_actions.iter())
            .collect();
        let effects_checksum =
            sha256_hex(serde_json::to_string(&all_actions).unwrap_or_default().as_bytes());

        let mut repaired_drift_count = 0usize;
        if !force {
            if let (Some(cur), Some(prev_m)) = (&current_gen, &previous_manifest) {
                if cur.checksum == files_checksum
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
            }
        }

        let pending_gen = self.db.create_generation(&files_checksum, actor).await?;
        self.emit_stage(
            pending_gen.id,
            "render",
            "running",
            &scope,
            Some(&format!("Rendering {} files", compiled.files.len())),
        );
        self.store.save_generation_snapshot(pending_gen.id, &snapshot)?;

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

        // Stage 2: Test
        journal_record.phase = "test".to_string();
        self.journal.save_journal(&mut journal_record)?;
        self.emit_stage(
            pending_gen.id,
            "test",
            "running",
            &scope,
            Some(&format!("Running {} config tests", compiled.tests.len())),
        );
        let staged_files = self
            .journal
            .verify_staged_integrity(pending_gen.id, &candidate_manifest)?;

        for test in &compiled.tests {
            let res = self.executor.run_test(test).await?;
            candidate_manifest.test_results.push(RecordedConfigTestResult {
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
                journal_record.phase = "failed".to_string();
                journal_record.error = Some(err_msg.clone());
                self.journal.cleanup_staging_dir(pending_gen.id);
                self.journal.save_journal(&mut journal_record)?;
                let failed_gen = self.db.mark_failed(pending_gen.id, &err_msg).await?;
                self.emit_stage(pending_gen.id, "test", "failed", &scope, Some(&err_msg));
                let mut detail = BTreeMap::new();
                detail.insert("failedTest".into(), serde_json::json!(test.name));
                detail.insert("error".into(), serde_json::json!(err_msg));
                let _ = self
                    .db
                    .append_audit(NewAuditEntry {
                        actor: actor.to_string(),
                        action: "reconcile.failed".to_string(),
                        target: format!("generation:{}", pending_gen.id),
                        detail,
                        outcome: AuditOutcome::Failed,
                        principal_id: None,
                        ip: None,
                    })
                    .await;
                return Ok(ReconcileOutcome {
                    status: "failed".to_string(),
                    generation: Some(failed_gen),
                    state_checksum: None,
                    files_count: None,
                    duration_ms: None,
                    removed_files_count: None,
                    repaired_drift_count: None,
                    rolled_back: Some(false),
                    restored_generation_id: None,
                    failed_test: Some(test.name.clone()),
                    error: Some(err_msg),
                    verification_required: Some(false),
                });
            }
        }
        self.db.mark_tested(pending_gen.id).await?;
        self.emit_stage(pending_gen.id, "test", "passed", &scope, None);

        // Stage 3: Activate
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
            let mut rb_ok = true;
            for backup in &journal_record.previous_files_backup {
                if backup.existed {
                    if let Some(ref content) = backup.content {
                        if self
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
        detail.insert(
            "filesCount".into(),
            serde_json::json!(compiled.files.len()),
        );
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
                if let Ok(Some(gen_rec)) = self.db.get_generation(candidate_id).await {
                    if self
                        .store
                        .read_generation_snapshot(candidate_id)?
                        .is_some()
                    {
                        eligible.push(serde_json::json!({
                            "generationId": gen_rec.id,
                            "checksum": gen_rec.checksum,
                            "createdAt": gen_rec.created_at,
                        }));
                    }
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
        serde_json::to_value(outcome)
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, format!("serialize error: {e}")))
    }
}
