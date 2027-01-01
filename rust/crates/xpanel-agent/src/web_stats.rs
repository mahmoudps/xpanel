//! Web statistics runs (`docs/decisions/2026-11-07-web-statistics.md`).
//!
//! The bandwidth meter stays the only reader of the edge site logs. Its collection tees every
//! newly consumed line, converted to the combined log format, into a root-only spool per site and
//! scheme ([`Tee`]). On the saved interval each engine (AWStats, Webalizer) processes a spool as
//! the account at low priority, with the spool on standard input and its reports in the account's
//! own `~/tmp` folders, as cPanel lays them out. AWStats month files are read back as the account
//! and reduced to the bounded report the panel shows. The same run keeps the GeoIP country
//! database current; the mail country filter reads it too.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::io::AsyncBufReadExt;
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_os::geoip::{self, GeoipStatus};
use xpanel_os::web_stats::{
    self as ws, AwstatsConfigInput, AwstatsMonth, AwstatsParser, ENGINES, GENERATORS, SCHEMES,
    StatsAccount, WebStatsConfig,
};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::{AccountRecord, StateSnapshot};

/// Root-owned and traversable, so account runs reach their configuration and the GeoIP database
/// and nothing else.
pub const STATS_ROOT: &str = "/var/lib/xpanel-stats";
pub const TICK_SECS: u64 = 900;
/// Per site and scheme; lines past it are counted as dropped until a run empties the spool.
pub const SPOOL_MAX_BYTES: u64 = 64 * 1024 * 1024;
const RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(60);
const DATA_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Encoded, a file stays inside the panel's bound on host replies.
pub const WEBALIZER_FILE_MAX_BYTES: u64 = 512 * 1024;
/// GeoIP2::Database::Reader, which the AWStats geoip2_country plugin loads: Ubuntu, then EPEL.
const GEOIP2_PERL_MODULES: [&str; 2] = [
    "/usr/share/perl5/GeoIP2/Database/Reader.pm",
    "/usr/share/perl5/vendor_perl/GeoIP2/Database/Reader.pm",
];
const BEHIND_ROWS_MAX: usize = 200;

/// One statistics run at a time: the scheduled one or a single account's process-now.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Serializes every change of `state.json` and the spools between the meter's tee and the runs.
static STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn now_iso(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        at.month() as u8,
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

fn parse_iso(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(OffsetDateTime::unix_timestamp)
}

fn month_of(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!("{:04}-{:02}", at.year(), at.month() as u8)
}

// ------------------------------------------------------------------------------- files

/// The statistics folders below one root: `/var/lib/xpanel-stats` on a host.
#[derive(Debug, Clone)]
pub struct StatsPaths {
    pub root: PathBuf,
}

impl StatsPaths {
    pub fn host() -> Self {
        Self {
            root: PathBuf::from(STATS_ROOT),
        }
    }
    fn state(&self) -> PathBuf {
        self.root.join("state.json")
    }
    fn spool_dir(&self) -> PathBuf {
        self.root.join("spool")
    }
    fn spool(&self, key: &str, batch: bool) -> PathBuf {
        self.spool_dir().join(format!(
            "{}.{}",
            key.replace('/', "_"),
            if batch { "batch" } else { "log" }
        ))
    }
    fn conf_dir(&self) -> PathBuf {
        self.root.join("conf")
    }
    fn reports(&self, account_id: &str) -> PathBuf {
        self.root.join("reports").join(format!("{account_id}.json"))
    }
    pub fn geoip_dir(&self) -> PathBuf {
        self.root.join("geoip")
    }
    pub fn geoip_database(&self) -> PathBuf {
        self.geoip_dir().join("dbip-country-lite.mmdb")
    }
    pub fn geoip_source(&self) -> PathBuf {
        self.geoip_dir().join("source.json")
    }
}

fn io_err(what: &str, e: std::io::Error) -> XpanelError {
    xpanel_err(ErrorCode::ServiceUnavailable, format!("{what}: {e}"))
}

fn is_root() -> bool {
    nix::unistd::geteuid().is_root()
}

/// Creates `path` (mode `mode`) and proves it is a real directory this process owns; root hands
/// it to `gid` so the account reads its own configuration and nothing else.
fn ensure_dir(path: &Path, mode: u32, gid: Option<u32>) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err("statistics folder", e)),
    }
    let meta = fs::symlink_metadata(path).map_err(|e| io_err("statistics folder", e))?;
    if !meta.is_dir() || meta.uid() != nix::unistd::geteuid().as_raw() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "a web statistics folder is not owned by the agent",
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| io_err("statistics folder", e))?;
    if let Some(gid) = gid.filter(|_| is_root()) {
        std::os::unix::fs::lchown(path, Some(0), Some(gid))
            .map_err(|e| io_err("statistics folder", e))?;
    }
    Ok(())
}

/// Replaces `path` atomically with a file only this process created (never a link), so the
/// state store's writer, which hands files to the panel user, is not used for these.
fn write_private(path: &Path, bytes: &[u8], mode: u32, gid: Option<u32>) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| io_err("statistics file", e))?;
    let written = f
        .set_permissions(fs::Permissions::from_mode(mode))
        .and_then(|()| f.write_all(bytes))
        .and_then(|()| f.sync_all())
        .and_then(|()| match gid.filter(|_| is_root()) {
            Some(g) => std::os::unix::fs::fchown(&f, Some(0), Some(g)),
            None => Ok(()),
        });
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(io_err("statistics file", e));
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

