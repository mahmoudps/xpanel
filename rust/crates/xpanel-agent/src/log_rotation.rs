//! Daily rotation of the per-site nginx access logs after their traffic is counted (cPanel Raw
//! Access archiving).
//!
//! A site log is renamed to `.1` only while the bandwidth meter follows that very file; nginx then
//! reopens a new one and the meter reads the renamed copy's last lines on its next collection.
//! Only a copy the meter no longer follows is archived, or deleted when the account does not
//! archive, so no counted line is lost and none is counted twice. An archive is compressed into the
//! root-only holding folder of the account's logs first and leaves it only once its copy into `~/logs`, made as the account
//! in its slice, is verified. A failed copy is retried on the account's next daily run. The holding
//! area is bounded by days and bytes; an archive removed undelivered is reported as lost. Archives
//! in `~/logs` are then purged by the account's retention settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufReader, BufWriter, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_lifecycle::safe_path;
use xpanel_os::account_logs::{self, Part, part_dir_in};
use xpanel_state::AccountLogSettings;

use crate::error::xpanel_err;
use crate::executor::CommandResult;
use crate::ports::{AccountRecord, StateSnapshot};
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const LOG_ROTATION_STATE_PATH: &str = "/var/lib/xpanel/log-rotation.json";
/// Root-owned staging the account reads through its group: `<dir>/<username>/<archive>`.
pub const LOG_ARCHIVE_STAGING_DIR: &str = "/var/lib/xpanel-log-archive";
/// The server's archive defaults, saved by `logs.settings.put` for the server.
pub const LOG_DEFAULTS_STATE: &str = "server/log-rotation.json";
/// A held archive waits this long for its copy into `~/logs` before it is dropped as lost.
pub const HOLD_DAYS: i64 = 7;
pub const HOLD_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const FAILURES_KEPT: usize = 50;
const PURGE_BATCH: usize = 64;
const ARCHIVE_LIST_MAX: usize = 2000;
/// Reopens every nginx log file; the master signals its workers.
pub const NGINX_REOPEN_COMMAND: [&str; 5] = [
    "/usr/bin/systemctl",
    "kill",
    "--kill-who=main",
    "--signal=USR1",
    "nginx.service",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteDay {
    pub account_id: String,
    pub day: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_day: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldReason {
    pub reason: String,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationFailure {
    pub username: String,
    pub site: String,
    pub reason: String,
    pub at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotationRun {
    pub at: String,
    pub rotated: u32,
    pub archived: u32,
    pub deleted: u32,
    pub removed_archives: u32,
    pub failures: u32,
    pub held: u32,
    pub lost: u32,
}

/// A state file that does not parse is not trusted: sites start their day again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotationState {
    #[serde(default)]
    pub sites: BTreeMap<String, SiteDay>,
    /// Per account id: the UTC day its held archives were last retried and its archives purged.
    #[serde(default)]
    pub purged: BTreeMap<String, String>,
    /// Per held archive (`username/name`): the last copy failure.
    #[serde(default)]
    pub held: BTreeMap<String, HeldReason>,
    #[serde(default)]
    pub last_run: Option<RotationRun>,
    #[serde(default)]
    pub failures: Vec<RotationFailure>,
}

/// Where the rotation works; the defaults are the host paths.
#[derive(Debug, Clone)]
pub struct RotationPaths {
    pub state: PathBuf,
    /// The root of the account log folders; each account's archives wait in its `held` part.
    pub logs: PathBuf,
    pub staging: PathBuf,
    pub state_root: PathBuf,
}

impl RotationPaths {
    pub fn host(state_root: &Path) -> Self {
        Self {
            state: PathBuf::from(LOG_ROTATION_STATE_PATH),
            logs: PathBuf::from(account_logs::ACCOUNTS_ROOT),
            staging: PathBuf::from(LOG_ARCHIVE_STAGING_DIR),
            state_root: state_root.to_path_buf(),
        }
    }
}

/// The commands the rotation runs: the nginx reopen and the account's archive copy and purge.
pub trait RotationCommands {
    fn run(&self, argv: Vec<String>) -> impl Future<Output = Result<CommandResult>> + Send;
}

impl RotationCommands for crate::executor::LinuxHostExecutor {
    async fn run(&self, argv: Vec<String>) -> Result<CommandResult> {
        self.run_command(&argv).await
    }
}

/// One site log the meter reads, with the identity its cursor follows.
pub struct RotationSite {
    pub path: PathBuf,
    pub account_id: String,
    pub cursor_identity: Option<String>,
}

pub fn archive_name(site: &str, day: &str, n: u32) -> String {
    if n > 1 {
        format!("{site}-{day}-{n}.gz")
    } else {
        format!("{site}-{day}.gz")
    }
}

fn is_day(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// `<site>-<YYYY-MM-DD>[-2..9].gz` as `(site, day)`.
pub fn parse_archive_name(name: &str) -> Option<(String, String)> {
    let mut stem = name.strip_suffix(".gz")?;
    if let Some((head, n)) = stem.rsplit_once('-')
        && matches!(n, "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        && head
            .get(head.len().saturating_sub(10)..)
            .is_some_and(is_day)
    {
        stem = head;
    }
    let (site, day) = stem.split_at_checked(stem.len().checked_sub(11)?)?;
    let day = day.strip_prefix('-')?;
    let site_ok = (1..=253).contains(&site.len())
        && site
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && site
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    (site_ok && is_day(day)).then(|| (site.to_owned(), day.to_owned()))
}

fn day_before(day: &str, days: i64) -> String {
    let parsed = time::Date::parse(
        day,
        time::macros::format_description!("[year]-[month]-[day]"),
    )
    .unwrap_or(time::macros::date!(1970 - 01 - 01));
    (parsed - time::Duration::days(days)).to_string()
}

/// Archives the settings remove on `today`: older than the retention and, with
/// `removePreviousMonthArchive`, those of earlier months.
pub fn archives_to_remove(
    archives: &[(String, String)],
    settings: &AccountLogSettings,
    today: &str,
) -> Vec<String> {
    let oldest = settings
        .retention_days
        .map(|d| day_before(today, i64::from(d)));
    archives
        .iter()
        .filter(|(_, day)| {
            oldest.as_deref().is_some_and(|o| day.as_str() < o)
                || (settings.remove_previous_month_archive && day[..7] < today[..7])
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The server's archive defaults; an unreadable file gives defaults that never delete an archive
/// early.
pub fn server_log_defaults(state_root: &Path) -> AccountLogSettings {
    let raw: Value = read_json_if_exists(&state_root.join(LOG_DEFAULTS_STATE))
        .ok()
        .flatten()
        .unwrap_or_default();
    AccountLogSettings {
        archive: raw.get("archive").and_then(Value::as_bool).unwrap_or(true),
        remove_previous_month_archive: raw
            .get("removePreviousMonthArchive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        retention_days: match raw.get("retentionDays") {
            Some(Value::Null) => None,
            Some(v) => v.as_u64().map(|n| n as u32).or(Some(30)),
            None => Some(30),
        },
    }
}

/// The systemd-run prefix of a command run as the account, in its slice, with only its home
/// writable; `options` are further systemd-run options of the caller.
pub(crate) fn jailed(
    acc: &AccountRecord,
    options: &[String],
    command: &[String],
) -> Result<Vec<String>> {
    let a = &acc.account;
    let user = xpanel_core::validation::validate_username(&a.username)?;
    let home = xpanel_core::validation::validate_home(&a.home, Some(&user))?;
    let mut argv: Vec<String> = [
        "/usr/bin/systemd-run",
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
    ]
    .map(str::to_owned)
    .to_vec();
    argv.extend([
        format!("--uid={user}"),
        format!("--gid={user}"),
        format!("--property=Slice=xpanel-{}.slice", a.uid),
        "--property=NoNewPrivileges=yes".to_owned(),
        "--property=PrivateTmp=yes".to_owned(),
        "--property=ProtectSystem=strict".to_owned(),
        "--property=ProtectHome=read-only".to_owned(),
        format!("--property=ReadWritePaths={home}"),
        "--property=UMask=0027".to_owned(),
    ]);
    argv.extend_from_slice(options);
    argv.push("--".to_owned());
    argv.extend_from_slice(command);
    Ok(argv)
}

pub fn install_argv(acc: &AccountRecord, staged: &Path, name: &str) -> Result<Vec<String>> {
    let target = Path::new(&acc.account.home).join("logs").join(name);
    jailed(
        acc,
        &[],
        &[
            "/usr/bin/install".to_owned(),
            "-D".to_owned(),
            "-m".to_owned(),
            "0640".to_owned(),
            "-T".to_owned(),
            "--".to_owned(),
            staged.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        ],
    )
}

pub fn remove_argv(acc: &AccountRecord, names: &[String]) -> Result<Vec<String>> {
    let dir = Path::new(&acc.account.home).join("logs");
    let mut cmd = vec!["/usr/bin/rm".to_owned(), "-f".to_owned(), "--".to_owned()];
    cmd.extend(
        names
            .iter()
            .map(|n| dir.join(n).to_string_lossy().into_owned()),
    );
    jailed(acc, &[], &cmd)
}

/// Why one copy into `~/logs` failed, from the jailed install's exit and message.
fn copy_failure(result: Option<&CommandResult>) -> &'static str {
    match result {
        None => "archive_failed",
        Some(r) if r.stderr.to_ascii_lowercase().contains("quota") => "archive_quota_exceeded",
        Some(r)
            if [
                "No such file",
                "Not a directory",
                "Permission denied",
                "Read-only file system",
            ]
            .iter()
            .any(|m| r.stderr.contains(m)) =>
        {
            "archive_home_unavailable"
        }
        Some(r) if r.ok => "archive_unverified",
        Some(_) => "archive_failed",
    }
}

fn identity(path: &Path) -> Option<(String, u64)> {
    let m = fs::symlink_metadata(path).ok()?;
    m.is_file()
        .then(|| (format!("{}:{}", m.dev(), m.ino()), m.len()))
}

fn rotated(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

fn site_of(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".access.log"))
        .unwrap_or_default()
        .to_owned()
}

/// The site whose nginx log `name` is: `<site>.access.log[.N[.gz]]` or `<site>.error.log[...]`.
fn log_site(name: &str) -> Option<&str> {
    ["access", "error"].iter().find_map(|kind| {
        let marker = format!(".{kind}.log");
        let at = name.rfind(&marker)?;
        let rest = &name[at + marker.len()..];
        let n = rest.strip_suffix(".gz").unwrap_or(rest);
        let numbered = n
            .strip_prefix('.')
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
        let site = &name[..at];
        ((rest.is_empty() || numbered) && xpanel_os::validate::is_domain_name(site)).then_some(site)
    })
}

/// Removes the nginx logs of sites no longer in the desired state, so a domain added again, by
/// this account or another, starts with an empty log. Only regular files whose name is a
/// site log are removed; a link is never followed. Returns the names removed and those that
/// could not be.
pub fn prune_site_logs(dir: &Path, live: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let (mut removed, mut failed) = (Vec::new(), Vec::new());
    let Ok(entries) = fs::read_dir(dir) else {
        return (removed, failed);
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let orphan = log_site(&name).is_some_and(|site| !live.contains(site));
        if !orphan || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => removed.push(name),
            Err(_) => failed.push(name),
        }
    }
    (removed, failed)
}

fn agent_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Creates or checks a directory the agent owns that no other user can change, then sets its
/// group and mode.
fn protected_dir(path: &Path, mode: u32, gid: Option<u32>) -> Result<()> {
    let unavailable = || {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the log holding directory is not protected",
        )
    };
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    let m = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if !m.is_dir() || m.uid() != agent_uid() {
        return Err(unavailable());
    }
    if let Some(gid) = gid {
        std::os::unix::fs::chown(path, None, Some(gid)).map_err(|_| unavailable())?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|_| unavailable())
}

/// Copies `source` to `target` through a `.part` file, gzip-compressed or as is; returns the
/// published size. Neither end follows a link.
fn write_from(
    source: &Path,
    target: &Path,
    mode: u32,
    gid: Option<u32>,
    gzip: bool,
) -> Result<u64> {
    let io = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::EngineUnavailable,
            format!("log archive copy failed: {e}"),
        )
    };
    let from = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)
        .map_err(io)?;
    let part = target.with_extension("gz.part");
    let _ = fs::remove_file(&part);
    let to = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)
        .map_err(io)?;
    if let Some(gid) = gid {
        std::os::unix::fs::fchown(&to, None, Some(gid)).map_err(io)?;
    }
    let mut reader = BufReader::new(from);
    let file = if gzip {
        let mut enc =
            flate2::write::GzEncoder::new(BufWriter::new(to), flate2::Compression::new(6));
        std::io::copy(&mut reader, &mut enc).map_err(io)?;
        enc.finish()
            .map_err(io)?
            .into_inner()
            .map_err(|e| io(e.into_error()))?
    } else {
        let mut w = BufWriter::new(to);
        std::io::copy(&mut reader, &mut w).map_err(io)?;
        w.into_inner().map_err(|e| io(e.into_error()))?
    };
    file.sync_all().map_err(io)?;
    fs::rename(&part, target).map_err(io)?;
    Ok(fs::symlink_metadata(target).map_err(io)?.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldLog {
    pub username: String,
    pub name: String,
    pub size_bytes: u64,
    pub held_at: i64,
}

/// Every archive in the accounts' holding folders under the log root, oldest first; anything
/// else in them is ignored.
pub fn list_held(root: &Path) -> Vec<HeldLog> {
    let mut out = Vec::new();
    let Ok(users) = fs::read_dir(root) else {
        return out;
    };
    for user in users.flatten() {
        let username = user.file_name().to_string_lossy().into_owned();
        if !crate::ports::is_valid_username(&username) {
            continue;
        }
        let Ok(files) = fs::read_dir(part_dir_in(root, &username, Part::Held)) else {
            continue;
        };
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Ok(m) = fs::symlink_metadata(f.path()) else {
                continue;
            };
            if parse_archive_name(&name).is_some()
                && m.is_file()
                && m.uid() == agent_uid()
                && m.nlink() == 1
            {
                out.push(HeldLog {
                    username: username.clone(),
                    name,
                    size_bytes: m.len(),
                    held_at: m.mtime(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.held_at.cmp(&b.held_at).then_with(|| a.name.cmp(&b.name)));
    out
}

/// The archives in `~/logs` as `(name, day)`, or `None` when it is not a directory the account
/// owns. Links and hard links are never listed.
pub fn list_account_archives(acc: &AccountRecord) -> Option<Vec<(String, String, u64, i64)>> {
    let dir = Path::new(&acc.account.home).join("logs");
    let m = fs::symlink_metadata(&dir).ok()?;
    if !m.is_dir() || m.uid() != acc.account.uid {
        return None;
    }
    let mut out = Vec::new();
    for e in fs::read_dir(&dir)
        .ok()?
        .flatten()
        .take(ARCHIVE_LIST_MAX * 4)
    {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((_, day)) = parse_archive_name(&name) else {
            continue;
        };
        if let Ok(f) = fs::symlink_metadata(e.path())
            && f.is_file()
            && f.uid() == acc.account.uid
            && f.nlink() == 1
        {
            out.push((name, day, f.len(), f.mtime()));
        }
        if out.len() >= ARCHIVE_LIST_MAX {
            break;
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Some(out)
}

/// The bytes of the archive `name` in `~/logs`: only a file of the account's own, never one that a
/// link leads to.
pub fn read_account_archive(acc: &AccountRecord, name: &str, max: usize) -> Result<Vec<u8>> {
    let missing = || xpanel_err(ErrorCode::NotFound, "log archive not found");
    if parse_archive_name(name).is_none() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid log archive name",
        ));
    }
    let path = Path::new(&acc.account.home).join("logs").join(name);
    let (_dir, entry) = safe_path::entry(&path, false).map_err(|_| missing())?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry)
        .map_err(|_| missing())?;
    let m = file.metadata().map_err(|_| missing())?;
    if !m.is_file() || m.uid() != acc.account.uid || m.nlink() != 1 {
        return Err(missing());
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| missing())?;
    if bytes.len() > max {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "the log archive is larger than the download limit; get it over FTP or the file manager",
        ));
    }
    Ok(bytes)
}

/// The undelivered archives of one account, for its Raw Access page; `None` when none wait.
pub fn held_pending(paths: &RotationPaths, username: &str) -> Option<Value> {
    let held: Vec<HeldLog> = list_held(&paths.logs)
        .into_iter()
        .filter(|h| h.username == username)
        .collect();
    let oldest = held.first()?;
    let state: RotationState = read_json_if_exists(&paths.state)
        .ok()
        .flatten()
        .unwrap_or_default();
    let reason = held
        .iter()
        .rev()
        .find_map(|h| state.held.get(&format!("{username}/{}", h.name)))
        .map_or("archive_failed", |r| r.reason.as_str());
    Some(serde_json::json!({
        "username": username,
        "code": "archive_pending",
        "count": held.len(),
        "bytes": held.iter().map(|h| h.size_bytes).sum::<u64>(),
        "oldest": crate::schedulers::iso(
            OffsetDateTime::from_unix_timestamp(oldest.held_at).unwrap_or(OffsetDateTime::UNIX_EPOCH)
        ),
        "reason": reason,
    }))
}

struct Run<'a, C: RotationCommands> {
    paths: &'a RotationPaths,
    commands: &'a C,
    state: RotationState,
    run: RotationRun,
    defaults: AccountLogSettings,
    fresh: BTreeSet<String>,
}

impl<C: RotationCommands> Run<'_, C> {
    fn fail(&mut self, username: &str, site: &str, reason: &str) {
        self.run.failures += 1;
        self.state.failures.push(RotationFailure {
            username: username.to_owned(),
            site: site.to_owned(),
            reason: reason.to_owned(),
            at: self.run.at.clone(),
        });
        let extra = self.state.failures.len().saturating_sub(FAILURES_KEPT);
        self.state.failures.drain(..extra);
    }

    fn settings(&self, acc: &AccountRecord) -> AccountLogSettings {
        acc.extra
            .logs
            .clone()
            .unwrap_or_else(|| self.defaults.clone())
    }

    fn held_path(&self, username: &str, name: &str) -> PathBuf {
        part_dir_in(&self.paths.logs, username, Part::Held).join(name)
    }

    fn unhold(&mut self, username: &str, name: &str) {
        let _ = fs::remove_file(self.held_path(username, name));
        self.state.held.remove(&format!("{username}/{name}"));
    }

    /// One verified copy of a held archive into `~/logs`; a failure keeps it held with its reason.
    async fn deliver(&mut self, acc: &AccountRecord, name: &str) {
        let username = acc.account.username.clone();
        let staging_dir = self.paths.staging.join(&username);
        let staged = staging_dir.join(name);
        let held = self.held_path(&username, name);
        let mut result = None;
        let mut delivered = false;
        let prepared = protected_dir(&self.paths.staging, 0o711, None)
            .and_then(|()| protected_dir(&staging_dir, 0o750, Some(acc.account.gid)))
            .and_then(|()| write_from(&held, &staged, 0o640, Some(acc.account.gid), false));
        if let Ok(size) = prepared
            && let Ok(argv) = install_argv(acc, &staged, name)
        {
            let r = self.commands.run(argv).await.ok();
            delivered = r.as_ref().is_some_and(|r| r.ok)
                && list_account_archives(acc)
                    .is_some_and(|all| all.iter().any(|a| a.0 == name && a.2 == size));
            result = r;
        }
        let _ = fs::remove_file(&staged);
        let key = format!("{username}/{name}");
        if delivered {
            self.unhold(&username, name);
            self.run.archived += 1;
            return;
        }
        let why = copy_failure(result.as_ref());
        let attempts = self.state.held.get(&key).map_or(0, |h| h.attempts) + 1;
        self.state.held.insert(
            key,
            HeldReason {
                reason: why.to_owned(),
                attempts,
            },
        );
        let site = parse_archive_name(name).map(|p| p.0).unwrap_or_default();
        self.fail(&username, &site, why);
    }

    /// The counted `.1` copy leaves the log directory: compressed into the holding area and
    /// delivered, or deleted when the account does not archive.
    async fn archive(&mut self, acc: &AccountRecord, site: &str, copy: &Path, day: &str) {
        let username = acc.account.username.clone();
        if !self.settings(acc).archive {
            let _ = fs::remove_file(copy);
            self.run.deleted += 1;
            return;
        }
        let mut taken: BTreeSet<String> = list_account_archives(acc)
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.0)
            .collect();
        taken.extend(
            list_held(&self.paths.logs)
                .into_iter()
                .filter(|h| h.username == username)
                .map(|h| h.name),
        );
        let Some(name) = (1..=9)
            .map(|n| archive_name(site, day, n))
            .find(|c| !taken.contains(c))
        else {
            // The copy is counted already; with every name of the day taken it cannot be kept.
            let _ = fs::remove_file(copy);
            self.fail(&username, site, "archive_name_taken");
            return;
        };
        // The account's log folder exists since its sites' logs do; the account cannot write it.
        let dir = part_dir_in(&self.paths.logs, &username, Part::Held);
        let (source, target) = (copy.to_path_buf(), dir.join(&name));
        let held = tokio::task::spawn_blocking(move || {
            protected_dir(&dir, 0o700, None)?;
            write_from(&source, &target, 0o600, None, true)
        })
        .await;
        // Without a protected holding area the rotated copy stays where it is.
        if !matches!(held, Ok(Ok(_))) {
            self.fail(&username, site, "hold_unavailable");
            return;
        }
        let _ = fs::remove_file(copy);
        self.fresh.insert(format!("{username}/{name}"));
        self.deliver(acc, &name).await;
    }

    /// Drops held archives older than the hold days, then the oldest above the byte bound.
    fn bound_held(&mut self, now: i64) -> Vec<HeldLog> {
        let mut kept = Vec::new();
        let mut bytes = 0u64;
        let mut lost = Vec::new();
        for h in list_held(&self.paths.logs) {
            if h.held_at < now - HOLD_DAYS * 86_400 {
                lost.push((h, "held_expired"));
            } else {
                bytes += h.size_bytes;
                kept.push(h);
            }
        }
        while bytes > HOLD_MAX_BYTES && !kept.is_empty() {
            let h = kept.remove(0);
            bytes -= h.size_bytes;
            lost.push((h, "held_evicted"));
        }
        for (h, why) in lost {
            self.unhold(&h.username, &h.name);
            self.run.lost += 1;
            let site = parse_archive_name(&h.name).map(|p| p.0).unwrap_or_default();
            self.fail(&h.username, &site, why);
        }
        kept
    }
}

