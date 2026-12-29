//! Backup and restore runner: per-account archives, host scheduled backup runs,
//! and panel control state snapshots (`/host/panel-backups`, `/host/backups/*`, `/accounts/*/backups`).

use crate::backup_restore::BACKUP_DATA_DIR;
use crate::backup_transport::{Remote, RemoteArchive};
use crate::container_data;
use crate::cpanel_fetch::Removed;
use crate::crypto_util::{Sha256, base64_decode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::job_progress::{self, JobSpec, TrackedJobs};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, DatabaseRecord, DurableJobRecord, is_account_home,
    is_valid_username, now_compact_stamp, now_iso_utc,
};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{Mutex, OwnedMutexGuard};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Result};
use xpanel_db::NewAuditEntry;
use xpanel_state::types::BackupDestination;

pub const DEFAULT_BACKUP_DIR: &str = "/var/lib/xpanel/backups";
pub const PANEL_BACKUP_SUBDIR: &str = "_control";
/// Outside `/var/lib/xpanel`, which accounts cannot traverse, so a step running as the account
/// reaches its own 0710 folder here; on the disk, since a moved account's archive is staged here.
pub const RESTORE_STAGING_DIR: &str = "/var/lib/xpanel-account-restores";
pub const BACKUP_RUN_LEDGER_PATH: &str = "/var/lib/xpanel/backup-runs.json";
pub const MAX_BACKUP_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
/// The most a timed local copy (the assistant's) may write in one archive.
pub(crate) const MAX_LOCAL_COPY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// What an archive leaves free on a disk of `total` bytes, which often holds the sites, the mail
/// and the databases too.
fn disk_reserve(total: u64) -> u64 {
    (total / 10).max(1024 * 1024 * 1024)
}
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
    /// Why the archive cannot be restored, when that is known: `archive_damaged`,
    /// `full_missing` or `full_damaged`.
    pub problem: Option<String>,
    /// Files of the live home that changed while they were read, so the archive may hold a part
    /// of them only. Known when the archive is made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
}

impl AccountBackupArchive {
    fn new(username: &str, file: String, bytes: u64) -> Self {
        let link = archive_link(username, &file).unwrap_or_default();
        Self {
            kind: link.kind().to_owned(),
            base: link.base().map(str::to_owned),
            problem: None,
            changed_files: Vec::new(),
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
    /// The run in progress; one that is here when the agent starts was cut.
    #[serde(default)]
    pub running: Option<RunningRun>,
    #[serde(default)]
    pub runs: Vec<serde_json::Value>,
    #[serde(default)]
    pub recoveries: Vec<serde_json::Value>,
    #[serde(default)]
    pub restores: Vec<serde_json::Value>,
}

impl BackupRunLedger {
    /// Puts the end of the running run first in the list; the oldest beyond 50 go.
    fn record(&mut self, run: serde_json::Value) {
        if run["trigger"] == "scheduled" {
            self.last_scheduled_at = run["startedAt"].as_str().map(str::to_owned);
        }
        self.running = None;
        self.runs.insert(0, run);
        self.runs.truncate(50);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningRun {
    pub id: String,
    pub trigger: String,
    pub actor: String,
    pub started_at: String,
    pub usernames: Vec<String>,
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
            // GNU tar 1.30 of Enterprise Linux 8 has no `--zstd`.
            Self::Zstd => "--use-compress-program=zstd",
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
        let member = crate::cpanel_import::tar_unquote(line.trim());
        let member = member.to_string_lossy();
        if member.is_empty() {
            continue;
        }
        if member.starts_with('/') || member.split('/').any(|seg| seg == "..") {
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
    let fulls: std::collections::BTreeMap<String, bool> = rows
        .iter()
        .filter(|a| a.kind == "full")
        .map(|a| {
            let damaged = read_seal(&dir.join(&a.file)).is_some_and(|s| s.damaged);
            (a.file.clone(), damaged)
        })
        .collect();
    for row in &mut rows {
        let problem = match (&row.base, fulls.get(row.base.as_ref().unwrap_or(&row.file))) {
            (None, Some(true)) => "archive_damaged",
            (Some(_), Some(true)) => "full_damaged",
            (Some(_), None) => "full_missing",
            _ => continue,
        };
        row.problem = Some(problem.to_owned());
    }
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

pub(crate) fn no_archive_room() -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::LimitExceeded, NO_ROOM)
}

const NO_ROOM: &str = "the backup disk has no room for the archive, since a tenth of it stays \
    free; free some space there or keep fewer copies";

/// What one archive may take on the disk that holds `path`.
pub(crate) fn archive_room(path: &Path) -> Result<u64> {
    let fs = nix::sys::statvfs::statvfs(path).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the free space of the backup disk could not be read",
        )
    })?;
    let bytes = |blocks: u64| blocks.saturating_mul(fs.fragment_size());
    bytes(fs.blocks_available())
        .checked_sub(disk_reserve(bytes(fs.blocks())))
        .filter(|room| *room > 0)
        .map(|room| room.min(MAX_BACKUP_BYTES))
        .ok_or_else(no_archive_room)
}

/// The writer and what it starts, such as gzip, stop before a file of theirs passes `room`.
fn within_room(argv: Vec<String>, room: u64) -> Vec<String> {
    [
        "/usr/bin/prlimit".to_owned(),
        format!("--fsize={room}:{room}"),
        "--core=0:0".to_owned(),
        "--".to_owned(),
    ]
    .into_iter()
    .chain(argv)
    .collect()
}

/// `argv` held to what the archive `file` may take, and that size.
fn bound_archive(
    executor: &LinuxHostExecutor,
    content: &ArchiveContent,
    argv: Vec<String>,
    file: &Path,
) -> Result<(Vec<String>, u64)> {
    Ok(match content.local {
        Some(local) => (
            bounded_writer(argv, local.limit, local.deadline, executor.timeout)?,
            local.limit,
        ),
        None => {
            let room = archive_room(file.parent().unwrap_or(file))?;
            (within_room(argv, room), room)
        }
    })
}

/// Whether the archive `file` stopped at the size it may take.
fn filled(file: &Path, room: u64) -> bool {
    let size = fs::symlink_metadata(file).map_or(0, |m| m.len());
    size.saturating_add(1024 * 1024) >= room
}

/// Writes what `reader` prints, run as `account` or else as root, to the new private `file`. With
/// `sum` it answers the file's sha256, taken while the file is written.
pub(crate) async fn write_archive(
    executor: &LinuxHostExecutor,
    content: &ArchiveContent,
    reader: &[String],
    account: Option<&AccountRecord>,
    codes: &[i32],
    file: &Path,
    sum: bool,
) -> Result<(Option<String>, String)> {
    new_private_file(file)?;
    let (reader, room) = bound_archive(executor, content, reader.to_vec(), file)?;
    let (reader, user) = match account {
        Some(account) => container_data::as_account(account, reader, executor.timeout)?,
        None => (reader, None),
    };
    let writer = if sum {
        vec!["/usr/bin/tee".to_owned(), file.display().to_string()]
    } else {
        vec![
            "/usr/bin/dd".to_owned(),
            format!("of={}", file.display()),
            "bs=64K".to_owned(),
            "status=none".to_owned(),
        ]
    };
    let (writer, _) = bound_archive(executor, content, writer, file)?;
    let summer = sum.then(|| lowest_priority(vec![SHA256SUM.to_owned()]));
    let run = executor.pipeline(
        &reader,
        user,
        codes,
        &writer,
        None,
        summer.as_deref(),
        executor.timeout,
    );
    job_progress::watch_size(file, None, run)
        .await
        .and_then(|(printed, said)| Ok((sum.then(|| printed_sha256(&printed)).transpose()?, said)))
        .map_err(|e| {
            if content.local.is_none() && filled(file, room) {
                no_archive_room()
            } else {
                e
            }
        })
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
    if seconds == 0 || !(1..=MAX_LOCAL_COPY_BYTES).contains(&bytes) {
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

const SHA256SUM: &str = "/usr/bin/sha256sum";

/// The sum `sha256sum` printed.
fn printed_sha256(printed: &str) -> Result<String> {
    printed
        .get(..64)
        .filter(|sum| sum.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the sha256 of the archive could not be read",
            )
        })
}

/// The sha256 of the archive at `path`, read at the lowest priority.
pub(crate) async fn sha256_of(executor: &LinuxHostExecutor, path: &Path) -> Result<String> {
    let argv = [SHA256SUM, "--", &path.to_string_lossy()].map(str::to_owned);
    let read = executor
        .for_account_data()
        .run_command(&lowest_priority(argv.to_vec()))
        .await?;
    printed_sha256(if read.ok { &read.stdout } else { "" })
}

/// What a full archive was when it was made, kept beside it. Differentials are made against a
/// full only while it is still that file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FullSeal {
    sha256: String,
    bytes: u64,
    /// The inode change time in nanoseconds. Every write moves it, so a full is read again only
    /// after something touched it.
    changed_at: i64,
    damaged: bool,
}

/// The full `base` of `folder` while it is still whole. One nothing vouches for, such as a full
/// made before fulls were sealed, is no base: the run makes a new full.
async fn whole_base<'a>(
    executor: &LinuxHostExecutor,
    folder: &Path,
    base: Option<&'a str>,
) -> Option<&'a str> {
    let base = base?;
    (full_is_whole(executor, &folder.join(base)).await == Some(true)).then_some(base)
}

fn seal_path(full: &Path) -> PathBuf {
    PathBuf::from(format!("{}.seal", full.display()))
}

fn read_seal(full: &Path) -> Option<FullSeal> {
    read_json_if_exists(&seal_path(full)).ok().flatten()
}

fn seal_full(full: &Path, sha256: String, damaged: bool) -> Result<()> {
    let meta = open_nofollow_readonly(full)?.metadata().map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the full archive could not be read",
        )
    })?;
    let seal = FullSeal {
        sha256,
        bytes: meta.len(),
        changed_at: changed_at(&meta),
        damaged,
    };
    atomic_write_json(&seal_path(full), &seal, 0o600)
}

fn changed_at(meta: &fs::Metadata) -> i64 {
    meta.ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.ctime_nsec())
}