// ------------------------------------------------------------------------------- state

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub identity: String,
    pub end: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spool {
    pub bytes: u64,
    pub dropped: u64,
    pub lost_bytes: u64,
    pub months: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    #[serde(flatten)]
    pub spool: Spool,
    /// Engines that finished this batch; a retry never feeds them the same lines again.
    pub done: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsState {
    /// Per edge log path: the identity and end offset already spooled, so a meter re-read after a
    /// lost ledger write is not spooled twice.
    pub marks: BTreeMap<String, Mark>,
    pub spools: BTreeMap<String, Spool>,
    pub batches: BTreeMap<String, Batch>,
    pub last_run_at: Option<String>,
    /// Account id to the end of its last run, full or single.
    pub accounts: BTreeMap<String, String>,
}

fn load_state(paths: &StatsPaths) -> StatsState {
    read_json(&paths.state()).unwrap_or_default()
}

fn save_state(paths: &StatsPaths, state: &StatsState) -> Result<()> {
    ensure_dir(&paths.root, 0o711, None)?;
    write_private(
        &paths.state(),
        &serde_json::to_vec(state).unwrap_or_default(),
        0o600,
        None,
    )
}

fn spool_key(account_id: &str, site: &str, scheme: &str) -> String {
    format!("{account_id}/{site}/{scheme}")
}

fn merge_months(into: &mut Vec<String>, more: &BTreeSet<String>) {
    let mut all: BTreeSet<String> = into.drain(..).collect();
    all.extend(more.iter().cloned());
    let skip = all.len().saturating_sub(24);
    *into = all.into_iter().skip(skip).collect();
}

// ------------------------------------------------------------------------------- tee

#[derive(Default)]
struct Pending {
    text: Vec<u8>,
    dropped: u64,
    lost_bytes: u64,
    months: BTreeSet<String>,
}

/// The meter's tee: lines staged during one collection, written by [`Tee::save`] before the
/// meter saves its ledger.
pub struct Tee {
    enabled: bool,
    paths: StatsPaths,
    committed: BTreeMap<String, u64>,
    marks: BTreeMap<String, Mark>,
    original: BTreeMap<String, Mark>,
    pending: BTreeMap<String, Pending>,
    max_bytes: u64,
}

impl Tee {
    /// Spools only while an engine is installed: nothing else would ever read the lines.
    pub fn load(paths: &StatsPaths, enabled: bool) -> Self {
        let state = if enabled {
            load_state(paths)
        } else {
            StatsState::default()
        };
        Self {
            enabled,
            paths: paths.clone(),
            committed: state
                .spools
                .iter()
                .map(|(k, s)| (k.clone(), s.bytes))
                .collect(),
            original: state.marks.clone(),
            marks: state.marks,
            pending: BTreeMap::new(),
            max_bytes: SPOOL_MAX_BYTES,
        }
    }

    pub fn disabled() -> Self {
        Self::load(
            &StatsPaths {
                root: PathBuf::new(),
            },
            false,
        )
    }

    /// `bytes` are complete lines of the site log `path` that the meter consumed from `start` of
    /// the file `identity` (`size` bytes long when read).
    pub fn ingest(
        &mut self,
        path: &Path,
        account_id: &str,
        identity: &str,
        start: u64,
        size: u64,
        bytes: &[u8],
    ) {
        if !self.enabled || bytes.is_empty() {
            return;
        }
        let Some(site) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".access.log"))
            .filter(|s| ws::is_site_name(s))
        else {
            return;
        };
        let key = path.to_string_lossy().into_owned();
        let end = start + bytes.len() as u64;
        let mark = self.marks.get(&key);
        let same = mark.is_some_and(|m| m.identity == identity && size >= m.end);
        let (skip, lost) = match mark {
            Some(m) if same => (
                m.end.saturating_sub(start).min(bytes.len() as u64),
                start.saturating_sub(m.end),
            ),
            _ => (0, 0),
        };
        let new_end = match mark {
            Some(m) if same => m.end.max(end),
            _ => end,
        };
        self.marks.insert(
            key,
            Mark {
                identity: identity.to_owned(),
                end: new_end,
            },
        );
        if lost > 0 {
            for scheme in SCHEMES {
                self.pending
                    .entry(spool_key(account_id, site, scheme))
                    .or_default()
                    .lost_bytes += lost;
            }
        }
        for line in bytes[skip as usize..].split(|b| *b == b'\n') {
            let Some(entry) = (!line.is_empty()).then(|| ws::to_combined(line)).flatten() else {
                continue;
            };
            let key = spool_key(account_id, site, entry.scheme);
            let committed = self.committed.get(&key).copied().unwrap_or(0);
            let p = self.pending.entry(key).or_default();
            if committed + p.text.len() as u64 + entry.text.len() as u64 > self.max_bytes {
                p.dropped += 1;
                continue;
            }
            p.text.extend_from_slice(entry.text.as_bytes());
            p.months.insert(entry.month);
        }
    }

    /// Appends the staged lines and saves the marks with the spool sizes in one state write.
    /// Bytes past a spool's committed size were appended by a save whose state write never
    /// landed; they are cut and written again.
    pub async fn save(self) -> Result<()> {
        if !self.enabled || (self.pending.is_empty() && self.marks == self.original) {
            return Ok(());
        }
        let _guard = STATE_LOCK.lock().await;
        let mut state = load_state(&self.paths);
        ensure_dir(&self.paths.root, 0o711, None)?;
        ensure_dir(&self.paths.spool_dir(), 0o700, None)?;
        for (key, p) in self.pending {
            let s = state.spools.entry(key.clone()).or_default();
            if !p.text.is_empty() {
                let mut f = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(self.paths.spool(&key, false))
                    .map_err(|e| io_err("statistics spool", e))?;
                let size = f
                    .metadata()
                    .map_err(|e| io_err("statistics spool", e))?
                    .len();
                if size > s.bytes {
                    f.set_len(s.bytes)
                        .map_err(|e| io_err("statistics spool", e))?;
                }
                if size < s.bytes {
                    s.lost_bytes += s.bytes - size;
                    s.bytes = size;
                }
                f.seek(SeekFrom::Start(s.bytes))
                    .and_then(|_| f.write_all(&p.text))
                    .and_then(|()| f.sync_all())
                    .map_err(|e| io_err("statistics spool", e))?;
                s.bytes += p.text.len() as u64;
            }
            s.dropped += p.dropped;
            s.lost_bytes += p.lost_bytes;
            merge_months(&mut s.months, &p.months);
        }
        state.marks = self.marks;
        save_state(&self.paths, &state)
    }
}

// ------------------------------------------------------------------------------- host

/// The engine programs installed here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Engines {
    pub awstats: Option<String>,
    pub webalizer: Option<String>,
}

impl Engines {
    pub fn installed() -> Self {
        Self {
            awstats: ws::AWSTATS_BINARIES
                .iter()
                .find(|p| Path::new(p).is_file())
                .map(|p| (*p).to_owned()),
            webalizer: Path::new(ws::WEBALIZER_BINARY)
                .is_file()
                .then(|| ws::WEBALIZER_BINARY.to_owned()),
        }
    }
    pub fn any(&self) -> bool {
        self.awstats.is_some() || self.webalizer.is_some()
    }
    /// Whether this host can run the generator. Analog is the panel's own traffic report, so it
    /// needs no program.
    pub fn has(&self, generator: &str) -> bool {
        generator == "analog" || self.program(generator).is_some()
    }
    fn program(&self, engine: &str) -> Option<&str> {
        match engine {
            "awstats" => self.awstats.as_deref(),
            _ => self.webalizer.as_deref(),
        }
    }
}

/// What a run does on the host; every command runs as the account except reading the spool.
pub trait StatsHost: Send + Sync {
    /// `argv` as the account; true when it succeeded.
    fn run_as(
        &self,
        user: &str,
        argv: &[String],
        timeout: Duration,
    ) -> impl Future<Output = bool> + Send;
    /// `argv` as the account with the root-only `input` file on its standard input.
    fn feed(
        &self,
        user: &str,
        input: &Path,
        argv: &[String],
        timeout: Duration,
    ) -> impl Future<Output = std::result::Result<(), String>> + Send;
    /// The lines of `path` read as the account; false when it is unreadable or past `max` bytes.
    fn read_lines_as(
        &self,
        user: &str,
        path: &str,
        max: u64,
        line: &mut (dyn FnMut(&str) + Send),
    ) -> impl Future<Output = bool> + Send;
    /// `path` read as the account; `None` when unreadable or past `max` bytes.
    fn read_as(
        &self,
        user: &str,
        path: &str,
        max: u64,
    ) -> impl Future<Output = Option<Vec<u8>>> + Send;
    /// Downloads `url` into `output`: `Ok(false)` when the publisher has no such file.
    fn download(
        &self,
        url: &str,
        output: &Path,
        max: u64,
    ) -> impl Future<Output = Result<bool>> + Send;
}

/// The host implementation: `runuser` for the account, `curl` for the GeoIP download.
pub struct LinuxStatsHost;

fn runuser(user: &str, argv: &[String]) -> Result<Vec<String>> {
    LinuxHostExecutor::user_argv(argv, Some(user))
}

fn spawn_reader(user: &str, path: &str) -> Option<tokio::process::Child> {
    let argv = runuser(
        user,
        &["/usr/bin/cat".to_owned(), "--".to_owned(), path.to_owned()],
    )
    .ok()?;
    tokio::process::Command::from(crate::executor::host_program(&argv[0]))
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()
}

impl StatsHost for LinuxStatsHost {
    async fn run_as(&self, user: &str, argv: &[String], timeout: Duration) -> bool {
        let exec = LinuxHostExecutor::with_limits(timeout.as_millis() as u64, 64 * 1024);
        exec.run_command_as(argv, Some(user))
            .await
            .is_ok_and(|r| r.ok)
    }

    async fn feed(
        &self,
        user: &str,
        input: &Path,
        argv: &[String],
        timeout: Duration,
    ) -> std::result::Result<(), String> {
        let exec = LinuxHostExecutor::with_limits(timeout.as_millis() as u64, 64 * 1024);
        let reader = [
            "/usr/bin/cat".to_owned(),
            "--".to_owned(),
            input.to_string_lossy().into_owned(),
        ];
        exec.run_pipeline(&reader, None, argv, Some(user), timeout)
            .await
            .map_err(|e| e.message.chars().take(200).collect())
    }

    async fn read_lines_as(
        &self,
        user: &str,
        path: &str,
        max: u64,
        line: &mut (dyn FnMut(&str) + Send),
    ) -> bool {
        let Some(mut child) = spawn_reader(user, path) else {
            return false;
        };
        let Some(out) = child.stdout.take() else {
            return false;
        };
        let mut lines = tokio::io::BufReader::new(out).lines();
        let mut total = 0u64;
        let read = async {
            while let Ok(Some(l)) = lines.next_line().await {
                total += l.len() as u64 + 1;
                if total > max {
                    return false;
                }
                line(&l);
            }
            true
        };
        let complete = tokio::time::timeout(Duration::from_secs(120), read)
            .await
            .unwrap_or(false);
        let _ = child.start_kill();
        let status = child.wait().await;
        complete && status.is_ok_and(|s| s.success())
    }

