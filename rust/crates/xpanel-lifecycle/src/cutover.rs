//! Stage `0.1.82 -> 0.1.83+` one-way authenticated cutover (`cutover-from-0.1.82`)
//! and pre-prune failure rollback (`cutover-rollback`) per `SPEC.md` §10.3.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use xpanel_db::Db;

use crate::error::{LifecycleError, Result};
use crate::release;
use crate::tls;
use crate::transition::{
    ArtifactInput, BootstrapReceipt, CoordinatorHelperInfo, CoordinatorReceipt,
    InstallationReceipt, LifecycleHead, LifecycleOutcome, LifecyclePaths, RUNTIME_MODE_RUST,
    RustRuntimeInfo, SourceMetadata, TARGET_LINUX_X64, acquire_exclusive_writer_lock,
    capture_owned_entry, db_migrate, db_quick_check, db_vacuum_into, ensure_dir_mode,
    ensure_launcher_keypair, install_release_binaries, now_compact_stamp, now_iso_utc,
    read_lifecycle_head, remove_node_runtime_artifacts, replace_symlink_atomic,
    restore_control_db_bytes, run_systemctl, sha256_bytes, sha256_file, sync_management_nginx,
    verify_artifact, verify_cgroups_empty, write_atomic_json, write_lifecycle_head,
    write_managed_units,
};
use crate::trust;
use crate::units;

pub const LATEST_CUTOVER_SNAPSHOT_POINTER: &str = "latest-cutover-snapshot";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFileEntry {
    pub original_path: String,
    pub backup_rel_path: String,
    pub kind: String,
    pub mode: u32,
    pub sha256: Option<String>,
    pub symlink_target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutoverSnapshotManifest {
    pub schema_version: u32,
    pub stamp: String,
    pub created_at: String,
    pub previous_version: String,
    pub previous_current_target: String,
    pub target_version: String,
    pub db_backup_path: String,
    pub db_backup_sha256: String,
    pub entries: Vec<SnapshotFileEntry>,
}

#[derive(Debug, Clone)]
pub struct CutoverOptions {
    pub artifact: ArtifactInput,
    pub apply: bool,
    pub prune_previous: bool,
}

#[derive(Debug, Clone)]
pub struct CutoverRollbackOptions {
    pub snapshot_dir: Option<PathBuf>,
    pub apply: bool,
}

pub fn precheck_0_1_82(paths: &LifecyclePaths) -> Result<(String, PathBuf, LifecycleHead)> {
    if paths.barrier_path().exists() {
        return Err(LifecycleError::attention(
            "CUTOVER_BARRIER_PRESENT",
            "writer-barrier.json exists on 0.1.82 host; clear/recover before cutover",
        ));
    }

    let head = read_lifecycle_head(paths)?.ok_or_else(|| {
        LifecycleError::prerequisite(
            "CUTOVER_HEAD_MISSING",
            format!("{} is required before cutover", paths.head_path().display()),
        )
    })?;
    if !matches!(head.phase.as_str(), "idle" | "retired") {
        return Err(LifecycleError::attention(
            "CUTOVER_HEAD_NOT_IDLE",
            format!(
                "0.1.82 HEAD.phase is '{}'; expected 'idle' or 'retired'",
                head.phase
            ),
        ));
    }

    if !paths.control_db.exists() {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_DATABASE_MISSING",
            format!("control.db missing at {}", paths.control_db.display()),
        ));
    }
    db_quick_check(&paths.control_db)?;

    let tls_path = paths.management_tls_path();
    let tls_bytes = fs::read(&tls_path).map_err(|e| {
        LifecycleError::prerequisite(
            "CUTOVER_MANAGEMENT_TLS_MISSING",
            format!("cannot read {}: {e}", tls_path.display()),
        )
    })?;
    let tls_json: serde_json::Value = serde_json::from_slice(&tls_bytes).map_err(|e| {
        LifecycleError::prerequisite(
            "CUTOVER_MANAGEMENT_TLS_INVALID",
            format!("invalid management-tls.json: {e}"),
        )
    })?;
    let tls_valid = tls_json
        .get("hostname")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
        && tls_json
            .get("addresses")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
        && tls_json
            .get("acmeEmail")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains('@'))
        && tls_json.get("acceptAcmeTerms").and_then(|v| v.as_bool()) == Some(true);
    if !tls_valid {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_MANAGEMENT_TLS_INVALID",
            "management-tls.json failed validation",
        ));
    }

    let current_target = fs::read_link(paths.current_link()).map_err(|e| {
        LifecycleError::prerequisite(
            "CUTOVER_CURRENT_MISSING",
            format!("cannot readlink {}: {e}", paths.current_link().display()),
        )
    })?;
    if !current_target.is_dir() {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_CURRENT_INVALID",
            format!(
                "current release {} is not a directory",
                current_target.display()
            ),
        ));
    }
    let prev_version = current_target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            LifecycleError::prerequisite("CUTOVER_CURRENT_INVALID", "invalid current version name")
        })?
        .to_string();

    Ok((prev_version, current_target, head))
}