/// Whether the full is still the archive that was made, or `None` when nothing says so: it was
/// made before fulls were sealed, or it cannot be checked now. Its size and change time answer;
/// after a change its contents are read again, and the answer is kept.
async fn full_is_whole(executor: &LinuxHostExecutor, full: &Path) -> Option<bool> {
    let seal = read_seal(full)?;
    let meta = fs::symlink_metadata(full).ok()?;
    if meta.len() == seal.bytes && changed_at(&meta) == seal.changed_at {
        return Some(!seal.damaged);
    }
    let argv = [SHA256SUM, "--", &full.to_string_lossy()].map(str::to_owned);
    let read = executor
        .for_account_data()
        .run_command(&lowest_priority(argv.to_vec()))
        .await
        .ok()?;
    let whole = match read.code {
        0 => read.stdout.starts_with(&seal.sha256),
        // The disk could not give the file back.
        1 => false,
        // Stopped before it had read the file, which says nothing about it.
        _ => return None,
    };
    seal_full(full, seal.sha256, !whole).ok()?;
    Some(whole)
}

/// Whether tar reads the archive `path`, named `file`, to its end.
async fn reads_to_its_end(executor: &LinuxHostExecutor, path: &Path, file: &str) -> Result<bool> {
    let argv = [
        "/usr/bin/tar",
        "--list",
        "--index-file=/dev/null",
        tar_compression_flag(file),
        &format!("--file={}", path.display()),
    ]
    .map(str::to_owned);
    let read = executor
        .for_account_data()
        .run_command(&lowest_priority(argv.to_vec()))
        .await?;
    Ok(read.ok)
}

/// Where the level of a full archive is kept: beside it, under a name no archive listing shows.
pub fn level_path(root: &Path, username: &str, full: &str) -> PathBuf {
    root.join(username).join(format!("{full}.level"))
}

/// The full a scheduled incremental run's differential follows, or `None` when the run makes a
/// new full: when no full with a kept level has the run's extension, on `full_weekday` (once
/// that UTC day), and when the newest full is a week old. A full dated after `now` was made while
/// the clock ran ahead and is followed by none.
pub fn incremental_base<'a>(
    fulls: &'a [String],
    ext: &str,
    full_weekday: u8,
    now: OffsetDateTime,
) -> Option<&'a str> {
    let (newest, at) = fulls
        .iter()
        .filter(|f| f.ends_with(&format!("-full.{ext}")))
        .filter_map(|f| Some((f, archive_made_at(f)?)))
        .filter(|(_, at)| *at < now)
        .max()?;
    let full_day = now.weekday().number_days_from_sunday() == full_weekday;
    if now - at >= time::Duration::days(7) || (full_day && at.date() != now.date()) {
        return None;
    }
    Some(newest)
}

/// When the archive was made, by its name.
pub(crate) fn archive_made_at(file: &str) -> Option<OffsetDateTime> {
    let at = crate::backup_restore::archive_created_at(file)?;
    OffsetDateTime::parse(&at, &Rfc3339).ok()
}

/// How an archive is built. The account reads its home; root writes every file, below the backup
/// root, so an archive takes nothing of the account's quota. Each command runs at the lowest CPU
/// and IO priority.
pub struct ArchiveSteps {
    /// The account's tar, writing the archive to its standard output.
    pub create: Vec<String>,
    /// With a level file only: root adds the dumps to the plain tar.
    pub append: Option<Vec<String>>,
    /// With a level file only: root compresses the plain tar to its standard output.
    pub compress: Option<Vec<String>>,
}

pub(crate) fn lowest_priority(argv: Vec<String>) -> Vec<String> {
    ["/usr/bin/nice", "-n", "19", "/usr/bin/ionice", "-c3"]
        .into_iter()
        .map(str::to_string)
        .chain(argv)
        .collect()
}

/// With a level file the home is one listed-incremental archive (GNU tar allows only one
/// directory then), the dumps are appended to it in `plain`, and it is compressed last.
pub fn archive_steps(
    home: &str,
    plain: &str,
    exclude_mail: bool,
    dumps: Option<&Path>,
    compression: Compression,
    level: Option<&str>,
) -> ArchiveSteps {
    let mut create = vec!["/usr/bin/tar".to_string(), "--create".to_string()];
    match level {
        Some(level) => create.push(format!("--listed-incremental={level}")),
        None if compression != Compression::Uncompressed => {
            create.push(compression.tar_flag().to_string());
        }
        None => {}
    }
    create.push("--file=-".to_string());
    create.push(format!("--directory={home}"));
    create.push(format!("--exclude=./{BACKUP_DATA_DIR}"));
    create.push(format!(
        "--exclude=./{}",
        xpanel_os::web::ACCOUNT_PROBE_FOLDER
    ));
    // Named volumes hold the account's data and stay in the archive.
    create.extend(container_data::rebuilt(".").map(|part| format!("--exclude={part}")));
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
    if level.is_none() {
        if let Some(stage) = dumps {
            data(&mut create, stage);
        }
        return ArchiveSteps {
            create: lowest_priority(create),
            append: None,
            compress: None,
        };
    }
    let append = dumps.map(|stage| {
        let mut append = vec![
            "/usr/bin/tar".to_string(),
            "--append".to_string(),
            format!("--file={plain}"),
        ];
        data(&mut append, stage);
        lowest_priority(append)
    });
    let compress = match compression {
        Compression::Zstd => Some(vec!["/usr/bin/zstd", "--quiet", "--stdout", "--", plain]),
        Compression::Gzip => Some(vec!["/usr/bin/gzip", "--no-name", "--stdout", "--", plain]),
        Compression::Uncompressed => None,
    };
    ArchiveSteps {
        create: lowest_priority(create),
        append,
        compress: compress
            .map(|argv| lowest_priority(argv.into_iter().map(str::to_string).collect())),
    }
}

/// The account opens to itself the folders and files of its own it had closed even to itself,
/// such as a `public_ftp` of mode 0: its tar could not read them. Other users gain nothing.
fn open_to_owner_argv(home: &str) -> Vec<String> {
    [
        "/usr/bin/find",
        home,
        "-xdev",
        "-type",
        "d",
        "!",
        "-perm",
        "-0500",
        "-exec",
        "/bin/chmod",
        "u+rx",
        "{}",
        ";",
        "-o",
        "-type",
        "f",
        "!",
        "-perm",
        "-0400",
        "-exec",
        "/bin/chmod",
        "u+r",
        "{}",
        ";",
    ]
    .map(str::to_string)
    .to_vec()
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
    let executor = &executor.for_account_data();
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
    let part = || dest_dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4()));
    let (plain, packed) = (part(), part());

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
    let dumps = {
        let until = content
            .local
            .map_or_else(|| Instant::now() + executor.timeout, |l| l.deadline);
        // A restore or an import that runs would put a half-loaded database into the archive.
        let _slot = if databases.iter().any(|d| d.account_id == acc.id) {
            Some(crate::website_backups::hold_when_free(&acc.username, until).await?)
        } else {
            None
        };
        crate::backup_restore::stage_database_dumps(
            executor,
            account,
            databases,
            &content.zones,
            content.local.map(|local| local.deadline),
        )
        .await?
    };
    let steps = archive_steps(
        &acc.home,
        &plain.to_string_lossy(),
        exclude_mail,
        dumps.as_deref(),
        content.compression,
        content.level.as_deref(),
    );

    let sealed = content.link == ArchiveLink::Full;
    let create_res: Result<(u64, Vec<String>)> = async {
        let stopped = "stopped as asked before the archive was stored; no archive was kept";
        stop_point(stopped)?;
        job_progress::phase("archive");
        // What stays closed is another user's: tar names it.
        let _ = executor
            .run_command_as(&open_to_owner_argv(&acc.home), Some(&acc.username))
            .await?;
        // GNU tar ends with 1 when a file of a live home changed while it was read.
        let (_, said) = write_archive(
            executor,
            content,
            &steps.create,
            Some(account),
            &[0, 1],
            &plain,
            false,
        )
        .await?;
        if let Some(append) = &steps.append {
            stop_point(stopped)?;
            let (argv, room) = bound_archive(executor, content, append.clone(), &plain)?;
            let made = executor.run_command(&argv).await?;
            if !made.ok {
                if content.local.is_none() && filled(&plain, room) {
                    return Err(no_archive_room());
                }
                return Err(crate::executor::command_failed(&made));
            }
        }
        let (made, sum) = match &steps.compress {
            Some(compress) => {
                stop_point(stopped)?;
                let (sum, _) =
                    write_archive(executor, content, compress, None, &[0], &packed, sealed).await?;
                (&packed, sum)
            }
            // The dumps were added in place, so only the finished file has a sum.
            None if sealed => {
                let argv = [SHA256SUM, "--", &plain.to_string_lossy()].map(str::to_owned);
                let read = executor
                    .run_command(&lowest_priority(argv.to_vec()))
                    .await?;
                (&plain, Some(printed_sha256(&read.stdout)?))
            }
            None => (&plain, None),
        };
        let bytes = fs::symlink_metadata(made).map_or(0, |m| m.len());
        if bytes == 0 || bytes > MAX_BACKUP_BYTES {
            return Err(xpanel_err(
                ErrorCode::LimitExceeded,
                "account backup size invalid or exceeds 1 TiB",
            ));
        }
        if let Some(local) = content.local
            && (bytes > local.limit || Instant::now() >= local.deadline)
        {
            return Err(local_unavailable());
        }
        stop_point(stopped)?;
        job_progress::phase("store");
        publish_archive(made, &destination)?;
        if let Some(sum) = sum {
            // A full without its seal is still whole; the next run makes a new full.
            let _ = seal_full(&destination, sum, false);
        }
        Ok((bytes, changed_files(&said)))
    }
    .await;

    for path in [plain, packed] {
        let _ = fs::remove_file(path);
    }
    if let Some(stage) = &dumps {
        crate::backup_restore::remove_stage(executor, stage).await;
    }
    let (bytes, changed_files) = create_res?;
    Ok(AccountBackupArchive {
        changed_files,
        ..AccountBackupArchive::new(&acc.username, file, bytes)
    })
}

/// How many files that changed an archive names.
const MAX_CHANGED_FILES: usize = 100;