    async fn read_as(&self, user: &str, path: &str, max: u64) -> Option<Vec<u8>> {
        let mut child = spawn_reader(user, path)?;
        let mut out = child.stdout.take()?;
        let mut bytes = Vec::new();
        let mut limited = tokio::io::AsyncReadExt::take(&mut out, max + 1);
        let read = tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut bytes);
        let ok = tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .is_ok_and(|r| r.is_ok());
        let status = child.wait().await;
        (ok && bytes.len() as u64 <= max && status.is_ok_and(|s| s.success())).then_some(bytes)
    }

    async fn download(&self, url: &str, output: &Path, max: u64) -> Result<bool> {
        let config = format!(
            "url = \"{url}\"\noutput = \"{}\"\nproto = \"=https\"\nmax-filesize = {max}\nmax-time = 120\nsilent\nwrite-out = \"%{{http_code}}\"\n",
            output.display()
        );
        let exec = LinuxHostExecutor::with_limits(130_000, 4096);
        let out = exec
            .run_command_input(
                &["/usr/bin/curl", "-q", "--config", "-"].map(str::to_owned),
                None,
                Some(config.as_bytes()),
            )
            .await?;
        match out.stdout.trim() {
            "200" if out.ok => Ok(true),
            "404" => Ok(false),
            code => Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("the country database download failed (HTTP {code})"),
            )),
        }
    }
}

// ------------------------------------------------------------------------------- GeoIP

/// The installed GeoIP database below `paths`.
pub fn geoip_status(paths: &StatsPaths) -> Option<GeoipStatus> {
    let raw: Value = read_json(&paths.geoip_source())?;
    paths
        .geoip_database()
        .is_file()
        .then(|| geoip::parse_status(&raw))
        .flatten()
}

/// Installs this month's release (or last month's before it is published) unless it is already
/// installed. A failed download or a file that is not a complete country database keeps the
/// installed copy.
pub async fn refresh_geoip<H: StatsHost>(
    paths: &StatsPaths,
    host: &H,
    now: OffsetDateTime,
) -> Result<Option<GeoipStatus>> {
    let current = geoip_status(paths);
    let month = month_of(now);
    let previous = month_of(now.replace_day(1).unwrap_or(now) - time::Duration::days(1));
    if current.as_ref().is_some_and(|c| c.month == month) {
        return Ok(current);
    }
    ensure_dir(&paths.root, 0o711, None)?;
    ensure_dir(&paths.geoip_dir(), 0o755, None)?;
    let download = paths.geoip_dir().join(".download.gz");
    let mut chosen = month.clone();
    let _ = fs::remove_file(&download);
    let mut found = host
        .download(
            &geoip::geoip_url(&month),
            &download,
            geoip::GEOIP_MAX_DOWNLOAD_BYTES,
        )
        .await?;
    if !found && current.as_ref().is_none_or(|c| c.month != previous) {
        chosen = previous;
        found = host
            .download(
                &geoip::geoip_url(&chosen),
                &download,
                geoip::GEOIP_MAX_DOWNLOAD_BYTES,
            )
            .await?;
    }
    if !found {
        let _ = fs::remove_file(&download);
        return Ok(current);
    }
    let unpacked = (|| -> Result<Vec<u8>> {
        let file = fs::File::open(&download).map_err(|e| io_err("country database download", e))?;
        if file
            .metadata()
            .map_err(|e| io_err("country database download", e))?
            .len()
            > geoip::GEOIP_MAX_DOWNLOAD_BYTES
        {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the country database download exceeds its size limit",
            ));
        }
        let mut db = Vec::new();
        flate2::read::GzDecoder::new(file)
            .take(geoip::GEOIP_MAX_DATABASE_BYTES + 1)
            .read_to_end(&mut db)
            .map_err(|e| io_err("country database download", e))?;
        if db.len() as u64 > geoip::GEOIP_MAX_DATABASE_BYTES {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the country database exceeds its size limit",
            ));
        }
        geoip::read_metadata(&db)?;
        Ok(db)
    })();
    let _ = fs::remove_file(&download);
    let db = unpacked?;
    let sha256: String = Sha256::digest(&db)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    write_private(&paths.geoip_database(), &db, 0o644, None)?;
    let source = json!({ "source": geoip::GEOIP_SOURCE, "url": geoip::geoip_url(&chosen), "month": chosen,
        "sha256": sha256, "installedAt": now_iso(now) });
    write_private(
        &paths.geoip_source(),
        source.to_string().as_bytes(),
        0o644,
        None,
    )?;
    Ok(geoip_status(paths))
}

fn geoip2_module_installed() -> bool {
    GEOIP2_PERL_MODULES.iter().any(|p| Path::new(p).is_file())
}

// ------------------------------------------------------------------------------- config

/// The saved configuration; `Ok(None)` when it needs review, which stops runs and keeps every
/// spool.
pub fn read_config(state_root: &Path) -> Result<Option<WebStatsConfig>> {
    let raw = xpanel_state::ServerSettingsStore::from_root(state_root)
        .read_value_if_exists(ws::CONFIG_STATE)?;
    Ok(ws::parse_config(raw.as_ref()))
}

fn stats_account(acc: &AccountRecord) -> StatsAccount<'_> {
    StatsAccount {
        id: &acc.account.id,
        username: &acc.account.username,
        owner_id: acc.account.owner_id.as_deref(),
    }
}

/// Plan entitlement per generator: its tool id is not disabled.
fn entitled(snapshot: &StateSnapshot, acc: &AccountRecord) -> BTreeMap<&'static str, bool> {
    let disabled = snapshot
        .plans
        .iter()
        .find(|p| p.id == acc.account.plan_id)
        .and_then(|p| {
            snapshot
                .feature_lists
                .iter()
                .find(|f| f.id == p.feature_list_id)
        })
        .map(|f| &f.disabled);
    GENERATORS
        .iter()
        .map(|g| {
            (
                *g,
                disabled.is_some_and(|ids| !ids.iter().any(|d| d == ws::feature_of(g))),
            )
        })
        .collect()
}

/// The account's sites: each site group's main name and every name it answers.
fn sites_of(snapshot: &StateSnapshot, acc: &AccountRecord) -> Result<Vec<(String, Vec<String>)>> {
    let domains: Vec<xpanel_os::Domain> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .map(crate::compiler::to_os_domain)
        .collect();
    let groups = xpanel_os::web::group_sites(&acc.account, &domains).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the saved site configuration requires review",
        )
    })?;
    Ok(groups
        .into_iter()
        .filter(|g| ws::is_site_name(&g.main.name))
        .map(|g| {
            let mut names: Vec<String> =
                g.names.iter().chain(g.wildcards.iter()).cloned().collect();
            names.truncate(100);
            (g.main.name, names)
        })
        .collect())
}