fn verify_trust_material(paths: &LifecyclePaths, artifact: &ArtifactInput) -> Result<()> {
    if paths.release_hmac_key_path().exists() {
        trust::verify_trusted_file(&paths.release_hmac_key_path(), 4096, Some(0o600), None)?;
    }
    if paths.release_trust_path().exists() {
        trust::verify_trusted_file(&paths.release_trust_path(), 8192, Some(0o600), None)?;
    }
    if paths.release_keys_path().exists() {
        trust::verify_trusted_file(&paths.release_keys_path(), 16 * 1024, None, None)?;
    }
    trust::verify_trusted_file(&artifact.signing_key_path, 4096, None, None)?;
    Ok(())
}

fn snapshot_single_path(
    meta_dir: &Path,
    idx: usize,
    path: &Path,
    entries: &mut Vec<SnapshotFileEntry>,
) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(LifecycleError::io(format!("lstat {}", path.display()), e)),
    };
    let mode = meta.mode() & 0o7777;
    let rel = format!("item-{idx:04}");
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)
            .map_err(|e| LifecycleError::io(format!("readlink {}", path.display()), e))?;
        entries.push(SnapshotFileEntry {
            original_path: path.to_string_lossy().to_string(),
            backup_rel_path: rel,
            kind: "symlink".to_string(),
            mode,
            sha256: None,
            symlink_target: Some(target.to_string_lossy().to_string()),
        });
        return Ok(());
    }
    if meta.is_file() {
        let bytes = fs::read(path)
            .map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))?;
        let digest = sha256_bytes(&bytes);
        let dst = meta_dir.join(&rel);
        trust::write_atomic_file(&dst, &bytes, 0o600)?;
        entries.push(SnapshotFileEntry {
            original_path: path.to_string_lossy().to_string(),
            backup_rel_path: rel,
            kind: "file".to_string(),
            mode,
            sha256: Some(digest),
            symlink_target: None,
        });
    }
    Ok(())
}

fn collect_snapshot_targets(paths: &LifecyclePaths) -> Vec<PathBuf> {
    let mut targets = vec![
        paths.bootstrap_path(),
        paths.installation_path(),
        paths.coordinator_path(),
        paths.dependencies_path(),
        paths.head_path(),
        paths.bin_dir().join("node"),
        paths.bin_dir().join("node.sha256"),
        paths.bin_dir().join("xpanel-ctl"),
        paths.bin_dir().join("xuapi"),
        paths.bin_dir().join("xwhmapi"),
        paths.bin_dir().join("xpanel-peer-identity.node"),
        paths.bin_dir().join("xpanel-peer-identity.node.sha256"),
        paths.bin_dir().join("xpanel-account-files"),
        paths.bin_dir().join("xpanel-account-files.sha256"),
        paths.bin_dir().join("xpanel-terminal-pty"),
        paths.bin_dir().join("xpanel-terminal-pty.sha256"),
        paths.usr_local_bin.join("xpanel-ctl"),
        paths.usr_local_bin.join("xuapi"),
        paths.usr_local_bin.join("xwhmapi"),
        paths.sieve_exec_dir.join("xpanel-boxtrapper"),
        paths.sieve_exec_dir.join("xpanel-list-gate"),
        paths.host_task_bin.clone(),
        paths.nginx_conf_dir.join("xpanel-management.conf"),
        paths
            .nginx_conf_dir
            .join("xpanel-management-challenge.conf"),
    ];

    if let Ok(rd) = fs::read_dir(&paths.systemd_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("xpanel-") || name == "xpanel.slice" {
                targets.push(entry.path());
            }
        }
    }
    for wants in [
        "multi-user.target.wants",
        "sockets.target.wants",
        "timers.target.wants",
    ] {
        let dir = paths.systemd_dir.join(wants);
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("xpanel-") || name == "xpanel.slice" {
                    targets.push(entry.path());
                }
            }
        }
    }
    targets
}