/// The files GNU tar says it read while they changed, shrank or went away, under the home.
fn changed_files(said: &str) -> Vec<String> {
    const CHANGES: [&str; 3] = [
        ": file changed as we read it",
        ": File removed before we read it",
        ": File shrank by ",
    ];
    said.lines()
        .filter_map(|line| {
            let named = line.split_once(": ")?.1;
            let end = CHANGES.iter().find_map(|change| named.rfind(change))?;
            let name = crate::cpanel_import::tar_unquote(&named[..end]);
            let name = name.to_string_lossy();
            Some(name.strip_prefix("./").unwrap_or(&name).to_owned())
        })
        .take(MAX_CHANGED_FILES)
        .collect()
}

/// Root reads an archive of the store for the account's tar, which could not open it itself.
pub(crate) fn archive_reader(archive: &Path) -> Vec<String> {
    vec![
        "/usr/bin/cat".to_owned(),
        "--".to_owned(),
        archive.to_string_lossy().into_owned(),
    ]
}

/// `tar` reading an archive from stdin over the home, without mail and its settings; run as the
/// account. With `containers` it leaves those folders of container data to [`container_extract_argv`].
pub(crate) fn home_extract_argv(home: &str, flag: &str, containers: &[&str]) -> Vec<String> {
    let mut argv = vec![
        "/usr/bin/tar".to_string(),
        "--extract".to_string(),
        flag.to_string(),
        "--file=-".to_string(),
        format!("--directory={home}"),
        "--no-overwrite-dir".to_string(),
        "--no-same-owner".to_string(),
        "--preserve-permissions".to_string(),
        "--anchored".to_string(),
        "--exclude=./.xpanel-backup-data".to_string(),
        "--exclude=.xpanel-backup-data".to_string(),
        // A home restore never touches mail or its settings.
        "--exclude=./mail".to_string(),
        "--exclude=./etc".to_string(),
        "--exclude=mail".to_string(),
        "--exclude=etc".to_string(),
    ];
    argv.extend(containers.iter().map(|f| format!("--exclude=./{f}")));
    argv.push("--".to_string());
    argv
}

/// `tar` reading an archive from stdin, for its folders of container data alone: in the account's
/// user namespace each file takes back the sub-id it belonged to.
fn container_extract_argv(home: &str, flag: &str, containers: &[&str]) -> Vec<String> {
    let mut argv = [
        "/usr/bin/tar",
        "--extract",
        flag,
        "--file=-",
        &format!("--directory={home}"),
        "--same-owner",
        "--numeric-owner",
        "--preserve-permissions",
        "--",
    ]
    .map(str::to_string)
    .to_vec();
    argv.extend(containers.iter().map(|f| format!("./{f}")));
    argv
}

/// Extracts an account archive over the home as the account, leaving mail and its settings.
/// Only `backup_restore::restore_home` calls it, after the owner's reviewed confirmation and with
/// the account's containers stopped.
pub async fn restore_account_backup(
    executor: &LinuxHostExecutor,
    root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<serde_json::Value> {
    let executor = &executor.for_account_data();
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
                "backup archive invalid or exceeds 1 TiB",
            ));
        }
    }
    let flag = tar_compression_flag(file);
    let source_str = source.to_string_lossy().into_owned();
    let listed = executor
        .for_file_listing()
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

    let mut containers = container_data::FOLDERS.to_vec();
    containers.retain(|f| listed.stdout.lines().any(|m| m == format!("./{f}/")));
    if !containers.is_empty()
        && !container_data::keeps_owners(executor, account, &source, flag).await?
    {
        containers.clear();
    }
    let mut runs = vec![home_extract_argv(&acc.home, flag, &containers)];
    if !containers.is_empty() {
        runs.push(container_extract_argv(&acc.home, flag, &containers));
    }
    for run in runs {
        let (argv, user) = container_data::as_account(account, run, executor.timeout)?;
        let reader = archive_reader(&source);
        executor
            .run_pipeline(&reader, None, &argv, user, executor.timeout)
            .await?;
    }
    crate::selinux::relabel_home(executor, &acc.username, &acc.home).await;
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

