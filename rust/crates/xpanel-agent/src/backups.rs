//! Backup and restore runner: per-account archives, host scheduled backup runs,
//! and panel control state snapshots (`/host/panel-backups`, `/host/backups/*`, `/accounts/*/backups`).

use crate::backup_restore::BACKUP_DATA_DIR;
use crate::backup_transport::{Remote, RemoteArchive};
use crate::crypto_util::{Sha256, base64_decode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::job_progress::{self, JobSpec, TrackedJobs};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, DatabaseRecord, DurableJobRecord, is_account_home,
    is_valid_username, now_compact_stamp, now_iso_utc,
};
use crate::reconciler::HostReconciler;
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{Mutex, OwnedMutexGuard};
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
/// The largest GNU tar level file kept or staged.
pub const MAX_LEVEL_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBackupArchive {
    pub file: String,
    pub bytes: u64,
    /// `standalone`, `full` or `differential` (see [`ArchiveLink`]).
    pub kind: String,
    /// The full archive a differential restores over.
    pub base: Option<String>,
}

impl AccountBackupArchive {
    fn new(username: &str, file: String, bytes: u64) -> Self {
        let link = archive_link(username, &file).unwrap_or_default();
        Self {
            kind: link.kind().to_owned(),
            base: link.base().map(str::to_owned),
            file,
            bytes,
        }
    }
}

/// How an account archive stands to the others, read from its name. An incremental schedule
/// makes a full archive, then differential archives of what changed since that full; a
/// differential restores only together with its full.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ArchiveLink {
    /// `xpanel-backup-<user>-<stamp>[-<nonce>]`: complete on its own.
    #[default]
    Standalone,
    /// `xpanel-backup-<user>-<stamp>-full`: complete, and the base of later differentials.
    Full,
    /// `xpanel-backup-<user>-<stamp>-diff-<full stamp>`; `base` is the full's file name.
    Differential { base: String },
}

impl ArchiveLink {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::Full => "full",
            Self::Differential { .. } => "differential",
        }
    }

    pub fn base(&self) -> Option<&str> {
        match self {
            Self::Differential { base } => Some(base),
            _ => None,
        }
    }
}

/// The link an account archive name spells, or `None` when it is no archive name of `username`.
/// A differential's full has the same extension and an older stamp.
pub fn archive_link(username: &str, file: &str) -> Option<ArchiveLink> {
    let rest = file.strip_prefix(&format!("xpanel-backup-{username}-"))?;
    let compression = Compression::of(rest)?;
    let ext = compression.ext();
    let stem = rest.strip_suffix(&format!(".{ext}"))?;
    if let Some(stamp) = stem.strip_suffix("-full") {
        return crate::backup_restore::is_archive_stamp(stamp).then_some(ArchiveLink::Full);
    }
    if let Some((stamp, base)) = stem.split_once("-diff-") {
        let ok = crate::backup_restore::is_archive_stamp(stamp)
            && crate::backup_restore::is_archive_stamp(base)
            && base < stamp;
        return ok.then(|| ArchiveLink::Differential {
            base: format!("xpanel-backup-{username}-{base}-full.{ext}"),
        });
    }
    is_valid_stamp_with_optional_nonce(stem).then_some(ArchiveLink::Standalone)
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
    if account.extra.trash.is_some() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "restore the retained account before managing its backups",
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
    archive_link(username, file).is_some()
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
    if !crate::backup_restore::is_archive_stamp(stamp) {
        return false;
    }
    match nonce {
        None => true,
        Some(n) => n.len() == 12 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
    }
}

/// How an archive is compressed, from its name or the schedule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Compression {
    #[default]
    Gzip,
    Zstd,
    /// A plain tar: larger, but built and restored with the least CPU.
    Uncompressed,
}

impl Compression {
    /// The compression an archive name ends in, or `None` for no tar name.
    pub fn of(file: &str) -> Option<Self> {
        if file.ends_with(".tar.gz") {
            Some(Self::Gzip)
        } else if file.ends_with(".tar.zst") {
            Some(Self::Zstd)
        } else if file.ends_with(".tar") {
            Some(Self::Uncompressed)
        } else {
            None
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Gzip => "tar.gz",
            Self::Zstd => "tar.zst",
            Self::Uncompressed => "tar",
        }
    }

    /// The GNU tar option that reads or writes this compression. A plain tar takes
    /// `--auto-compress`, which picks the compression from the `.tar` suffix: none.
    pub fn tar_flag(self) -> &'static str {
        match self {
            Self::Gzip => "--gzip",
            Self::Zstd => "--zstd",
            Self::Uncompressed => "--auto-compress",
        }
    }
}

pub(crate) fn tar_compression_flag(file: &str) -> &'static str {
    Compression::of(file).unwrap_or_default().tar_flag()
}

pub fn backup_media_type(file: &str) -> &'static str {
    match Compression::of(file).unwrap_or_default() {
        Compression::Gzip => "application/gzip",
        Compression::Zstd => "application/zstd",
        Compression::Uncompressed => "application/x-tar",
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
    account_archives(root, account, usize::MAX)
}

fn account_archives(
    root: &Path,
    account: &AccountRecord,
    scan_limit: usize,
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
    for (index, entry) in entries.enumerate() {
        if index >= scan_limit {
            return Err(local_unavailable());
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) if scan_limit == usize::MAX => continue,
            Err(_) => return Err(local_unavailable()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_account_backup_name(&account.account.username, &name) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(entry.path())
            && meta.is_file()
            && !meta.file_type().is_symlink()
        {
            rows.push(AccountBackupArchive::new(
                &account.account.username,
                name,
                meta.len(),
            ));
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
    pub compression: Compression,
    /// Saved zones whose records are written to `.xpanel-backup-data/dns/<zone>.json`.
    pub zones: Vec<crate::ports::DnsZoneRecord>,
    /// A GNU tar level file the account can write: the home is archived against it (empty for a
    /// level 0) and it records this archive, for the next level (a live transfer's final sync, or
    /// a scheduled differential).
    pub level: Option<String>,
    /// What the archive is named as; a full or differential needs `level`.
    pub link: ArchiveLink,
    pub(crate) local: Option<LocalArchive>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LocalArchive {
    limit: u64,
    deadline: Instant,
}

pub(crate) fn local_unavailable() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::PreconditionFailed,
        "local backup scope or capacity is unavailable",
    )
}

/// Bound the writer, including descendants such as gzip. For account archives
/// the executor applies runuser outside this argv. No shell is involved.
pub(crate) fn bounded_writer(
    argv: Vec<String>,
    bytes: u64,
    deadline: Instant,
    command_timeout: Duration,
) -> Result<Vec<String>> {
    let seconds = deadline
        .saturating_duration_since(Instant::now())
        .min(command_timeout)
        .as_secs()
        .saturating_sub(3);
    if seconds == 0 || !(1..=MAX_BACKUP_BYTES).contains(&bytes) {
        return Err(local_unavailable());
    }
    let mut command = vec![
        "/usr/bin/timeout".to_owned(),
        "--kill-after=2s".to_owned(),
        "--".to_owned(),
        format!("{seconds}s"),
        "/usr/bin/prlimit".to_owned(),
        format!("--fsize={bytes}:{bytes}"),
        "--core=0:0".to_owned(),
        "--".to_owned(),
    ];
    command.extend(argv);
    Ok(command)
}

/// A level file the account's tar rewrites in place: a fresh name in the account's root-owned
/// restore folder, which the account can enter but not write, holding a copy of the level at
/// `from` (none for a level 0). Root never writes where the account can.
pub(crate) async fn stage_level(
    executor: &LinuxHostExecutor,
    user: &str,
    from: Option<&Path>,
) -> Result<PathBuf> {
    let dir = PathBuf::from(RESTORE_STAGING_DIR).join(user);
    executor
        .run_action(&HostAction::EnsureDir {
            path: RESTORE_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: dir.to_string_lossy().into_owned(),
            mode: 0o710,
            owner: "root".to_owned(),
            group: user.to_owned(),
        })
        .await?;
    let staged = dir.join(format!("{}.snar", uuid::Uuid::new_v4()));
    let mut to = new_private_file(&staged)?;
    if let Some(from) = from {
        let mut from = open_nofollow_readonly(from)?;
        std::io::copy(&mut from, &mut to).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed staging the level file: {e}"),
            )
        })?;
    }
    let path = staged.to_string_lossy().into_owned();
    executor
        .run_action(&HostAction::Exec {
            argv: vec![
                "/bin/chown".to_owned(),
                format!("{user}:{user}"),
                "--".to_owned(),
                path,
            ],
            run_as_user: None,
        })
        .await?;
    Ok(staged)
}

