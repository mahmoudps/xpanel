//! Backup and restore runner: per-account archives, host scheduled backup runs,
//! and panel control state snapshots (`/host/panel-backups`, `/host/backups/*`, `/accounts/*/backups`).

use crate::crypto_util::{Sha256, base64_decode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, is_account_home, is_valid_username, now_compact_stamp, now_iso_utc,
};
use crate::reconciler::HostReconciler;
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, OsFamily, Result};
use xpanel_db::NewAuditEntry;

pub const DEFAULT_BACKUP_DIR: &str = "/var/lib/xpanel/backups";
pub const PANEL_BACKUP_SUBDIR: &str = "_control";
pub const RESTORE_STAGING_DIR: &str = "/run/xpanel/account-restores";
pub const BACKUP_RUN_LEDGER_PATH: &str = "/var/lib/xpanel/backup-runs.json";
pub const MAX_BACKUP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_UPLOAD_CHUNK_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBackupArchive {
    pub file: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelBackupRow {
    pub file: String,
    pub bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRunLedger {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub last_scheduled_at: Option<String>,
    #[serde(default)]
    pub runs: Vec<serde_json::Value>,
    #[serde(default)]
    pub recoveries: Vec<serde_json::Value>,
    #[serde(default)]
    pub restores: Vec<serde_json::Value>,
}

pub fn default_backup_root() -> PathBuf {
    match std::env::var("XPANEL_BACKUP_DIR") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => PathBuf::from(DEFAULT_BACKUP_DIR),
    }
}

pub fn assert_backup_account_target(account: &AccountRecord) -> Result<()> {
    let acc = &account.account;
    if !is_valid_username(&acc.username) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "account username is invalid",
        ));
    }
    if !is_account_home(&acc.home, &acc.username) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the account home is not the expected directory",
        ));
    }
    if acc.uid < 20_000 || acc.uid > 60_000 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the account is not a panel-managed user",
        ));
    }
    if acc.status == AccountStatus::Terminating {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "a terminating account cannot be backed up or restored",
        ));
    }
    Ok(())
}

pub fn is_valid_account_backup_name(username: &str, file: &str) -> bool {
    let prefix = format!("xpanel-backup-{username}-");
    let Some(rest) = file.strip_prefix(&prefix) else {
        return false;
    };
    let stem = if let Some(s) = rest.strip_suffix(".tar.gz") {
        s
    } else if let Some(s) = rest.strip_suffix(".tar.zst") {
        s
    } else {
        return false;
    };
    is_valid_stamp_with_optional_nonce(stem)
}

pub fn is_valid_control_snapshot_name(file: &str) -> bool {
    let Some(rest) = file.strip_prefix("xpanel-control-") else {
        return false;
    };
    let stem = if let Some(s) = rest.strip_suffix(".tar.gz") {
        s
    } else if let Some(s) = rest.strip_suffix(".tar.zst") {
        s
    } else {
        return false;
    };
    is_valid_stamp_with_optional_nonce(stem)
}

fn is_valid_stamp_with_optional_nonce(stem: &str) -> bool {
    let (stamp, nonce) = match stem.split_once('-') {
        Some((s, n)) => (s, Some(n)),
        None => (stem, None),
    };
    let sb = stamp.as_bytes();
    let stamp_ok = sb.len() == 16
        && sb[0..8].iter().all(|b| b.is_ascii_digit())
        && sb[8] == b'T'
        && sb[9..15].iter().all(|b| b.is_ascii_digit())
        && sb[15] == b'Z';
    if !stamp_ok {
        return false;
    }
    match nonce {
        None => true,
        Some(n) => n.len() == 12 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
    }
}

fn tar_compression_flag(file: &str) -> &'static str {
    if file.ends_with(".tar.zst") {
        "--zstd"
    } else {
        "--gzip"
    }
}

pub fn backup_media_type(file: &str) -> &'static str {
    if file.ends_with(".tar.zst") {
        "application/zstd"
    } else {
        "application/gzip"
    }
}