pub async fn handle_panel_backup_upload(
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
    let actual_sha = file_sha256(&part).await?;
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

/// How many accounts whose archive failed a run names in the list of runs.
const LISTED_FAILURES: usize = 20;

/// A run as the list of runs shows it.
fn run_in_short(mut run: serde_json::Value) -> serde_json::Value {
    let rows = match run["accounts"].take() {
        serde_json::Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    run["accountCount"] = rows.len().into();
    let mut failed: Vec<_> = rows
        .into_iter()
        .filter(|row| row["outcome"] != "created")
        .collect();
    run["failedCount"] = failed.len().into();
    failed.truncate(LISTED_FAILURES);
    run["accounts"] = failed.into();
    run
}

fn archive_limit(previous: &[AccountBackupArchive]) -> Result<u64> {
    let largest = previous
        .iter()
        .filter(|row| row.kind != "differential")
        .map(|row| row.bytes)
        .max()
        .filter(|n| (1..=MAX_LOCAL_COPY_BYTES).contains(n))
        .ok_or_else(local_unavailable)?;
    Ok((2 * largest).clamp(64 * 1024 * 1024, MAX_LOCAL_COPY_BYTES))
}

fn has_headroom(available: u64, total: u64, needed: u64) -> bool {
    total > 0
        && available <= total
        && available
            .checked_sub(needed)
            .is_some_and(|left| left >= disk_reserve(total))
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
        // At most LOCAL_ACCOUNTS bounded archives, each at most MAX_LOCAL_COPY_BYTES.
        let needed = remaining.iter().sum::<u64>()
            + remaining.iter().max().copied().unwrap_or(0)
            + if staging { MAX_LOCAL_COPY_BYTES } else { 0 };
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

    /// The recorded runs in short: the counts and the first accounts whose archive was not made
    /// and sent; [`Self::run_record`] has one whole. A run in progress is a job; this never waits
    /// for it.
    pub fn view(&self) -> Result<serde_json::Value> {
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
            "runs": ledger.runs.into_iter().map(run_in_short).collect::<Vec<_>>(),
            "recoveries": ledger.recoveries,
            "restores": ledger.restores,
            "nativeQualified": true,
        }))
    }

    /// One recorded run with every account.
    pub fn run_record(&self, id: &str) -> Result<serde_json::Value> {
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        ledger
            .runs
            .into_iter()
            .find(|run| run["id"] == id)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "backup run not found"))
    }

    /// Whether a recorded run made an archive. One that cannot be read counts as one that did.
    pub fn made_archives(&self) -> bool {
        let Ok(ledger) = read_json_if_exists::<BackupRunLedger>(&self.ledger_path) else {
            return true;
        };
        let runs = ledger.unwrap_or_default().runs;
        runs.iter().any(|run| {
            let accounts = run["accounts"].as_array().into_iter().flatten();
            accounts
                .chain([&run["control"]])
                .any(|row| row["archive"].is_string())
        })
    }

    /// The archives of every account on this server.
    pub fn archives(&self) -> Result<Vec<serde_json::Value>> {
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
                    "problem": a.problem,
                }));
            }
        }
        Ok(archives)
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

    /// Saves a change of the run records; nothing is written before the panel's folder exists.
    fn change_ledger(&self, change: impl FnOnce(&mut BackupRunLedger)) -> Result<()> {
        let mut ledger: BackupRunLedger =
            read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        change(&mut ledger);
        if self.ledger_path.parent().is_some_and(Path::exists) {
            atomic_write_json(&self.ledger_path, &ledger, 0o600)?;
        }
        Ok(())
    }

    /// Records the run a stopped agent cut, with the archives it had made, and removes the archives
    /// it was writing. Called at start, before any run.
    pub fn settle_cut_run(&self) -> Result<()> {
        let folders = fs::read_dir(&self.backup_root).into_iter().flatten();
        for folder in folders.flatten().filter(|f| {
            f.file_type().is_ok_and(|t| t.is_dir())
                && is_valid_username(&f.file_name().to_string_lossy())
        }) {
            for file in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if file.file_name().to_string_lossy().starts_with(PART_PREFIX)
                    && let Err(e) = fs::remove_file(file.path())
                {
                    tracing::warn!(error = %e, "a cut archive was not removed");
                }
            }
        }
        let ledger: BackupRunLedger = read_json_if_exists(&self.ledger_path)?.unwrap_or_default();
        let Some(cut) = ledger.running else {
            return Ok(());
        };
        let started = OffsetDateTime::parse(&cut.started_at, &Rfc3339).ok();
        let made = |username: &str| {
            let dir = fs::read_dir(self.backup_root.join(username)).ok()?;
            dir.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|file| is_valid_account_backup_name(username, file))
                // The name keeps whole seconds.
                .filter(|file| {
                    archive_made_at(file).map(|at| at + time::Duration::SECOND) > started
                })
                .max()
        };
        let accounts: Vec<_> = cut
            .usernames
            .iter()
            .map(|username| {
                let archive = made(username);
                let outcome = if archive.is_some() {
                    "created"
                } else {
                    "interrupted"
                };
                serde_json::json!({ "username": username, "archive": archive, "outcome": outcome })
            })
            .collect();
        let entry = serde_json::json!({
            "id": cut.id,
            "trigger": cut.trigger,
            "state": "interrupted",
            "actor": cut.actor,
            "startedAt": cut.started_at,
            "finishedAt": now_iso_utc(),
            "accounts": accounts,
            "control": null,
            "retention": [],
        });
        self.change_ledger(|ledger| ledger.record(entry))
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
        let again = schedule.enabled && cut_run_is_due(&ledger.runs);
        if !again && !schedule_due(&schedule, ledger.last_scheduled_at.as_deref(), now) {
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
        self.change_ledger(|ledger| {
            ledger.running = Some(RunningRun {
                id: run_id.clone(),
                trigger: options.trigger.to_owned(),
                actor: actor.to_owned(),
                started_at: started_at.clone(),
                usernames: accounts
                    .iter()
                    .map(|a| a.account.username.clone())
                    .collect(),
            });
        })?;
        let mut rows = Vec::new();
        let mut failed = 0usize;
        // Destinations that missed an archive of this run.
        let mut unsent = BTreeSet::<String>::new();
        let mut cancelled = false;
        let (mut short, mut no_room) = (false, false);
        let count = accounts.len() as u64;
        let held = self.held_archives(options).await;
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
            let mut created = self.archive(acc, snapshot, options, budget).await;
            // What the saved rules no longer keep makes room, once a run: runs whose uploads
            // failed leave it behind, and so does a schedule saved with fewer copies.
            if let (Err(e), Some(keep), false) = (&created, options.retention, short)
                && e.message == NO_ROOM
            {
                short = true;
                let mut removed = 0;
                for acc in accounts {
                    removed += self.prune(acc, keep).await;
                }
                if removed > 0 {
                    created = self.archive(acc, snapshot, options, budget).await;
                }
            }
            no_room |= matches!(&created, Err(e) if e.message == NO_ROOM);
            let succeeded = match created {
                Ok(created) => {
                    let local = self
                        .backup_root
                        .join(&acc.account.username)
                        .join(&created.file);
                    let (uploads, upload_failed) = self
                        .send(options, &acc.account.username, &local, &held)
                        .await;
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
                        "changedFiles": created.changed_files,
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
        if !cancelled {
            job_progress::end_step(failed > 0);
        }
        let control = if options.include_control && !cancelled {
            job_progress::phase("control");
            let made = crate::panel_snapshots::create_panel_backup(
                &self.executor,
                &*self.db,
                &self.backup_root,
                self.store.root_dir(),
            )
            .await;
            let row = match made {
                Ok(a) => {
                    let local = self.backup_root.join(PANEL_BACKUP_SUBDIR).join(&a.file);
                    let (uploads, upload_failed) =
                        self.send(options, PANEL_BACKUP_SUBDIR, &local, &held).await;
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
            };
            if let Some(keep) = options.retention
                && (row["outcome"] == "created" || options.strict_retention)
            {
                crate::panel_snapshots::prune(&self.backup_root, keep);
            }
            job_progress::end_step(row["outcome"] != "created");
            Some(row)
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
            job_progress::end_step(retention.iter().any(|r| r["outcome"] == "failed"));
        }
        let total = rows.len() + usize::from(control.is_some());
        let state = match (failed, total) {
            _ if cancelled => "cancelled",
            (0, _) => "succeeded",
            (f, n) if f == n => "failed",
            _ => "partial",
        };
        if failed > 0 {
            let why = if no_room {
                format!("{failed} of {total} archives failed: {NO_ROOM}")
            } else {
                format!("{failed} of {total} archives failed")
            };
            job_progress::fail_with(why);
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
        self.change_ledger(|ledger| ledger.record(entry.clone()))?;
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

    /// Makes one account's archive of a run.
    async fn archive(
        &self,
        acc: &AccountRecord,
        snapshot: &crate::ports::StateSnapshot,
        options: &RunOptions,
        budget: Option<LocalArchive>,
    ) -> Result<AccountBackupArchive> {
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
        match self.chain_link(acc, options).await {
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
        }
    }

    /// The archives each destination of an incremental run holds, `<folder>/<file>` with its size.
    /// One whose listing cannot be read has no entry.
    async fn held_archives(&self, options: &RunOptions) -> HeldArchives {
        let mut held = HeldArchives::new();
        if options.incremental.is_none() {
            return held;
        }
        for dest in &options.destinations {
            let listed = async {
                let (_, remote) = self.open_destination(&dest.id, true).await?;
                remote.list(&self.executor).await
            };
            if let Ok(listed) = listed.await {
                let sizes = listed
                    .iter()
                    .map(|a| (format!("{}/{}", a.folder, a.file), a.bytes));
                held.insert(dest.id.clone(), sizes.collect());
            }
        }
        held
    }

    /// Sends one archive to every destination of the run; answers each outcome and whether any
    /// failed. The local archive stays either way. A destination that lacks the full of a
    /// differential, or holds a part of it, gets the full first.
    async fn send(
        &self,
        options: &RunOptions,
        folder: &str,
        local: &Path,
        held: &HeldArchives,
    ) -> (Vec<serde_json::Value>, bool) {
        let mut rows = Vec::new();
        let mut failed = false;
        if !options.destinations.is_empty() {
            job_progress::phase("upload");
        }
        for dest in &options.destinations {
            let upload = |path: PathBuf| async move {
                crate::backup_transport::upload(
                    &self.executor,
                    &self.transport_paths,
                    self.store.root_dir(),
                    dest,
                    folder,
                    &path,
                )
                .await
            };
            let sent = match lacking_full(held.get(&dest.id), folder, local) {
                Some(full) => upload(full).await.map_err(|e| {
                    let message = format!("its full archive could not be sent: {}", e.message);
                    xpanel_err(e.code, message)
                }),
                None => Ok(()),
            };
            let sent = match sent {
                Ok(()) => upload(local.to_path_buf()).await,
                refused => refused,
            };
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
    /// for its tar: a differential of the full [`incremental_base`] picks while that full is
    /// still whole, or a new full.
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
        let folder = self.backup_root.join(user);
        let base = incremental_base(&fulls, ext, full_weekday, OffsetDateTime::now_utc());
        let base = whole_base(&self.executor, &folder, base).await;
        let staged = match base {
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
    /// A deleted full takes its kept level file and seal with it. Answers how many went.
    async fn prune(&self, acc: &AccountRecord, keep: Retention) -> usize {
        let Ok(archives) = list_account_backups(&self.backup_root, acc) else {
            return 0;
        };
        let folder = self.backup_root.join(&acc.account.username);
        let mut damaged = BTreeSet::new();
        for full in archives.iter().filter(|a| a.kind == "full") {
            if full_is_whole(&self.executor, &folder.join(&full.file)).await == Some(false) {
                damaged.insert(full.file.clone());
            }
        }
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
            &damaged,
            OffsetDateTime::now_utc(),
        );
        let mut removed = 0;
        for row in rows.iter().filter(|r| r.action == "delete") {
            removed += 1;
            let archive = self.backup_root.join(&row.name);
            let level = PathBuf::from(format!("{}.level", archive.display()));
            let seal = seal_path(&archive);
            for path in [archive, level, seal] {
                let _ = self
                    .executor
                    .run_action(&HostAction::RemovePath {
                        path: path.to_string_lossy().into_owned(),
                    })
                    .await;
            }
        }
        removed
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
            &BTreeSet::new(),
            OffsetDateTime::now_utc(),
        );
        Ok((listed, rows, digest))
    }

    /// `GET /host/backups/destinations/{id}/retention`: what retention would keep and delete.
    pub async fn retention_preview(&self, id: &str) -> Result<serde_json::Value> {
        // Without the run lock, which a long backup holds for hours: the digest guards the plan.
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
        let _guard = self.lock.try_lock().map_err(|_| {
            xpanel_err_detail(
                ErrorCode::Conflict,
                "a backup is running; remove old archives when it has ended",
                &[("stateChanged", serde_json::json!(false))],
            )
        })?;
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

    /// `POST /host/backups/destinations/{id}/recover`: starts a `backup.fetch` job that brings
    /// `archive`, `<folder>/<file>` as the destination lists it, back to this server.
    pub async fn start_fetch(
        self: &Arc<Self>,
        actor: &str,
        id: &str,
        archive: &str,
    ) -> Result<DurableJobRecord> {
        let wanted = archive
            .split_once('/')
            .and_then(|(folder, file)| crate::backup_transport::archive_in(folder, file, 0))
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    "name the archive as the destination lists it",
                )
            })?;
        let account_id = if wanted.folder == PANEL_BACKUP_SUBDIR {
            None
        } else {
            let snapshot = self.store.live().read_snapshot()?;
            let acc = snapshot
                .accounts
                .iter()
                .find(|a| a.account.username == wanted.folder)
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::NotFound,
                        "this server has no account of that name; create or restore it first",
                    )
                })?;
            assert_backup_account_target(acc)?;
            Some(acc.account.id.clone())
        };
        let (dest, remote) = self.open_destination(id, true).await?;
        let spec = JobSpec {
            kind: "backup.fetch",
            account_id,
            actor: actor.to_owned(),
            summary: format!("Fetch {archive} from {}", dest.name),
            steps: &["fetch", "checksum"],
            cancellable: true,
        };
        let (this, who) = (self.clone(), actor.to_owned());
        self.tracked
            .start(spec, async move {
                let _lease = this.wait_for_lock().await;
                let fetched = this.fetch(&remote, &wanted).await;
                let _ = this
                    .db
                    .append_audit(NewAuditEntry {
                        actor: who,
                        action: "backups.archive.fetched".to_string(),
                        target: format!("backup-destination:{}", dest.id),
                        detail: [("archive".to_owned(), serde_json::json!(wanted.file))].into(),
                        outcome: if fetched.is_ok() {
                            AuditOutcome::Ok
                        } else {
                            AuditOutcome::Failed
                        },
                        principal_id: None,
                        ip: None,
                    })
                    .await;
                match fetched {
                    Err(e) if is_stopped(&e) => Ok(serde_json::json!({ "archive": null })),
                    other => other,
                }
            })
            .await
    }

    /// Brings an archive of the destination here, with the full a differential needs. Each file
    /// arrives under a temporary name and takes its own once its size and checksum are right, so
    /// an archive that is listed is whole. One that is here already is kept, unless it is a full
    /// known to be damaged. Callers hold the run lock.
    async fn fetch(&self, remote: &Remote, wanted: &RemoteArchive) -> Result<serde_json::Value> {
        let failed = |message: String| xpanel_err(ErrorCode::PreconditionFailed, message);
        let RemoteArchive { folder, file, .. } = wanted;
        let dir = self.backup_root.join(folder);
        crate::backup_transport::ensure_dir(&dir)?;
        let base = archive_link(folder, file).and_then(|link| link.base().map(str::to_owned));
        let listed = remote.list(&self.executor).await?;
        let mut missing = Vec::new();
        for name in base.iter().chain([file]) {
            let here = dir.join(name);
            if fs::symlink_metadata(&here).is_ok()
                && full_is_whole(&self.executor, &here).await != Some(false)
            {
                continue;
            }
            let found = listed
                .iter()
                .find(|a| a.folder == *folder && a.file == *name)
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::NotFound,
                        format!("the destination does not hold {name}"),
                    )
                })?;
            missing.push(found);
        }
        if missing.is_empty() {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "the archive is already on this server",
            ));
        }
        let total = missing.iter().map(|a| a.bytes).sum::<u64>();
        check_headroom(&dir, total).map_err(|_| no_archive_room())?;

        let arrive = async {
            job_progress::phase("fetch");
            let (mut parts, mut done) = (Vec::new(), 0);
            for archive in &missing {
                job_progress::item(Some(&archive.file));
                let part = new_part(&dir)?;
                job_progress::watch_bytes(
                    || job_progress::file_size(&part.0).map(|size| done + size),
                    Some(total),
                    remote.fetch(&self.executor, folder, &archive.file, &part.0),
                )
                .await?;
                if job_progress::file_size(&part.0) != Some(archive.bytes) {
                    return Err(failed(format!("{} did not arrive whole", archive.file)));
                }
                done += archive.bytes;
                parts.push(part);
            }
            job_progress::phase("checksum");
            let mut proven = Vec::new();
            for (archive, part) in missing.iter().zip(parts) {
                job_progress::item(Some(&archive.file));
                let sha = sha256_of(&self.executor, &part.0).await?;
                let known = match read_seal(&dir.join(&archive.file)) {
                    Some(seal) => Some(seal.sha256),
                    None => self.sent_checksum(remote, archive, &dir).await,
                };
                if known.as_ref().is_some_and(|known| *known != sha) {
                    return Err(failed(format!(
                        "{} is damaged at the destination: its checksum differs",
                        archive.file
                    )));
                }
                // Without a checksum its size there says nothing: the upload may have broken off.
                if known.is_none()
                    && !reads_to_its_end(&self.executor, &part.0, &archive.file).await?
                {
                    return Err(failed(format!(
                        "{} is damaged at the destination: it cannot be read to its end",
                        archive.file
                    )));
                }
                proven.push((archive, part, known));
            }
            Ok(proven)
        };
        let arrived = crate::cpanel_fetch::or_stopped(&true.into(), arrive).await?;
        job_progress::finished_before_stop();
        // The full comes first, so its differential is never here without it.
        let mut proven = true;
        for (archive, part, sha) in arrived {
            let here = dir.join(&archive.file);
            File::open(&part.0)
                .and_then(|f| f.sync_all())
                .and_then(|()| fs::rename(&part.0, &here))
                .map_err(|e| failed(format!("failed saving {}: {e}", archive.file)))?;
            proven &= sha.is_some();
            if let (Some(sha), Some(ArchiveLink::Full)) = (sha, archive_link(folder, &archive.file))
            {
                seal_full(&here, sha, false)?;
            }
        }
        Ok(serde_json::json!({
            "archive": format!("{folder}/{file}"),
            "files": missing.iter().map(|a| &a.file).collect::<Vec<_>>(),
            "bytes": total,
            "proven": proven,
        }))
    }

    /// The sha256 sent beside an archive, or `None` when the destination has none to read.
    async fn sent_checksum(
        &self,
        remote: &Remote,
        archive: &RemoteArchive,
        dir: &Path,
    ) -> Option<String> {
        let part = new_part(dir).ok()?;
        let name = crate::backup_transport::checksum_name(&archive.file);
        remote
            .fetch(&self.executor, &archive.folder, &name, &part.0)
            .await
            .ok()?;
        let mut line = String::new();
        let sum = File::open(&part.0).ok()?;
        sum.take(64).read_to_string(&mut line).ok()?;
        printed_sha256(&line).ok()
    }

    /// `GET /host/backups/destinations/{id}/space`: free space where a verified destination
    /// stores archives, or null when its transport cannot tell or the read fails.
    pub async fn space(&self, id: &str) -> Result<serde_json::Value> {
        let (dest, remote) = self.open_destination(id, false).await?;
        let space = remote.space(&self.executor).await.ok().flatten();
        Ok(serde_json::json!({ "destinationId": dest.id, "space": space }))
    }
}