/// Keeps the level file the account's tar wrote: read once without following a link, at most
/// [`MAX_LEVEL_BYTES`], into a new root-only file `to`.
pub(crate) fn keep_level(level: &Path, to: &Path) -> Result<()> {
    let mut from = open_nofollow_readonly(level)?;
    let mut out = new_private_file(to)?;
    let copied = std::io::copy(&mut Read::take(&mut from, MAX_LEVEL_BYTES + 1), &mut out);
    if !copied.is_ok_and(|n| n <= MAX_LEVEL_BYTES) {
        let _ = fs::remove_file(to);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the account's level file is unreadable or larger than 512 MiB",
        ));
    }
    Ok(())
}

/// A new 0600 file; an existing name is refused, so nothing is followed or overwritten.
pub(crate) fn new_private_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed creating {}: {e}", path.display()),
            )
        })
}

/// Where the level of a full archive is kept: beside it, under a name no archive listing shows.
pub fn level_path(root: &Path, username: &str, full: &str) -> PathBuf {
    root.join(username).join(format!("{full}.level"))
}

/// The full a scheduled incremental run's differential follows, or `None` when the run makes a
/// new full: when no full with a kept level has the run's extension, on `full_weekday` (once
/// that UTC day), and when the newest full is a week old.
pub fn incremental_base<'a>(
    fulls: &'a [String],
    ext: &str,
    full_weekday: u8,
    now: OffsetDateTime,
) -> Option<&'a str> {
    let newest = fulls
        .iter()
        .filter(|f| f.ends_with(&format!("-full.{ext}")))
        .max()?;
    let at = crate::backup_restore::archive_created_at(newest)
        .and_then(|t| OffsetDateTime::parse(&t, &Rfc3339).ok())?;
    let full_day = now.weekday().number_days_from_sunday() == full_weekday;
    if now - at >= time::Duration::days(7) || (full_day && at.date() != now.date()) {
        return None;
    }
    Some(newest)
}

/// The parts of rootless Podman storage a backup leaves out: layers, container state and caches.
const PODMAN_REBUILT_STORAGE: &[&str] = &[
    "overlay",
    "overlay-containers",
    "overlay-images",
    "overlay-layers",
    "libpod",
    "db.sql",
    "cache",
    "tmp",
];

/// The commands the account runs to build an archive, each at the lowest CPU and IO priority.
/// With a level file the home is one listed-incremental archive (GNU tar allows only one
/// directory then), the dumps are appended to it, and it is compressed last.
pub fn archive_argvs(
    home: &str,
    staging: &str,
    exclude_mail: bool,
    dumps: Option<&Path>,
    compression: Compression,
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
    let plain = plain_staging(staging);
    let mut create = vec!["/usr/bin/tar".to_string(), "--create".to_string()];
    match level {
        Some(level) => {
            create.push(format!("--listed-incremental={level}"));
            create.push(format!("--file={plain}"));
        }
        None => {
            if compression != Compression::Uncompressed {
                create.push(compression.tar_flag().to_string());
            }
            create.push(format!("--file={staging}"));
        }
    }
    create.push(format!("--directory={home}"));
    create.push(format!("--exclude={name}"));
    if level.is_some() && plain != staging {
        create.push(format!(
            "--exclude={}",
            plain.rsplit('/').next().unwrap_or(plain)
        ));
    }
    create.push(format!("--exclude=./{BACKUP_DATA_DIR}"));
    // Rootless Podman keeps image layers and container state under the account's own home; its
    // overlay work folders are unreadable even to the account, and every part is rebuilt from the
    // image. Named volumes hold the account's data and stay in the archive.
    for part in PODMAN_REBUILT_STORAGE {
        create.push(format!(
            "--exclude=./.local/share/containers/storage/{part}"
        ));
    }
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
    match compression {
        Compression::Zstd => steps.push(low(vec![
            "/usr/bin/zstd".to_string(),
            "--rm".to_string(),
            "--quiet".to_string(),
            "--".to_string(),
            plain.to_string(),
        ])),
        Compression::Gzip => steps.push(low(vec![
            "/usr/bin/gzip".to_string(),
            "--no-name".to_string(),
            "--".to_string(),
            plain.to_string(),
        ])),
        Compression::Uncompressed => {}
    }
    steps
}

/// The uncompressed tar a level archive is built as before it is compressed to `staging`
/// (`staging` itself for an uncompressed archive).
fn plain_staging(staging: &str) -> &str {
    staging
        .strip_suffix(".gz")
        .or_else(|| staging.strip_suffix(".zst"))
        .unwrap_or(staging)
}

/// A stop asked of the current job, taken only between whole steps: what the job made is removed
/// and nothing half-written is kept.
pub fn stop_point(message: &'static str) -> Result<()> {
    if !job_progress::cancel_requested() {
        return Ok(());
    }
    Err(xpanel_err_detail(
        ErrorCode::Conflict,
        message,
        &[
            ("reason", serde_json::json!("cancelled")),
            ("stateChanged", serde_json::json!(false)),
        ],
    ))
}

/// Whether `e` is a [`stop_point`] stop rather than a failure.
pub fn is_stopped(e: &xpanel_core::XpanelError) -> bool {
    e.detail.get("reason") == Some(&serde_json::json!("cancelled"))
}