pub fn create_pre_cutover_snapshot(
    paths: &LifecyclePaths,
    prev_version: &str,
    prev_target: &Path,
    target_version: &str,
) -> Result<(PathBuf, CutoverSnapshotManifest)> {
    ensure_dir_mode(&paths.backups_dir(), 0o700)?;
    let stamp = now_compact_stamp();
    let db_backup = paths.backups_dir().join(format!("pre-0.1.83-{stamp}.db"));
    let db_sha = db_vacuum_into(&paths.control_db, &db_backup)?;

    let meta_dir = paths.backups_dir().join(format!("pre-0.1.83-meta-{stamp}"));
    ensure_dir_mode(&meta_dir, 0o700)?;

    let mut entries = Vec::new();
    for (idx, path) in collect_snapshot_targets(paths).into_iter().enumerate() {
        snapshot_single_path(&meta_dir, idx, &path, &mut entries)?;
    }

    let manifest = CutoverSnapshotManifest {
        schema_version: 2,
        stamp: stamp.clone(),
        created_at: now_iso_utc(),
        previous_version: prev_version.to_string(),
        previous_current_target: prev_target.to_string_lossy().to_string(),
        target_version: target_version.to_string(),
        db_backup_path: db_backup.to_string_lossy().to_string(),
        db_backup_sha256: db_sha,
        entries,
    };
    write_atomic_json(&meta_dir.join("snapshot-manifest.json"), &manifest, 0o600)?;
    trust::write_atomic_file(
        &paths.backups_dir().join(LATEST_CUTOVER_SNAPSHOT_POINTER),
        format!("{}\n", meta_dir.display()).as_bytes(),
        0o600,
    )?;
    Ok((meta_dir, manifest))
}

fn remove_stale_lifecycle_sockets(paths: &LifecyclePaths) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    if !paths.lifecycle_runtime_dir.is_dir() {
        return Ok(removed);
    }
    for entry in fs::read_dir(&paths.lifecycle_runtime_dir)
        .map_err(|e| LifecycleError::io("readdir lifecycle runtime", e))?
        .flatten()
    {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("sock") {
            fs::remove_file(&p)
                .map_err(|e| LifecycleError::io(format!("remove stale {}", p.display()), e))?;
            removed.push(p.to_string_lossy().to_string());
        }
    }
    Ok(removed)
}

fn check_nginx_and_reload(paths: &LifecyclePaths) -> Result<()> {
    if !paths.execute_host_commands {
        return Ok(());
    }
    let test = Command::new("/usr/sbin/nginx")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .arg("-t")
        .output()
        .map_err(|e| LifecycleError::io("execute nginx -t", e))?;
    if !test.status.success() {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_NGINX_TEST_FAILED",
            format!(
                "nginx -t failed: {}",
                String::from_utf8_lossy(&test.stderr).trim()
            ),
        ));
    }
    run_systemctl(paths, &["reload", "nginx.service"])?;
    Ok(())
}