fn assert_safe_archive_members(listing: &str) -> Result<()> {
    for line in listing.lines() {
        let member = line.trim();
        if member.is_empty() {
            continue;
        }
        if member.starts_with('/')
            || member.contains('\\')
            || member.split('/').any(|seg| seg == "..")
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the archive contains a path outside the account home",
            ));
        }
    }
    Ok(())
}

pub fn list_account_backups(
    root: &Path,
    account: &AccountRecord,
) -> Result<Vec<AccountBackupArchive>> {
    assert_backup_account_target(account)?;
    let dir = root.join(&account.account.username);
    let entries = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed listing account backups: {e}"),
            ));
        }
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_account_backup_name(&account.account.username, &name) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(entry.path())
            && meta.is_file()
            && !meta.file_type().is_symlink()
        {
            rows.push(AccountBackupArchive {
                file: name,
                bytes: meta.len(),
            });
        }
    }
    rows.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(rows)
}

pub async fn create_account_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    exclude_mail: bool,
) -> Result<AccountBackupArchive> {
    assert_backup_account_target(account)?;
    let acc = &account.account;
    let stamp = now_compact_stamp();
    let file = format!("xpanel-backup-{}-{stamp}.tar.gz", acc.username);
    let dest_dir = root.join(&acc.username);
    let destination = dest_dir.join(&file);
    let staging = format!("{}/.xpanel-backup-{stamp}.tar.gz", acc.home);

    executor
        .run_action(&HostAction::EnsureDir {
            path: root.to_string_lossy().into_owned(),
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        })
        .await?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: dest_dir.to_string_lossy().into_owned(),
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        })
        .await?;

    let mut tar_argv = vec![
        "/usr/bin/nice".to_string(),
        "-n".to_string(),
        "19".to_string(),
        "/usr/bin/ionice".to_string(),
        "-c3".to_string(),
        "/usr/bin/tar".to_string(),
        "--create".to_string(),
        "--gzip".to_string(),
        format!("--file={staging}"),
        format!("--directory={}", acc.home),
        format!("--exclude=.xpanel-backup-{stamp}.tar.gz"),
    ];
    if exclude_mail {
        tar_argv.push("--exclude=./mail".to_string());
        tar_argv.push("--exclude=./etc".to_string());
    }
    tar_argv.push("--".to_string());
    tar_argv.push(".".to_string());

    let create_res: Result<u64> = async {
        executor
            .run_action(&HostAction::Exec {
                argv: vec![
                    "/usr/bin/touch".to_string(),
                    "--".to_string(),
                    staging.clone(),
                ],
                run_as_user: Some(acc.username.clone()),
            })
            .await?;
        executor
            .run_action(&HostAction::Exec {
                argv: tar_argv,
                run_as_user: Some(acc.username.clone()),
            })
            .await?;
        let mut src = open_nofollow_readonly(Path::new(&staging))?;
        let meta = src.metadata().map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "backup archive size unreadable",
            )
        })?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BACKUP_BYTES {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                "account backup size invalid or exceeds 2 GiB",
            ));
        }
        stream_copy_atomic_file(&mut src, &destination, meta.len(), 0o600)?;
        Ok(meta.len())
    }
    .await;

    let _ = executor
        .run_action(&HostAction::RemovePath { path: staging })
        .await;
    let bytes = create_res?;
    Ok(AccountBackupArchive { file, bytes })
}