/// One rotation run over the sites the meter collected. Returns the run's counts.
pub async fn rotate<C: RotationCommands>(
    paths: &RotationPaths,
    commands: &C,
    snapshot: &StateSnapshot,
    sites: &[RotationSite],
    now: OffsetDateTime,
    reopen_wait: Duration,
) -> Result<RotationRun> {
    let at = crate::schedulers::iso(now);
    let today = at[..10].to_owned();
    let yesterday = day_before(&today, 1);
    let accounts: BTreeMap<&str, &AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .map(|a| (a.account.id.as_str(), a))
        .collect();
    let mut r = Run {
        paths,
        commands,
        state: read_json_if_exists(&paths.state)
            .ok()
            .flatten()
            .unwrap_or_default(),
        run: RotationRun {
            at: at.clone(),
            ..Default::default()
        },
        defaults: server_log_defaults(&paths.state_root),
        fresh: BTreeSet::new(),
    };
    let mut renamed: Vec<(&RotationSite, &AccountRecord)> = Vec::new();
    for site in sites {
        let Some(acc) = accounts.get(site.account_id.as_str()).copied() else {
            continue;
        };
        let key = site.path.to_string_lossy().into_owned();
        let name = site_of(&site.path);
        let copy_path = rotated(&site.path);
        let (copy, current) = (identity(&copy_path), identity(&site.path));
        if let Some((copy_id, _)) = copy {
            // nginx never reopened: put the copy back where it still writes.
            if current.is_none() {
                let _ = fs::rename(&copy_path, &site.path);
                r.fail(&acc.account.username, &name, "reopen_unverified");
                continue;
            }
            if site.cursor_identity.as_deref() == Some(copy_id.as_str()) {
                continue;
            }
            let entry = r.state.sites.get(&key).cloned();
            let day = entry
                .as_ref()
                .and_then(|e| e.archive_day.clone())
                .unwrap_or_else(|| yesterday.clone());
            r.archive(acc, &name, &copy_path, &day).await;
            if let Some(e) = r.state.sites.get_mut(&key) {
                e.archive_day = None;
            }
            continue;
        }
        let entry = r
            .state
            .sites
            .get(&key)
            .filter(|e| e.account_id == site.account_id)
            .cloned();
        let Some(entry) = entry else {
            r.state.sites.insert(
                key,
                SiteDay {
                    account_id: site.account_id.clone(),
                    day: today.clone(),
                    archive_day: None,
                },
            );
            continue;
        };
        let Some((current_id, size)) = current else {
            continue;
        };
        // Due once per UTC day, and only while the meter follows this very file.
        if size == 0
            || entry.day >= today
            || site.cursor_identity.as_deref() != Some(current_id.as_str())
        {
            continue;
        }
        if fs::rename(&site.path, &copy_path).is_err() {
            r.fail(&acc.account.username, &name, "rename_failed");
            continue;
        }
        r.state.sites.insert(
            key,
            SiteDay {
                account_id: site.account_id.clone(),
                day: today.clone(),
                archive_day: Some(entry.day),
            },
        );
        renamed.push((site, acc));
    }
    if !renamed.is_empty() {
        let argv: Vec<String> = NGINX_REOPEN_COMMAND.map(str::to_owned).to_vec();
        let reopened = commands.run(argv).await.is_ok_and(|res| res.ok);
        if reopened {
            let deadline = tokio::time::Instant::now() + reopen_wait;
            while !renamed.iter().all(|(s, _)| identity(&s.path).is_some())
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        for (site, acc) in renamed {
            if reopened && identity(&site.path).is_some() {
                r.run.rotated += 1;
                continue;
            }
            if identity(&site.path).is_none() {
                let _ = fs::rename(rotated(&site.path), &site.path);
            }
            r.fail(&acc.account.username, &site_of(&site.path), "reopen_failed");
        }
    }
    let mut due = BTreeSet::new();
    for acc in accounts.values() {
        if r.state.purged.get(&acc.account.id) != Some(&today) {
            r.state.purged.insert(acc.account.id.clone(), today.clone());
            due.insert(acc.account.username.clone());
        }
    }
    let by_name: BTreeMap<&str, &AccountRecord> = accounts
        .values()
        .map(|a| (a.account.username.as_str(), *a))
        .collect();
    let now_s = now.unix_timestamp();
    for h in r.bound_held(now_s) {
        let key = format!("{}/{}", h.username, h.name);
        if !due.contains(&h.username) || r.fresh.contains(&key) {
            continue;
        }
        let Some(acc) = by_name.get(h.username.as_str()).copied() else {
            continue;
        };
        if r.settings(acc).archive {
            r.deliver(acc, &h.name).await;
        } else {
            r.unhold(&h.username, &h.name);
            r.run.deleted += 1;
        }
    }
    for acc in accounts.values() {
        if !due.contains(&acc.account.username) {
            continue;
        }
        let Some(archives) = list_account_archives(acc) else {
            continue;
        };
        let pairs: Vec<(String, String)> = archives.into_iter().map(|a| (a.0, a.1)).collect();
        let remove = archives_to_remove(&pairs, &r.settings(acc), &today);
        for names in remove.chunks(PURGE_BATCH) {
            let ok = match remove_argv(acc, names) {
                Ok(argv) => commands.run(argv).await.is_ok_and(|res| res.ok),
                Err(_) => false,
            };
            if ok {
                r.run.removed_archives += names.len() as u32;
            } else {
                r.fail(&acc.account.username, "", "purge_failed");
            }
        }
    }
    // Archives held by this run count against the same bound at once.
    let held = r.bound_held(now_s);
    let keys: BTreeSet<String> = held
        .iter()
        .map(|h| format!("{}/{}", h.username, h.name))
        .collect();
    r.state.held.retain(|k, _| keys.contains(k));
    r.run.held = held.len() as u32;
    let listed: BTreeSet<String> = sites
        .iter()
        .map(|s| s.path.to_string_lossy().into_owned())
        .collect();
    r.state.sites.retain(|k, _| listed.contains(k));
    r.state
        .purged
        .retain(|id, _| accounts.contains_key(id.as_str()));
    r.state.last_run = Some(r.run.clone());
    atomic_write_json(&paths.state, &r.state, 0o600)?;
    Ok(r.run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::sync::Mutex;
    use time::macros::datetime;

    struct FakeHost {
        calls: Mutex<Vec<Vec<String>>>,
        reopen_ok: bool,
        reopen_creates: Vec<PathBuf>,
    }

    impl RotationCommands for FakeHost {
        async fn run(&self, argv: Vec<String>) -> Result<CommandResult> {
            if argv[0] == "/usr/bin/systemctl" && self.reopen_ok {
                for p in &self.reopen_creates {
                    fs::write(p, b"").unwrap();
                }
            }
            let ok = argv[0] != "/usr/bin/systemctl" || self.reopen_ok;
            self.calls.lock().unwrap().push(argv);
            Ok(CommandResult {
                ok,
                code: if ok { 0 } else { 1 },
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn snapshot(archive: bool) -> StateSnapshot {
        serde_json::from_value(serde_json::json!({ "accounts": [{
            "id": "acc1", "username": "alice", "uid": 2001, "gid": unsafe { libc::getegid() }, "home": "/home/alice",
            "primaryDomain": "a.test", "planId": "p", "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
            "shell": "none", "createdAt": "2026-12-01T00:00:00Z",
            "logs": { "archive": archive, "removePreviousMonthArchive": false, "retentionDays": 30 }
        }]}))
        .unwrap()
    }

    fn setup() -> (crate::test_dir::TestDir, RotationPaths, PathBuf) {
        let dir = crate::test_dir::TestDir::new("xpanel-rot");
        fs::create_dir_all(dir.join("state")).unwrap();
        let paths = RotationPaths {
            state: dir.join("log-rotation.json"),
            logs: dir.join("accounts"),
            staging: dir.join("staging"),
            state_root: dir.join("state"),
        };
        let site_logs = part_dir_in(&paths.logs, "alice", Part::Nginx);
        fs::create_dir_all(&site_logs).unwrap();
        let log = site_logs.join("a.test.access.log");
        fs::write(&log, b"line\n").unwrap();
        (dir, paths, log)
    }

    fn site(log: &Path, cursor: Option<String>) -> Vec<RotationSite> {
        vec![RotationSite {
            path: log.to_path_buf(),
            account_id: "acc1".to_owned(),
            cursor_identity: cursor,
        }]
    }

    #[test]
    fn an_archive_is_read_only_as_a_file_of_the_account() {
        use std::os::unix::fs::symlink;
        let home = crate::test_dir::TestDir::new("xpanel-archive");
        let mut acc = snapshot(true).accounts.remove(0);
        acc.account.home = home.to_string_lossy().into_owned();
        acc.account.uid = fs::metadata(&home).unwrap().uid();
        let read = |name: &str| read_account_archive(&acc, name, 8);
        let name = "a.test-2026-12-15.gz";
        fs::create_dir_all(home.join("logs")).unwrap();
        fs::write(home.join("logs").join(name), b"zipped").unwrap();
        assert_eq!(read(name).unwrap(), b"zipped");
        fs::write(home.join("logs/b.test-2026-12-15.gz"), b"too large").unwrap();
        assert_eq!(
            read("b.test-2026-12-15.gz").unwrap_err().code,
            ErrorCode::LimitExceeded
        );
        for invalid in ["passwd", "../logs/a.test-2026-12-15.gz", "plain?a.gz"] {
            assert_eq!(read(invalid).unwrap_err().code, ErrorCode::Validation);
        }
        let linked = "c.test-2026-12-15.gz";
        symlink(name, home.join("logs").join(linked)).unwrap();
        assert_eq!(read(linked).unwrap_err().code, ErrorCode::NotFound);
        fs::remove_dir_all(home.join("logs")).unwrap();
        symlink("/etc", home.join("logs")).unwrap();
        assert_eq!(read(name).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn archive_names_parse_and_retention_selects_old_archives() {
        assert_eq!(
            parse_archive_name("a.test-2026-12-15.gz"),
            Some(("a.test".into(), "2026-12-15".into()))
        );
        assert_eq!(
            parse_archive_name("a-b.test-2026-12-15-3.gz"),
            Some(("a-b.test".into(), "2026-12-15".into()))
        );
        assert_eq!(parse_archive_name("../x-2026-12-15.gz"), None);
        assert_eq!(parse_archive_name("a.test-2026-12-15-1.gz"), None);
        assert_eq!(
            archive_name("a.test", "2026-12-15", 2),
            "a.test-2026-12-15-2.gz"
        );
        let archives = vec![
            ("a.test-2026-10-01.gz".to_owned(), "2026-10-01".to_owned()),
            ("a.test-2026-11-20.gz".to_owned(), "2026-11-20".to_owned()),
            ("a.test-2026-12-10.gz".to_owned(), "2026-12-10".to_owned()),
        ];
        let keep30 = AccountLogSettings {
            archive: true,
            remove_previous_month_archive: false,
            retention_days: Some(30),
        };
        assert_eq!(
            archives_to_remove(&archives, &keep30, "2026-12-16"),
            ["a.test-2026-10-01.gz"]
        );
        let month = AccountLogSettings {
            retention_days: None,
            remove_previous_month_archive: true,
            ..keep30
        };
        assert_eq!(archives_to_remove(&archives, &month, "2026-12-16").len(), 2);
    }

    #[test]
    fn archive_commands_run_as_the_account_in_its_slice() {
        let snap = snapshot(true);
        let acc = &snap.accounts[0];
        let argv = install_argv(
            acc,
            Path::new("/var/lib/xpanel-log-archive/alice/a.test-2026-12-15.gz"),
            "a.test-2026-12-15.gz",
        )
        .unwrap();
        let tail = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            &argv[..5],
            [
                "/usr/bin/systemd-run",
                "--quiet",
                "--wait",
                "--pipe",
                "--collect"
            ]
        );
        assert!(
            argv.contains(&"--uid=alice".to_owned())
                && argv.contains(&"--property=Slice=xpanel-2001.slice".to_owned())
        );
        assert!(argv.contains(&"--property=ReadWritePaths=/home/alice".to_owned()));
        assert_eq!(
            &argv[tail + 1..],
            [
                "/usr/bin/install",
                "-D",
                "-m",
                "0640",
                "-T",
                "--",
                "/var/lib/xpanel-log-archive/alice/a.test-2026-12-15.gz",
                "/home/alice/logs/a.test-2026-12-15.gz"
            ]
        );
        let rm = remove_argv(acc, &["a.test-2026-10-01.gz".to_owned()]).unwrap();
        assert_eq!(
            rm[rm.len() - 4..],
            [
                "/usr/bin/rm",
                "-f",
                "--",
                "/home/alice/logs/a.test-2026-10-01.gz"
            ]
        );
    }

    #[tokio::test]
    async fn rotates_once_a_day_after_counting_then_holds_the_counted_copy() {
        let (_dir, paths, log) = setup();
        let snap = snapshot(true);
        let host = FakeHost {
            calls: Mutex::new(vec![]),
            reopen_ok: true,
            reopen_creates: vec![log.clone()],
        };
        let wait = Duration::from_millis(50);
        let id = || identity(&log).unwrap().0;

        // First sight starts the site's day; nothing is renamed.
        rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(id())),
            datetime!(2026-12-15 10:00 UTC),
            wait,
        )
        .await
        .unwrap();
        assert!(!rotated(&log).exists());

        // A new UTC day while the meter follows the file: renamed to .1 and nginx reopens.
        let before = id();
        let run = rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(before.clone())),
            datetime!(2026-12-16 00:05 UTC),
            wait,
        )
        .await
        .unwrap();
        assert_eq!(run.rotated, 1);
        assert_eq!(identity(&rotated(&log)).unwrap().0, before);
        assert_eq!(
            host.calls.lock().unwrap()[0],
            NGINX_REOPEN_COMMAND.map(str::to_owned)
        );

        // The meter still reads the copy: it stays.
        rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(before.clone())),
            datetime!(2026-12-16 00:10 UTC),
            wait,
        )
        .await
        .unwrap();
        assert!(rotated(&log).exists());

        // Once the meter follows the new file, the copy is compressed into the holding area and its
        // copy into ~/logs is tried as the account; ~/logs is not there, so it stays held.
        let run = rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(id())),
            datetime!(2026-12-16 00:15 UTC),
            wait,
        )
        .await
        .unwrap();
        assert!(!rotated(&log).exists());
        assert_eq!((run.archived, run.held), (0, 1));
        let held = part_dir_in(&paths.logs, "alice", Part::Held).join("a.test-2026-12-15.gz");
        assert_eq!(
            fs::metadata(&held).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // The holding folder is the account log folder's root-only part.
        assert_eq!(
            fs::metadata(held.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut gz = flate2::read::GzDecoder::new(File::open(&held).unwrap());
        let mut text = String::new();
        std::io::Read::read_to_string(&mut gz, &mut text).unwrap();
        assert_eq!(text, "line\n");
        let install = host.calls.lock().unwrap().last().unwrap().clone();
        assert!(install.contains(&"/home/alice/logs/a.test-2026-12-15.gz".to_owned()));
        let pending = held_pending(&paths, "alice").unwrap();
        assert_eq!(
            (pending["count"].as_u64(), pending["reason"].as_str()),
            (Some(1), Some("archive_unverified"))
        );
        assert!(!paths.staging.join("alice/a.test-2026-12-15.gz").exists());
    }

    #[tokio::test]
    async fn a_failed_reopen_puts_the_log_back_and_an_unarchived_copy_is_deleted() {
        let (_dir, paths, log) = setup();
        let snap = snapshot(false);
        let id = identity(&log).unwrap().0;
        let failing = FakeHost {
            calls: Mutex::new(vec![]),
            reopen_ok: false,
            reopen_creates: vec![],
        };
        let wait = Duration::from_millis(10);
        rotate(
            &paths,
            &failing,
            &snap,
            &site(&log, Some(id.clone())),
            datetime!(2026-12-15 10:00 UTC),
            wait,
        )
        .await
        .unwrap();
        let run = rotate(
            &paths,
            &failing,
            &snap,
            &site(&log, Some(id.clone())),
            datetime!(2026-12-16 00:05 UTC),
            wait,
        )
        .await
        .unwrap();
        assert_eq!((run.rotated, run.failures), (0, 1));
        assert_eq!(identity(&log).unwrap().0, id);
        assert!(!rotated(&log).exists());

        let host = FakeHost {
            calls: Mutex::new(vec![]),
            reopen_ok: true,
            reopen_creates: vec![log.clone()],
        };
        let state: RotationState = read_json_if_exists(&paths.state).unwrap().unwrap();
        assert_eq!(state.failures.last().unwrap().reason, "reopen_failed");
        // The day was recorded with the failed attempt, so the next try is the next UTC day.
        let run = rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(id.clone())),
            datetime!(2026-12-17 00:05 UTC),
            wait,
        )
        .await
        .unwrap();
        assert_eq!(run.rotated, 1);
        let new_id = identity(&log).unwrap().0;
        let run = rotate(
            &paths,
            &host,
            &snap,
            &site(&log, Some(new_id)),
            datetime!(2026-12-17 00:10 UTC),
            wait,
        )
        .await
        .unwrap();
        assert_eq!((run.deleted, run.held), (1, 0));
        assert!(!rotated(&log).exists());
        assert!(!part_dir_in(&paths.logs, "alice", Part::Held).exists());
    }

    #[test]
    fn prune_removes_only_regular_logs_of_sites_gone_from_the_state() {
        let dir = crate::test_dir::TestDir::new("xpanel-prune");
        let logs = dir.join("nginx");
        fs::create_dir_all(logs.join("held/alice")).unwrap();
        let outside = dir.join("outside.txt");
        fs::write(&outside, b"keep").unwrap();
        let gone = [
            "gone.test.access.log",
            "gone.test.access.log.1",
            "gone.test.error.log",
            "gone.test.error.log.1",
            "gone.test.error.log.2.gz",
            "a.access.log.b.test.access.log",
        ];
        let kept = [
            "live.test.access.log",
            "live.test.error.log.3.gz",
            "access.log",
            "error.log",
            "default.access.log",
            "modsec_audit.log",
            "gone.test.access.log.gz",
            "gone.test.access.log.old",
        ];
        for name in gone.iter().chain(kept.iter()) {
            fs::write(logs.join(name), b"x").unwrap();
        }
        std::os::unix::fs::symlink(&outside, logs.join("link.test.access.log")).unwrap();
        let live = BTreeSet::from(["live.test".to_owned()]);
        let (mut removed, failed) = prune_site_logs(&logs, &live);
        removed.sort();
        let mut expected: Vec<String> = gone.iter().map(|s| (*s).to_owned()).collect();
        expected.sort();
        assert_eq!(removed, expected);
        assert!(failed.is_empty());
        for name in kept {
            assert!(logs.join(name).is_file(), "{name}");
        }
        assert!(fs::symlink_metadata(logs.join("link.test.access.log")).is_ok());
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
        assert!(logs.join("held/alice").is_dir());
    }
}