// ------------------------------------------------------------------------------- run

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineRun {
    pub state: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemeReport {
    pub awstats: Option<EngineRun>,
    pub webalizer: Option<EngineRun>,
    /// Lines past the spool limit.
    pub dropped_lines: u64,
    /// Bytes of the site log that were never spooled (a lost save before a restart).
    pub lost_bytes: u64,
    pub months: BTreeMap<String, AwstatsMonth>,
}

impl SchemeReport {
    fn set(&mut self, engine: &str, state: &str, at: &str, reason: Option<&str>) {
        let run = Some(EngineRun {
            state: state.to_owned(),
            at: at.to_owned(),
            reason: reason.map(str::to_owned),
        });
        if engine == "awstats" {
            self.awstats = run;
        } else {
            self.webalizer = run;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountReports {
    pub account_id: String,
    pub updated_at: String,
    pub sites: BTreeMap<String, BTreeMap<String, SchemeReport>>,
}

fn read_reports(paths: &StatsPaths, account_id: &str) -> Option<AccountReports> {
    read_json::<AccountReports>(&paths.reports(account_id)).filter(|r| r.account_id == account_id)
}

/// What one run reads besides the host.
pub struct RunInput<'a> {
    pub snapshot: &'a StateSnapshot,
    pub config: &'a WebStatsConfig,
    pub engines: &'a Engines,
    /// The GeoIP database AWStats loads, when it and its Perl reader are installed.
    pub geoip_database: Option<String>,
    /// One account for WHM process-now; it leaves the schedule and removed sites alone.
    pub only: Option<&'a str>,
    pub now: fn() -> OffsetDateTime,
}

/// One engine over one batch, as the account; the AWStats data files it touched are read back
/// the same way.
async fn run_engine<H: StatsHost>(
    paths: &StatsPaths,
    host: &H,
    input: &RunInput<'_>,
    acc: &AccountRecord,
    (site, names, scheme, engine): (&str, &[String], &str, &str),
    batch: &Batch,
    report: &mut SchemeReport,
) -> bool {
    let a = &acc.account;
    let user = &a.username;
    let at = now_iso((input.now)());
    let (awstats_dir, webalizer_dir) = ws::report_dirs(&a.home, site, scheme);
    let dir = if engine == "awstats" {
        &awstats_dir
    } else {
        &webalizer_dir
    };
    let mkdir = ["/usr/bin/mkdir", "-p", "--", dir].map(str::to_owned);
    if !host.run_as(user, &mkdir, PREPARE_TIMEOUT).await {
        report.set(
            engine,
            "failed",
            &at,
            Some("report directory could not be created"),
        );
        return false;
    }
    let Some(program) = input.engines.program(engine) else {
        return false;
    };
    let argv = if engine == "awstats" {
        let include = input
            .config
            .policy
            .allow_include
            .then(|| format!("{}/tmp/awstats/awstats.conf.include", a.home));
        // AWStats stops on a missing include, and an owner who never wrote one must still get reports.
        if let Some(inc) = &include
            && !host
                .run_as(
                    user,
                    &["/usr/bin/touch".to_owned(), "--".to_owned(), inc.clone()],
                    PREPARE_TIMEOUT,
                )
                .await
        {
            report.set(
                engine,
                "failed",
                &at,
                Some("include file could not be prepared"),
            );
            return false;
        }
        let conf = paths.conf_dir().join(user).join(scheme);
        let rendered = ws::render_awstats_config(&AwstatsConfigInput {
            site,
            names,
            data_dir: &awstats_dir,
            geoip_database: input.geoip_database.as_deref(),
            reverse_dns: input.config.policy.reverse_dns,
            include: include.as_deref(),
        });
        let written = rendered
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid site"))
            .and_then(|text| {
                ensure_dir(&paths.conf_dir(), 0o711, None)?;
                ensure_dir(&paths.conf_dir().join(user), 0o750, Some(a.gid))?;
                ensure_dir(&conf, 0o750, Some(a.gid))?;
                write_private(
                    &conf.join(format!("awstats.{site}.conf")),
                    text.as_bytes(),
                    0o640,
                    Some(a.gid),
                )
            });
        if written.is_err() {
            report.set(
                engine,
                "failed",
                &at,
                Some("configuration could not be written"),
            );
            return false;
        }
        ws::awstats_argv(program, site, &conf.to_string_lossy())
    } else {
        let config = paths.conf_dir().join("webalizer.conf");
        let written = ensure_dir(&paths.conf_dir(), 0o711, None).and_then(|()| {
            write_private(
                &config,
                b"# Managed by xPanel: every Webalizer option is on its command line.\n",
                0o644,
                None,
            )
        });
        if written.is_err() {
            report.set(
                engine,
                "failed",
                &at,
                Some("configuration could not be written"),
            );
            return false;
        }
        ws::webalizer_argv(&config.to_string_lossy(), site, &webalizer_dir)
    };
    let batch_file = paths.spool(&spool_key(&a.id, site, scheme), true);
    if let Err(reason) = host.feed(user, &batch_file, &argv, RUN_TIMEOUT).await {
        report.set(engine, "failed", &at, Some(&reason));
        return false;
    }
    report.set(engine, "updated", &at, None);
    if engine == "awstats" {
        for month in &batch.spool.months {
            let mut parser = AwstatsParser::new(month);
            let file = format!("{awstats_dir}/{}", ws::awstats_data_file(month, site));
            if host
                .read_lines_as(user, &file, DATA_FILE_MAX_BYTES, &mut |l| parser.line(l))
                .await
            {
                report.months.insert(month.clone(), parser.finish());
            }
        }
        let skip = report.months.len().saturating_sub(ws::MONTHS_KEPT);
        let old: Vec<String> = report.months.keys().take(skip).cloned().collect();
        for m in old {
            report.months.remove(&m);
        }
    }
    true
}

/// Every account (or one, for process-now): takes each spool as a batch, feeds the engines the
/// plan includes, the owner chose and the host has, and records each engine's outcome.
pub async fn run_once<H: StatsHost>(
    paths: &StatsPaths,
    host: &H,
    input: &RunInput<'_>,
) -> Result<String> {
    let started = (input.now)();
    let mut live: BTreeSet<String> = BTreeSet::new();
    let mut ran = 0usize;
    ensure_dir(&paths.root, 0o711, None)?;
    ensure_dir(&paths.root.join("reports"), 0o700, None)?;
    for acc in &input.snapshot.accounts {
        let a = &acc.account;
        if input.only.is_some_and(|o| o != a.id) {
            continue;
        }
        let sites = match sites_of(input.snapshot, acc) {
            Ok(s) => s,
            Err(_) => {
                // a site configuration that needs review keeps the account's spools for a later run
                let state = load_state(paths);
                live.extend(
                    state
                        .spools
                        .keys()
                        .chain(state.batches.keys())
                        .filter(|k| k.starts_with(&format!("{}/", a.id)))
                        .cloned(),
                );
                continue;
            }
        };
        let rights = entitled(input.snapshot, acc);
        let mut reports = read_reports(paths, &a.id).unwrap_or_else(|| AccountReports {
            account_id: a.id.clone(),
            ..Default::default()
        });
        for (site, names) in &sites {
            for scheme in SCHEMES {
                let key = spool_key(&a.id, site, scheme);
                live.insert(key.clone());
                if a.status != AccountStatus::Active {
                    continue;
                }
                let batch = {
                    let _g = STATE_LOCK.lock().await;
                    let mut state = load_state(paths);
                    if !state.batches.contains_key(&key)
                        && let Some(spool) = state.spools.remove(&key)
                    {
                        match fs::rename(paths.spool(&key, false), paths.spool(&key, true)) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => return Err(io_err("statistics spool", e)),
                        }
                        state.batches.insert(
                            key.clone(),
                            Batch {
                                spool,
                                done: vec![],
                            },
                        );
                        save_state(paths, &state)?;
                    }
                    state.batches.get(&key).cloned()
                };
                let Some(mut batch) = batch else { continue };
                let chosen = ws::selected(input.config, &stats_account(acc), site);
                let report = reports
                    .sites
                    .entry(site.clone())
                    .or_default()
                    .entry(scheme.to_owned())
                    .or_default();
                report.dropped_lines += batch.spool.dropped;
                report.lost_bytes += batch.spool.lost_bytes;
                batch.spool.dropped = 0;
                batch.spool.lost_bytes = 0;
                for engine in ENGINES {
                    if batch.done.iter().any(|d| d == engine) {
                        continue;
                    }
                    let at = now_iso((input.now)());
                    // an engine the plan does not include or the host does not have never sees these lines
                    let skip = if !rights[engine] {
                        Some(("not-entitled", None))
                    } else if !chosen.contains(&engine) {
                        Some(("not-selected", None))
                    } else if input.engines.program(engine).is_none() {
                        Some(("unavailable", Some("not installed")))
                    } else {
                        None
                    };
                    if let Some((state, reason)) = skip {
                        report.set(engine, state, &at, reason);
                        batch.done.push(engine.to_owned());
                        continue;
                    }
                    let exists = paths.spool(&key, true).is_file();
                    if !exists
                        || run_engine(
                            paths,
                            host,
                            input,
                            acc,
                            (site, names, scheme, engine),
                            &batch,
                            report,
                        )
                        .await
                    {
                        batch.done.push(engine.to_owned());
                    }
                    ran += 1;
                }
                let _g = STATE_LOCK.lock().await;
                let mut state = load_state(paths);
                if ENGINES.iter().all(|e| batch.done.iter().any(|d| d == e)) {
                    let _ = fs::remove_file(paths.spool(&key, true));
                    state.batches.remove(&key);
                } else {
                    state.batches.insert(key.clone(), batch);
                }
                save_state(paths, &state)?;
            }
        }
        reports.updated_at = now_iso((input.now)());
        reports
            .sites
            .retain(|s, _| sites.iter().any(|(name, _)| name == s));
        write_private(
            &paths.reports(&a.id),
            &serde_json::to_vec(&reports).unwrap_or_default(),
            0o600,
            None,
        )?;
        let _g = STATE_LOCK.lock().await;
        let mut state = load_state(paths);
        state.accounts.insert(a.id.clone(), now_iso((input.now)()));
        save_state(paths, &state)?;
    }
    if input.only.is_some() {
        return Ok(format!("{ran} engine runs"));
    }
    // a site, account or log that no longer exists keeps no spool
    let _g = STATE_LOCK.lock().await;
    let mut state = load_state(paths);
    let gone: Vec<String> = state
        .spools
        .keys()
        .chain(state.batches.keys())
        .filter(|k| !live.contains(*k))
        .cloned()
        .collect();
    for key in gone {
        let _ = fs::remove_file(paths.spool(&key, false));
        let _ = fs::remove_file(paths.spool(&key, true));
        state.spools.remove(&key);
        state.batches.remove(&key);
    }
    let users: BTreeMap<&str, &str> = input
        .snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    // The meter may read the logs from a copy of the tree: a mark matches by its place in it.
    let logs: BTreeSet<String> = live
        .iter()
        .filter_map(|k| {
            let mut parts = k.split('/');
            let user = users.get(parts.next()?)?;
            xpanel_os::account_logs::nginx_access_log(user, parts.next()?).ok()
        })
        .filter_map(|l| {
            l.strip_prefix(xpanel_os::account_logs::ACCOUNTS_ROOT)
                .map(str::to_owned)
        })
        .collect();
    state
        .marks
        .retain(|path, _| logs.iter().any(|l| path.ends_with(l.as_str())));
    let known: BTreeSet<&str> = input
        .snapshot
        .accounts
        .iter()
        .map(|a| a.account.id.as_str())
        .collect();
    state.accounts.retain(|id, _| known.contains(id.as_str()));
    state.last_run_at = Some(now_iso(started));
    save_state(paths, &state)?;
    Ok(format!("{ran} engine runs"))
}

/// Removes what is kept of a removed account: its spools, its report and its AWStats configuration.
/// A scheduled run drops only spools, and runs only while an engine is installed.
pub async fn forget_account(paths: &StatsPaths, account_id: &str, username: &str) -> Result<()> {
    if uuid::Uuid::parse_str(account_id).is_err() {
        return Err(xpanel_err(ErrorCode::Validation, "account id is invalid"));
    }
    let _g = STATE_LOCK.lock().await;
    let mut files = vec![paths.reports(account_id)];
    if let Ok(entries) = fs::read_dir(paths.spool_dir()) {
        let own = format!("{account_id}_");
        files.extend(entries.flatten().map(|e| e.path()).filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&own))
        }));
    }
    let removed = files
        .iter()
        .map(fs::remove_file)
        .chain([fs::remove_dir_all(paths.conf_dir().join(username))]);
    for done in removed {
        if let Err(e) = done
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(io_err("statistics of a removed account", e));
        }
    }
    let before = load_state(paths);
    let mut state = before.clone();
    let own = format!("{account_id}/");
    let logs = format!("{}/", xpanel_os::account_logs::account_dir(username));
    state.spools.retain(|key, _| !key.starts_with(&own));
    state.batches.retain(|key, _| !key.starts_with(&own));
    state.accounts.remove(account_id);
    state.marks.retain(|log, _| !log.starts_with(&logs));
    if state == before {
        return Ok(());
    }
    save_state(paths, &state)
}