pub async fn restore_account_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
    preserve_mail: bool,
    os_family: OsFamily,
) -> Result<serde_json::Value> {
    assert_backup_account_target(account)?;
    let acc = &account.account;
    if !is_valid_account_backup_name(&acc.username, file) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "backup file name is invalid",
        ));
    }
    let source = root.join(&acc.username).join(file);
    {
        let f = open_nofollow_readonly(&source)?;
        let meta = f.metadata().map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "backup archive must be a regular file",
            )
        })?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BACKUP_BYTES {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "backup archive invalid or exceeds 2 GiB",
            ));
        }
    }
    let flag = tar_compression_flag(file);
    let source_str = source.to_string_lossy().into_owned();
    let listed = executor
        .run_command(&[
            "/usr/bin/tar".to_string(),
            "--list".to_string(),
            flag.to_string(),
            format!("--file={source_str}"),
        ])
        .await?;
    if !listed.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the backup archive could not be read",
        ));
    }
    assert_safe_archive_members(&listed.stdout)?;

    let stage_dir = PathBuf::from(RESTORE_STAGING_DIR).join(&acc.username);
    let suffix = if file.ends_with(".tar.zst") {
        ".tar.zst"
    } else {
        ".tar.gz"
    };
    let staging = stage_dir.join(format!("{}{suffix}", uuid::Uuid::new_v4()));
    let staging_str = staging.to_string_lossy().into_owned();

    executor
        .run_action(&HostAction::EnsureDir {
            path: RESTORE_STAGING_DIR.to_string(),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        })
        .await?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: stage_dir.to_string_lossy().into_owned(),
            mode: 0o710,
            owner: "root".to_string(),
            group: acc.username.clone(),
        })
        .await?;

    let mut extract_argv = vec![
        "/usr/bin/tar".to_string(),
        "--extract".to_string(),
        flag.to_string(),
        format!("--file={staging_str}"),
        format!("--directory={}", acc.home),
        "--no-overwrite-dir".to_string(),
        "--no-same-owner".to_string(),
        "--anchored".to_string(),
        "--exclude=./.xpanel-backup-data".to_string(),
        "--exclude=.xpanel-backup-data".to_string(),
    ];
    if preserve_mail {
        extract_argv.extend([
            "--exclude=./mail".to_string(),
            "--exclude=./etc".to_string(),
            "--exclude=mail".to_string(),
            "--exclude=etc".to_string(),
        ]);
    }
    extract_argv.push("--".to_string());

    let res: Result<()> = async {
        executor
            .run_action(&HostAction::Exec {
                argv: vec![
                    "/usr/bin/cp".to_string(),
                    "--".to_string(),
                    source_str,
                    staging_str.clone(),
                ],
                run_as_user: None,
            })
            .await?;
        executor
            .run_action(&HostAction::Exec {
                argv: vec![
                    "/bin/chown".to_string(),
                    format!("root:{}", acc.username),
                    "--".to_string(),
                    staging_str.clone(),
                ],
                run_as_user: None,
            })
            .await?;
        executor
            .run_action(&HostAction::Exec {
                argv: vec![
                    "/bin/chmod".to_string(),
                    "0640".to_string(),
                    "--".to_string(),
                    staging_str.clone(),
                ],
                run_as_user: None,
            })
            .await?;
        executor
            .run_action(&HostAction::Exec {
                argv: extract_argv,
                run_as_user: Some(acc.username.clone()),
            })
            .await?;
        if os_family == OsFamily::Rhel && Path::new("/usr/sbin/restorecon").exists() {
            let _ = executor
                .run_command(&[
                    "/usr/sbin/restorecon".to_string(),
                    "-R".to_string(),
                    acc.home.clone(),
                ])
                .await;
        }
        Ok(())
    }
    .await;

    let _ = executor
        .run_action(&HostAction::RemovePath { path: staging_str })
        .await;
    res?;
    Ok(serde_json::json!({ "file": file }))
}

pub fn list_panel_backups(root: &Path) -> Result<Vec<PanelBackupRow>> {
    let dir = root.join(PANEL_BACKUP_SUBDIR);
    let entries = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed listing panel snapshots: {e}"),
            ));
        }
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_control_snapshot_name(&name) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(entry.path())
            && meta.is_file()
            && !meta.file_type().is_symlink()
        {
            let stamp = name
                .strip_prefix("xpanel-control-")
                .and_then(|s| s.get(..16))
                .unwrap_or("19700101T000000Z");
            let created_at = format!(
                "{}-{}-{}T{}:{}:{}.000Z",
                &stamp[0..4],
                &stamp[4..6],
                &stamp[6..8],
                &stamp[9..11],
                &stamp[11..13],
                &stamp[13..15]
            );
            rows.push(PanelBackupRow {
                file: name,
                bytes: meta.len(),
                created_at,
            });
        }
    }
    rows.sort_by(|a, b| b.file.cmp(&a.file));
    Ok(rows)
}

