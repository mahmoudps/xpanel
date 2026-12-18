//! Backup and restore runner: per-account archives, host scheduled backup runs,
//! and panel control state snapshots (`/host/panel-backups`, `/host/backups/*`, `/accounts/*/backups`).

use crate::backup_restore::BACKUP_DATA_DIR;
use crate::backup_transport::{Remote, RemoteArchive};
use crate::crypto_util::{Sha256, base64_decode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, DatabaseRecord, is_account_home, is_valid_username,
    now_compact_stamp, now_iso_utc,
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
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, OsFamily, Result};
use xpanel_db::NewAuditEntry;
use xpanel_state::types::BackupDestination;

pub const DEFAULT_BACKUP_DIR: &str = "/var/lib/xpanel/backups";
pub const PANEL_BACKUP_SUBDIR: &str = "_control";
/// Outside `/run/xpanel` (0750 root:xpanel-agent), which accounts cannot traverse, so the
/// extract step running as the account reaches its own 0710 folder here.
pub const RESTORE_STAGING_DIR: &str = "/run/xpanel-account-restores";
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

pub(crate) fn tar_compression_flag(file: &str) -> &'static str {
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

/// The saved zones an account archive carries: the zone of each domain of the account.
pub fn account_zones(
    domains: &[crate::ports::DomainRecord],
    zones: &[crate::ports::DnsZoneRecord],
    account_id: &str,
) -> Vec<crate::ports::DnsZoneRecord> {
    zones
        .iter()
        .filter(|z| {
            domains
                .iter()
                .any(|d| d.account_id == account_id && d.name == z.name)
        })
        .cloned()
        .collect()
}

/// What an account archive holds beyond the home folder.
#[derive(Debug, Clone, Default)]
pub struct ArchiveContent {
    /// Zstandard instead of gzip.
    pub zstd: bool,
    /// Saved zones whose records are written to `.xpanel-backup-data/dns/<zone>.json`.
    pub zones: Vec<crate::ports::DnsZoneRecord>,
    /// A GNU tar level file the account can write: the home is archived against it (empty for a
    /// level 0) and it records this archive, for the next level (a live transfer's final sync).
    pub level: Option<String>,
}

/// The commands the account runs to build an archive, each at the lowest CPU and IO priority.
/// With a level file the home is one listed-incremental archive (GNU tar allows only one
/// directory then), the dumps are appended to it, and it is compressed last.
pub fn archive_argvs(
    home: &str,
    staging: &str,
    exclude_mail: bool,
    dumps: Option<&Path>,
    codec: &str,
    level: Option<&str>,
) -> Vec<Vec<String>> {
    let low = |argv: Vec<String>| -> Vec<String> {
        ["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c3"]
            .into_iter()
            .map(str::to_string)
            .chain(argv)
            .collect()
    };
    let name = staging.rsplit('/').next().unwrap_or(staging);
    let plain = staging.strip_suffix(".gz").unwrap_or(staging);
    let mut create = vec!["/usr/bin/tar".to_string(), "--create".to_string()];
    match level {
        Some(level) => {
            create.push(format!("--listed-incremental={level}"));
            create.push(format!("--file={plain}"));
        }
        None => {
            create.push(codec.to_string());
            create.push(format!("--file={staging}"));
        }
    }
    create.push(format!("--directory={home}"));
    create.push(format!("--exclude={name}"));
    if level.is_some() {
        create.push(format!(
            "--exclude={}",
            plain.rsplit('/').next().unwrap_or(plain)
        ));
    }
    create.push(format!("--exclude=./{BACKUP_DATA_DIR}"));
    if exclude_mail {
        create.push("--exclude=./mail".to_string());
        create.push("--exclude=./etc".to_string());
    }
    // No `--` here: `--directory` must stay an option between the two member lists.
    create.push(".".to_string());
    let data = |into: &mut Vec<String>, stage: &Path| {
        into.push(format!("--directory={}", stage.display()));
        into.push(BACKUP_DATA_DIR.to_string());
    };
    let Some(_) = level else {
        if let Some(stage) = dumps {
            data(&mut create, stage);
        }
        return vec![low(create)];
    };
    let mut steps = vec![low(create)];
    if let Some(stage) = dumps {
        let mut append = vec![
            "/usr/bin/tar".to_string(),
            "--append".to_string(),
            format!("--file={plain}"),
        ];
        data(&mut append, stage);
        steps.push(low(append));
    }
    steps.push(low(vec![
        "/usr/bin/gzip".to_string(),
        "--no-name".to_string(),
        "--".to_string(),
        plain.to_string(),
    ]));
    steps
}