/// Follows an account to its other name: how far its logs were read, and its AWStats configuration.
/// The reports and the spools go by its id.
pub(crate) async fn rename_account(paths: &StatsPaths, from: &str, to: &str) -> Result<()> {
    let _g = STATE_LOCK.lock().await;
    // The next run writes the configuration under the new name.
    if let Err(e) = fs::remove_dir_all(paths.conf_dir().join(from))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(io_err("statistics of a renamed account", e));
    }
    let mut state = load_state(paths);
    let folder = |user| format!("{}/", xpanel_os::account_logs::account_dir(user));
    let (from, to) = (folder(from), folder(to));
    if !state.marks.keys().any(|log| log.starts_with(&from)) {
        return Ok(());
    }
    state.marks = std::mem::take(&mut state.marks)
        .into_iter()
        .map(|(log, mark)| match log.strip_prefix(&from) {
            Some(rest) => (format!("{to}{rest}"), mark),
            None => (log, mark),
        })
        .collect();
    save_state(paths, &state)
}

/// Starts `work` in the background unless a run holds the slot.
fn launch(work: impl Future<Output = Result<String>> + Send + 'static) -> bool {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    tokio::spawn(async move {
        if let Err(err) = work.await {
            tracing::warn!(error = %err, "web statistics run failed");
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
    true
}

async fn run_host(
    state: std::sync::Arc<crate::routes::AgentAppState>,
    only: Option<String>,
) -> Result<String> {
    let paths = StatsPaths::host();
    let config = read_config(state.store.root_dir())?.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "saved statistics configuration requires review",
        )
    })?;
    if only.is_none()
        && let Err(err) = refresh_geoip(&paths, &LinuxStatsHost, OffsetDateTime::now_utc()).await
    {
        tracing::warn!(error = %err, "country database refresh failed; the installed copy stays");
    }
    let engines = Engines::installed();
    if !engines.any() {
        return Ok("no statistics engine installed".to_owned());
    }
    let snapshot = state.store.read_snapshot()?;
    let geoip_database = (geoip_status(&paths).is_some() && geoip2_module_installed())
        .then(|| paths.geoip_database().to_string_lossy().into_owned());
    run_once(
        &paths,
        &LinuxStatsHost,
        &RunInput {
            snapshot: &snapshot,
            config: &config,
            engines: &engines,
            geoip_database,
            only: only.as_deref(),
            now: OffsetDateTime::now_utc,
        },
    )
    .await
}

/// The 15-minute tick: starts the scheduled run in the background once it is due.
pub async fn tick(state: std::sync::Arc<crate::routes::AgentAppState>) -> Result<String> {
    let Some(config) = read_config(state.store.root_dir())? else {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "saved statistics configuration requires review",
        ));
    };
    let now = OffsetDateTime::now_utc();
    let last =
        xpanel_state::saved_time(load_state(&StatsPaths::host()).last_run_at.as_deref(), now)
            .map(OffsetDateTime::unix_timestamp);
    if !ws::run_due(
        &config.policy,
        last,
        now.unix_timestamp(),
        now.hour(),
        state.backups.busy(),
    ) {
        return Ok("not due".to_owned());
    }
    Ok(if launch(run_host(state, None)) {
        "started"
    } else {
        "a run is in progress"
    }
    .to_owned())
}

/// WHM process-now for one saved, active account, in the background.
pub async fn process_now(
    state: std::sync::Arc<crate::routes::AgentAppState>,
    body: &Value,
) -> Result<Value> {
    let username = body["username"]
        .as_str()
        .filter(|_| body.as_object().is_some_and(|o| o.len() == 1))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "an account username is required"))?;
    let snapshot = state.store.read_snapshot()?;
    let acc = snapshot
        .accounts
        .iter()
        .find(|a| a.account.username == username)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    if acc.account.status != AccountStatus::Active {
        return Err(refusal(
            ErrorCode::PreconditionFailed,
            "a suspended account keeps its lines until it is active again",
            "web_stats_account_inactive",
        ));
    }
    if read_config(state.store.root_dir())?.is_none() {
        return Err(refusal(
            ErrorCode::PreconditionFailed,
            "saved statistics configuration requires review",
            "web_stats_config_review",
        ));
    }
    if !Engines::installed().any() {
        return Err(XpanelError::with_detail(
            ErrorCode::EngineUnavailable,
            "neither AWStats nor Webalizer is installed on this server, so there is no statistics run to start",
            [("reason".to_owned(), json!("host_gated"))].into(),
        ));
    }
    if !launch(run_host(state.clone(), Some(acc.account.id.clone()))) {
        return Err(refusal(
            ErrorCode::Conflict,
            "a statistics run is in progress; retry when it finishes",
            "web_stats_run_active",
        ));
    }
    Ok(json!({ "username": username, "state": "started" }))
}

fn refusal(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    XpanelError::with_detail(code, message, [("reason".to_owned(), json!(reason))].into())
}

// ------------------------------------------------------------------------------- views

fn next_run(config: Option<&WebStatsConfig>, last: Option<&str>) -> Option<String> {
    let (config, last) = (config?, parse_iso(last?)?);
    let at =
        OffsetDateTime::from_unix_timestamp(last + (config.policy.interval_hours * 3600.0) as i64)
            .ok()?;
    Some(now_iso(at))
}

/// Spools and batches together, per key.
fn pending_spools(state: &StatsState) -> BTreeMap<String, Spool> {
    let mut out = state.spools.clone();
    for (k, b) in &state.batches {
        let s = out.entry(k.clone()).or_default();
        s.bytes += b.spool.bytes;
        s.dropped += b.spool.dropped;
        s.lost_bytes += b.spool.lost_bytes;
    }
    out
}