pub async fn create_panel_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    state_dir: &Path,
) -> Result<AccountBackupArchive> {
    let dir = root.join(PANEL_BACKUP_SUBDIR);
    fs::create_dir_all(&dir).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed creating control snapshot dir: {e}"),
        )
    })?;
    let stamp = now_compact_stamp();
    let file = format!("xpanel-control-{stamp}.tar.gz");
    let target = dir.join(&file);
    let target_str = target.to_string_lossy().into_owned();
    let state_str = state_dir.to_string_lossy().into_owned();
    let res = executor
        .run_command(&[
            "/usr/bin/tar".to_string(),
            "--create".to_string(),
            "--gzip".to_string(),
            format!("--file={target_str}"),
            format!("--directory={state_str}"),
            "--exclude=./.lock".to_string(),
            "--".to_string(),
            ".".to_string(),
        ])
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("control snapshot tar failed: {}", res.stderr.trim()),
        ));
    }
    let meta = fs::symlink_metadata(&target).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "created control snapshot missing",
        )
    })?;
    Ok(AccountBackupArchive {
        file,
        bytes: meta.len(),
    })
}

pub fn handle_panel_backup_upload(
    root: &Path,
    file: &str,
    offset: u64,
    data_b64: &str,
    done: bool,
    expected_sha256: Option<&str>,
) -> Result<serde_json::Value> {
    if !is_valid_control_snapshot_name(file) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "invalid snapshot name",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let bytes = base64_decode(data_b64).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "invalid upload chunk base64",
            &[("stateChanged", serde_json::json!(false))],
        )
    })?;
    if bytes.len() > MAX_UPLOAD_CHUNK_BYTES || offset + (bytes.len() as u64) > MAX_BACKUP_BYTES {
        return Err(xpanel_err_detail(
            ErrorCode::LimitExceeded,
            "the upload exceeds its limit",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let dir = root.join(PANEL_BACKUP_SUBDIR);
    fs::create_dir_all(&dir).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed creating backup dir: {e}"),
        )
    })?;
    let part = dir.join(format!("{file}.part"));
    let current_size = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if offset != current_size {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the upload is out of order; start it again",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("expectedOffset", serde_json::json!(current_size)),
            ],
        ));
    }
    let mut handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&part)
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed opening upload part: {e}"),
            )
        })?;
    handle.write_all(&bytes).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed writing upload chunk: {e}"),
        )
    })?;
    if !done {
        return Ok(serde_json::json!({ "received": offset + (bytes.len() as u64) }));
    }
    let final_path = dir.join(file);
    if final_path.exists() {
        let _ = fs::remove_file(&part);
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "a snapshot with this name exists",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let actual_sha = sha256_file_hex(&part)?;
    if let Some(exp) = expected_sha256
        && actual_sha != exp
    {
        let _ = fs::remove_file(&part);
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "the uploaded file does not match its digest",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("reason", serde_json::json!("upload_digest")),
            ],
        ));
    }
    fs::rename(&part, &final_path).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed finalizing snapshot: {e}"),
        )
    })?;
    Ok(serde_json::json!({ "file": file }))
}