/// Archives the account home, plus a dump of each of `databases` the account owns under
/// `.xpanel-backup-data/` (pass none for a files-only archive).
pub async fn create_account_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    exclude_mail: bool,
    databases: &[DatabaseRecord],
    content: &ArchiveContent,
) -> Result<AccountBackupArchive> {
    assert_backup_account_target(account)?;
    let acc = &account.account;
    let stamp = now_compact_stamp();
    let (ext, codec) = if content.zstd {
        if !Path::new("/usr/bin/zstd").exists() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the schedule asks for Zstandard, but zstd is not installed on this server",
            ));
        }
        ("tar.zst", "--zstd")
    } else {
        ("tar.gz", "--gzip")
    };
    let file = format!("xpanel-backup-{}-{stamp}.{ext}", acc.username);
    let dest_dir = root.join(&acc.username);
    let destination = dest_dir.join(&file);
    let staging = format!("{}/.xpanel-backup-{stamp}.{ext}", acc.home);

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

    let dumps =
        crate::backup_restore::stage_database_dumps(executor, account, databases, &content.zones)
            .await?;
    if content.level.is_some() && content.zstd {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a level archive is compressed with gzip",
        ));
    }
    let steps = archive_argvs(
        &acc.home,
        &staging,
        exclude_mail,
        dumps.as_deref(),
        codec,
        content.level.as_deref(),
    );
    let plain = content
        .level
        .as_ref()
        .and_then(|_| staging.strip_suffix(".gz"))
        .map(str::to_string);

    let create_res: Result<u64> = async {
        if content.level.is_none() {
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
        }
        for argv in steps {
            executor
                .run_action(&HostAction::Exec {
                    argv,
                    run_as_user: Some(acc.username.clone()),
                })
                .await?;
        }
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

    for path in std::iter::once(staging).chain(plain) {
        let _ = executor.run_action(&HostAction::RemovePath { path }).await;
    }
    if let Some(stage) = &dumps {
        crate::backup_restore::remove_stage(executor, stage).await;
    }
    let bytes = create_res?;
    Ok(AccountBackupArchive { file, bytes })
}