fn count_xpanel_node_processes(paths: &LifecyclePaths) -> usize {
    if !paths.execute_host_commands {
        return 0;
    }
    let Ok(rd) = fs::read_dir("/proc") else {
        return 0;
    };
    let mut count = 0;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let exe_ok = fs::read_link(entry.path().join("exe"))
            .ok()
            .is_some_and(|p| p.to_string_lossy().contains("node"));
        if !exe_ok {
            continue;
        }
        if let Ok(cmd) = fs::read_to_string(entry.path().join("cmdline"))
            && (cmd.contains("/opt/xpanel") || cmd.contains("xpanel-"))
        {
            count += 1;
        }
    }
    count
}

fn read_service_rss_kb(unit: &str) -> Option<u64> {
    let cg_mem = PathBuf::from("/sys/fs/cgroup/system.slice")
        .join(unit)
        .join("memory.current");
    fs::read_to_string(cg_mem)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|b| b / 1024)
}

pub fn cutover_from_0_1_82(
    paths: &LifecyclePaths,
    opts: &CutoverOptions,
) -> Result<LifecycleOutcome> {
    let (prev_version, prev_target, prev_head) = precheck_0_1_82(paths)?;
    verify_trust_material(paths, &opts.artifact)?;

    let report = verify_artifact(paths, &opts.artifact)?;

    if report.manifest.version == prev_version {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_SAME_VERSION",
            format!("release {} is already active", report.manifest.version),
        ));
    }

    if !opts.apply {
        return Ok(LifecycleOutcome::ok(
            "CUTOVER_PLANNED",
            "planned",
            serde_json::json!({
                "fromVersion": prev_version,
                "toVersion": report.manifest.version,
                "runtimeMode": RUNTIME_MODE_RUST,
                "prunePrevious": opts.prune_previous,
            }),
        ));
    }

    let release_root = paths.releases_dir().join(&report.manifest.version);
    if !release_root.exists() {
        ensure_dir_mode(&paths.releases_dir(), 0o755)?;
        release::extract_authenticated_release(&report, &release_root)?;
    }

    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    let (snapshot_dir, _snapshot) =
        create_pre_cutover_snapshot(paths, &prev_version, &prev_target, &report.manifest.version)?;

    (|| -> Result<LifecycleOutcome> {
        // Quiesce 0.1.82 units and clear stale coordinator sockets
        for unit in [
            "xpanel-api.service",
            "xpanel-agent.service",
            "xpanel-lifecycle.socket",
            "xpanel-lifecycle.service",
            "xpanel-management-tls.timer",
        ] {
            let _ = run_systemctl(paths, &["stop", unit]);
        }
        verify_cgroups_empty(
            paths,
            &[
                "xpanel-api.service",
                "xpanel-agent.service",
                "xpanel-lifecycle.service",
            ],
        )?;
        let stale_sockets = remove_stale_lifecycle_sockets(paths)?;

        // Migrate DB (schema v8 parity)
        let migrate_out = db_migrate(&paths.control_db, false)?;
        let schema_ver = migrate_out
            .details
            .get("schemaVersion")
            .and_then(|v| v.as_u64())
            .unwrap_or(8) as usize;

        // Install pure-Rust binaries and remove Node artifacts
        let mut owned_files = install_release_binaries(paths, &release_root)?;
        let removed_node = remove_node_runtime_artifacts(paths)?;

        // Render pure-Rust systemd units + NGINX
        let release_root_str = release_root.to_string_lossy().to_string();
        let (panel_units, coord_units) = write_managed_units(paths, &release_root_str)?;
        owned_files.extend(panel_units);

        // Flip /opt/xpanel/current atomically, render NGINX, and reload systemd/NGINX
        replace_symlink_atomic(&paths.current_link(), &release_root)?;
        run_systemctl(paths, &["daemon-reload"])?;
        if paths.execute_host_commands {
            sync_management_nginx(paths, &release_root_str)?;
            check_nginx_and_reload(paths)?;
        }

        // Write schemaVersion: 2 receipts pinned to real file inodes/SHA-256s
        let (priv_key, pub_key) = ensure_launcher_keypair(paths)?;
        let mut coord_files = coord_units;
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
            control_db_schema_version: schema_ver,
            runtime: runtime.clone(),
            created_at: now.clone(),
        };
        write_atomic_json(&paths.bootstrap_path(), &bootstrap, 0o600)?;

        let deps_receipt = serde_json::json!({
            "schemaVersion": 2,
            "kind": "xpanel-installed-dependencies",
            "verifiedAt": now,
            "root": release_root_str,
            "archiveSha256": report.archive_sha256,
            "manifestSha256": report.manifest_sha256,
            "controlDbSchemaVersion": schema_ver,
            "runtime": {
                "mode": RUNTIME_MODE_RUST,
                "target": TARGET_LINUX_X64,
            },
        });
        write_atomic_json(&paths.dependencies_path(), &deps_receipt, 0o600)?;

        let installation = InstallationReceipt {
            schema_version: 2,
            product: "xpanel".to_string(),
            status: "active".to_string(),
            official_reference: None,
            last_lifecycle_reference: prev_head.reference.clone(),
            created_at: now.clone(),
            source: SourceMetadata {
                root: paths.opt_root.to_string_lossy().to_string(),
                version: report.manifest.version.clone(),
                archive_sha256: report.archive_sha256.clone(),
                manifest_sha256: report.manifest_sha256.clone(),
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
                version: report.manifest.version.clone(),
                release_root: release_root_str.clone(),
                archive_path: opts.artifact.path.to_string_lossy().to_string(),
                archive_sha256: report.archive_sha256.clone(),
                manifest_sha256: report.manifest_sha256.clone(),
            },
            files: coord_files,
        };
        write_atomic_json(&paths.coordinator_path(), &coordinator, 0o600)?;

        let op_id = Uuid::new_v4().to_string();
        let next_head = LifecycleHead {
            schema_version: 2,
            issuer_id: prev_head.issuer_id.clone(),
            sequence: prev_head.sequence + 1,
            phase: "retired".to_string(),
            operation_id: op_id.clone(),
            reference: prev_head.reference.clone(),
            kind: "upgrade".to_string(),
            request_fingerprint: sha256_bytes(report.archive_sha256.as_bytes()),
            updated_at: now,
        };
        write_lifecycle_head(paths, &next_head)?;

        // Start pure-Rust services
        run_systemctl(paths, &["start", "xpanel-lifecycle.socket"])?;
        run_systemctl(paths, &["start", "xpanel-agent.service"])?;
        run_systemctl(paths, &["start", "xpanel-api.service"])?;
        run_systemctl(paths, &["start", "xpanel-management-tls.timer"])?;

        // Verify DB, TLS, Node absence, and RSS
        db_quick_check(&paths.control_db)?;
        if paths.execute_host_commands {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                match tls::verify_tls_readiness(true) {
                    Ok(_) => break,
                    Err(err) => {
                        if std::time::Instant::now() >= deadline {
                            return Err(err);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                }
            }
        }
        let node_procs = count_xpanel_node_processes(paths);
        if node_procs > 0 {
            return Err(LifecycleError::attention(
                "CUTOVER_NODE_PROCESSES_REMAIN",
                format!("{node_procs} Node processes still running after cutover"),
            ));
        }

        if opts.prune_previous && paths.execute_host_commands {
            let _ = release::prune_releases(false);
        }

        Ok(LifecycleOutcome::ok(
            "CUTOVER_COMMITTED",
            "committed",
            serde_json::json!({
                "operationId": op_id,
                "fromVersion": prev_version,
                "toVersion": report.manifest.version,
                "releaseRoot": release_root_str,
                "schemaVersion": schema_ver,
                "snapshotDir": snapshot_dir.to_string_lossy(),
                "removedNodeArtifacts": removed_node,
                "removedStaleSockets": stale_sockets,
                "nodeProcesses": node_procs,
                "apiRssKb": read_service_rss_kb("xpanel-api.service"),
                "agentRssKb": read_service_rss_kb("xpanel-agent.service"),
                "runtimeMode": RUNTIME_MODE_RUST,
            }),
        ))
    })()
}