/// Archives the account home, plus a dump of each of `databases` the account owns under
/// `.xpanel-backup-data/` (pass none for a files-only archive). A stop asked of the job is taken
/// between its steps (before the dumps, before the archive, between archive steps and before the
/// copy to the store); the staged files are removed and no archive is kept.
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
    if content.compression == Compression::Zstd && !Path::new("/usr/bin/zstd").exists() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the schedule asks for Zstandard, but zstd is not installed on this server",
        ));
    }
    let ext = content.compression.ext();
    let tail = match &content.link {
        ArchiveLink::Standalone => String::new(),
        ArchiveLink::Full => "-full".to_owned(),
        ArchiveLink::Differential { base } => {
            let base_stamp = base
                .strip_prefix(&format!("xpanel-backup-{}-", acc.username))
                .filter(|_| base.ends_with(&format!("-full.{ext}")))
                .and_then(|r| r.get(..16))
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        "a differential follows a full archive of the account in the same format",
                    )
                })?;
            format!("-diff-{base_stamp}")
        }
    };
    if content.link != ArchiveLink::Standalone && content.level.is_none() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a full or differential archive is made against a level file",
        ));
    }
    let file = format!("xpanel-backup-{}-{stamp}{tail}.{ext}", acc.username);
    let dest_dir = root.join(&acc.username);
    let destination = dest_dir.join(&file);
    let staging = format!(
        "{}/.xpanel-backup-{stamp}-{}.{ext}",
        acc.home,
        uuid::Uuid::new_v4().simple()
    );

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

    stop_point("stopped as asked before the database dumps; no archive was made")?;
    let dumps = crate::backup_restore::stage_database_dumps(
        executor,
        account,
        databases,
        &content.zones,
        content.local.map(|local| local.deadline),
    )
    .await?;
    let steps = archive_argvs(
        &acc.home,
        &staging,
        exclude_mail,
        dumps.as_deref(),
        content.compression,
        content.level.as_deref(),
    );
    let plain = content
        .level
        .as_ref()
        .map(|_| plain_staging(&staging).to_string());

    let create_res: Result<u64> = async {
        let stopped = "stopped as asked before the archive was stored; no archive was kept";
        stop_point(stopped)?;
        job_progress::phase("archive");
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
        let count = steps.len();
        for (index, argv) in steps.into_iter().enumerate() {
            stop_point(stopped)?;
            let argv = match content.local {
                Some(local) => bounded_writer(argv, local.limit, local.deadline, executor.timeout)?,
                None => argv,
            };
            // The tar steps of a level archive write the plain tar; the last step writes staging.
            let written = match &plain {
                Some(plain) if index + 1 < count => plain.as_str(),
                _ => staging.as_str(),
            };
            job_progress::watch_size(
                Path::new(written),
                None,
                executor.run_action(&HostAction::Exec {
                    argv,
                    run_as_user: Some(acc.username.clone()),
                }),
            )
            .await?;
        }
        let mut src = if content.local.is_some() {
            // The account controls its home. A replacement FIFO must not stall this job.
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&staging)
                .map_err(|_| local_unavailable())?
        } else {
            open_nofollow_readonly(Path::new(&staging))?
        };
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
        if let Some(local) = content.local
            && (meta.len() > local.limit || meta.uid() != acc.uid || meta.nlink() != 1)
        {
            return Err(local_unavailable());
        }
        // The copy to the store is atomic and is never stopped once it starts.
        stop_point(stopped)?;
        job_progress::phase("store");
        stream_copy_atomic_file(
            &mut src,
            &destination,
            meta.len(),
            0o600,
            content.local.map(|l| l.deadline),
        )?;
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
    Ok(AccountBackupArchive::new(&acc.username, file, bytes))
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
    let ext = Compression::of(file).unwrap_or_default().ext();
    let staging = stage_dir.join(format!("{}.{ext}", uuid::Uuid::new_v4()));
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
            // Generations are this host's own history, listed in its control database. Old ones
            // are removed at any time, which would fail the archive.
            "--exclude=./generations".to_string(),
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
        kind: ArchiveLink::Standalone.kind().to_owned(),
        base: None,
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

    let never_restored: BTreeSet<&str> = [
        ".lock",
        "authority.json",
        "control.db",
        "generations",
        xpanel_state::paths::REMOVED_ACCOUNTS_FILE,
    ]
    .into();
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
    lock: Arc<Mutex<()>>,
    tracked: Arc<TrackedJobs>,
}

const LOCAL_ACCOUNTS: usize = 32;
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);

struct LocalRun<'a> {
    schedule: &'a xpanel_state::BackupSchedule,
    limits: Vec<u64>,
    deadline: Instant,
}

fn archive_limit(previous: &[AccountBackupArchive]) -> Result<u64> {
    let largest = previous
        .iter()
        .filter(|row| row.kind != "differential")
        .map(|row| row.bytes)
        .max()
        .filter(|n| (1..=MAX_BACKUP_BYTES).contains(n))
        .ok_or_else(local_unavailable)?;
    Ok((2 * largest).clamp(64 * 1024 * 1024, MAX_BACKUP_BYTES))
}

fn has_headroom(available: u64, total: u64, needed: u64) -> bool {
    total > 0
        && available <= total
        && available
            .checked_sub(needed)
            .is_some_and(|left| left >= (total / 10).max(1024 * 1024 * 1024))
}

fn check_headroom(path: &Path, needed: u64) -> Result<()> {
    let fs = nix::sys::statvfs::statvfs(path).map_err(|_| local_unavailable())?;
    let bytes = |n: u64| {
        n.checked_mul(fs.fragment_size())
            .ok_or_else(local_unavailable)
    };
    if !has_headroom(bytes(fs.blocks_available())?, bytes(fs.blocks())?, needed) {
        return Err(local_unavailable());
    }
    Ok(())
}