/// Extracts an account archive over the home as the account, leaving mail and its settings.
/// Only `backup_restore::restore_home` calls it, after the owner's reviewed confirmation.
pub async fn restore_account_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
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

    let extract_argv = vec![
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
        // A home restore never touches mail or its settings.
        "--exclude=./mail".to_string(),
        "--exclude=./etc".to_string(),
        "--exclude=mail".to_string(),
        "--exclude=etc".to_string(),
        "--".to_string(),
    ];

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
            // As the account: a root walk of a tenant-writable tree could follow a swapped symlink out of it.
            let _ = executor
                .run_action(&HostAction::Exec {
                    argv: vec![
                        "/usr/sbin/restorecon".to_string(),
                        "-RF".to_string(),
                        "--".to_string(),
                        acc.home.clone(),
                    ],
                    run_as_user: Some(acc.username.clone()),
                })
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
    transport_paths: crate::backup_transport::TransportPaths,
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
    /// A backup run holds the lock; statistics runs wait for it to finish.
    pub fn busy(&self) -> bool {
        self.lock.try_lock().is_err()
    }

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
            transport_paths: crate::backup_transport::TransportPaths::host(),
            lock: Mutex::new(()),
        }
    }

    #[cfg(test)]
    pub fn with_ledger_path(mut self, path: PathBuf) -> Self {
        self.ledger_path = path;
        self
    }

    pub async fn view(&self) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let mut archives = Vec::new();
        for acc in self.store.list_account_records()? {
            for a in list_account_backups(&self.backup_root, &acc).unwrap_or_default() {
                archives.push(serde_json::json!({
                    "accountId": acc.account.id,
                    "username": acc.account.username,
                    "file": a.file,
                    "bytes": a.bytes,
                }));
            }
        }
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
            "lastScheduledAt": ledger.last_scheduled_at,
            "scheduler": { "state": "running", "tickSeconds": SCHEDULER_TICK.as_secs() },
            "storage": null,
            "activeId": null,
            "runs": ledger.runs,
            "recoveries": ledger.recoveries,
            "restores": ledger.restores,
            "archives": archives,
            "nativeQualified": true,
        }))
    }

    pub async fn start_accounts(
        &self,
        actor: &str,
        usernames: &[String],
    ) -> Result<serde_json::Value> {
        let snapshot = self.store.read_snapshot()?;
        let mut accounts = Vec::new();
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
            accounts.push(acc.clone());
        }
        let options = RunOptions {
            trigger: "manual",
            include_databases: true,
            include_mail: true,
            include_dns: true,
            include_control: false,
            zstd: false,
            retention: None,
            destinations: Vec::new(),
        };
        self.run(actor, &accounts, &snapshot, &options).await
    }

    /// Runs the saved schedule when it is due. Returns the run, or `None` when nothing was due.
    pub async fn run_due(&self, now: OffsetDateTime) -> Result<Option<serde_json::Value>> {
        let Some(schedule) = self.store.backup_schedule()? else {
            return Ok(None);
        };
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        if !schedule_due(&schedule, ledger.last_scheduled_at.as_deref(), now) {
            return Ok(None);
        }
        let snapshot = self.store.read_snapshot()?;
        let accounts: Vec<AccountRecord> = snapshot
            .accounts
            .iter()
            .filter(|a| {
                schedule.selected_account_ids.is_empty()
                    || schedule.selected_account_ids.contains(&a.account.id)
            })
            .cloned()
            .collect();
        let options = RunOptions {
            trigger: "scheduled",
            include_databases: schedule.include_databases,
            include_mail: schedule.include_mail,
            include_dns: schedule.include_dns,
            include_control: schedule.include_control,
            zstd: schedule.compress == "zstd",
            retention: Some(keep_of(&schedule)),
            destinations: schedule
                .destination_ids
                .iter()
                .filter_map(|id| {
                    crate::backup_transport::read_destination(self.store.root_dir(), id)
                        .ok()
                        .flatten()
                })
                .filter(|d| d.enabled)
                .collect(),
        };
        self.run("system:scheduler", &accounts, &snapshot, &options)
            .await
            .map(Some)
    }

    async fn run(
        &self,
        actor: &str,
        accounts: &[AccountRecord],
        snapshot: &crate::ports::StateSnapshot,
        options: &RunOptions,
    ) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let run_id = uuid::Uuid::new_v4().to_string();
        let started_at = now_iso_utc();
        let mut rows = Vec::new();
        let mut failed = 0usize;
        for acc in accounts {
            let dbs: &[DatabaseRecord] = if options.include_databases {
                &snapshot.databases
            } else {
                &[]
            };
            let content = ArchiveContent {
                zstd: options.zstd,
                zones: if options.include_dns {
                    account_zones(&snapshot.domains, &snapshot.zones, &acc.account.id)
                } else {
                    Vec::new()
                },
                level: None,
            };
            let created = create_account_backup(
                &self.executor,
                &self.backup_root,
                acc,
                !options.include_mail,
                dbs,
                &content,
            )
            .await;
            match created {
                Ok(created) => {
                    let local = self
                        .backup_root
                        .join(&acc.account.username)
                        .join(&created.file);
                    let (uploads, upload_failed) =
                        self.send(options, &acc.account.username, &local).await;
                    failed += usize::from(upload_failed);
                    if let Some(keep) = options.retention {
                        self.prune(acc, keep).await;
                    }
                    rows.push(serde_json::json!({
                        "username": acc.account.username,
                        "archive": created.file,
                        "bytes": created.bytes,
                        "outcome": if upload_failed { "upload_failed" } else { "created" },
                        "uploads": uploads,
                    }));
                }
                Err(e) => {
                    failed += 1;
                    rows.push(serde_json::json!({
                        "username": acc.account.username,
                        "archive": null,
                        "outcome": "failed",
                        "error": e.message,
                    }));
                }
            }
        }
        let control = if options.include_control {
            Some(
                match create_panel_backup(&self.executor, &self.backup_root, self.store.root_dir())
                    .await
                {
                    Ok(a) => {
                        let local = self.backup_root.join(PANEL_BACKUP_SUBDIR).join(&a.file);
                        let (uploads, upload_failed) =
                            self.send(options, PANEL_BACKUP_SUBDIR, &local).await;
                        failed += usize::from(upload_failed);
                        serde_json::json!({
                            "archive": a.file,
                            "bytes": a.bytes,
                            "outcome": if upload_failed { "upload_failed" } else { "created" },
                            "uploads": uploads,
                        })
                    }
                    Err(e) => {
                        failed += 1;
                        serde_json::json!({ "archive": null, "outcome": "failed", "error": e.message })
                    }
                },
            )
        } else {
            None
        };
        let total = rows.len() + usize::from(control.is_some());
        let state = match (failed, total) {
            (0, _) => "succeeded",
            (f, n) if f == n => "failed",
            _ => "partial",
        };
        let mut ledger: BackupRunLedger =
            read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        if options.trigger == "scheduled" {
            ledger.last_scheduled_at = Some(started_at.clone());
        }
        ledger.runs.insert(
            0,
            serde_json::json!({
                "id": run_id,
                "trigger": options.trigger,
                "state": state,
                "actor": actor,
                "startedAt": started_at,
                "finishedAt": now_iso_utc(),
                "accounts": rows,
                "control": control,
            }),
        );
        ledger.runs.truncate(50);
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
                outcome: if failed == 0 {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            })
            .await;
        Ok(serde_json::json!({ "id": run_id, "runId": run_id, "state": state }))
    }

    /// Sends one archive to every destination of the run; answers each outcome and whether any
    /// failed. The local archive stays either way.
    async fn send(
        &self,
        options: &RunOptions,
        folder: &str,
        local: &Path,
    ) -> (Vec<serde_json::Value>, bool) {
        let mut rows = Vec::new();
        let mut failed = false;
        for dest in &options.destinations {
            let sent = crate::backup_transport::upload(
                &self.executor,
                &self.transport_paths,
                self.store.root_dir(),
                dest,
                folder,
                local,
            )
            .await;
            failed |= sent.is_err();
            rows.push(serde_json::json!({
                "destinationId": dest.id,
                "outcome": if sent.is_ok() { "sent" } else { "failed" },
                "error": sent.err().map(|e| e.message),
            }));
        }
        (rows, failed)
    }

    /// Applies the schedule's keep counts to the account's local archives, with no day floor.
    async fn prune(&self, acc: &AccountRecord, keep: Retention) {
        let Ok(archives) = list_account_backups(&self.backup_root, acc) else {
            return;
        };
        let listed: Vec<RemoteArchive> = archives
            .into_iter()
            .map(|a| RemoteArchive {
                folder: acc.account.username.clone(),
                file: a.file,
                bytes: a.bytes,
            })
            .collect();
        let (rows, _) = plan_retention(
            &listed,
            0,
            keep,
            &BTreeSet::new(),
            OffsetDateTime::now_utc(),
        );
        for row in rows.iter().filter(|r| r.action == "delete") {
            let _ = self
                .executor
                .run_action(&HostAction::RemovePath {
                    path: self
                        .backup_root
                        .join(&row.name)
                        .to_string_lossy()
                        .into_owned(),
                })
                .await;
        }
    }

    /// The saved schedule's keep counts; seven daily archives while no schedule is saved.
    fn keep(&self) -> Result<Retention> {
        Ok(self.store.backup_schedule()?.map_or(
            Retention {
                daily: 7,
                weekly: 0,
                monthly: 0,
            },
            |s| keep_of(&s),
        ))
    }

    /// Per folder, the newest archive the run ledger records as sent to the destination:
    /// retention keeps it even when newer copies are listed there.
    fn protected(&self, destination_id: &str) -> Result<BTreeSet<String>> {
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        let mut newest = std::collections::BTreeMap::<String, String>::new();
        for run in &ledger.runs {
            let accounts = run["accounts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| (row["username"].as_str(), row));
            let control = run
                .get("control")
                .filter(|c| !c.is_null())
                .map(|c| (Some(PANEL_BACKUP_SUBDIR), c));
            for (folder, row) in accounts.chain(control) {
                let (Some(folder), Some(file)) = (folder, row["archive"].as_str()) else {
                    continue;
                };
                let sent = row["uploads"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|u| u["destinationId"] == destination_id && u["outcome"] == "sent");
                let kept = newest.entry(folder.to_owned()).or_default();
                if sent && file > kept.as_str() {
                    *kept = file.to_owned();
                }
            }
        }
        Ok(newest
            .into_iter()
            .filter(|(_, file)| !file.is_empty())
            .map(|(folder, file)| format!("{folder}/{file}"))
            .collect())
    }

    /// A saved destination opened through its current proof; retention needs it active.
    async fn open_destination(
        &self,
        id: &str,
        require_active: bool,
    ) -> Result<(BackupDestination, Remote)> {
        let dest = crate::backup_transport::read_destination(self.store.root_dir(), id)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "backup destination not found"))?;
        if require_active && !dest.enabled {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "activate the destination before its archives are read or changed",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let remote = Remote::open(&self.transport_paths, self.store.root_dir(), &dest).await?;
        Ok((dest, remote))
    }

    /// The retention plan of the archives listed at the destination now.
    async fn retention_plan(
        &self,
        dest: &BackupDestination,
        remote: &Remote,
    ) -> Result<(Vec<RemoteArchive>, Vec<RetentionRow>, String)> {
        let listed = remote.list(&self.executor).await?;
        let (rows, digest) = plan_retention(
            &listed,
            dest.retention_days,
            self.keep()?,
            &self.protected(&dest.id)?,
            OffsetDateTime::now_utc(),
        );
        Ok((listed, rows, digest))
    }

    /// `GET /host/backups/destinations/{id}/retention`: what retention would keep and delete.
    pub async fn retention_preview(&self, id: &str) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let (dest, remote) = self.open_destination(id, true).await?;
        let (_, rows, digest) = self.retention_plan(&dest, &remote).await?;
        let keep = self.keep()?;
        Ok(serde_json::json!({
            "destinationId": dest.id,
            "retentionDays": dest.retention_days,
            "keep": { "daily": keep.daily, "weekly": keep.weekly, "monthly": keep.monthly },
            "planDigest": digest,
            "rows": rows,
        }))
    }

    /// `POST /host/backups/destinations/{id}/retention`: deletes exactly the reviewed plan's
    /// expired archives, then lists again; verified only when none of them is still there.
    pub async fn retention_apply(
        &self,
        actor: &str,
        id: &str,
        expected_digest: &str,
    ) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let (dest, remote) = self.open_destination(id, true).await?;
        let (listed, rows, digest) = self.retention_plan(&dest, &remote).await?;
        if digest != expected_digest {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                "the remote archives or retention settings changed; review the plan again",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
        let name = |a: &RemoteArchive| format!("{}/{}", a.folder, a.file);
        let expired: Vec<&RemoteArchive> = listed
            .iter()
            .filter(|a| {
                rows.iter()
                    .any(|r| r.action == "delete" && r.name == name(a))
            })
            .collect();
        let mut failed = false;
        for archive in &expired {
            failed |= remote.delete(&self.executor, archive).await.is_err();
        }
        let (deleted, outcome) = match remote.list(&self.executor).await {
            Ok(after) => {
                let deleted: Vec<String> = expired
                    .iter()
                    .filter(|a| !after.iter().any(|b| name(b) == name(a)))
                    .map(|a| name(a))
                    .collect();
                let outcome = match (deleted.len() == expired.len(), failed) {
                    (true, _) => "verified",
                    (false, true) => "failed",
                    (false, false) => "unknown",
                };
                (deleted, outcome)
            }
            Err(_) => (Vec::new(), "unknown"),
        };
        let _ = self
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_string(),
                action: "backups.retention.applied".to_string(),
                target: format!("backup-destination:{id}"),
                detail: Default::default(),
                outcome: if outcome == "verified" {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            })
            .await;
        Ok(serde_json::json!({ "destinationId": dest.id, "deleted": deleted, "outcome": outcome }))
    }

    /// `GET /host/backups/destinations/{id}/space`: free space where a verified destination
    /// stores archives, or null when its transport cannot tell or the read fails.
    pub async fn space(&self, id: &str) -> Result<serde_json::Value> {
        let (dest, remote) = self.open_destination(id, false).await?;
        let space = remote.space(&self.executor).await.ok().flatten();
        Ok(serde_json::json!({ "destinationId": dest.id, "space": space }))
    }
}