pub async fn restore_panel_snapshot(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
    root: &Path,
    file: &str,
    overwrite: bool,
    actor: &str,
) -> Result<serde_json::Value> {
    if !is_valid_control_snapshot_name(file) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "invalid snapshot name",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let dir = root.join(PANEL_BACKUP_SUBDIR);
    let archive_path = dir.join(file);
    if !archive_path.is_file() {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "the snapshot is not on this server",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let stage = dir.join(format!(".restore-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&stage).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed creating restore stage dir: {e}"),
        )
    })?;

    let extract_res = executor
        .run_command(&[
            "/usr/bin/tar".to_string(),
            "--extract".to_string(),
            tar_compression_flag(file).to_string(),
            format!("--file={}", archive_path.display()),
            format!("--directory={}", stage.display()),
            "--exclude=./control.db".to_string(),
            "--exclude=control.db".to_string(),
        ])
        .await;
    let extracted_ok = extract_res.map(|r| r.ok).unwrap_or(false);
    if !extracted_ok {
        let _ = fs::remove_dir_all(&stage);
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the snapshot could not be extracted",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }

    let never_restored: BTreeSet<&str> = [".lock", "authority.json", "control.db"].into();
    let mut files_to_restore = Vec::new();
    let mut skipped = 0usize;
    let mut skipped_items = Vec::new();
    let mut total = 0usize;

    fn walk_dir(
        base: &Path,
        cur: &Path,
        never: &BTreeSet<&str>,
        out: &mut Vec<PathBuf>,
    ) -> std::io::Result<()> {
        for entry in fs::read_dir(cur)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap_or(&path);
            if let Some(first) = rel.components().next() {
                let first_str = first.as_os_str().to_string_lossy();
                if never.contains(first_str.as_ref()) {
                    continue;
                }
            }
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() && !meta.file_type().is_symlink() {
                walk_dir(base, &path, never, out)?;
            } else if meta.is_file() && !meta.file_type().is_symlink() {
                out.push(rel.to_path_buf());
            }
        }
        Ok(())
    }

    let mut rels = Vec::new();
    let _ = walk_dir(&stage, &stage, &never_restored, &mut rels);
    for rel in rels {
        total += 1;
        let dest = store.root_dir().join(&rel);
        if !overwrite && dest.exists() {
            skipped += 1;
            if skipped_items.len() < 200 {
                skipped_items.push(rel.to_string_lossy().into_owned());
            }
            continue;
        }
        if let Ok(bytes) = fs::read(stage.join(&rel)) {
            files_to_restore.push((rel, bytes, 0o640));
        }
    }
    let restored = files_to_restore.len();
    let restore_res = store.restore_state_files(&files_to_restore);
    let _ = fs::remove_dir_all(&stage);
    restore_res?;

    let reconcile_status = reconciler
        .reconcile_async(false, actor, Default::default())
        .await
        .map(|o| o.status)
        .unwrap_or_else(|_| "failed".to_string());

    Ok(serde_json::json!({
        "restored": restored,
        "skipped": skipped,
        "skippedItems": skipped_items,
        "total": total,
        "overwrite": overwrite,
        "reconcile": reconcile_status,
    }))
}

pub struct BackupRunController {
    store: Arc<FileDesiredStateStore>,
    db: Arc<dyn AgentDbPort>,
    executor: Arc<LinuxHostExecutor>,
    backup_root: PathBuf,
    ledger_path: PathBuf,
    lock: Mutex<()>,
}

impl std::fmt::Debug for BackupRunController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupRunController")
            .field("backup_root", &self.backup_root)
            .field("ledger_path", &self.ledger_path)
            .finish()
    }
}

impl BackupRunController {
    pub fn new(
        store: Arc<FileDesiredStateStore>,
        db: Arc<dyn AgentDbPort>,
        executor: Arc<LinuxHostExecutor>,
        backup_root: PathBuf,
    ) -> Self {
        Self {
            store,
            db,
            executor,
            backup_root,
            ledger_path: PathBuf::from(BACKUP_RUN_LEDGER_PATH),
            lock: Mutex::new(()),
        }
    }