/// `GET /accounts/{username}/web-stats` (`WebStatsView`): the owner's sites, each engine's last
/// outcome and the selected AWStats month.
pub fn account_view(
    paths: &StatsPaths,
    state_root: &Path,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    installed: &Engines,
    query: &str,
    now: OffsetDateTime,
) -> Result<Value> {
    let a = &acc.account;
    if a.status != AccountStatus::Active {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "the current account owner is not authorized",
        ));
    }
    let rights = entitled(snapshot, acc);
    if !ENGINES.iter().any(|e| rights[e]) {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "web statistics are disabled by the account plan",
        ));
    }
    let sites = sites_of(snapshot, acc)?;
    let mut selector: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if !["site", "scheme", "month"].contains(&k.as_ref())
            || selector.insert(k.into_owned(), v.into_owned()).is_some()
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "unknown or repeated selector",
            ));
        }
    }
    let site = selector
        .get("site")
        .cloned()
        .or_else(|| sites.first().map(|s| s.0.clone()));
    let scheme = selector
        .get("scheme")
        .cloned()
        .unwrap_or_else(|| "http".to_owned());
    let month = selector
        .get("month")
        .cloned()
        .unwrap_or_else(|| month_of(now));
    if !SCHEMES.contains(&scheme.as_str()) || !geoip::is_month(&month) {
        return Err(xpanel_err(ErrorCode::Validation, "invalid scheme or month"));
    }
    if site
        .as_ref()
        .is_some_and(|s| !sites.iter().any(|(n, _)| n == s))
    {
        return Err(xpanel_err(ErrorCode::NotFound, "site not found"));
    }
    let config = read_config(state_root)?;
    let state = load_state(paths);
    let reports = read_reports(paths, &a.id);
    let spools = pending_spools(&state);
    let geoip = geoip_status(paths);
    let sa = stats_account(acc);
    let empty = SchemeReport::default();
    let site_rows: Vec<Value> = sites
        .iter()
        .map(|(name, names)| {
            let schemes: serde_json::Map<String, Value> = SCHEMES
                .iter()
                .map(|s| {
                    let r = reports.as_ref().and_then(|r| r.sites.get(name)).and_then(|x| x.get(*s)).unwrap_or(&empty);
                    let spool = spools.get(&spool_key(&a.id, name, s)).cloned().unwrap_or_default();
                    ((*s).to_owned(), json!({
                        "awstats": rights["awstats"].then_some(&r.awstats),
                        "webalizer": rights["webalizer"].then_some(&r.webalizer),
                        "droppedLines": r.dropped_lines + spool.dropped, "lostBytes": r.lost_bytes + spool.lost_bytes,
                        "pendingBytes": spool.bytes }))
                })
                .collect();
            json!({ "site": name, "names": names,
                "selected": config.as_ref().map(|c| ws::selected(c, &sa, name)).unwrap_or_default(),
                "schemes": schemes })
        })
        .collect();
    let selected_report = site
        .as_ref()
        .filter(|_| rights["awstats"])
        .and_then(|s| reports.as_ref()?.sites.get(s)?.get(&scheme).cloned());
    let mut months: Vec<Value> = selected_report
        .iter()
        .flat_map(|r| r.months.values().map(AwstatsMonth::totals))
        .collect();
    months.reverse();
    Ok(json!({
        "context": { "accountId": a.id, "username": a.username },
        "observedAt": now_iso(now),
        "engines": GENERATORS.iter()
            .map(|g| ((*g).to_owned(), json!({ "installed": installed.has(g), "entitled": rights[*g] })))
            .collect::<serde_json::Map<_, _>>(),
        "geoip": { "installed": geoip.is_some(), "month": geoip.map(|g| g.month), "source": geoip::GEOIP_SOURCE },
        "schedule": {
            "intervalHours": config.as_ref().map(|c| c.policy.interval_hours),
            "lastRunAt": state.last_run_at,
            "nextRunAt": next_run(config.as_ref(), state.last_run_at.as_deref()),
        },
        "choice": {
            // An engine this host lacks is not offered: a choice of it would never run.
            "choosable": config.as_ref().map(|c| ws::choosable(c, &sa).into_iter()
                .filter(|g| rights[*g] && installed.has(g)).collect::<Vec<_>>()).unwrap_or_default(),
            "revision": config.as_ref().map(ws::revision),
        },
        "sites": site_rows,
        "selection": site.as_ref().map(|s| json!({ "site": s, "scheme": scheme, "month": month })),
        "months": months,
        "report": selected_report.and_then(|r| r.months.get(&month).cloned()),
    }))
}

/// `GET /host/web-stats/status`: the run schedule, installed engines and the accounts whose
/// lines wait past the interval.
pub fn host_status(
    paths: &StatsPaths,
    state_root: &Path,
    snapshot: &StateSnapshot,
    bandwidth: Option<&Value>,
    now: OffsetDateTime,
) -> Result<Value> {
    let config = read_config(state_root)?;
    let state = load_state(paths);
    let spools = pending_spools(&state);
    let installed = Engines::installed();
    let geoip = geoip_status(paths);
    let interval = config
        .as_ref()
        .map_or(0.0, |c| c.policy.interval_hours * 60.0);
    let mut behind: Vec<(Option<i64>, Value)> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
        .filter_map(|a| {
            let pending: u64 = spools.iter().filter(|(k, _)| k.starts_with(&format!("{}/", a.account.id))).map(|(_, s)| s.bytes).sum();
            let late = state.accounts.get(&a.account.id).and_then(|t| parse_iso(t)).map(|t| ((now.unix_timestamp() - t) as f64 / 60.0 - interval).floor() as i64);
            (pending > 0 && late.is_none_or(|m| m > 0)).then(|| (late, json!({ "username": a.account.username, "minutes": late, "pendingBytes": pending })))
        })
        .collect();
    behind.sort_by_key(|(m, _)| std::cmp::Reverse(m.unwrap_or(i64::MAX)));
    behind.truncate(BEHIND_ROWS_MAX);
    Ok(json!({
        "engines": { "awstats": installed.awstats.is_some(), "webalizer": installed.webalizer.is_some() },
        "geoip": { "installed": geoip.is_some(), "month": geoip.map(|g| g.month) },
        "lastRunAt": state.last_run_at,
        "nextRunAt": next_run(config.as_ref(), state.last_run_at.as_deref()),
        "running": RUNNING.load(Ordering::SeqCst),
        "bandwidth": bandwidth.map(|b| json!({ "lastCollectedAt": b["updatedAt"], "pendingBytes": b["pendingBytes"] })),
        "behind": behind.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
    }))
}