/// The keep counts of a saved schedule.
fn keep_of(schedule: &xpanel_state::BackupSchedule) -> Retention {
    Retention {
        daily: schedule.retention_count.max(1) as usize,
        weekly: schedule.retention_weekly as usize,
        monthly: schedule.retention_monthly as usize,
    }
}

struct RunOptions {
    trigger: &'static str,
    include_databases: bool,
    include_mail: bool,
    include_dns: bool,
    include_control: bool,
    zstd: bool,
    retention: Option<Retention>,
    /// Enabled destinations of the schedule; each archive is sent to all of them.
    destinations: Vec<xpanel_state::types::BackupDestination>,
}

/// Grandfather-father-son retention: the newest `daily` archives, plus the newest archive of
/// each of the last `weekly` ISO weeks and `monthly` calendar months.
#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub daily: usize,
    pub weekly: usize,
    pub monthly: usize,
}

/// What retention does with one archive, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionRow {
    /// `<folder>/<file>`.
    pub name: String,
    /// The folder: the account's username, or `_control`.
    pub username: String,
    pub created_at: String,
    pub bytes: u64,
    pub action: &'static str,
    pub reason: &'static str,
}

/// Per folder, keeps the newest archive, every protected name, the newest `keep.daily`, and the
/// newest archive of each of the last `keep.weekly` ISO weeks and `keep.monthly` months; deletes
/// only archives that are also older than `retention_days`. Answers the rows and a digest the
/// operator confirms, so an apply deletes exactly what was reviewed.
pub fn plan_retention(
    archives: &[crate::backup_transport::RemoteArchive],
    retention_days: u32,
    keep: Retention,
    protected: &BTreeSet<String>,
    now: OffsetDateTime,
) -> (Vec<RetentionRow>, String) {
    let cutoff = now - time::Duration::days(i64::from(retention_days));
    let cutoff = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        cutoff.year(),
        u8::from(cutoff.month()),
        cutoff.day(),
        cutoff.hour(),
        cutoff.minute(),
        cutoff.second()
    );
    let mut folders: std::collections::BTreeMap<&str, Vec<(&str, String, u64)>> =
        Default::default();
    for a in archives {
        if let Some(at) = crate::backup_restore::archive_created_at(&a.file) {
            folders
                .entry(&a.folder)
                .or_default()
                .push((&a.file, at, a.bytes));
        }
    }
    let mut rows = Vec::new();
    for (folder, mut list) in folders {
        list.sort_by(|a, b| b.0.cmp(a.0));
        // The newest archive of a period represents it; the newest `count` periods are kept.
        let weeks: Vec<String> = list.iter().map(|(_, at, _)| iso_week(at)).collect();
        let months: Vec<String> = list.iter().map(|(_, at, _)| at[..7].to_owned()).collect();
        let newest_of = |periods: &[String], count: usize| -> BTreeSet<&str> {
            let mut seen: Vec<&String> = Vec::new();
            let mut out = BTreeSet::new();
            for ((file, _, _), period) in list.iter().zip(periods) {
                if seen.len() < count && !seen.contains(&period) {
                    seen.push(period);
                    out.insert(*file);
                }
            }
            out
        };
        let weekly = newest_of(&weeks, keep.weekly);
        let monthly = newest_of(&months, keep.monthly);
        for (rank, (file, at, bytes)) in list.iter().enumerate() {
            let name = format!("{folder}/{file}");
            let reason = if rank == 0 {
                "newest"
            } else if protected.contains(&name) {
                "protected"
            } else if rank < keep.daily {
                "within_count"
            } else if weekly.contains(file) {
                "weekly"
            } else if monthly.contains(file) {
                "monthly"
            } else if at.as_str() >= cutoff.as_str() {
                "within_days"
            } else {
                "expired"
            };
            rows.push(RetentionRow {
                name,
                username: folder.to_owned(),
                created_at: at.clone(),
                bytes: *bytes,
                action: if reason == "expired" {
                    "delete"
                } else {
                    "keep"
                },
                reason,
            });
        }
    }
    let digest = sha256_hex(
        serde_json::json!([
            retention_days,
            [keep.daily, keep.weekly, keep.monthly],
            rows
        ])
        .to_string()
        .as_bytes(),
    );
    (rows, digest)
}