pub fn cutover_rollback(
    paths: &LifecyclePaths,
    opts: &CutoverRollbackOptions,
) -> Result<LifecycleOutcome> {
    let snapshot_dir = match &opts.snapshot_dir {
        Some(dir) => dir.clone(),
        None => {
            let pointer = paths.backups_dir().join(LATEST_CUTOVER_SNAPSHOT_POINTER);
            let raw = fs::read_to_string(&pointer).map_err(|e| {
                LifecycleError::prerequisite(
                    "CUTOVER_SNAPSHOT_MISSING",
                    format!("cannot read {}: {e}", pointer.display()),
                )
            })?;
            PathBuf::from(raw.trim())
        }
    };
    let manifest_path = snapshot_dir.join("snapshot-manifest.json");
    let raw_manifest = fs::read(&manifest_path).map_err(|e| {
        LifecycleError::prerequisite(
            "CUTOVER_SNAPSHOT_INVALID",
            format!("cannot read {}: {e}", manifest_path.display()),
        )
    })?;
    let manifest: CutoverSnapshotManifest = serde_json::from_slice(&raw_manifest)
        .map_err(|e| LifecycleError::json("parse cutover snapshot manifest", e))?;

    let db_backup = PathBuf::from(&manifest.db_backup_path);
    if !db_backup.is_file() {
        return Err(LifecycleError::prerequisite(
            "CUTOVER_DB_BACKUP_MISSING",
            format!("missing DB backup {}", db_backup.display()),
        ));
    }
    db_quick_check(&db_backup)?;
    if sha256_file(&db_backup)? != manifest.db_backup_sha256 {
        return Err(LifecycleError::attention(
            "CUTOVER_DB_BACKUP_DRIFT",
            "DB backup SHA-256 mismatch",
        ));
    }

    if !opts.apply {
        return Ok(LifecycleOutcome::ok(
            "CUTOVER_ROLLBACK_PLANNED",
            "planned",
            serde_json::json!({
                "snapshotDir": snapshot_dir.to_string_lossy(),
                "restoreVersion": manifest.previous_version,
                "restoreTarget": manifest.previous_current_target,
                "dbBackupPath": manifest.db_backup_path,
            }),
        ));
    }

    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    for unit in [
        "xpanel-api.service",
        "xpanel-agent.service",
        "xpanel-lifecycle.socket",
        "xpanel-lifecycle.service",
        "xpanel-management-tls.timer",
    ] {
        let _ = run_systemctl(paths, &["stop", unit]);
    }
    let _ = remove_stale_lifecycle_sockets(paths)?;

    // Restore control.db cleanly (0600 atomic write then 0660 root:xpanel permissions)
    let db_bytes =
        fs::read(&db_backup).map_err(|e| LifecycleError::io("read backup control.db", e))?;
    restore_control_db_bytes(&paths.control_db, &db_bytes)?;

    // Restore backed-up files & symlinks
    let mut restored_count = 0usize;
    for entry in &manifest.entries {
        let dst = PathBuf::from(&entry.original_path);
        if let Some(parent) = dst.parent() {
            ensure_dir_mode(parent, 0o755)?;
        }
        if entry.kind == "symlink" {
            if let Some(target) = &entry.symlink_target {
                replace_symlink_atomic(&dst, Path::new(target))?;
                restored_count += 1;
            }
        } else if entry.kind == "file" {
            let src = snapshot_dir.join(&entry.backup_rel_path);
            let bytes = fs::read(&src)
                .map_err(|e| LifecycleError::io(format!("read {}", src.display()), e))?;
            if let Some(expected_sha) = &entry.sha256
                && sha256_bytes(&bytes) != *expected_sha
            {
                return Err(LifecycleError::attention(
                    "CUTOVER_SNAPSHOT_CORRUPT",
                    format!("snapshot item {} digest mismatch", entry.original_path),
                ));
            }
            trust::write_atomic_file(&dst, &bytes, entry.mode)?;
            restored_count += 1;
        }
    }

    replace_symlink_atomic(
        &paths.current_link(),
        Path::new(&manifest.previous_current_target),
    )?;

    run_systemctl(paths, &["daemon-reload"])?;
    check_nginx_and_reload(paths)?;
    run_systemctl(paths, &["start", "xpanel-lifecycle.socket"])?;
    run_systemctl(paths, &["start", "xpanel-agent.service"])?;
    run_systemctl(paths, &["start", "xpanel-api.service"])?;
    run_systemctl(paths, &["start", "xpanel-management-tls.timer"])?;

    let _ = Db::open_pre_migration(&paths.control_db)?;

    Ok(LifecycleOutcome::ok(
        "CUTOVER_ROLLED_BACK",
        "committed",
        serde_json::json!({
            "restoredVersion": manifest.previous_version,
            "restoredTarget": manifest.previous_current_target,
            "restoredFiles": restored_count,
            "snapshotDir": snapshot_dir.to_string_lossy(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_cutover_paths() -> (PathBuf, LifecyclePaths) {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("xpanel-co-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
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
    fn snapshot_and_rollback_restore_pre_0_1_83_state() {
        let (root, paths) = temp_cutover_paths();
        fs::create_dir_all(paths.releases_dir().join("0.1.82")).unwrap();
        fs::create_dir_all(paths.bin_dir()).unwrap();
        fs::create_dir_all(&paths.lifecycle_root).unwrap();
        fs::create_dir_all(&paths.etc_dir).unwrap();
        fs::create_dir_all(&paths.systemd_dir).unwrap();
        fs::create_dir_all(&paths.nginx_conf_dir).unwrap();
        fs::create_dir_all(paths.control_db.parent().unwrap()).unwrap();

        replace_symlink_atomic(&paths.current_link(), &paths.releases_dir().join("0.1.82"))
            .unwrap();

        let db = Db::open_pre_migration(&paths.control_db).unwrap();
        db.migrate().unwrap();

        fs::write(paths.bin_dir().join("node"), b"node-0.1.82").unwrap();
        fs::set_permissions(
            paths.bin_dir().join("node"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(
            paths.bin_dir().join("xpanel-peer-identity.node"),
            b"addon-0.1.82",
        )
        .unwrap();
        fs::set_permissions(
            paths.bin_dir().join("xpanel-peer-identity.node"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(
            paths.management_tls_path(),
            br#"{"schemaVersion":1,"hostname":"panel.example.net","addresses":["203.0.113.10"],"acmeEmail":"ops@example.net","acceptAcmeTerms":true}"#,
        )
        .unwrap();

        let head = LifecycleHead {
            schema_version: 1,
            issuer_id: Uuid::new_v4().to_string(),
            sequence: 15,
            phase: "retired".to_string(),
            operation_id: Uuid::new_v4().to_string(),
            reference: Some("XP-JOB-2026-000028".to_string()),
            kind: "upgrade".to_string(),
            request_fingerprint: "a".repeat(64),
            updated_at: now_iso_utc(),
        };
        write_lifecycle_head(&paths, &head).unwrap();

        let (prev_ver, prev_target, _) = precheck_0_1_82(&paths).unwrap();
        assert_eq!(prev_ver, "0.1.82");

        let (snap_dir, _manifest) =
            create_pre_cutover_snapshot(&paths, &prev_ver, &prev_target, "0.1.83").unwrap();

        // Simulate cutover mutation: remove node/addon, flip current to 0.1.83
        fs::create_dir_all(paths.releases_dir().join("0.1.83")).unwrap();
        replace_symlink_atomic(&paths.current_link(), &paths.releases_dir().join("0.1.83"))
            .unwrap();
        remove_node_runtime_artifacts(&paths).unwrap();
        assert!(!paths.bin_dir().join("node").exists());

        // Rollback restores 0.1.82
        let rb = cutover_rollback(
            &paths,
            &CutoverRollbackOptions {
                snapshot_dir: Some(snap_dir),
                apply: true,
            },
        )
        .unwrap();
        assert_eq!(rb.exit_code, 0);
        assert_eq!(
            fs::read_link(paths.current_link()).unwrap(),
            paths.releases_dir().join("0.1.82")
        );
        assert_eq!(
            fs::read(paths.bin_dir().join("node")).unwrap(),
            b"node-0.1.82"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