/// One generated Webalizer file, read as the account; `None` when it does not exist or is
/// larger than the bound.
pub async fn webalizer_file<H: StatsHost>(
    host: &H,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    scheme: &str,
    site: &str,
    file: &str,
) -> Result<Vec<u8>> {
    let rights = entitled(snapshot, acc);
    if !rights["webalizer"] {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "Webalizer is disabled by the account plan",
        ));
    }
    let sites = sites_of(snapshot, acc)?;
    if !SCHEMES.contains(&scheme)
        || !ws::is_webalizer_file(file)
        || !sites.iter().any(|(n, _)| n == site)
    {
        return Err(xpanel_err(ErrorCode::NotFound, "report file not found"));
    }
    if Engines::installed().webalizer.is_none() {
        return Err(refusal(
            ErrorCode::PreconditionFailed,
            "Webalizer is not installed on this server",
            "web_stats_engine_unavailable",
        ));
    }
    let (_, dir) = ws::report_dirs(&acc.account.home, site, scheme);
    host.read_as(
        &acc.account.username,
        &format!("{dir}/{file}"),
        WEBALIZER_FILE_MAX_BYTES,
    )
    .await
    .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "report file not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeHost {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        fed: Mutex<Vec<String>>,
        files: BTreeMap<String, String>,
        fail_feed: bool,
        downloads: BTreeMap<String, Vec<u8>>,
    }

    impl StatsHost for FakeHost {
        async fn run_as(&self, user: &str, argv: &[String], _: Duration) -> bool {
            self.calls
                .lock()
                .unwrap()
                .push((user.to_owned(), argv.to_vec()));
            true
        }
        async fn feed(
            &self,
            user: &str,
            input: &Path,
            argv: &[String],
            _: Duration,
        ) -> std::result::Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push((user.to_owned(), argv.to_vec()));
            self.fed
                .lock()
                .unwrap()
                .push(fs::read_to_string(input).unwrap());
            if self.fail_feed {
                Err("exit 1".to_owned())
            } else {
                Ok(())
            }
        }
        async fn read_lines_as(
            &self,
            user: &str,
            path: &str,
            _: u64,
            line: &mut (dyn FnMut(&str) + Send),
        ) -> bool {
            self.calls
                .lock()
                .unwrap()
                .push((user.to_owned(), vec!["read".to_owned(), path.to_owned()]));
            match self.files.get(path) {
                Some(text) => {
                    text.lines().for_each(&mut *line);
                    true
                }
                None => false,
            }
        }
        async fn read_as(&self, _: &str, path: &str, _: u64) -> Option<Vec<u8>> {
            self.files.get(path).map(|t| t.as_bytes().to_vec())
        }
        async fn download(&self, url: &str, output: &Path, _: u64) -> Result<bool> {
            match self.downloads.get(url) {
                Some(bytes) => {
                    fs::write(output, bytes).unwrap();
                    Ok(true)
                }
                None => Ok(false),
            }
        }
    }

    fn snapshot(status: &str) -> StateSnapshot {
        serde_json::from_value(json!({
            "accounts": [{ "id": "a1", "username": "alice", "uid": 2001, "gid": 2001, "home": "/home/alice",
                "primaryDomain": "a.test", "planId": "p1", "ownerId": null, "status": status, "suspendReason": null,
                "contactEmail": "a@a.test", "ipv4": "203.0.113.5", "shell": "none", "createdAt": "2026-01-01T00:00:00Z" }],
            "plans": [{ "id":"p1", "name":"basic", "featureListId":"f1",
                "resources":{"diskMb":1024, "bandwidthMbMonth":10240, "ioReadBps":10000, "ioWriteBps":10000,
                    "ioReadIops":100, "ioWriteIops":100, "memoryMb":512, "maxProcesses":32, "cpuPercent":100},
                "caps":{"addonDomains":5, "aliasDomains":5, "subdomains":5, "mailboxes":5, "forwarders":5,
                    "mailingLists":5, "ftpAccounts":5, "databases":5, "phpWorkers":5}
            }],
            "featureLists": [{ "id":"f1", "name":"standard", "disabled":[] }],
            "domains": [{ "id": "d1", "accountId": "a1", "name": "a.test", "kind": "primary", "docRoot": "/home/alice/public_html",
                "siteType": "php", "createdAt": "2026-01-01T00:00:00Z" }],
        }))
        .unwrap()
    }

    fn edge(scheme: &str, uri: &str) -> String {
        format!(
            "{{\"time\":\"2026-12-16T10:00:00+00:00\",\"ip\":\"203.0.113.9\",\"method\":\"GET\",\"uri\":\"{uri}\",\"status\":200,\"body_bytes\":5,\"bytes\":9,\"request_bytes\":1,\"scheme\":\"{scheme}\",\"protocol\":\"HTTP/1.1\",\"referer\":\"\",\"agent\":\"t\"}}\n"
        )
    }

    fn fixed_now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_797_000_000).unwrap()
    }

    #[tokio::test]
    async fn the_tee_spools_each_line_once_per_scheme_and_counts_what_it_cannot_keep() {
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let log = Path::new("/var/log/nginx/xpanel/a.test.access.log");
        let lines = format!("{}{}", edge("http", "/x"), edge("https", "/y"));
        let mut tee = Tee::load(&paths, true);
        tee.ingest(log, "a1", "1:2", 0, lines.len() as u64, lines.as_bytes());
        tee.save().await.unwrap();
        // the meter re-reads the same bytes after a lost ledger write: nothing is spooled twice
        let mut tee = Tee::load(&paths, true);
        tee.ingest(log, "a1", "1:2", 0, lines.len() as u64, lines.as_bytes());
        tee.save().await.unwrap();
        let http = fs::read_to_string(paths.spool("a1/a.test/http", false)).unwrap();
        assert_eq!(
            http,
            "203.0.113.9 - - [16/Dec/2026:10:00:00 +0000] \"GET /x HTTP/1.1\" 200 5 \"-\" \"t\"\n"
        );
        assert_eq!(
            fs::metadata(paths.spool("a1/a.test/http", false))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let state = load_state(&paths);
        assert_eq!(state.spools["a1/a.test/https"].bytes, http.len() as u64);
        assert_eq!(
            state.marks[&log.to_string_lossy().into_owned()].end,
            lines.len() as u64
        );
        // a gap in offsets is reported as log bytes never read, and a full spool drops lines
        let mut tee = Tee::load(&paths, true);
        tee.max_bytes = http.len() as u64;
        let more = edge("http", "/z");
        tee.ingest(
            log,
            "a1",
            "1:2",
            lines.len() as u64 + 10,
            10_000,
            more.as_bytes(),
        );
        tee.save().await.unwrap();
        let state = load_state(&paths);
        assert_eq!(state.spools["a1/a.test/http"].dropped, 1);
        assert_eq!(state.spools["a1/a.test/http"].lost_bytes, 10);
        // no engine installed: nothing is spooled
        let mut off = Tee::load(
            &StatsPaths {
                root: root.join("off"),
            },
            false,
        );
        off.ingest(log, "a1", "1:2", 0, 1, lines.as_bytes());
        off.save().await.unwrap();
        assert!(!root.join("off").exists());
    }

    #[tokio::test]
    async fn a_removed_account_leaves_no_statistics_and_another_keeps_its_own() {
        const GONE: &str = "11111111-1111-4111-8111-111111111111";
        const KEPT: &str = "22222222-2222-4222-8222-222222222222";
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let line = edge("http", "/x");
        let mut tee = Tee::load(&paths, true);
        for (id, user) in [(GONE, "alice"), (KEPT, "bob")] {
            let log = xpanel_os::account_logs::nginx_access_log(user, "a.test").unwrap();
            let size = line.len() as u64;
            tee.ingest(Path::new(&log), id, "1:2", 0, size, line.as_bytes());
            for file in [
                paths.reports(id),
                paths.conf_dir().join(user).join("http/awstats.a.test.conf"),
            ] {
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "{}").unwrap();
            }
        }
        tee.save().await.unwrap();
        let spool = |id: &str| paths.spool(&spool_key(id, "a.test", "http"), false);
        assert!(spool(GONE).exists() && spool(KEPT).exists());
        for _ in 0..2 {
            forget_account(&paths, GONE, "alice").await.unwrap();
        }
        assert!(!spool(GONE).exists() && spool(KEPT).exists());
        assert!(!paths.reports(GONE).exists() && paths.reports(KEPT).exists());
        assert!(!paths.conf_dir().join("alice").exists() && paths.conf_dir().join("bob").exists());
        let state = load_state(&paths);
        assert!(state.spools.keys().all(|k| k.starts_with(KEPT)));
        assert_eq!((state.spools.len(), state.marks.len()), (1, 1));
        assert!(forget_account(&paths, "../..", "alice").await.is_err());
    }

    #[tokio::test]
    async fn an_account_with_another_name_is_not_counted_again() {
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let line = edge("http", "/x");
        let log = |user| xpanel_os::account_logs::nginx_access_log(user, "a.test").unwrap();
        let mut tee = Tee::load(&paths, true);
        for (id, user) in [("a1", "alice"), ("b1", "alicebob")] {
            let size = line.len() as u64;
            tee.ingest(Path::new(&log(user)), id, "1:2", 0, size, line.as_bytes());
        }
        tee.save().await.unwrap();
        fs::create_dir_all(paths.conf_dir().join("alice")).unwrap();
        let before = load_state(&paths);
        for _ in 0..2 {
            rename_account(&paths, "alice", "zoe").await.unwrap();
            let marks = load_state(&paths).marks;
            assert_eq!(
                marks.keys().collect::<Vec<_>>(),
                [&log("alicebob"), &log("zoe")]
            );
        }
        assert!(!paths.conf_dir().join("alice").exists());
        rename_account(&paths, "zoe", "alice").await.unwrap();
        assert_eq!(load_state(&paths), before);
    }

    #[tokio::test]
    async fn a_run_feeds_each_engine_as_the_account_and_reads_its_report_back() {
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let log = Path::new("/var/log/nginx/xpanel/a.test.access.log");
        let line = edge("http", "/x");
        let mut tee = Tee::load(&paths, true);
        tee.ingest(log, "a1", "1:2", 0, line.len() as u64, line.as_bytes());
        tee.save().await.unwrap();
        let data = "BEGIN_GENERAL 2\nTotalVisits 3\nEND_GENERAL\nBEGIN_DAY 1\n20261216 1 2 300 3\nEND_DAY\n";
        let host = FakeHost {
            files: [(
                "/home/alice/tmp/awstats/awstats122026.a.test.txt".to_owned(),
                data.to_owned(),
            )]
            .into(),
            ..Default::default()
        };
        let snap = snapshot("active");
        let mut config = WebStatsConfig::default();
        config.policy.allow_include = true;
        let engines = Engines {
            awstats: Some(ws::AWSTATS_BINARIES[0].to_owned()),
            webalizer: Some(ws::WEBALIZER_BINARY.to_owned()),
        };
        let input = RunInput {
            snapshot: &snap,
            config: &config,
            engines: &engines,
            geoip_database: None,
            only: None,
            now: fixed_now,
        };
        run_once(&paths, &host, &input).await.unwrap();

        let calls = host.calls.lock().unwrap().clone();
        assert!(calls.iter().all(|(u, _)| u == "alice"));
        assert!(
            calls
                .iter()
                .any(|(_, a)| a == &["/usr/bin/mkdir", "-p", "--", "/home/alice/tmp/awstats"])
        );
        assert!(calls.iter().any(|(_, a)| a
            == &[
                "/usr/bin/touch",
                "--",
                "/home/alice/tmp/awstats/awstats.conf.include"
            ]));
        let conf_dir = root.join("conf/alice/http");
        assert!(calls.iter().any(|(_, a)| *a
            == ws::awstats_argv(
                ws::AWSTATS_BINARIES[0],
                "a.test",
                &conf_dir.to_string_lossy()
            )));
        assert!(calls.iter().any(|(_, a)| *a
            == ws::webalizer_argv(
                &root.join("conf/webalizer.conf").to_string_lossy(),
                "a.test",
                "/home/alice/tmp/webalizer/a.test"
            )));
        assert_eq!(
            host.fed.lock().unwrap().as_slice(),
            [line_text(&line), line_text(&line)]
        );
        let conf = fs::read_to_string(conf_dir.join("awstats.a.test.conf")).unwrap();
        assert!(
            conf.contains("DirData=\"/home/alice/tmp/awstats\"")
                && conf.contains("Include \"/home/alice/tmp/awstats/awstats.conf.include\"")
        );
        assert_eq!(
            fs::metadata(conf_dir.join("awstats.a.test.conf"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );

        // the batch is gone, the report kept the month, and the view shows both
        let state = load_state(&paths);
        assert!(state.batches.is_empty() && state.spools.is_empty());
        assert!(!paths.spool("a1/a.test/http", true).exists());
        let reports = read_reports(&paths, "a1").unwrap();
        let http = &reports.sites["a.test"]["http"];
        assert_eq!(http.awstats.as_ref().unwrap().state, "updated");
        assert_eq!(http.months["2026-12"].visits, 3);
        assert!(
            !reports.sites["a.test"].contains_key("https"),
            "no https lines, no run"
        );

        let view_on = |snapshot: &StateSnapshot, installed: &Engines| {
            account_view(
                &paths,
                &root,
                snapshot,
                &snapshot.accounts[0],
                installed,
                "site=a.test&scheme=http&month=2026-12",
                fixed_now(),
            )
        };
        let view = |snapshot: &StateSnapshot| view_on(snapshot, &engines);
        let both = view(&snap).unwrap();
        assert_eq!(both["report"]["visits"], 3);
        assert_eq!(
            both["choice"]["choosable"],
            json!(["analog", "awstats", "webalizer"])
        );

        // a host without Webalizer reports it absent and offers it to no one
        let no_webalizer = Engines {
            awstats: engines.awstats.clone(),
            webalizer: None,
        };
        let without = view_on(&snap, &no_webalizer).unwrap();
        assert_eq!(
            without["engines"]["webalizer"],
            json!({ "installed": false, "entitled": true })
        );
        assert_eq!(
            without["engines"]["analog"],
            json!({ "installed": true, "entitled": true })
        );
        assert_eq!(without["choice"]["choosable"], json!(["analog", "awstats"]));
        let mut restricted = snap.clone();
        restricted.feature_lists[0]
            .disabled
            .push("web-stats-awstats".to_owned());
        let only_webalizer = view(&restricted).unwrap();
        assert_eq!(only_webalizer["months"], json!([]));
        assert!(only_webalizer["report"].is_null());
        let scheme = &only_webalizer["sites"][0]["schemes"]["http"];
        assert!(scheme["awstats"].is_null());
        assert_eq!(scheme["webalizer"]["state"], "updated");
        assert!(
            !only_webalizer["choice"]["choosable"]
                .as_array()
                .unwrap()
                .contains(&json!("awstats"))
        );
        restricted.feature_lists.clear();
        assert_eq!(view(&restricted).unwrap_err().code, ErrorCode::Forbidden);
    }

    fn line_text(edge: &str) -> String {
        ws::to_combined(edge.trim_end().as_bytes()).unwrap().text
    }

    #[tokio::test]
    async fn a_failed_engine_keeps_its_batch_and_an_unselected_engine_never_sees_the_lines() {
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let line = edge("https", "/x");
        let mut tee = Tee::load(&paths, true);
        tee.ingest(
            Path::new("/l/a.test.access.log"),
            "a1",
            "1:2",
            0,
            line.len() as u64,
            line.as_bytes(),
        );
        tee.save().await.unwrap();
        let host = FakeHost {
            fail_feed: true,
            ..Default::default()
        };
        let snap = snapshot("active");
        let mut config = WebStatsConfig::default();
        config.choices.insert(
            "a1".into(),
            [("a.test".into(), vec!["awstats".into()])].into(),
        );
        let engines = Engines {
            awstats: Some(ws::AWSTATS_BINARIES[0].to_owned()),
            webalizer: None,
        };
        let input = RunInput {
            snapshot: &snap,
            config: &config,
            engines: &engines,
            geoip_database: None,
            only: None,
            now: fixed_now,
        };
        run_once(&paths, &host, &input).await.unwrap();
        let state = load_state(&paths);
        assert_eq!(state.batches["a1/a.test/https"].done, ["webalizer"]);
        assert!(paths.spool("a1/a.test/https", true).is_file());
        let r = &read_reports(&paths, "a1").unwrap().sites["a.test"]["https"];
        assert_eq!(r.awstats.as_ref().unwrap().state, "failed");
        assert_eq!(r.webalizer.as_ref().unwrap().state, "not-selected");
        // a suspended account keeps its lines and runs nothing
        let host = FakeHost::default();
        let snap = snapshot("suspended");
        let input = RunInput {
            snapshot: &snap,
            config: &config,
            engines: &engines,
            geoip_database: None,
            only: None,
            now: fixed_now,
        };
        run_once(&paths, &host, &input).await.unwrap();
        assert!(host.calls.lock().unwrap().is_empty());
        assert!(load_state(&paths).batches.contains_key("a1/a.test/https"));
    }

    #[tokio::test]
    async fn the_country_database_is_installed_only_after_its_metadata_checks() {
        let root = crate::test_dir::TestDir::new("xpanel-stats");
        let paths = StatsPaths {
            root: root.to_path_buf(),
        };
        let db = xpanel_os::geoip::fixtures::ipv4_database();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&db).unwrap();
        let now = fixed_now();
        let previous = month_of(now.replace_day(1).unwrap() - time::Duration::days(1));
        // this month is not published yet: last month's release is installed
        let host = FakeHost {
            downloads: [(geoip::geoip_url(&previous), gz.finish().unwrap())].into(),
            ..Default::default()
        };
        let status = refresh_geoip(&paths, &host, now).await.unwrap().unwrap();
        assert_eq!(status.month, previous);
        assert_eq!(fs::read(paths.geoip_database()).unwrap(), db);
        assert_eq!(
            fs::metadata(paths.geoip_database())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        // a damaged release keeps the installed copy
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(b"not a database").unwrap();
        let host = FakeHost {
            downloads: [(geoip::geoip_url(&month_of(now)), gz.finish().unwrap())].into(),
            ..Default::default()
        };
        assert!(refresh_geoip(&paths, &host, now).await.is_err());
        assert_eq!(geoip_status(&paths).unwrap().month, previous);
    }
}