/// The ISO week (`2026-W51`) of a `YYYY-MM-DDTHH:MM:SSZ` stamp.
fn iso_week(at: &str) -> String {
    let date = (|| {
        let month = time::Month::try_from(at.get(5..7)?.parse::<u8>().ok()?).ok()?;
        time::Date::from_calendar_date(
            at.get(..4)?.parse().ok()?,
            month,
            at.get(8..10)?.parse().ok()?,
        )
        .ok()
    })();
    date.map(|d| {
        let (y, w, _) = d.to_iso_week_date();
        format!("{y}-W{w:02}")
    })
    .unwrap_or_default()
}

/// How often the agent checks whether the saved schedule is due.
pub const SCHEDULER_TICK: std::time::Duration = std::time::Duration::from_secs(300);

/// Whether an enabled schedule is due: never run, or its period has passed since the last run.
pub fn schedule_due(
    schedule: &xpanel_state::BackupSchedule,
    last_scheduled_at: Option<&str>,
    now: OffsetDateTime,
) -> bool {
    if !schedule.enabled {
        return false;
    }
    let last = last_scheduled_at.and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok());
    if let Some(cron) = &schedule.cron {
        let Some(cron) = xpanel_state::backup_cron::BackupCron::parse(cron) else {
            return false;
        };
        // A matching minute since the last run, within two ticks: a stopped agent skips the
        // runs it missed instead of running them all at once.
        let window = time::Duration::seconds(2 * SCHEDULER_TICK.as_secs() as i64);
        let from = last.map_or(now - window, |l| l.max(now - window));
        let mut t = now
            .replace_second(0)
            .unwrap_or(now)
            .replace_nanosecond(0)
            .unwrap_or(now);
        while t > from {
            if cron.matches(
                u32::from(t.minute()),
                u32::from(t.hour()),
                u32::from(t.day()),
                t.month() as u32,
                u32::from(t.weekday().number_days_from_sunday()),
            ) {
                return true;
            }
            t -= time::Duration::minutes(1);
        }
        return false;
    }
    let Some(period) = schedule_period(&schedule.frequency) else {
        return false;
    };
    match last {
        Some(last) => now - last >= period,
        None => true,
    }
}