impl LocalRun<'_> {
    /// Assume all output paths can share one filesystem. Archives accumulate,
    /// while only one home staging archive and dump directory exist at a time.
    fn check(&self, root: &Path, account: &AccountRecord, index: usize) -> Result<LocalArchive> {
        let home = Path::new(&account.account.home);
        let meta = fs::symlink_metadata(home).map_err(|_| local_unavailable())?;
        if !meta.is_dir() || meta.uid() != account.account.uid || Instant::now() >= self.deadline {
            return Err(local_unavailable());
        }
        let remaining = &self.limits[index..];
        let staging = self.schedule.include_databases || self.schedule.include_dns;
        // At most LOCAL_ACCOUNTS bounded archives, each at most MAX_BACKUP_BYTES.
        let needed = remaining.iter().sum::<u64>()
            + remaining.iter().max().copied().unwrap_or(0)
            + if staging { MAX_BACKUP_BYTES } else { 0 };
        check_headroom(root, needed)?;
        check_headroom(home, needed)?;
        if staging {
            let dir = Path::new(crate::backup_restore::BACKUP_STAGING_DIR);
            let path = match fs::symlink_metadata(dir) {
                Ok(m) if m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0 => dir,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    dir.parent().ok_or_else(local_unavailable)?
                }
                _ => return Err(local_unavailable()),
            };
            check_headroom(path, needed)?;
        }
        Ok(LocalArchive {
            limit: remaining[0],
            deadline: self.deadline,
        })
    }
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
            tracked: TrackedJobs::new(db.clone()),
            db,
            executor,
            backup_root,
            ledger_path: PathBuf::from(BACKUP_RUN_LEDGER_PATH),
            transport_paths: crate::backup_transport::TransportPaths::host(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// The backup and restore jobs of this agent: runs, account archives and restores.
    pub fn tracked(&self) -> Arc<TrackedJobs> {
        self.tracked.clone()
    }

    #[cfg(test)]
    pub fn with_ledger_path(mut self, path: PathBuf) -> Self {
        self.ledger_path = path;
        self
    }

    /// What the backups page reads. A run in progress is a job; this never waits for it.
    pub async fn view(&self) -> Result<serde_json::Value> {
        let mut archives = Vec::new();
        for acc in self.store.live().list_account_records()? {
            for a in list_account_backups(&self.backup_root, &acc).unwrap_or_default() {
                archives.push(serde_json::json!({
                    "accountId": acc.account.id,
                    "username": acc.account.username,
                    "file": a.file,
                    "bytes": a.bytes,
                    "kind": a.kind,
                    "base": a.base,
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
            "runs": ledger.runs,
            "recoveries": ledger.recoveries,
            "restores": ledger.restores,
            "archives": archives,
            "nativeQualified": true,
        }))
    }

    /// One extra local account copy. Never opens a destination, applies retention,
    /// advances the normal schedule or includes panel credentials.
    pub(crate) async fn local_copy(
        self: &Arc<Self>,
        actor: &str,
        expected: Option<&str>,
    ) -> Result<serde_json::Value> {
        // Never queue a previously reviewed snapshot behind another backup.
        let lease = self
            .lock
            .clone()
            .try_lock_owned()
            .map_err(|_| xpanel_err(ErrorCode::Conflict, "local backup scope changed"))?;
        let deadline = Instant::now() + LOCAL_TIMEOUT;
        let schedule = self
            .store
            .backup_schedule()?
            .ok_or_else(local_unavailable)?;
        let snapshot = self.store.live().read_snapshot()?;
        let mut accounts: Vec<_> = snapshot
            .accounts
            .iter()
            .filter(|a| {
                schedule.selected_account_ids.is_empty()
                    || schedule.selected_account_ids.contains(&a.account.id)
            })
            .take(LOCAL_ACCOUNTS + 1)
            .cloned()
            .collect();
        accounts.sort_by(|a, b| a.account.id.cmp(&b.account.id));
        if accounts.is_empty()
            || accounts.len() > LOCAL_ACCOUNTS
            || snapshot.revision == 0
            || (!schedule.selected_account_ids.is_empty()
                && accounts.len() != schedule.selected_account_ids.len())
        {
            return Err(local_unavailable());
        }
        let mut limits = Vec::new();
        let mut selection = Vec::new();
        let private = |path: &Path| {
            if !fs::symlink_metadata(path)
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o077 == 0)
            {
                return Err(local_unavailable());
            }
            Ok(())
        };
        private(&self.backup_root)?;
        for acc in &accounts {
            assert_backup_account_target(acc)?;
            private(&self.backup_root.join(&acc.account.username))?;
            let previous = account_archives(&self.backup_root, acc, 4096)?;
            limits.push(archive_limit(&previous)?);
            selection.push((
                &acc.account.id,
                &acc.account.username,
                acc.account.uid,
                previous.last().map(|row| row.file.clone()),
            ));
        }
        let local = LocalRun {
            schedule: &schedule,
            limits,
            deadline,
        };
        for (index, account) in accounts.iter().enumerate() {
            local.check(&self.backup_root, account, index)?;
        }
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        let latest = ledger.runs.first().map(|r| &r["id"]);
        let digest = sha256_hex(
            serde_json::json!([schedule, selection, snapshot.revision, local.limits, latest])
                .to_string()
                .as_bytes(),
        );
        let Some(expected) = expected else {
            return Ok(serde_json::json!({"accounts":accounts.len(),"revision":digest}));
        };
        if digest != expected {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "local backup scope changed",
            ));
        }
        let options = local_options(&schedule);
        self.run(lease, actor, &accounts, &snapshot, &options, Some(&local))
            .await
    }

    /// Starts a run of the named accounts as a `backup.run` job and answers the job; the run
    /// waits for one already running.
    pub async fn start_accounts(
        self: &Arc<Self>,
        actor: &str,
        usernames: &[String],
    ) -> Result<DurableJobRecord> {
        let snapshot = self.store.live().read_snapshot()?;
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
        // "Run backup now" follows the saved schedule: its type, contents, retention and destinations.
        let options = match self.store.backup_schedule()? {
            Some(schedule) => schedule_options(&schedule, "manual", self.store.root_dir()),
            None => RunOptions {
                trigger: "manual",
                include_databases: true,
                include_mail: true,
                include_dns: true,
                include_control: false,
                compression: Compression::Gzip,
                incremental: None,
                retention: None,
                strict_retention: false,
                destinations: Vec::new(),
            },
        };
        let this = self.clone();
        let who = actor.to_owned();
        self.tracked
            .start(run_spec(actor, &accounts, &options), async move {
                let lease = this.wait_for_lock().await;
                this.run(lease, &who, &accounts, &snapshot, &options, None)
                    .await
            })
            .await
    }

    async fn wait_for_lock(&self) -> OwnedMutexGuard<()> {
        match self.lock.clone().try_lock_owned() {
            Ok(lease) => lease,
            Err(_) => {
                job_progress::phase("waiting");
                self.lock.clone().lock_owned().await
            }
        }
    }

    /// Runs the saved schedule when it is due. Returns the run, or `None` when nothing was due.
    pub async fn run_due(
        self: &Arc<Self>,
        now: OffsetDateTime,
    ) -> Result<Option<serde_json::Value>> {
        let Some(schedule) = self.store.backup_schedule()? else {
            return Ok(None);
        };
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        if !schedule_due(&schedule, ledger.last_scheduled_at.as_deref(), now) {
            return Ok(None);
        }
        let snapshot = self.store.live().read_snapshot()?;
        let accounts: Vec<AccountRecord> = snapshot
            .accounts
            .iter()
            .filter(|a| {
                schedule.selected_account_ids.is_empty()
                    || schedule.selected_account_ids.contains(&a.account.id)
            })
            .cloned()
            .collect();
        let options = schedule_options(&schedule, "scheduled", self.store.root_dir());
        let this = self.clone();
        self.tracked
            .run(
                run_spec("system:scheduler", &accounts, &options),
                async move {
                    let lease = this.wait_for_lock().await;
                    this.run(
                        lease,
                        "system:scheduler",
                        &accounts,
                        &snapshot,
                        &options,
                        None,
                    )
                    .await
                },
            )
            .await
            .map(Some)
    }

    /// Backs up `accounts` one after another and records the run in the ledger. Answers the
    /// ledger entry. Inside a job it reports each account, and a stop asked for between two
    /// accounts records the rest as cancelled.
    async fn run(
        &self,
        _lease: OwnedMutexGuard<()>,
        actor: &str,
        accounts: &[AccountRecord],
        snapshot: &crate::ports::StateSnapshot,
        options: &RunOptions,
        local: Option<&LocalRun<'_>>,
    ) -> Result<serde_json::Value> {
        let run_id = uuid::Uuid::new_v4().to_string();
        let started_at = now_iso_utc();
        let mut rows = Vec::new();
        let mut failed = 0usize;
        // Destinations that missed an archive of this run.
        let mut unsent = BTreeSet::<String>::new();
        let mut cancelled = false;
        let count = accounts.len() as u64;
        for (index, acc) in accounts.iter().enumerate() {
            if cancelled || job_progress::cancel_requested() {
                cancelled = true;
                rows.push(
                    serde_json::json!({"username":acc.account.username,"archive":null,
                    "outcome":"cancelled"}),
                );
                continue;
            }
            job_progress::phase("accounts");
            job_progress::units(index as u64, Some(count), "accounts");
            job_progress::item(Some(&acc.account.username));
            let budget = if let Some(local) = local {
                let ready = failed == 0
                    && self.store.get_revision().ok() == Some(snapshot.revision)
                    && self.store.backup_schedule().ok().flatten().as_ref() == Some(local.schedule);
                let Some(budget) = ready
                    .then(|| local.check(&self.backup_root, acc, index).ok())
                    .flatten()
                else {
                    // Report every skipped account, never an optimistic complete run.
                    failed += 1;
                    rows.push(
                        serde_json::json!({"username":acc.account.username,"archive":null,
                        "outcome":"failed","error":local_unavailable().message}),
                    );
                    continue;
                };
                Some(budget)
            } else {
                None
            };
            let dbs: &[DatabaseRecord] = if options.include_databases {
                &snapshot.databases
            } else {
                &[]
            };
            let mut content = ArchiveContent {
                compression: options.compression,
                local: budget,
                zones: if options.include_dns {
                    account_zones(&snapshot.domains, &snapshot.zones, &acc.account.id)
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            let created = match self.chain_link(acc, options).await {
                Ok(staged) => {
                    if let Some((link, level)) = &staged {
                        content.link = link.clone();
                        content.level = Some(level.to_string_lossy().into_owned());
                    }
                    let created = create_account_backup(
                        &self.executor,
                        &self.backup_root,
                        acc,
                        !options.include_mail,
                        dbs,
                        &content,
                    )
                    .await;
                    if let Some((link, level)) = staged {
                        if let (ArchiveLink::Full, Ok(made)) = (&link, &created) {
                            // A full whose level is not kept is still whole; the next run makes
                            // a new full instead of a differential.
                            let _ = keep_level(
                                &level,
                                &level_path(&self.backup_root, &acc.account.username, &made.file),
                            );
                        }
                        let _ = self
                            .executor
                            .run_action(&HostAction::RemovePath {
                                path: level.to_string_lossy().into_owned(),
                            })
                            .await;
                    }
                    created
                }
                Err(e) => Err(e),
            };
            let succeeded = match created {
                Ok(created) => {
                    let local = self
                        .backup_root
                        .join(&acc.account.username)
                        .join(&created.file);
                    let (uploads, upload_failed) =
                        self.send(options, &acc.account.username, &local).await;
                    failed += usize::from(upload_failed);
                    for (dest, row) in options.destinations.iter().zip(&uploads) {
                        if row["outcome"] != "sent" {
                            unsent.insert(dest.id.clone());
                        }
                    }
                    rows.push(serde_json::json!({
                        "username": acc.account.username,
                        "archive": created.file,
                        "kind": created.kind,
                        "base": created.base,
                        "bytes": created.bytes,
                        "outcome": if upload_failed { "upload_failed" } else { "created" },
                        "uploads": uploads,
                    }));
                    !upload_failed
                }
                Err(e) if is_stopped(&e) => {
                    cancelled = true;
                    rows.push(serde_json::json!({
                        "username": acc.account.username,
                        "archive": null,
                        "outcome": "cancelled",
                    }));
                    false
                }
                Err(e) => {
                    failed += 1;
                    unsent.extend(options.destinations.iter().map(|d| d.id.clone()));
                    rows.push(serde_json::json!({
                        "username": acc.account.username,
                        "archive": null,
                        "outcome": "failed",
                        "error": e.message,
                    }));
                    false
                }
            };
            if let Some(keep) = options.retention
                && (succeeded || options.strict_retention)
            {
                self.prune(acc, keep).await;
            }
        }
        job_progress::units(count, Some(count), "accounts");
        job_progress::item(None);
        let control = if options.include_control && !cancelled {
            job_progress::phase("control");
            Some(
                match create_panel_backup(&self.executor, &self.backup_root, self.store.root_dir())
                    .await
                {
                    Ok(a) => {
                        let local = self.backup_root.join(PANEL_BACKUP_SUBDIR).join(&a.file);
                        let (uploads, upload_failed) =
                            self.send(options, PANEL_BACKUP_SUBDIR, &local).await;
                        failed += usize::from(upload_failed);
                        for (dest, row) in options.destinations.iter().zip(&uploads) {
                            if row["outcome"] != "sent" {
                                unsent.insert(dest.id.clone());
                            }
                        }
                        serde_json::json!({
                            "archive": a.file,
                            "bytes": a.bytes,
                            "outcome": if upload_failed { "upload_failed" } else { "created" },
                            "uploads": uploads,
                        })
                    }
                    Err(e) => {
                        failed += 1;
                        unsent.extend(options.destinations.iter().map(|d| d.id.clone()));
                        serde_json::json!({ "archive": null, "outcome": "failed", "error": e.message })
                    }
                },
            )
        } else {
            None
        };
        // Each destination's retention after the run, as a local prune is: only when the
        // destination received every archive of the run, unless retention is strict.
        let mut retention = Vec::new();
        if options.retention.is_some() && !cancelled {
            if !options.destinations.is_empty() {
                job_progress::phase("retention");
            }
            for dest in &options.destinations {
                if unsent.contains(&dest.id) && !options.strict_retention {
                    retention.push(
                        serde_json::json!({ "destinationId": dest.id, "outcome": "skipped" }),
                    );
                    continue;
                }
                let applied = self.prune_destination(actor, &dest.id, None).await;
                retention.push(match applied {
                    Ok(v) => serde_json::json!({
                        "destinationId": dest.id,
                        "outcome": v["outcome"],
                        "deleted": v["deleted"].as_array().map_or(0, Vec::len),
                    }),
                    Err(e) => serde_json::json!({ "destinationId": dest.id, "outcome": "failed", "error": e.message }),
                });
            }
        }
        let total = rows.len() + usize::from(control.is_some());
        let state = match (failed, total) {
            _ if cancelled => "cancelled",
            (0, _) => "succeeded",
            (f, n) if f == n => "failed",
            _ => "partial",
        };
        if failed > 0 {
            job_progress::fail_with(format!("{failed} of {total} archives failed"));
        }
        let mut ledger: BackupRunLedger =
            read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        if options.trigger == "scheduled" {
            ledger.last_scheduled_at = Some(started_at.clone());
        }
        let entry = serde_json::json!({
            "id": run_id,
            "trigger": options.trigger,
            "state": state,
            "actor": actor,
            "startedAt": started_at,
            "finishedAt": now_iso_utc(),
            "accounts": rows,
            "control": control,
            "retention": retention,
        });
        ledger.runs.insert(0, entry.clone());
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
                action: if options.trigger == "local" {
                    "backups.local.completed"
                } else {
                    "backups.run.completed"
                }
                .to_string(),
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
        Ok(entry)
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
        if !options.destinations.is_empty() {
            job_progress::phase("upload");
        }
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

    /// For an incremental run, the link of the account's next archive and the level file staged
    /// for its tar: a differential of the full [`incremental_base`] picks, or a new full.
    async fn chain_link(
        &self,
        acc: &AccountRecord,
        options: &RunOptions,
    ) -> Result<Option<(ArchiveLink, PathBuf)>> {
        let Some(full_weekday) = options.incremental else {
            return Ok(None);
        };
        let user = &acc.account.username;
        let fulls: Vec<String> = list_account_backups(&self.backup_root, acc)?
            .into_iter()
            .filter(|a| a.kind == "full" && level_path(&self.backup_root, user, &a.file).is_file())
            .map(|a| a.file)
            .collect();
        let ext = options.compression.ext();
        let staged = match incremental_base(&fulls, ext, full_weekday, OffsetDateTime::now_utc()) {
            Some(base) => (
                ArchiveLink::Differential {
                    base: base.to_owned(),
                },
                stage_level(
                    &self.executor,
                    user,
                    Some(&level_path(&self.backup_root, user, base)),
                )
                .await?,
            ),
            None => (
                ArchiveLink::Full,
                stage_level(&self.executor, user, None).await?,
            ),
        };
        Ok(Some(staged))
    }

    /// Applies the schedule's keep counts to the account's local archives, with no day floor.
    /// A deleted full takes its kept level file with it.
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
            let archive = self.backup_root.join(&row.name);
            let level = PathBuf::from(format!("{}.level", archive.display()));
            for path in [archive, level] {
                let _ = self
                    .executor
                    .run_action(&HostAction::RemovePath {
                        path: path.to_string_lossy().into_owned(),
                    })
                    .await;
            }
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
        self.prune_destination(actor, id, Some(expected_digest))
            .await
    }

    /// Deletes the expired archives of the destination's retention plan, when given the digest
    /// of the plan an operator reviewed only if it is still that plan; a scheduled run passes
    /// none. Callers hold the run lock.
    async fn prune_destination(
        &self,
        actor: &str,
        id: &str,
        expected_digest: Option<&str>,
    ) -> Result<serde_json::Value> {
        let (dest, remote) = self.open_destination(id, true).await?;
        let (listed, rows, digest) = self.retention_plan(&dest, &remote).await?;
        if expected_digest.is_some_and(|d| d != digest) {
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

/// The run a saved schedule describes; `trigger` tells a scheduled run from "Run backup now".
fn schedule_options(
    schedule: &xpanel_state::BackupSchedule,
    trigger: &'static str,
    state_root: &Path,
) -> RunOptions {
    RunOptions {
        trigger,
        include_databases: schedule.include_databases,
        include_mail: schedule.include_mail,
        include_dns: schedule.include_dns,
        include_control: schedule.include_control,
        compression: match (schedule.kind.as_str(), schedule.compress.as_str()) {
            ("uncompressed", _) => Compression::Uncompressed,
            (_, "zstd") => Compression::Zstd,
            _ => Compression::Gzip,
        },
        incremental: (schedule.kind == "incremental").then_some(schedule.full_weekday),
        retention: Some(keep_of(schedule)),
        strict_retention: schedule.strict_retention,
        destinations: schedule
            .destination_ids
            .iter()
            .filter_map(|id| {
                crate::backup_transport::read_destination(state_root, id)
                    .ok()
                    .flatten()
            })
            .filter(|d| d.enabled)
            .collect(),
    }
}

fn local_options(schedule: &xpanel_state::BackupSchedule) -> RunOptions {
    RunOptions {
        trigger: "local",
        include_databases: schedule.include_databases,
        include_mail: schedule.include_mail,
        include_dns: schedule.include_dns,
        include_control: false,
        compression: Compression::Gzip,
        incremental: None,
        retention: None,
        strict_retention: false,
        destinations: Vec::new(),
    }
}

/// The job of a run: its accounts, then the control snapshot and the destinations' retention
/// when the run has them.
fn run_spec(actor: &str, accounts: &[AccountRecord], options: &RunOptions) -> JobSpec {
    let retention = options.retention.is_some() && !options.destinations.is_empty();
    JobSpec {
        kind: "backup.run",
        account_id: None,
        actor: actor.to_owned(),
        summary: format!("Back up {} accounts ({})", accounts.len(), options.trigger),
        steps: match (options.include_control, retention) {
            (false, false) => &["accounts"],
            (true, false) => &["accounts", "control"],
            (false, true) => &["accounts", "retention"],
            (true, true) => &["accounts", "control", "retention"],
        },
        cancellable: true,
    }
}

struct RunOptions {
    trigger: &'static str,
    include_databases: bool,
    include_mail: bool,
    include_dns: bool,
    include_control: bool,
    compression: Compression,
    /// The full weekday of an incremental schedule; `None` makes whole archives.
    incremental: Option<u8>,
    retention: Option<Retention>,
    /// Prune even after a failed archive or upload.
    strict_retention: bool,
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
/// only archives that are also older than `retention_days`. The full of every kept differential
/// is kept (`chain_base`), so no kept archive loses what it restores over. Answers the rows and
/// a digest the operator confirms, so an apply deletes exactly what was reviewed.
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
        let mut reasons: Vec<&'static str> = Vec::with_capacity(list.len());
        for (rank, (file, at, _)) in list.iter().enumerate() {
            let name = format!("{folder}/{file}");
            reasons.push(if rank == 0 {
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
            });
        }
        // A kept differential restores only over its full, so its full is kept too.
        let bases: BTreeSet<String> = list
            .iter()
            .zip(&reasons)
            .filter(|(_, reason)| **reason != "expired")
            .filter_map(|((file, _, _), _)| archive_link(folder, file)?.base().map(str::to_owned))
            .collect();
        for ((file, _, _), reason) in list.iter().zip(reasons.iter_mut()) {
            if *reason == "expired" && bases.contains(*file) {
                *reason = "chain_base";
            }
        }
        for ((file, at, bytes), reason) in list.iter().zip(reasons) {
            let name = format!("{folder}/{file}");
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
        return cron.fired_between(from, now);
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
    deadline: Option<Instant>,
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
            if deadline.is_some_and(|end| Instant::now() >= end) {
                let _ = fs::remove_file(&tmp);
                return Err(local_unavailable());
            }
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
            job_progress::bytes(written, Some(expected_max_bytes));
        }
        if let Err(e) = dst.sync_all() {
            let _ = fs::remove_file(&tmp);
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed syncing backup archive: {e}"),
            ));
        }
    }
    if written != expected_max_bytes || deadline.is_some_and(|end| Instant::now() >= end) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "backup changed while being copied",
        ));
    }
    if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed setting permissions on backup archive: {e}"),
        ));
    }
    // Publish without replacing a same-second archive from a concurrent run.
    if let Err(e) = fs::hard_link(&tmp, destination) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed finalizing backup archive: {e}"),
        ));
    }
    let _ = fs::remove_file(&tmp);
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
            kind: "compressed".to_owned(),
            full_weekday: 0,
            strict_retention: false,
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
    fn local_backups_never_send_or_prune() {
        let mut saved = schedule(true, "daily");
        saved.kind = "incremental".into();
        saved.strict_retention = true;
        saved.include_control = true;
        saved.destination_ids.push("remote".into());
        let opts = super::local_options(&saved);
        assert!(opts.destinations.is_empty() && opts.retention.is_none() && !opts.strict_retention);
        assert!(opts.incremental.is_none() && !opts.include_control);
        assert_eq!(opts.trigger, "local");
    }

    #[tokio::test]
    async fn local_copy_refuses_a_busy_runner_before_reading_any_state() {
        use super::{Arc, BackupRunController, FileDesiredStateStore, LinuxHostExecutor};
        let root = std::env::temp_dir().join(format!("xpanel-local-{}", uuid::Uuid::new_v4()));
        let controller = Arc::new(
            BackupRunController::new(
                Arc::new(FileDesiredStateStore::new(&root)),
                Arc::new(crate::state_store::LocalAgentDb::new(
                    std::path::Path::new(":memory:"),
                    &root,
                )),
                Arc::new(LinuxHostExecutor::default()),
                root.join("archives"),
            )
            .with_ledger_path(root.join("runs.json")),
        );
        let _held = controller.lock.lock().await;
        for expected in [None, Some("reviewed")] {
            let err = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                controller.local_copy("system:ops", expected),
            )
            .await
            .expect("must not wait on another backup")
            .unwrap_err();
            assert_eq!(err.code, xpanel_core::ErrorCode::Conflict);
        }
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn a_panel_snapshot_neither_takes_nor_brings_back_generations() {
        use super::{Arc, FileDesiredStateStore, LinuxHostExecutor, PANEL_BACKUP_SUBDIR, fs};
        use xpanel_state::paths;
        let dir = crate::test_dir::TestDir::new("xpanel-panel-snapshot");
        let state = dir.join("state");
        let write = |rel: &str, text: &str| {
            let path = state.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let resolvers = paths::server_file(paths::RESOLVERS_FILE);
        write(&resolvers, "{}");
        write("generations/1.json", "{}");
        write(paths::REMOVED_ACCOUNTS_FILE, "[]");
        let executor = Arc::new(LinuxHostExecutor::default());
        let made = super::create_panel_backup(&executor, &dir, &state)
            .await
            .unwrap();
        let archive = dir.join(PANEL_BACKUP_SUBDIR).join(&made.file);
        let tar = |args: &[&str]| {
            let out = std::process::Command::new("/usr/bin/tar")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let archive = archive.to_str().unwrap();
        let held = tar(&["-tzf", archive]);
        assert!(held.contains(&resolvers), "{held}");
        assert!(!held.contains("generations"), "{held}");

        // An archive of an earlier release holds them; a restore leaves this host's own.
        tar(&["-czf", archive, "-C", state.to_str().unwrap(), "."]);
        fs::remove_file(state.join(&resolvers)).unwrap();
        fs::remove_file(state.join("generations/1.json")).unwrap();
        write(paths::REMOVED_ACCOUNTS_FILE, r#"["alice"]"#);
        // An open journal stops the apply after the restore, so the test touches no host.
        write("generations/journal/active-journal.json", "{");
        let store = Arc::new(FileDesiredStateStore::new(&state));
        let reconciler = crate::reconciler::HostReconciler::new(
            store.clone(),
            Arc::new(crate::state_store::LocalAgentDb::new(
                std::path::Path::new(":memory:"),
                &state,
            )),
            executor.clone(),
            xpanel_os::SupportedOs {
                family: xpanel_core::OsFamily::Debian,
                id: xpanel_os::SupportedOsId::Ubuntu,
                version_id: "24.04".to_owned(),
                major: 24,
                codename: "noble".to_owned(),
            },
        );
        let done = super::restore_panel_snapshot(
            &executor,
            &store,
            &reconciler,
            &dir,
            &made.file,
            true,
            "root",
        )
        .await
        .unwrap();
        assert_eq!(
            (&done["restored"], &done["reconcile"]),
            (&1.into(), &"failed".into())
        );
        assert!(state.join(&resolvers).is_file());
        assert!(!state.join("generations/1.json").exists());
        assert!(
            xpanel_state::removed_accounts(&state)
                .unwrap()
                .contains("alice")
        );
    }

    #[test]
    fn local_copy_limits_use_whole_archives_and_reserve_real_free_space() {
        use super::{AccountBackupArchive, MAX_BACKUP_BYTES, archive_limit, has_headroom};
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        let row = |kind: &str, bytes: u64| AccountBackupArchive {
            file: String::new(),
            kind: kind.into(),
            base: None,
            bytes,
        };
        assert!(archive_limit(&[]).is_err());
        assert!(archive_limit(&[row("differential", GIB)]).is_err());
        assert!(archive_limit(&[row("standalone", 0)]).is_err());
        assert!(archive_limit(&[row("full", u64::MAX)]).is_err());
        assert_eq!(archive_limit(&[row("standalone", 1)]).unwrap(), 64 * MIB);
        assert_eq!(
            archive_limit(&[row("full", 100 * MIB), row("differential", GIB)]).unwrap(),
            200 * MIB
        );
        assert_eq!(
            archive_limit(&[row("full", MAX_BACKUP_BYTES)]).unwrap(),
            MAX_BACKUP_BYTES
        );
        assert!(has_headroom(3 * GIB, 8 * GIB, 2 * GIB));
        assert!(!has_headroom(3 * GIB - 1, 8 * GIB, 2 * GIB));
        assert!(!has_headroom(11 * GIB, 100 * GIB, 2 * GIB));
        assert!(!has_headroom(GIB, 8 * GIB, u64::MAX));
        assert!(!has_headroom(8 * GIB, 0, 1));
    }

    #[test]
    fn local_copy_bounds_the_actual_writer_as_the_original_user() {
        use super::{Duration, Instant, LinuxHostExecutor, MAX_BACKUP_BYTES, bounded_writer};
        let command = vec!["/usr/bin/tar".to_owned(), "--create".to_owned()];
        let timeout = Duration::from_secs(30);
        let end = Instant::now() + Duration::from_secs(90);
        for bytes in [0, MAX_BACKUP_BYTES + 1] {
            assert!(bounded_writer(command.clone(), bytes, end, timeout).is_err());
        }
        assert!(bounded_writer(command.clone(), 123, Instant::now(), timeout).is_err());
        let args = bounded_writer(command, 123, end, timeout).unwrap();
        let account = LinuxHostExecutor::user_argv(&args, Some("example")).unwrap();
        assert_eq!(
            account,
            [
                "/usr/sbin/runuser",
                "-u",
                "example",
                "--",
                "/usr/bin/timeout",
                "--kill-after=2s",
                "--",
                "27s",
                "/usr/bin/prlimit",
                "--fsize=123:123",
                "--core=0:0",
                "--",
                "/usr/bin/tar",
                "--create"
            ]
        );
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
    fn archive_names_spell_whole_full_and_differential_archives() {
        use super::{ArchiveLink, archive_link, is_valid_account_backup_name};
        let link = |f: &str| archive_link("alice", f);
        assert_eq!(
            link("xpanel-backup-alice-20261216T020000Z.tar.gz"),
            Some(ArchiveLink::Standalone)
        );
        assert_eq!(
            link("xpanel-backup-alice-20261216T020000Z-0123456789ab.tar.zst"),
            Some(ArchiveLink::Standalone)
        );
        assert_eq!(
            link("xpanel-backup-alice-20261213T020000Z-full.tar.zst"),
            Some(ArchiveLink::Full)
        );
        // An uncompressed archive is a plain tar.
        assert_eq!(
            link("xpanel-backup-alice-20261216T020000Z.tar"),
            Some(ArchiveLink::Standalone)
        );
        assert_eq!(
            link("xpanel-backup-alice-20261216T020000Z-diff-20261213T020000Z.tar.zst"),
            Some(ArchiveLink::Differential {
                base: "xpanel-backup-alice-20261213T020000Z-full.tar.zst".to_owned()
            })
        );
        for bad in [
            // A base newer than the differential, a base of another shape, another account.
            "xpanel-backup-alice-20261216T020000Z-diff-20261217T020000Z.tar.gz",
            "xpanel-backup-alice-20261216T020000Z-diff-full.tar.gz",
            "xpanel-backup-alice-20261216T020000Z-diff-.tar.gz",
            "xpanel-backup-bob-20261213T020000Z-full.tar.gz",
            "xpanel-backup-alice-20261213T020000Z-full.tar.bz2",
        ] {
            assert!(!is_valid_account_backup_name("alice", bad), "{bad}");
        }
    }

    #[test]
    fn an_incremental_run_makes_a_full_on_its_day_or_after_a_week() {
        use super::incremental_base;
        let at = |t: &str| OffsetDateTime::parse(t, &Rfc3339).unwrap();
        // 2026-12-13 is a Sunday (weekday 0).
        let fulls = vec![
            "xpanel-backup-alice-20261206T020000Z-full.tar.gz".to_owned(),
            "xpanel-backup-alice-20261213T020000Z-full.tar.gz".to_owned(),
        ];
        let newest = Some("xpanel-backup-alice-20261213T020000Z-full.tar.gz");
        assert_eq!(
            incremental_base(&fulls, "tar.gz", 0, at("2026-12-16T02:00:00Z")),
            newest
        );
        // The full day: a new full, but only once that day.
        assert_eq!(
            incremental_base(&fulls, "tar.gz", 0, at("2026-12-20T02:00:00Z")),
            None
        );
        assert_eq!(
            incremental_base(&fulls, "tar.gz", 0, at("2026-12-13T08:00:00Z")),
            newest
        );
        // A missed full day: a new full once the newest is a week old.
        assert_eq!(
            incremental_base(&fulls, "tar.gz", 3, at("2026-12-19T02:00:00Z")),
            newest
        );
        assert_eq!(
            incremental_base(&fulls, "tar.gz", 3, at("2026-12-20T02:00:00Z")),
            None
        );
        // No full in the run's format, or none at all.
        assert_eq!(
            incremental_base(&fulls, "tar.zst", 0, at("2026-12-16T02:00:00Z")),
            None
        );
        assert_eq!(
            incremental_base(&[], "tar.gz", 0, at("2026-12-16T02:00:00Z")),
            None
        );
    }

    #[test]
    fn retention_never_deletes_the_full_a_kept_differential_needs() {
        use super::{Retention, plan_retention};
        let file = |f: &str| crate::backup_transport::RemoteArchive {
            folder: "alice".to_owned(),
            file: format!("xpanel-backup-alice-{f}.tar.gz"),
            bytes: 1,
        };
        let archives = [
            file("20261129T020000Z-full"),
            file("20261130T020000Z-diff-20261129T020000Z"),
            file("20261206T020000Z-full"),
            file("20261207T020000Z-diff-20261206T020000Z"),
            file("20261208T020000Z-diff-20261206T020000Z"),
            file("20261209T020000Z-diff-20261206T020000Z"),
        ];
        let now = OffsetDateTime::parse("2026-12-09T03:00:00Z", &Rfc3339).unwrap();
        let keep = Retention {
            daily: 2,
            weekly: 0,
            monthly: 0,
        };
        let (rows, _) = plan_retention(&archives, 0, keep, &Default::default(), now);
        let reason = |stem: &str| {
            rows.iter()
                .find(|r| r.name == format!("alice/xpanel-backup-alice-{stem}.tar.gz"))
                .map(|r| (r.action, r.reason))
                .unwrap()
        };
        assert_eq!(
            reason("20261209T020000Z-diff-20261206T020000Z"),
            ("keep", "newest")
        );
        assert_eq!(
            reason("20261208T020000Z-diff-20261206T020000Z"),
            ("keep", "within_count")
        );
        assert_eq!(reason("20261206T020000Z-full"), ("keep", "chain_base"));
        assert_eq!(
            reason("20261207T020000Z-diff-20261206T020000Z"),
            ("delete", "expired")
        );
        // The previous chain has no kept differential, so its full goes with it.
        assert_eq!(
            reason("20261130T020000Z-diff-20261129T020000Z"),
            ("delete", "expired")
        );
        assert_eq!(reason("20261129T020000Z-full"), ("delete", "expired"));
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
        let dir = crate::test_dir::TestDir::new("xpanel-backup-test");
        let src_path = dir.join("src.tar.gz");
        let dst_path = dir.join("out").join("dst.tar.gz");
        let payload = vec![b'A'; 200 * 1024 + 13];
        fs::write(&src_path, &payload).unwrap();
        let mut src = File::open(&src_path).unwrap();
        assert!(
            stream_copy_atomic_file(
                &mut src,
                &dst_path,
                payload.len() as u64,
                0o600,
                Some(std::time::Instant::now())
            )
            .is_err()
        );
        assert!(
            dst_path
                .parent()
                .unwrap()
                .read_dir()
                .unwrap()
                .next()
                .is_none()
        );
        let copied =
            stream_copy_atomic_file(&mut src, &dst_path, payload.len() as u64, 0o600, None)
                .unwrap();
        assert_eq!(copied, payload.len() as u64);
        fs::write(&src_path, b"replacement").unwrap();
        let mut next = File::open(&src_path).unwrap();
        assert!(stream_copy_atomic_file(&mut next, &dst_path, 11, 0o600, None).is_err());
        assert_eq!(fs::read(&dst_path).unwrap(), payload);
        assert_eq!(
            fs::metadata(&dst_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(test)]
mod archive_tests {
    use super::{Compression, archive_argvs};
    use std::path::Path;

    const LOW: [&str; 5] = ["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c3"];

    #[test]
    fn run_now_follows_the_saved_schedule_type_contents_and_retention() {
        let schedule: xpanel_state::BackupSchedule = serde_json::from_value(serde_json::json!({
            "enabled": false, "frequency": "daily", "kind": "incremental", "fullWeekday": 3,
            "retentionCount": 5, "compress": "zstd", "selectedAccountIds": [],
            "destinationIds": ["missing"], "includeDatabases": false, "includeMail": true,
            "includeDns": false, "includeControl": false, "updatedAt": ""
        }))
        .unwrap();
        let root =
            std::env::temp_dir().join(format!("xpanel-backup-opts-{}", uuid::Uuid::new_v4()));
        let now = super::schedule_options(&schedule, "manual", &root);
        assert_eq!(now.trigger, "manual");
        assert_eq!(now.incremental, Some(3));
        assert_eq!(now.compression, Compression::Zstd);
        assert!(!now.include_databases && now.include_mail && !now.include_dns);
        assert!(now.retention.is_some());
        // A destination that no longer exists is skipped, not an error.
        assert!(now.destinations.is_empty());
        let scheduled = super::schedule_options(&schedule, "scheduled", &root);
        assert_eq!(scheduled.trigger, "scheduled");
        assert_eq!(scheduled.incremental, now.incremental);
    }

    #[test]
    fn a_home_with_rootless_podman_storage_archives_and_keeps_its_volumes() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("xpanel-backup-podman-{}", uuid::Uuid::new_v4()));
        let home = dir.join("home");
        let storage = home.join(".local/share/containers/storage");
        let work = storage.join("overlay/0123/work/work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(storage.join("volumes/data/_data")).unwrap();
        std::fs::write(storage.join("volumes/data/_data/kept.txt"), "kept").unwrap();
        std::fs::write(home.join("index.html"), "site").unwrap();
        // Podman leaves the overlay work folder unreadable to the account itself.
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o000)).unwrap();
        let staging = dir.join("out.tar");
        let steps = archive_argvs(
            home.to_str().unwrap(),
            staging.to_str().unwrap(),
            false,
            None,
            Compression::Uncompressed,
            None,
        );
        let argv = &steps[0][5..];
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let list = std::process::Command::new("/usr/bin/tar")
            .arg("--list")
            .arg(format!("--file={}", staging.display()))
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout).into_owned();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(list.contains("./index.html"), "{list}");
        assert!(
            list.contains("storage/volumes/data/_data/kept.txt"),
            "{list}"
        );
        assert!(!list.contains("storage/overlay/"), "{list}");
    }

    #[test]
    fn a_level_archive_lists_the_home_appends_the_dumps_then_compresses() {
        let steps = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar.gz",
            false,
            Some(Path::new("/run/dumps")),
            Compression::Gzip,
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
                "--exclude=./.local/share/containers/storage/overlay",
                "--exclude=./.local/share/containers/storage/overlay-containers",
                "--exclude=./.local/share/containers/storage/overlay-images",
                "--exclude=./.local/share/containers/storage/overlay-layers",
                "--exclude=./.local/share/containers/storage/libpod",
                "--exclude=./.local/share/containers/storage/db.sql",
                "--exclude=./.local/share/containers/storage/cache",
                "--exclude=./.local/share/containers/storage/tmp",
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
            Compression::Gzip,
            None,
        );
        assert_eq!(plain.len(), 1);
        assert!(plain[0].contains(&"--exclude=./mail".to_owned()));
        // A Zstandard level archive is compressed by zstd, which replaces the plain tar.
        let zstd = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar.zst",
            false,
            None,
            Compression::Zstd,
            Some("/run/level.snar"),
        );
        assert_eq!(zstd.len(), 2);
        assert!(zstd[0].contains(&"--file=/home/carol/.xpanel-backup-1.tar".to_owned()));
        assert_eq!(
            zstd[1][5..],
            [
                "/usr/bin/zstd",
                "--rm",
                "--quiet",
                "--",
                "/home/carol/.xpanel-backup-1.tar"
            ]
        );
        // An uncompressed archive is one plain tar, with no compression option or step.
        let tar = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar",
            false,
            None,
            Compression::Uncompressed,
            None,
        );
        assert_eq!(
            tar[0][5..8],
            [
                "/usr/bin/tar",
                "--create",
                "--file=/home/carol/.xpanel-backup-1.tar"
            ]
        );
        let tar_level = archive_argvs(
            "/home/carol",
            "/home/carol/.xpanel-backup-1.tar",
            false,
            None,
            Compression::Uncompressed,
            Some("/run/level.snar"),
        );
        assert_eq!(tar_level.len(), 1);
        assert_eq!(
            tar_level[0]
                .iter()
                .filter(|a| a.starts_with("--exclude=.xpanel-backup-1"))
                .count(),
            1
        );
        assert_eq!(plain[0].last().unwrap(), ".xpanel-backup-data");
        assert!(
            !plain[0]
                .iter()
                .any(|a| a.starts_with("--listed-incremental"))
        );
    }
}