/// The start of the name a file has until it is whole: the sweep of the backup root and
/// [`BackupController::settle_cut_run`] know it.
const PART_PREFIX: &str = ".xpanel-tmp-";

/// A new private file in a folder of the backup root, removed unless it takes another name.
fn new_part(dir: &Path) -> Result<Removed> {
    let part = Removed(dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4())));
    new_private_file(&part.0)?;
    Ok(part)
}

/// The archives one destination holds, each with its size.
type Held = std::collections::BTreeMap<String, u64>;
/// The same by destination id.
type HeldArchives = std::collections::BTreeMap<String, Held>;

/// The full of the differential `local` when the destination is known not to hold it whole.
fn lacking_full(held: Option<&Held>, folder: &str, local: &Path) -> Option<PathBuf> {
    let file = local.file_name()?.to_str()?;
    let full = archive_link(folder, file)?.base()?.to_owned();
    let there = held?.get(&format!("{folder}/{full}"));
    let here = local.with_file_name(full);
    (there != Some(&fs::metadata(&here).ok()?.len())).then_some(here)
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
        summary: match options.trigger {
            "scheduled" => match accounts {
                [only] => format!("Scheduled backup of account {}", only.account.username),
                _ => format!("Scheduled backup of {} accounts", accounts.len()),
            },
            _ => match accounts {
                [only] => format!("Back up account {}", only.account.username),
                _ => format!("Back up {} accounts", accounts.len()),
            },
        },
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
/// is kept (`chain_base`), so no kept archive loses what it restores over. An archive that cannot
/// be restored, being one of the `damaged` fulls or a differential whose full is damaged or not
/// listed, takes the place of no other: it goes once `keep.daily` newer archives can be restored.
/// Answers the rows and a digest the operator confirms, so an apply deletes exactly what was
/// reviewed.
pub fn plan_retention(
    archives: &[crate::backup_transport::RemoteArchive],
    retention_days: u32,
    keep: Retention,
    protected: &BTreeSet<String>,
    damaged: &BTreeSet<String>,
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
        let whole: Vec<bool> = list
            .iter()
            .map(|(file, _, _)| {
                let base = archive_link(folder, file).and_then(|l| l.base().map(str::to_owned));
                !damaged.contains(*file)
                    && base.is_none_or(|b| {
                        !damaged.contains(&b) && list.iter().any(|(file, _, _)| *file == b)
                    })
            })
            .collect();
        // The newest archive of a period represents it; the newest `count` periods are kept.
        let weeks: Vec<String> = list.iter().map(|(_, at, _)| iso_week(at)).collect();
        let months: Vec<String> = list.iter().map(|(_, at, _)| at[..7].to_owned()).collect();
        let newest_of = |periods: &[String], count: usize| -> BTreeSet<&str> {
            let mut seen: Vec<&String> = Vec::new();
            let mut out = BTreeSet::new();
            for (((file, _, _), period), whole) in list.iter().zip(periods).zip(&whole) {
                if !whole {
                    continue;
                }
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
        // How many newer archives can be restored.
        let mut rank = 0;
        for ((file, at, _), whole) in list.iter().zip(&whole) {
            let name = format!("{folder}/{file}");
            reasons.push(if rank == 0 && *whole {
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
            rank += usize::from(*whole);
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
    let last = xpanel_state::saved_time(last_scheduled_at, now);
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

/// Whether the last scheduled run was cut and is to be made again: once, so a run that ends the
/// agent each time waits for its next time.
fn cut_run_is_due(runs: &[serde_json::Value]) -> bool {
    let mut cut = runs
        .iter()
        .filter(|run| run["trigger"] == "scheduled")
        .map(|run| run["state"] == "interrupted");
    cut.next() == Some(true) && cut.next() != Some(true)
}

/// The time every account must have a good archive from, by the saved schedule: a day after a run
/// was due its archives are expected. Without a schedule that is on, a week and a day.
pub fn archives_expected_since(
    schedule: Option<&xpanel_state::BackupSchedule>,
    now: OffsetDateTime,
) -> OffsetDateTime {
    let day = time::Duration::days(1);
    let schedule = schedule.filter(|s| s.enabled);
    if let Some(cron) = schedule.and_then(|s| s.cron.as_deref()) {
        let cron = xpanel_state::backup_cron::BackupCron::parse(cron);
        // The start of the last due hour; one that is due in no hour of a month counts as a month.
        return cron
            .and_then(|cron| {
                (1..=31 * 24)
                    .map(|hours| now - day - time::Duration::hours(hours))
                    .find(|from| cron.fired_between(*from, *from + time::Duration::hours(1)))
            })
            .unwrap_or(now - day * 31);
    }
    let period = schedule.and_then(|s| schedule_period(&s.frequency));
    now - day - period.unwrap_or(day * 7)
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

/// Gives the finished private file `made` its archive name in the same folder, never replacing
/// a same-second archive of a concurrent run.
pub(crate) fn publish_archive(made: &Path, destination: &Path) -> Result<()> {
    let failed = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed finalizing backup archive: {e}"),
        )
    };
    File::open(made)
        .and_then(|f| f.sync_all())
        .map_err(failed)?;
    fs::hard_link(made, destination).map_err(failed)?;
    let _ = fs::remove_file(made);
    if let Some(dir) = destination.parent().and_then(|p| File::open(p).ok()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The SHA-256 of a file of any size, read off the agent's one async worker.
pub(crate) async fn file_sha256(path: &Path) -> Result<String> {
    let path = path.to_owned();
    job_progress::blocking(move || sha256_file_hex(&path))
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the job stopped unexpectedly",
            )
        })?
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

    #[test]
    fn fifty_runs_of_360_accounts_make_a_small_list() {
        use super::{Arc, BackupRunController, FileDesiredStateStore, LinuxHostExecutor, fs};
        let root = crate::test_dir::TestDir::new("xpanel-run-list");
        let controller = BackupRunController::new(
            Arc::new(FileDesiredStateStore::new(root.join("state"))),
            Arc::new(crate::state_store::LocalAgentDb::new(
                std::path::Path::new(":memory:"),
                &root,
            )),
            Arc::new(LinuxHostExecutor::default()),
            root.join("archives"),
        )
        .with_ledger_path(root.join("runs.json"));
        let upload = |n: u32, outcome: &str| {
            serde_json::json!({
                "destinationId": format!("00000000-0000-4000-8000-00000000000{n}"),
                "outcome": outcome,
                "error": (outcome == "failed").then_some("the storage answered HTTP 503 to the upload"),
            })
        };
        // Every upload of every second run failed.
        let runs: Vec<_> = (0..50)
            .map(|run| {
                let (row, sent) = [("created", "sent"), ("upload_failed", "failed")][run % 2];
                let accounts: Vec<_> = (0..360)
                    .map(|n| {
                        serde_json::json!({
                            "username": format!("account{n}"),
                            "archive": format!("xpanel-backup-account{n}-20261225T020000Z.tar.gz"),
                            "kind": "standalone",
                            "base": null,
                            "bytes": 8_300_000_000_u64,
                            "outcome": row,
                            "uploads": [upload(1, sent), upload(2, sent)],
                        })
                    })
                    .collect();
                serde_json::json!({ "id": format!("run-{run}"), "state": "partial", "accounts": accounts })
            })
            .collect();
        let ledger = serde_json::json!({ "runs": runs }).to_string();
        assert!(ledger.len() > 6 << 20, "{}", ledger.len());
        fs::write(root.join("runs.json"), ledger).unwrap();

        let view = controller.view().unwrap();
        let bytes = view.to_string().len();
        assert!(bytes < 1 << 20, "{bytes}");
        let of = |run: usize| {
            let run = &view["runs"][run];
            let named = run["accounts"].as_array().unwrap().len();
            (
                run["accountCount"].clone(),
                run["failedCount"].clone(),
                named,
            )
        };
        assert_eq!(of(0), (360.into(), 0.into(), 0));
        assert_eq!(of(1), (360.into(), 360.into(), 20));
        let whole = controller.run_record("run-0").unwrap();
        assert_eq!(whole["accounts"].as_array().unwrap().len(), 360);
        assert_eq!(
            controller.run_record("run-50").unwrap_err().code,
            xpanel_core::ErrorCode::NotFound
        );
    }

    fn controller(root: &std::path::Path) -> std::sync::Arc<super::BackupRunController> {
        use super::{Arc, BackupRunController, FileDesiredStateStore, LinuxHostExecutor};
        Arc::new(
            BackupRunController::new(
                Arc::new(FileDesiredStateStore::new(root)),
                Arc::new(crate::state_store::LocalAgentDb::new(
                    std::path::Path::new(":memory:"),
                    root,
                )),
                Arc::new(LinuxHostExecutor::default()),
                root.join("archives"),
            )
            .with_ledger_path(root.join("runs.json")),
        )
    }

    #[test]
    fn a_run_the_agent_did_not_finish_is_recorded_with_what_it_made() {
        use crate::state_store::{atomic_write_json, read_json_if_exists};
        let dir = crate::test_dir::TestDir::new("xpanel-cut-run");
        let ledger = || -> super::BackupRunLedger {
            read_json_if_exists(&dir.join("runs.json"))
                .unwrap()
                .unwrap_or_default()
        };
        let runs = controller(&dir);
        runs.settle_cut_run().unwrap();
        assert!(ledger().runs.is_empty());
        assert!(!runs.made_archives());

        let alice = dir.join("archives/alice");
        std::fs::create_dir_all(&alice).unwrap();
        let part = alice.join(".xpanel-tmp-5f0c4c52-3b1e-4a53-9f57-3a1f0c1f7a11");
        std::fs::write(&part, "half").unwrap();
        for stamp in ["20261215T020000Z", "20261216T020001Z"] {
            std::fs::write(
                alice.join(format!("xpanel-backup-alice-{stamp}.tar.gz")),
                "x",
            )
            .unwrap();
        }
        let running = super::RunningRun {
            id: "r1".into(),
            trigger: "scheduled".into(),
            actor: "system:scheduler".into(),
            started_at: "2026-12-16T02:00:01.500Z".into(),
            usernames: vec!["alice".into(), "bob".into()],
        };
        let open = super::BackupRunLedger {
            running: Some(running),
            ..Default::default()
        };
        atomic_write_json(&dir.join("runs.json"), &open, 0o600).unwrap();
        runs.settle_cut_run().unwrap();
        assert!(!part.exists(), "a cut archive gives its room back");
        let saved = ledger();
        assert!(saved.running.is_none());
        assert_eq!(
            saved.last_scheduled_at.as_deref(),
            Some("2026-12-16T02:00:01.500Z")
        );
        assert_eq!(saved.runs.len(), 1);
        assert_eq!(saved.runs[0]["state"], "interrupted");
        assert!(runs.made_archives());
        assert_eq!(
            saved.runs[0]["accounts"],
            serde_json::json!([
                { "username": "alice", "outcome": "created",
                  "archive": "xpanel-backup-alice-20261216T020001Z.tar.gz" },
                { "username": "bob", "outcome": "interrupted", "archive": null },
            ])
        );
    }

    #[tokio::test]
    async fn local_copy_refuses_a_busy_runner_before_reading_any_state() {
        let root = std::env::temp_dir().join(format!("xpanel-local-{}", uuid::Uuid::new_v4()));
        let controller = controller(&root);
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

    #[test]
    fn a_differential_is_sent_after_a_full_the_destination_lacks() {
        let full = "xpanel-backup-alice-20261220T020000Z-full.tar.gz";
        let diff = "xpanel-backup-alice-20261221T020000Z-diff-20261220T020000Z.tar.gz";
        let here = crate::test_dir::TestDir::new("xpanel-lacking-full");
        std::fs::write(here.join(full), "whole").unwrap();
        let held = |bytes| [(format!("alice/{full}"), bytes)].into();
        let lacking = |held: Option<super::Held>, file| {
            super::lacking_full(held.as_ref(), "alice", &here.join(file))
        };
        let sent = Some(here.join(full));
        assert_eq!(lacking(Some(super::Held::new()), diff), sent);
        assert_eq!(lacking(Some(held(5)), diff), None);
        // Its upload broke off.
        assert_eq!(lacking(Some(held(4)), diff), sent);
        assert_eq!(lacking(Some(super::Held::new()), full), None);
        // A listing that could not be read says nothing.
        assert_eq!(lacking(None, diff), None);
    }

    #[tokio::test]
    async fn the_archives_of_a_destination_answer_while_a_backup_runs() {
        use super::{Arc, BackupRunController, FileDesiredStateStore, LinuxHostExecutor};
        use xpanel_core::ErrorCode;
        let root = crate::test_dir::TestDir::new("xpanel-retention-lock");
        let controller = BackupRunController::new(
            Arc::new(FileDesiredStateStore::new(root.join("state"))),
            Arc::new(crate::state_store::LocalAgentDb::new(
                std::path::Path::new(":memory:"),
                &root.join("state"),
            )),
            Arc::new(LinuxHostExecutor::default()),
            root.join("archives"),
        );
        let _run = controller.lock.clone().lock_owned().await;
        let soon = std::time::Duration::from_secs(5);
        let id = "0b5c1d2e-3f40-4a51-8b62-7c83d94ea5f6";
        // The list goes on to the destination, which is not here; the removal is refused at once.
        let list = tokio::time::timeout(soon, controller.retention_preview(id)).await;
        assert_eq!(list.unwrap().unwrap_err().code, ErrorCode::NotFound);
        let removal = tokio::time::timeout(soon, controller.retention_apply("root", id, "x")).await;
        let refused = removal.unwrap().unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        assert!(refused.message.contains("a backup is running"));
    }

    #[tokio::test]
    async fn an_archive_is_fetched_with_its_full_and_only_when_it_is_whole() {
        use super::{Arc, BackupRunController, FileDesiredStateStore, LinuxHostExecutor, fs};
        use crate::backup_transport::{Remote, RemoteArchive, checksum_name};
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use xpanel_core::ErrorCode;
        let root = crate::test_dir::TestDir::new("xpanel-fetch");
        let there = root.join("destination");
        let away = there.join("alice");
        fs::create_dir_all(&away).unwrap();
        for dir in [&there, &away] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let full = "xpanel-backup-alice-20261220T020000Z-full.tar.gz";
        let diff = "xpanel-backup-alice-20261221T020000Z-diff-20261220T020000Z.tar.gz";
        let old = "xpanel-backup-alice-20261101T020000Z.tar.gz";
        let lone = "xpanel-backup-alice-20261223T020000Z-diff-20261222T020000Z.tar.gz";
        for file in [full, diff, old, lone] {
            fs::write(away.join(file), file).unwrap();
        }
        // An archive sent by an earlier release has no checksum beside it.
        for file in [full, diff, lone] {
            let line = format!("{}  {file}\n", super::sha256_hex(file.as_bytes()));
            fs::write(away.join(checksum_name(file)), line).unwrap();
        }
        let controller = BackupRunController::new(
            Arc::new(FileDesiredStateStore::new(root.join("state"))),
            Arc::new(crate::state_store::LocalAgentDb::new(
                std::path::Path::new(":memory:"),
                &root.join("state"),
            )),
            Arc::new(LinuxHostExecutor::default()),
            root.join("archives"),
        );
        // /proc is another filesystem than the temporary folder, as a separate disk would be.
        let remote = Remote::Local {
            owner: fs::metadata(&there).unwrap().uid(),
            directory: there,
            archive_root: "/proc".into(),
        };
        let named = |file: &str| RemoteArchive {
            folder: "alice".into(),
            file: file.into(),
            bytes: 0,
        };
        let here = root.join("archives/alice");
        let held = || {
            let mut names: Vec<_> = fs::read_dir(&here)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        // Other bytes than the checksum names: nothing is kept, the full included.
        fs::write(away.join(diff), "x".repeat(diff.len())).unwrap();
        let err = controller.fetch(&remote, &named(diff)).await.unwrap_err();
        assert!(err.message.contains("checksum differs"), "{}", err.message);
        assert!(held().is_empty(), "{:?}", held());
        fs::write(away.join(diff), diff).unwrap();

        let got = controller.fetch(&remote, &named(diff)).await.unwrap();
        assert_eq!(got["proven"], true, "{got}");
        assert_eq!(got["files"], serde_json::json!([full, diff]), "{got}");
        let seal = format!("{full}.seal");
        assert_eq!(held(), [full, seal.as_str(), diff]);
        assert_eq!(fs::read_to_string(here.join(diff)).unwrap(), diff);
        assert_eq!(fs::metadata(here.join(diff)).unwrap().mode() & 0o777, 0o600);
        let err = controller.fetch(&remote, &named(diff)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);

        // A full that is damaged here is replaced by the whole one.
        fs::write(here.join(full), "damaged").unwrap();
        let got = controller.fetch(&remote, &named(diff)).await.unwrap();
        assert_eq!(got["files"], serde_json::json!([full]), "{got}");
        assert_eq!(fs::read_to_string(here.join(full)).unwrap(), full);

        // Without a checksum the archive itself tells whether it is whole.
        let err = controller.fetch(&remote, &named(old)).await.unwrap_err();
        assert!(err.message.contains("to its end"), "{}", err.message);
        let packed = std::process::Command::new("tar")
            .args(["--create", "--gzip", "--file"])
            .arg(away.join(old))
            .args(["--directory", "/etc", "hostname"])
            .status();
        assert!(packed.unwrap().success());
        let got = controller.fetch(&remote, &named(old)).await.unwrap();
        assert_eq!(got["proven"], false, "{got}");
        let err = controller.fetch(&remote, &named(lone)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound, "{}", err.message);
        assert_eq!(held(), [old, full, seal.as_str(), diff]);

        remote
            .delete(&controller.executor, &named(diff))
            .await
            .unwrap();
        assert!(!away.join(checksum_name(diff)).exists());
    }

    #[test]
    fn local_copy_limits_use_whole_archives_and_reserve_real_free_space() {
        use super::{AccountBackupArchive, MAX_LOCAL_COPY_BYTES, archive_limit, has_headroom};
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;
        let row = |kind: &str, bytes: u64| AccountBackupArchive {
            file: String::new(),
            kind: kind.into(),
            base: None,
            problem: None,
            changed_files: Vec::new(),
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
            archive_limit(&[row("full", MAX_LOCAL_COPY_BYTES)]).unwrap(),
            MAX_LOCAL_COPY_BYTES
        );
        assert!(has_headroom(3 * GIB, 8 * GIB, 2 * GIB));
        assert!(!has_headroom(3 * GIB - 1, 8 * GIB, 2 * GIB));
        assert!(!has_headroom(11 * GIB, 100 * GIB, 2 * GIB));
        assert!(!has_headroom(GIB, 8 * GIB, u64::MAX));
        assert!(!has_headroom(8 * GIB, 0, 1));
    }

    #[test]
    fn an_archive_stops_before_it_fills_the_disk() {
        const GIB: u64 = 1 << 30;
        assert_eq!(super::disk_reserve(4000 * GIB), 400 * GIB);
        assert_eq!(super::disk_reserve(5 * GIB), GIB);
        let dir = crate::test_dir::TestDir::new("xpanel-archive-room");
        assert!(super::archive_room(&dir).unwrap() <= super::MAX_BACKUP_BYTES);
        std::fs::write(dir.join("data"), vec![7u8; 256 * 1024]).unwrap();
        let archive = dir.join("a.tar");
        for (room, whole) in [(1024 * 1024, true), (64 * 1024, false)] {
            let tar = ["/usr/bin/tar", "--create"].map(str::to_owned).to_vec();
            let mut argv = super::within_room(tar, room);
            argv.push(format!("--file={}", archive.display()));
            argv.push(format!("--directory={}", dir.display()));
            argv.push("data".to_owned());
            let ended = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert_eq!(ended.status.success(), whole);
            let size = std::fs::metadata(&archive).unwrap().len();
            assert!(size <= room, "{size}");
        }
    }

    #[test]
    fn local_copy_bounds_the_actual_writer_as_the_original_user() {
        use super::{Duration, Instant, LinuxHostExecutor, MAX_LOCAL_COPY_BYTES, bounded_writer};
        let command = vec!["/usr/bin/tar".to_owned(), "--create".to_owned()];
        let timeout = Duration::from_secs(30);
        let end = Instant::now() + Duration::from_secs(90);
        for bytes in [0, MAX_LOCAL_COPY_BYTES + 1] {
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

    #[test]
    fn a_clock_that_ran_ahead_holds_back_no_run_and_no_full() {
        let at = |t: &str| OffsetDateTime::parse(t, &Rfc3339).unwrap();
        let now = at("2026-12-16T02:03:00Z");
        let ahead = Some("2026-12-18T02:00:00Z");
        assert!(schedule_due(&schedule(true, "daily"), ahead, now));
        let mut cron = schedule(true, "daily");
        cron.cron = Some("0 2 * * *".to_owned());
        assert!(schedule_due(&cron, ahead, now));
        // A clock set back by seconds repeats no run.
        let just = Some("2026-12-16T02:03:05Z");
        assert!(!schedule_due(&schedule(true, "daily"), just, now));
        assert!(!schedule_due(&cron, just, now));

        let mut fulls = vec!["xpanel-backup-alice-20261218T020000Z-full.tar.gz".to_owned()];
        assert_eq!(super::incremental_base(&fulls, "tar.gz", 0, now), None);
        fulls.push("xpanel-backup-alice-20261215T020000Z-full.tar.gz".to_owned());
        assert_eq!(
            super::incremental_base(&fulls, "tar.gz", 0, now),
            Some(fulls[1].as_str())
        );
    }

    #[test]
    fn archives_are_expected_a_day_after_their_run_was_due() {
        let at = |t: &str| OffsetDateTime::parse(t, &Rfc3339).unwrap();
        let now = at("2026-12-16T12:00:00Z");
        let since = |s: &xpanel_state::BackupSchedule| super::archives_expected_since(Some(s), now);
        assert_eq!(since(&schedule(true, "daily")), at("2026-12-14T12:00:00Z"));
        assert_eq!(since(&schedule(true, "weekly")), at("2026-12-08T12:00:00Z"));
        assert_eq!(since(&schedule(false, "daily")), at("2026-12-08T12:00:00Z"));
        assert_eq!(
            super::archives_expected_since(None, now),
            at("2026-12-08T12:00:00Z")
        );
        let mut monthly = schedule(true, "daily");
        monthly.cron = Some("30 2 1 * *".to_owned());
        assert_eq!(since(&monthly), at("2026-12-01T02:00:00Z"));
    }

    #[test]
    fn a_cut_scheduled_run_is_made_again_once() {
        let run = |state: &str| serde_json::json!({ "trigger": "scheduled", "state": state });
        let manual = serde_json::json!({ "trigger": "manual", "state": "interrupted" });
        assert!(super::cut_run_is_due(&[
            run("interrupted"),
            run("succeeded")
        ]));
        assert!(super::cut_run_is_due(&[run("interrupted")]));
        assert!(!super::cut_run_is_due(&[
            run("interrupted"),
            run("interrupted")
        ]));
        assert!(!super::cut_run_is_due(&[manual, run("succeeded")]));
        assert!(!super::cut_run_is_due(&[]));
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
        let (rows, digest) = plan_retention(
            &files,
            0,
            keep,
            &Default::default(),
            &Default::default(),
            now,
        );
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
        let (rows, _) = plan_retention(
            &files,
            0,
            all,
            &Default::default(),
            &Default::default(),
            now,
        );
        assert!(rows.iter().all(|r| r.action == "keep"));
        // The day floor keeps recent archives; a protected name is kept; the digest follows.
        let one = Retention {
            daily: 1,
            weekly: 0,
            monthly: 0,
        };
        let protected = ["alice/xpanel-backup-alice-20261001T020000Z.tar.gz".to_owned()].into();
        let (rows, other) = plan_retention(&files, 20, one, &protected, &Default::default(), now);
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
    fn archives_that_cannot_be_restored_push_no_good_archive_out() {
        use super::{Retention, plan_retention};
        let archives: Vec<_> = [
            "20261129T020000Z-full",
            "20261130T020000Z-diff-20261129T020000Z",
            "20261206T020000Z-full",
            "20261207T020000Z-diff-20261206T020000Z",
            "20261208T020000Z-diff-20261206T020000Z",
            "20261209T020000Z-full",
            "20261210T020000Z-full",
        ]
        .map(|f| crate::backup_transport::RemoteArchive {
            folder: "alice".to_owned(),
            file: format!("xpanel-backup-alice-{f}.tar.gz"),
            bytes: 1,
        })
        .into();
        let now = OffsetDateTime::parse("2026-12-10T03:00:00Z", &Rfc3339).unwrap();
        let keep = Retention {
            daily: 2,
            weekly: 0,
            monthly: 0,
        };
        let damaged = ["xpanel-backup-alice-20261206T020000Z-full.tar.gz".to_owned()].into();
        let deleted = |listed: &[crate::backup_transport::RemoteArchive],
                       damaged: &std::collections::BTreeSet<String>|
         -> Vec<String> {
            plan_retention(listed, 0, keep, &Default::default(), damaged, now)
                .0
                .into_iter()
                .filter(|r| r.action == "delete")
                .map(|r| r.name[26..34].to_owned())
                .collect()
        };
        // The newest archives are of the damaged full: both archives of the chain before stay.
        assert!(deleted(&archives[..5], &damaged).is_empty());
        // One good full more: the differential before it still counts and needs its own full.
        assert!(deleted(&archives[..6], &damaged).is_empty());
        // Two good archives after the damaged chain: everything before them may go.
        assert_eq!(
            deleted(&archives, &damaged),
            ["20261208", "20261207", "20261206", "20261130", "20261129"]
        );
        // A full that is not there at all leaves its differentials as useless.
        let mut baseless = archives[..5].to_vec();
        baseless.remove(2);
        assert!(deleted(&baseless, &Default::default()).is_empty());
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
        let (rows, _) = plan_retention(
            &archives,
            0,
            keep,
            &Default::default(),
            &Default::default(),
            now,
        );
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
    use super::account_zones;
    use std::fs;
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

    #[tokio::test]
    async fn an_archive_is_a_private_file_and_a_failed_reader_is_named() {
        let dir = crate::test_dir::TestDir::new("xpanel-backup-write");
        fs::create_dir(dir.join("home")).unwrap();
        fs::write(dir.join("home/index.html"), vec![7u8; 300 * 1024]).unwrap();
        let home = dir.join("home").to_string_lossy().into_owned();
        let executor = super::LinuxHostExecutor::default();
        let content = super::ArchiveContent::default();
        let write = async |home: &str, file: &str| {
            let steps = super::archive_steps(home, "", false, None, super::Compression::Gzip, None);
            super::write_archive(
                &executor,
                &content,
                &steps.create,
                None,
                &[0, 1],
                &dir.join(file),
                file == "summed",
            )
            .await
            .map(|(sum, _)| sum)
        };
        assert_eq!(write(&home, "a").await.unwrap(), None);
        let sum = write(&home, "summed").await.unwrap();
        let file_sum = super::sha256_file_hex(&dir.join("summed")).unwrap();
        assert_eq!(sum, Some(file_sum));
        let mode = fs::metadata(dir.join("a")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let listed = std::process::Command::new("/usr/bin/tar")
            .args(["--list", "--gzip", "--file"])
            .arg(dir.join("a"))
            .output()
            .unwrap();
        assert!(listed.status.success());
        assert!(String::from_utf8_lossy(&listed.stdout).contains("./index.html"));
        let refused = write("/nonexistent-home", "b").await.unwrap_err();
        assert!(refused.message.contains("nonexistent-home"), "{refused}");
    }

    #[tokio::test]
    async fn a_full_is_followed_and_listed_as_good_only_while_it_is_the_file_that_was_made() {
        let dir = crate::test_dir::TestDir::new("xpanel-backup-seal");
        let folder = dir.join("alice");
        fs::create_dir(&folder).unwrap();
        let full = "xpanel-backup-alice-20261213T020000Z-full.tar.gz";
        let diff = "xpanel-backup-alice-20261214T020000Z-diff-20261213T020000Z.tar.gz";
        let path = folder.join(full);
        fs::write(&path, vec![7u8; 4096]).unwrap();
        fs::write(folder.join(diff), "d").unwrap();
        let exec = super::LinuxHostExecutor::default();
        let mut acc = crate::staging::tests::account();
        acc.account.uid = 20_003;
        let problems = || -> Vec<Option<String>> {
            super::list_account_backups(&dir, &acc)
                .unwrap()
                .into_iter()
                .map(|a| a.problem)
                .collect()
        };
        let good: Vec<Option<String>> = vec![None, None];

        // A full of an earlier release has no seal: nothing says it is whole or damaged.
        assert_eq!(super::full_is_whole(&exec, &path).await, None);
        assert_eq!(super::whole_base(&exec, &folder, Some(full)).await, None);
        assert_eq!(problems(), good);

        let sum = super::sha256_file_hex(&path).unwrap();
        super::seal_full(&path, sum, false).unwrap();
        assert_eq!(
            super::whole_base(&exec, &folder, Some(full)).await,
            Some(full)
        );

        // Eight other bytes in place: the same name, size and age.
        let whole = fs::read(&path).unwrap();
        let mut damaged = whole.clone();
        damaged[1000..1008].fill(0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, &damaged).unwrap();
        assert_eq!(super::whole_base(&exec, &folder, Some(full)).await, None);
        assert_eq!(super::full_is_whole(&exec, &path).await, Some(false));
        assert_eq!(
            problems(),
            [
                Some("archive_damaged".to_owned()),
                Some("full_damaged".to_owned())
            ]
        );

        // The good file copied back is good again, though its times differ.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, &whole).unwrap();
        assert_eq!(super::full_is_whole(&exec, &path).await, Some(true));
        assert_eq!(problems(), good);

        fs::remove_file(&path).unwrap();
        assert_eq!(problems(), [Some("full_missing".to_owned())]);
    }

    #[test]
    fn files_that_changed_while_they_were_read_are_named() {
        let said = "/usr/bin/tar: ./public_html/a: b.log: file changed as we read it\n\
            /usr/bin/tar: ./tmp/x: File removed before we read it\n\
            /usr/bin/tar: ./\\331\\205.db: File shrank by 512 bytes; padding with zeros\n\
            /usr/bin/tar: ./s: socket ignored\n";
        assert_eq!(
            super::changed_files(said),
            ["public_html/a: b.log", "tmp/x", "م.db"]
        );
        assert!(super::changed_files("").is_empty());
    }

    #[test]
    fn a_finished_archive_takes_its_name_and_replaces_none() {
        let dir = crate::test_dir::TestDir::new("xpanel-backup-publish");
        let named = dir.join("a.tar.gz");
        for (bytes, taken) in [("first", false), ("second", true)] {
            let made = dir.join(".xpanel-tmp");
            let _ = fs::remove_file(&made);
            super::new_private_file(&made).unwrap();
            fs::write(&made, bytes).unwrap();
            assert_eq!(super::publish_archive(&made, &named).is_err(), taken);
        }
        assert_eq!(fs::read(&named).unwrap(), b"first");
        assert_eq!(
            fs::metadata(&named).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn folders_the_account_closed_to_itself_are_opened_for_its_archive() {
        let dir = crate::test_dir::TestDir::new("xpanel-backup-closed");
        let closed = dir.join("public_ftp");
        fs::create_dir_all(closed.join("inner")).unwrap();
        fs::write(closed.join("inner/f"), "x").unwrap();
        fs::write(dir.join("shared"), "x").unwrap();
        for (path, mode) in [
            ("public_ftp/inner/f", 0),
            ("public_ftp/inner", 0),
            ("public_ftp", 0),
            ("shared", 0o640),
        ] {
            fs::set_permissions(dir.join(path), fs::Permissions::from_mode(mode)).unwrap();
        }
        let argv = super::open_to_owner_argv(dir.to_str().unwrap());
        let run = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let mode = |p: &str| fs::metadata(dir.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("public_ftp"), 0o500);
        assert_eq!(mode("shared"), 0o640);
        assert_eq!(fs::read(closed.join("inner/f")).unwrap(), b"x");
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(closed.join("inner"), fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[cfg(test)]
mod archive_tests {
    use super::{Compression, archive_steps};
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
        let steps = archive_steps(
            home.to_str().unwrap(),
            "",
            false,
            None,
            Compression::Uncompressed,
            None,
        );
        let argv = &steps.create[5..];
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        // The listings of a restore and of a transfer leave out the same parts.
        let home_name = home.to_str().unwrap();
        let listings = [
            crate::backup_restore::read_home_argv(home_name),
            crate::transfer_tasks::home_changes_argv(home_name, 0),
        ]
        .map(|argv| {
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap()
        });
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        for listed in listings {
            assert!(listed.status.success(), "{listed:?}");
            let names = String::from_utf8_lossy(&listed.stdout).into_owned();
            assert!(names.contains("volumes/data/_data/kept.txt"), "{names}");
            assert!(!names.contains("storage/overlay"), "{names}");
        }
        std::fs::write(&staging, &out.stdout).unwrap();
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
        let steps = |dumps, compression, level: Option<&str>| {
            archive_steps(
                "/home/carol",
                "/backups/carol/part",
                level.is_none(),
                dumps,
                compression,
                level,
            )
        };
        let dumps = Some(Path::new("/run/dumps"));
        let level = Some("/run/level.snar");
        let made = steps(dumps, Compression::Gzip, level);
        assert_eq!(made.create[..5], LOW);
        assert_eq!(
            made.create[5..],
            [
                "/usr/bin/tar",
                "--create",
                "--listed-incremental=/run/level.snar",
                "--file=-",
                "--directory=/home/carol",
                "--exclude=./.xpanel-backup-data",
                "--exclude=./.xpanel-probe",
                "--exclude=./.local/share/containers/storage/overlay",
                "--exclude=./.local/share/containers/storage/overlay-containers",
                "--exclude=./.local/share/containers/storage/overlay-images",
                "--exclude=./.local/share/containers/storage/overlay-layers",
                "--exclude=./.local/share/containers/storage/vfs",
                "--exclude=./.local/share/containers/storage/vfs-containers",
                "--exclude=./.local/share/containers/storage/vfs-images",
                "--exclude=./.local/share/containers/storage/vfs-layers",
                "--exclude=./.local/share/containers/storage/libpod",
                "--exclude=./.local/share/containers/storage/db.sql",
                "--exclude=./.local/share/containers/storage/cache",
                "--exclude=./.local/share/containers/storage/tmp",
                ".",
            ]
        );
        assert_eq!(
            made.append.unwrap()[5..],
            [
                "/usr/bin/tar",
                "--append",
                "--file=/backups/carol/part",
                "--directory=/run/dumps",
                ".xpanel-backup-data",
            ]
        );
        assert_eq!(
            made.compress.unwrap()[5..],
            [
                "/usr/bin/gzip",
                "--no-name",
                "--stdout",
                "--",
                "/backups/carol/part"
            ]
        );
        // Without a level the archive is one compressed tar of both trees.
        let whole = steps(dumps, Compression::Gzip, None);
        assert!(whole.append.is_none() && whole.compress.is_none());
        assert!(whole.create.contains(&"--exclude=./mail".to_owned()));
        assert!(whole.create.contains(&"--gzip".to_owned()));
        assert_eq!(whole.create.last().unwrap(), ".xpanel-backup-data");
        assert!(
            !whole
                .create
                .iter()
                .any(|a| a.starts_with("--listed-incremental"))
        );
        let zstd = steps(None, Compression::Zstd, level);
        assert!(zstd.append.is_none());
        assert_eq!(
            zstd.compress.unwrap()[5..],
            [
                "/usr/bin/zstd",
                "--quiet",
                "--stdout",
                "--",
                "/backups/carol/part"
            ]
        );
        // An uncompressed archive is one plain tar, with no compression option or step.
        let tar = steps(None, Compression::Uncompressed, None);
        assert_eq!(tar.create[5..8], ["/usr/bin/tar", "--create", "--file=-"]);
        assert!(
            steps(None, Compression::Uncompressed, level)
                .compress
                .is_none()
        );
    }
}