fn schedule_period(frequency: &str) -> Option<time::Duration> {
    match frequency {
        "hourly" => Some(time::Duration::hours(1)),
        "daily" => Some(time::Duration::days(1)),
        "weekly" => Some(time::Duration::days(7)),
        "monthly" => Some(time::Duration::days(30)),
        _ => None,
    }
}

/// Checks the schedule every [`SCHEDULER_TICK`] for as long as the agent runs.
pub fn spawn_scheduler(controller: Arc<BackupRunController>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SCHEDULER_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match controller.run_due(OffsetDateTime::now_utc()).await {
                Ok(Some(run)) => tracing::info!(run = %run, "scheduled backup run finished"),
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e.message, "scheduled backup run failed"),
            }
        }
    });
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

pub(crate) fn sha256_file_hex(path: &Path) -> Result<String> {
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
mod schedule_tests {
    use super::schedule_due;
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;

    fn schedule(enabled: bool, frequency: &str) -> xpanel_state::BackupSchedule {
        xpanel_state::BackupSchedule {
            enabled,
            frequency: frequency.to_owned(),
            cron: None,
            retention_count: 3,
            retention_weekly: 0,
            retention_monthly: 0,
            compress: "gzip".to_owned(),
            selected_account_ids: Vec::new(),
            destination_ids: Vec::new(),
            include_databases: true,
            include_mail: true,
            include_dns: true,
            include_control: true,
            updated_at: "2026-12-01T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn a_cron_schedule_runs_at_its_minute_once() {
        let mut s = schedule(true, "daily");
        s.cron = Some("0 2 * * *".to_owned());
        let at = |t: &str| OffsetDateTime::parse(t, &Rfc3339).unwrap();
        assert!(schedule_due(&s, None, at("2026-12-16T02:03:00Z")));
        assert!(!schedule_due(&s, None, at("2026-12-16T03:00:00Z")));
        assert!(!schedule_due(
            &s,
            Some("2026-12-16T02:01:00Z"),
            at("2026-12-16T02:04:00Z")
        ));
        assert!(schedule_due(
            &s,
            Some("2026-12-15T02:01:00Z"),
            at("2026-12-16T02:00:30Z")
        ));
    }

    fn alice(days: &[&str]) -> Vec<crate::backup_transport::RemoteArchive> {
        days.iter()
            .map(|d| crate::backup_transport::RemoteArchive {
                folder: "alice".to_owned(),
                file: format!("xpanel-backup-alice-{d}T020000Z.tar.gz"),
                bytes: 1,
            })
            .collect()
    }

    #[test]
    fn retention_keeps_daily_weekly_and_monthly_archives() {
        use super::{Retention, plan_retention};
        let files = alice(&[
            "20261001", "20261102", "20261130", "20261207", "20261214", "20261215", "20261216",
        ]);
        let now = OffsetDateTime::parse("2026-12-16T03:00:00Z", &Rfc3339).unwrap();
        let keep = Retention {
            daily: 2,
            weekly: 3,
            monthly: 2,
        };
        let (rows, digest) = plan_retention(&files, 0, keep, &Default::default(), now);
        let kept: Vec<(&str, &str)> = rows
            .iter()
            .filter(|r| r.action == "keep")
            .map(|r| (&r.created_at[..10], r.reason))
            .collect();
        // 2 newest, the newest of weeks 51/50/49, the newest of December and November.
        assert_eq!(
            kept,
            [
                ("2026-12-16", "newest"),
                ("2026-12-15", "within_count"),
                ("2026-12-07", "weekly"),
                ("2026-11-30", "weekly"),
            ]
        );
        let all = Retention {
            daily: 7,
            weekly: 0,
            monthly: 0,
        };
        let (rows, _) = plan_retention(&files, 0, all, &Default::default(), now);
        assert!(rows.iter().all(|r| r.action == "keep"));
        // The day floor keeps recent archives; a protected name is kept; the digest follows.
        let one = Retention {
            daily: 1,
            weekly: 0,
            monthly: 0,
        };
        let protected = ["alice/xpanel-backup-alice-20261001T020000Z.tar.gz".to_owned()].into();
        let (rows, other) = plan_retention(&files, 20, one, &protected, now);
        let deleted: Vec<&str> = rows
            .iter()
            .filter(|r| r.action == "delete")
            .map(|r| &r.created_at[..10])
            .collect();
        assert_eq!(deleted, ["2026-11-02"]);
        assert_eq!(rows.last().unwrap().reason, "protected");
        assert_ne!(digest, other);
    }

    #[test]
    fn a_schedule_is_due_once_per_period() {
        let now = OffsetDateTime::parse("2026-12-16T02:00:00Z", &Rfc3339).unwrap();
        assert!(schedule_due(&schedule(true, "daily"), None, now));
        assert!(!schedule_due(&schedule(false, "daily"), None, now));
        assert!(!schedule_due(&schedule(true, "fortnightly"), None, now));
        assert!(!schedule_due(
            &schedule(true, "daily"),
            Some("2026-12-15T03:00:00Z"),
            now
        ));
        assert!(schedule_due(
            &schedule(true, "daily"),
            Some("2026-12-15T02:00:00Z"),
            now
        ));
        assert!(!schedule_due(
            &schedule(true, "weekly"),
            Some("2026-12-10T02:00:00Z"),
            now
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::{account_zones, stream_copy_atomic_file};
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn an_account_archive_carries_every_zone_of_that_account_only() {
        let d = |id: &str, account: &str, name: &str| -> crate::ports::DomainRecord {
            serde_json::from_value(serde_json::json!({
                "id": id, "accountId": account, "name": name, "kind": "primary",
                "docRoot": "public_html", "siteType": "php",
            }))
            .unwrap()
        };
        let domains = [
            d("1", "a", "a.example"),
            d("2", "b", "b.example"),
            d("3", "a", "shop.example"),
        ];
        let z = |name: &str| -> crate::ports::DnsZoneRecord {
            serde_json::from_value(serde_json::json!({ "id": name, "name": name })).unwrap()
        };
        let zones = [
            z("a.example"),
            z("b.example"),
            z("shop.example"),
            z("stray.example"),
        ];
        let names = |account: &str| -> Vec<String> {
            account_zones(&domains, &zones, account)
                .into_iter()
                .map(|z| z.name)
                .collect()
        };
        assert_eq!(names("a"), ["a.example", "shop.example"]);
        assert!(names("c").is_empty());
    }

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

#[cfg(test)]
mod archive_tests {
    use super::archive_argvs;
    use std::path::Path;

    const LOW: [&str; 5] = ["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c3"];

    #[test]
    fn a_level_archive_lists_the_home_appends_the_dumps_then_compresses() {
        let steps = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar.gz",
            false,
            Some(Path::new("/run/dumps")),
            "--gzip",
            Some("/run/level.snar"),
        );
        assert_eq!(steps.len(), 3);
        assert!(steps.iter().all(|s| s[..5] == LOW));
        assert_eq!(
            steps[0][5..],
            [
                "/usr/bin/tar",
                "--create",
                "--listed-incremental=/run/level.snar",
                "--file=/home/carol/.xpanel-backup-1.tar",
                "--directory=/home/carol",
                "--exclude=.xpanel-backup-1.tar.gz",
                "--exclude=.xpanel-backup-1.tar",
                "--exclude=./.xpanel-backup-data",
                ".",
            ]
        );
        assert_eq!(
            steps[1][5..],
            [
                "/usr/bin/tar",
                "--append",
                "--file=/home/carol/.xpanel-backup-1.tar",
                "--directory=/run/dumps",
                ".xpanel-backup-data",
            ]
        );
        assert_eq!(
            steps[2][5..],
            [
                "/usr/bin/gzip",
                "--no-name",
                "--",
                "/home/carol/.xpanel-backup-1.tar"
            ]
        );
        // Without a level the archive stays one compressed tar of both trees.
        let plain = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar.gz",
            true,
            Some(Path::new("/run/dumps")),
            "--gzip",
            None,
        );
        assert_eq!(plain.len(), 1);
        assert!(plain[0].contains(&"--exclude=./mail".to_owned()));
        assert_eq!(plain[0].last().unwrap(), ".xpanel-backup-data");
        assert!(
            !plain[0]
                .iter()
                .any(|a| a.starts_with("--listed-incremental"))
        );
    }
}