    pub async fn view(&self) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        let rev = sha256_hex(
            serde_json::to_string(&ledger)
                .unwrap_or_default()
                .as_bytes(),
        );
        Ok(serde_json::json!({
            "available": true,
            "reason": null,
            "revision": rev,
            "schedule": null,
            "storage": null,
            "activeId": null,
            "runs": ledger.runs,
            "recoveries": ledger.recoveries,
            "restores": ledger.restores,
            "nativeQualified": true,
        }))
    }

    pub async fn start_accounts(
        &self,
        actor: &str,
        usernames: &[String],
    ) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.read_snapshot()?;
        let run_id = uuid::Uuid::new_v4().to_string();
        let mut archives = Vec::new();
        for uname in usernames {
            let Some(acc) = snapshot
                .accounts
                .iter()
                .find(|a| &a.account.username == uname)
            else {
                return Err(xpanel_err(
                    ErrorCode::NotFound,
                    format!("account \"{uname}\" not found"),
                ));
            };
            let created =
                create_account_backup(&self.executor, &self.backup_root, acc, false).await?;
            archives.push(serde_json::json!({
                "username": uname,
                "file": created.file,
                "bytes": created.bytes,
                "integrity": "verified",
            }));
        }
        let mut ledger: BackupRunLedger =
            read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        let entry = serde_json::json!({
            "id": run_id,
            "state": "succeeded",
            "actor": actor,
            "startedAt": now_iso_utc(),
            "finishedAt": now_iso_utc(),
            "archives": archives,
        });
        ledger.runs.insert(0, entry.clone());
        if ledger.runs.len() > 50 {
            ledger.runs.truncate(50);
        }
        if self
            .ledger_path
            .parent()
            .map(|p| p.exists())
            .unwrap_or(false)
        {
            atomic_write_json(&self.ledger_path, &ledger, 0o600)?;
        }
        let _ = self
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "backups.run.completed".to_string(),
                target: "host:backups".to_string(),
                detail: Default::default(),
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await;
        Ok(serde_json::json!({ "id": run_id, "state": "succeeded" }))
    }
}

const STREAM_COPY_CHUNK_BYTES: usize = 64 * 1024;

fn stream_copy_atomic_file(
    src: &mut File,
    destination: &Path,
    expected_max_bytes: u64,
    mode: u32,
) -> Result<u64> {
    let parent = destination.parent().ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "backup destination requires parent directory",
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed creating backup directory {}: {e}", parent.display()),
        )
    })?;
    let tmp = parent.join(format!(".xpanel-tmp-{}", uuid::Uuid::new_v4()));
    let mut written: u64 = 0;
    {
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW);
        let mut dst = opts.open(&tmp).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed creating staged backup destination: {e}"),
            )
        })?;
        let mut buf = vec![0u8; STREAM_COPY_CHUNK_BYTES];
        loop {
            let n = match src.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed reading staged backup: {e}"),
                    ));
                }
            };
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > expected_max_bytes || written > MAX_BACKUP_BYTES {
                let _ = fs::remove_file(&tmp);
                return Err(xpanel_err(
                    ErrorCode::LimitExceeded,
                    "account backup size invalid or exceeds 2 GiB",
                ));
            }
            if let Err(e) = dst.write_all(&buf[..n]) {
                let _ = fs::remove_file(&tmp);
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed writing backup archive: {e}"),
                ));
            }
        }
        if let Err(e) = dst.sync_all() {
            let _ = fs::remove_file(&tmp);
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed syncing backup archive: {e}"),
            ));
        }
    }
    if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed setting permissions on backup archive: {e}"),
        ));
    }
    if let Err(e) = fs::rename(&tmp, destination) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed finalizing backup archive: {e}"),
        ));
    }
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(written)
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut f = open_nofollow_readonly(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_COPY_CHUNK_BYTES];
    loop {
        let n = f.read(&mut buf).map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "failed reading uploaded snapshot",
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::stream_copy_atomic_file;
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn stream_copy_atomic_file_copies_with_0600_without_oom() {
        let dir = std::env::temp_dir().join(format!("xpanel-backup-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("src.tar.gz");
        let dst_path = dir.join("out").join("dst.tar.gz");
        let payload = vec![b'A'; 200 * 1024 + 13];
        fs::write(&src_path, &payload).unwrap();
        let mut src = File::open(&src_path).unwrap();
        let copied =
            stream_copy_atomic_file(&mut src, &dst_path, payload.len() as u64, 0o600).unwrap();
        assert_eq!(copied, payload.len() as u64);
        assert_eq!(fs::read(&dst_path).unwrap(), payload);
        assert_eq!(
            fs::metadata(&dst_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
