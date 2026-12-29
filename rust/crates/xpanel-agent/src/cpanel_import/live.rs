//! The in-place read: the import plan of one account from the live server, with no archive,
//! and what the in-place apply needs to adopt the account where it lies (`adopt`).
//!
//! The panel's records are laid out as its own backup lays them (`settings`) and read by the
//! reader of that backup: HestiaCP's, Plesk's and CyberPanel's by the stream script's settings
//! part, cPanel's, DirectAdmin's and those of a server with no panel here. The account's files are
//! walked where they lie, never through a link, and given to the reader as a backup's entries
//! would be; where the copy would write an entry otherwise, the read records an edit instead.
//! Databases are listed from the running server, never dumped. Nothing on the server changes:
//! the plan and the new bytes of rewritten files are written below the folder of `--out`, each
//! file mode 0600.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{self, Cursor, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat, readlinkat};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat, fstatat};
use serde_json::{Value, json};
use xpanel_core::validation::MAX_UPLOAD_MB;
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::inplace::model::{Host, Output, Panel};
use xpanel_lifecycle::inplace::panels::{mysql_program, panel_name};
use xpanel_lifecycle::safe_path;

use super::formats::{self, Entry, Origin, Source, Walk};
use super::{
    HomeEntry, Kind, Limits, ReadResult, ReadState, Rehomed, SqlRef, clip, invalid, is_domain,
    mail_route, maildir_on_disk, server_facts, source_php, unreadable, webmail,
};
use crate::cpanel_fetch::facts;
use crate::error::xpanel_err;
use crate::inplace_adopt;

/// The most entries one live account may hold; a backup's limit guards against a crafted
/// archive, which a server's own folders are not.
const MAX_LIVE_ENTRIES: u64 = 20_000_000;

/// The deepest a folder below a home may lie.
const MAX_DEPTH: usize = 256;

/// The most of a file read to compare what a reader made of it with what lies there.
const COMPARE_CAP: u64 = 16 * 1024 * 1024;

/// Text files below this size are searched for the old home's path when the home moves.
pub(super) const TEXT_CAP: u64 = 1024 * 1024;

/// The most text files named for a home path rewrite.
const MAX_TEXT_REWRITES: usize = 20_000;

/// The most of a record file read from the server.
const RECORD_CAP: u64 = super::META_CAP;

// --- The live tree --------------------------------------------------------------------------------

/// What becomes of an entry the panel's own backup leaves out: it moves to the trash, or stays
/// where it lies and is named. `Elsewhere` is walked under another folder of the tree, or one of the
/// archives that move to the account's backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Left {
    Trash(&'static str),
    Skip(&'static str),
    Elsewhere,
}

type LeftOut = Box<dyn Fn(&str) -> Option<Left>>;

/// One folder of the account on the server and the archive path its reader knows it by.
pub(super) struct Root {
    prefix: String,
    /// Absolute on the server.
    server: PathBuf,
    left: LeftOut,
}

impl Root {
    pub(super) fn new(prefix: impl Into<String>, server: impl Into<PathBuf>) -> Self {
        Self {
            prefix: prefix.into(),
            server: server.into(),
            left: Box::new(|_| None),
        }
    }

    fn leaving(mut self, left: impl Fn(&str) -> Option<Left> + 'static) -> Self {
        self.left = Box::new(left);
        self
    }
}

/// How an entry of the walk reaches the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Read,
    Refused(&'static str, &'static str),
    Left(Left),
}

/// One entry of the live tree.
pub(super) struct LiveEntry {
    /// Its archive path: the root's prefix and its path below the root.
    pub(super) entry: Entry,
    /// Its path below the root.
    pub(super) rel: String,
    pub(super) server: PathBuf,
    dev: u64,
    ino: u64,
    uid: u32,
    gid: u32,
    pub(super) state: State,
}

/// What the walk calls for each entry, with its body when the reader may read it.
pub(super) type Visit<'a> = dyn FnMut(&LiveEntry, Option<&mut dyn Read>) -> Result<()> + 'a;

/// The account as it lies on the server: its records in its backup's layout, its folders and
/// its databases.
pub(super) struct Tree {
    /// An uncompressed tar of the records.
    pub(super) settings: Vec<u8>,
    roots: Vec<Root>,
    databases: BTreeMap<String, Value>,
    /// `/` on a live server.
    root: PathBuf,
    /// Set when the reader reads the body of the entry it was given.
    touched: Arc<AtomicBool>,
}

impl Tree {
    fn host_path(&self, server: &Path) -> PathBuf {
        host_path(&self.root, server)
    }

    /// Calls `visit` for every entry below each root, a folder before what it holds and names
    /// in byte order, never through a link nor into another filesystem. An entry the walk does
    /// not give the reader comes without a body.
    pub(super) fn walk(&self, limits: Limits, visit: &mut Visit<'_>) -> Result<()> {
        let mut count = 0;
        let max = limits.max_entries.max(MAX_LIVE_ENTRIES);
        for root in &self.roots {
            let path = self.host_path(&root.server);
            let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
            let fd = match nix::fcntl::open(&path, flags, Mode::empty()) {
                Ok(fd) => fd,
                // A mail folder of a domain with no mailbox is not there.
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(unreadable(io::Error::from(e))),
            };
            let st = fstat(&fd).map_err(|e| unreadable(io::Error::from(e)))?;
            let mut at = Walking {
                tree: self,
                root,
                dev: st.st_dev,
                count: &mut count,
                max,
                visit,
            };
            at.folder(&fd, "", &root.server, 0)?;
        }
        Ok(())
    }

    /// Lists each database of the account in the state as an archive's dump would be.
    pub(super) fn lend_databases(&self, s: &mut ReadState) {
        for (db, facts) in &self.databases {
            let named = |key: &str| facts[key].as_array().is_some_and(|l| !l.is_empty());
            if ["views", "routines", "triggers", "events"]
                .iter()
                .any(|k| named(k))
            {
                s.warn(
                    "database-definers",
                    format!("{db}: its views, routines, triggers and events run as this database's own definer user here, not as the user the source names"),
                    None,
                );
            }
            if facts["newerCollations"] == true {
                s.warn(
                    "database-collations",
                    format!("{db}: it uses collations of a newer MariaDB or MySQL; where this server lacks one, the nearest it has is used"),
                    None,
                );
            }
            s.sql.insert(
                db.clone(),
                SqlRef {
                    archive_path: String::new(),
                    size: facts["bytes"].as_u64().unwrap_or(0),
                    sha256: String::new(),
                    events: named("events"),
                    live: Some(facts.clone()),
                },
            );
        }
    }
}

struct Walking<'w, 'v> {
    tree: &'w Tree,
    root: &'w Root,
    dev: u64,
    count: &'w mut u64,
    max: u64,
    visit: &'v mut Visit<'v>,
}

fn errno(e: Errno) -> xpanel_core::XpanelError {
    unreadable(io::Error::from(e))
}

impl Walking<'_, '_> {
    fn folder(&mut self, fd: &OwnedFd, rel: &str, server: &Path, depth: usize) -> Result<()> {
        let mut names: Vec<CString> = Vec::new();
        let mut dir = Dir::from_fd(fd.try_clone().map_err(unreadable)?).map_err(errno)?;
        for item in dir.iter() {
            let name = item.map_err(errno)?.file_name().to_owned();
            if !matches!(name.as_bytes(), b"." | b"..") {
                names.push(name);
            }
        }
        names.sort();
        for name in names {
            *self.count += 1;
            if *self.count > self.max {
                return Err(xpanel_err(
                    ErrorCode::LimitExceeded,
                    format!("the account holds more than {} entries", self.max),
                ));
            }
            self.entry(fd, &name, rel, server, depth)?;
        }
        Ok(())
    }

    fn entry(
        &mut self,
        fd: &OwnedFd,
        name: &CStr,
        rel: &str,
        server: &Path,
        depth: usize,
    ) -> Result<()> {
        let path = server.join(OsStr::from_bytes(name.to_bytes()));
        let st = match fstatat(fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            // Gone since the folder was listed.
            Err(Errno::ENOENT) => return Ok(()),
            Err(e) => return Err(errno(e)),
        };
        let shown = String::from_utf8_lossy(name.to_bytes()).replace(char::is_control, "?");
        let child = formats::join(rel, &shown);
        let plain =
            std::str::from_utf8(name.to_bytes()).is_ok_and(|n| !n.chars().any(char::is_control));
        let kind = match SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT {
            SFlag::S_IFDIR => Some(Kind::Dir),
            SFlag::S_IFREG => Some(Kind::File),
            SFlag::S_IFLNK => Some(Kind::Symlink),
            _ => None,
        };
        let state = if !plain {
            State::Refused(
                "control-chars",
                "the entry name has control characters or is not UTF-8",
            )
        } else if kind.is_none() {
            State::Refused("special-file", "device and FIFO entries are never imported")
        } else if let Some(left) = (self.root.left)(&child) {
            State::Left(left)
        } else if kind == Some(Kind::Dir) && st.st_dev != self.dev {
            State::Refused(
                "other-filesystem",
                "a folder of another filesystem is mounted here; it stays where it is",
            )
        } else if kind == Some(Kind::Dir) && depth + 1 > MAX_DEPTH {
            State::Refused("too-deep", "the folder lies too deep to be read")
        } else {
            State::Read
        };
        let link = match kind {
            Some(Kind::Symlink) if state == State::Read => Some(
                readlinkat(fd, name)
                    .map_err(errno)?
                    .to_string_lossy()
                    .into_owned(),
            ),
            _ => None,
        };
        let e = LiveEntry {
            entry: Entry {
                path: formats::join(&self.root.prefix, &child),
                kind: kind.unwrap_or(Kind::File),
                mode: st.st_mode & 0o7777,
                mtime: u64::try_from(st.st_mtime).unwrap_or(0),
                size: u64::try_from(st.st_size).unwrap_or(0),
                link,
            },
            rel: child.clone(),
            server: path.clone(),
            dev: st.st_dev,
            ino: st.st_ino,
            uid: st.st_uid,
            gid: st.st_gid,
            state,
        };
        if state != State::Read {
            return (self.visit)(&e, None);
        }
        self.tree.touched.store(false, Ordering::Relaxed);
        match e.entry.kind {
            Kind::File => {
                let mut body = Body {
                    dir: fd.as_fd(),
                    name,
                    st: &st,
                    file: None,
                    touched: &self.tree.touched,
                };
                (self.visit)(&e, Some(&mut body))
            }
            Kind::Dir => {
                (self.visit)(&e, Some(&mut io::empty()))?;
                let flags =
                    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
                let sub = match openat(fd, name, flags, Mode::empty()) {
                    Ok(sub) => sub,
                    Err(Errno::ENOENT) => return Ok(()),
                    Err(e) => return Err(errno(e)),
                };
                if !same_file(&fstat(&sub).map_err(errno)?, &st) {
                    return Err(invalid(format!(
                        "{} changed while it was read; read the account again",
                        clip(&path.to_string_lossy(), 200)
                    )));
                }
                self.folder(&sub, &child, &path, depth + 1)
            }
            _ => (self.visit)(&e, Some(&mut io::empty())),
        }
    }
}

fn same_file(a: &FileStat, b: &FileStat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

/// A file's body, opened when it is first read: the same file the walk found, never a link.
struct Body<'a> {
    dir: BorrowedFd<'a>,
    name: &'a CStr,
    st: &'a FileStat,
    file: Option<File>,
    touched: &'a AtomicBool,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.file.is_none() {
            self.touched.store(true, Ordering::Relaxed);
            self.file = Some(open_same(self.dir, self.name, self.st)?);
        }
        match &mut self.file {
            Some(f) => f.read(buf),
            None => Ok(0),
        }
    }
}

/// Opens `name` in `dir` for reading when it is still the regular file `st` describes.
fn open_same(dir: BorrowedFd<'_>, name: &CStr, st: &FileStat) -> io::Result<File> {
    let flags = OFlag::O_RDONLY
        | OFlag::O_NOFOLLOW
        | OFlag::O_CLOEXEC
        | OFlag::O_NOCTTY
        | OFlag::O_NONBLOCK;
    let fd = openat(dir, name, flags, Mode::empty())?;
    let now = fstat(&fd)?;
    let regular = SFlag::from_bits_truncate(now.st_mode) & SFlag::S_IFMT == SFlag::S_IFREG;
    if !regular || !same_file(&now, st) {
        return Err(io::Error::other("the file changed while it was read"));
    }
    Ok(File::from(fd))
}

fn host_path(root: &Path, server: &Path) -> PathBuf {
    root.join(server.strip_prefix("/").unwrap_or(server))
}

/// The regular file at the server path `server`, opened without following a link at its end.
fn open_file(root: &Path, server: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(host_path(root, server))
        .and_then(|f| {
            if f.metadata()?.is_file() {
                Ok(f)
            } else {
                Err(io::Error::other("not a regular file"))
            }
        })
}

/// A record file of the server, None when it is not there. One larger than `cap` is refused.
fn record(host: &dyn Host, server: &str, cap: u64) -> Result<Option<Vec<u8>>> {
    let f = match open_file(host.root(), Path::new(server)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(invalid(format!(
                "{} is not readable: {e}",
                clip(server, 200)
            )));
        }
    };
    let mut bytes = Vec::new();
    f.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > cap {
        return Err(invalid(format!(
            "{} is larger than a record file can be",
            clip(server, 200)
        )));
    }
    Ok(Some(bytes))
}

pub(super) fn record_text(host: &dyn Host, server: &str) -> Result<Option<String>> {
    Ok(record(host, server, RECORD_CAP)?.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// The names of a folder of the server; empty when it is not there.
pub(super) fn names(host: &dyn Host, server: &str) -> Vec<String> {
    let mut out: Vec<String> = safe_path::names(&host.path(Path::new(server)))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| name.into_string().ok())
        .collect();
    out.sort();
    out
}

/// `/etc/passwd` for one user: home, shell, uid and gid.
#[derive(Debug, Clone)]
pub(super) struct Login {
    pub(super) home: PathBuf,
    pub(super) shell: String,
    pub(super) uid: u32,
    pub(super) gid: u32,
}

pub(super) fn login(host: &dyn Host, user: &str) -> Result<Option<Login>> {
    find_login(host, |name, _| name == user)
}

/// The first login of `/etc/passwd` whose name and row `wanted` takes.
fn find_login(host: &dyn Host, wanted: impl Fn(&str, &Login) -> bool) -> Result<Option<Login>> {
    let text = record_text(host, "/etc/passwd")?.unwrap_or_default();
    Ok(text.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() < 7 {
            return None;
        }
        let login = Login {
            home: PathBuf::from(f[5]),
            shell: f[6].trim().to_owned(),
            uid: f[2].parse().ok()?,
            gid: f[3].parse().ok()?,
        };
        wanted(f[0], &login).then_some(login)
    }))
}

/// The stored hash of `user` in `/etc/shadow`, for the plan file only.
pub(super) fn shadow_hash(host: &dyn Host, user: &str) -> Result<Option<String>> {
    let text = record_text(host, "/etc/shadow")?.unwrap_or_default();
    Ok(text.lines().find_map(|line| {
        let mut f = line.split(':');
        (f.next() == Some(user))
            .then(|| f.next().map(str::to_owned))
            .flatten()
    }))
}

// --- Settings in a backup's layout ---------------------------------------------------------------

/// An in-memory tar of record files, each mode 0600.
pub(super) struct Settings {
    tar: tar::Builder<Vec<u8>>,
}

impl Settings {
    pub(super) fn new() -> Self {
        Self {
            tar: tar::Builder::new(Vec::new()),
        }
    }

    pub(super) fn add(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o600);
        h.set_size(bytes.len() as u64);
        h.set_entry_type(tar::EntryType::Regular);
        self.tar
            .append_data(&mut h, path, bytes)
            .map_err(super::io_err)
    }

    /// Adds the server's file `server` as `path` when it is there; true when it was.
    pub(super) fn copy(&mut self, host: &dyn Host, path: &str, server: &str) -> Result<bool> {
        match record(host, server, RECORD_CAP)? {
            Some(bytes) => self.add(path, &bytes).map(|()| true),
            None => Ok(false),
        }
    }

    pub(super) fn finish(self) -> Result<Vec<u8>> {
        self.tar.into_inner().map_err(super::io_err)
    }
}

/// What the read of one panel's account starts from.
pub(super) struct Layout {
    /// The reader that reads it; None for pkgacct's layout, which the cPanel reader reads.
    pub(super) reader: Option<Origin>,
    pub(super) settings: Vec<u8>,
    pub(super) roots: Vec<Root>,
    pub(super) home: PathBuf,
    pub(super) databases: Vec<String>,
    /// The database client this panel's databases answer.
    pub(super) client: Vec<String>,
    pub(super) certificates: Vec<PathBuf>,
    /// Where a copy of the account's backups and web logs may lie: `(folder, name test)`.
    pub(super) backups: Vec<(String, NameTest)>,
    pub(super) logs: Vec<(String, NameTest)>,
    /// Notices for the review that no record of the panel holds.
    pub(super) notices: Vec<(&'static str, String)>,
    /// For pkgacct's layout, what [`super::read_live`] takes as the server's own word.
    pub(super) server: Value,
}

pub(super) type NameTest = Box<dyn Fn(&str) -> bool>;

pub(super) fn starts(prefix: String) -> NameTest {
    Box::new(move |n: &str| n.starts_with(&prefix))
}

/// The client the panel's own tools reach MariaDB with, as root.
pub(super) fn client(host: &dyn Host, panel: Panel) -> Vec<String> {
    if panel == Panel::Plesk {
        return ["/usr/sbin/plesk", "db", "-N", "-B", "-e"]
            .map(str::to_owned)
            .to_vec();
    }
    let mut argv = vec![mysql_program(host)];
    // The client takes the file of settings as its first option only.
    argv.extend(xpanel_os::db::panel_sign_in(host.root()));
    argv.extend(["-N", "-B", "-e"].map(str::to_owned));
    argv
}

pub(super) fn sql(host: &dyn Host, client: &[String], statement: &str) -> Result<Vec<Vec<String>>> {
    let mut argv: Vec<&str> = client.iter().map(String::as_str).collect();
    argv.push(statement);
    let out = host
        .run(&argv, None)
        .map_err(|e| invalid(format!("the database server did not answer: {e}")))?;
    if !out.ok() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(invalid(format!(
            "the database server refused a query: {}",
            clip(why.lines().next().unwrap_or("no reason given"), 200)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\t').map(unbatch).collect())
        .collect())
}

/// One field as `mysql --batch` prints it, which escapes a backslash, tab, newline and NUL
/// (`csrc1\_shop` of `SHOW GRANTS` arrives as `csrc1\\_shop`).
fn unbatch(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut it = field.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `name` in an SQL string literal; every name this read puts in one is checked to need no
/// escaping.
fn literal(name: &str) -> Result<String> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        return Err(invalid(format!(
            "{} cannot be named in a query",
            clip(name, 80)
        )));
    }
    Ok(format!("'{name}'"))
}

/// The `LIKE` pattern of the names `<user>_<anything>`: `'user\_%'`, its underscore a literal one.
fn prefix_pattern(user: &str) -> Result<String> {
    literal(user)?;
    Ok(format!("'{user}\\_%'"))
}

/// What the running server says of one database: its tables, size, character set and the
/// objects that run as a definer.
fn database_facts(host: &dyn Host, client: &[String], db: &str) -> Result<Value> {
    let d = literal(db)?;
    let rows = sql(
        host,
        client,
        &format!(
            "SELECT 'schema', SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME, '' FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {d} \
             UNION ALL SELECT 'table', TABLE_NAME, COALESCE(TABLE_ROWS, 0), COALESCE(DATA_LENGTH, 0) + COALESCE(INDEX_LENGTH, 0), COALESCE(TABLE_COLLATION, '') FROM information_schema.TABLES WHERE TABLE_SCHEMA = {d} AND TABLE_TYPE = 'BASE TABLE' \
             UNION ALL SELECT 'view', TABLE_NAME, DEFINER, '', '' FROM information_schema.VIEWS WHERE TABLE_SCHEMA = {d} \
             UNION ALL SELECT 'routine', ROUTINE_NAME, DEFINER, ROUTINE_TYPE, '' FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {d} \
             UNION ALL SELECT 'trigger', TRIGGER_NAME, DEFINER, EVENT_OBJECT_TABLE, '' FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {d} \
             UNION ALL SELECT 'event', EVENT_NAME, DEFINER, STATUS, '' FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {d}"
        ),
    )?;
    let col = |r: &[String], i: usize| r.get(i).cloned().unwrap_or_default();
    let mut facts = json!({
        "engine": "mariadb", "charset": null, "collation": null, "tables": 0, "rowsEstimate": 0,
        "bytes": 0, "views": [], "routines": [], "triggers": [], "events": [], "newerCollations": false,
    });
    let (mut tables, mut rows_estimate, mut bytes) = (0u64, 0u64, 0u64);
    let mut newer = false;
    let mut found = false;
    for r in &rows {
        let num = |i: usize| col(r, i).parse::<u64>().unwrap_or(0);
        let kind = col(r, 0);
        let list = match kind.as_str() {
            "schema" => {
                found = true;
                facts["charset"] = json!(col(r, 2));
                facts["collation"] = json!(col(r, 3));
                newer |= newer_collation(&col(r, 3));
                continue;
            }
            "table" => {
                tables += 1;
                rows_estimate += num(2);
                bytes += num(3);
                newer |= newer_collation(&col(r, 4));
                continue;
            }
            "view" => "views",
            "routine" => "routines",
            "trigger" => "triggers",
            "event" => "events",
            _ => continue,
        };
        if let Some(items) = facts[list].as_array_mut()
            && items.len() < 1000
        {
            items.push(json!({ "name": clip(&col(r, 1), 64), "definer": clip(&col(r, 2), 200), "detail": clip(&col(r, 3), 64) }));
        }
    }
    if !found {
        return Err(invalid(format!(
            "the database server has no database {}",
            clip(db, 64)
        )));
    }
    facts["tables"] = json!(tables);
    facts["rowsEstimate"] = json!(rows_estimate);
    facts["bytes"] = json!(bytes);
    facts["newerCollations"] = json!(newer);
    Ok(facts)
}

fn newer_collation(name: &str) -> bool {
    name.contains("_uca1400_") || name.contains("_0900_")
}

/// The accounts of the database server named `<user>` or `<user>_<anything>`: `SHOW GRANTS` of
/// each, and their stored passwords as cPanel's `mysql.sql-auth.json` holds them. `named` are the
/// users the panel lists for the account, which need not begin with its name.
fn grants_of(
    host: &dyn Host,
    client: &[String],
    user: &str,
    named: &[String],
) -> Result<(String, String)> {
    let u = std::iter::once(user)
        .chain(named.iter().map(String::as_str))
        .map(literal)
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    let like = prefix_pattern(user)?;
    let accounts = sql(
        host,
        client,
        &format!(
            "SELECT User, Host, plugin, authentication_string FROM mysql.user WHERE User IN ({u}) OR User LIKE {like}"
        ),
    )?;
    let mut grants = String::new();
    let mut auth = serde_json::Map::new();
    for a in &accounts {
        let (Some(name), Some(at)) = (a.first(), a.get(1)) else {
            continue;
        };
        if literal(name).is_err()
            || !at
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.%:-".contains(&b))
        {
            continue;
        }
        for row in sql(host, client, &format!("SHOW GRANTS FOR '{name}'@'{at}'"))? {
            if let Some(g) = row.first() {
                grants.push_str(g);
                grants.push_str(";\n");
            }
        }
        let entry = auth.entry(name.clone()).or_insert_with(|| json!({}));
        entry[at] = json!({ "auth_plugin": a.get(2).cloned().unwrap_or_default(), "pass_hash": a.get(3).cloned().unwrap_or_default() });
    }
    Ok((grants, Value::Object(auth).to_string()))
}

/// The databases of the server named `<user>_<anything>`.
fn prefixed_databases(host: &dyn Host, client: &[String], user: &str) -> Result<Vec<String>> {
    let like = prefix_pattern(user)?;
    Ok(sql(
        host,
        client,
        &format!(
            "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE {like}"
        ),
    )?
    .into_iter()
    .filter_map(|r| r.into_iter().next())
    .collect())
}

/// cPanel: the account's records as pkgacct lays them out (`cpmove-<user>/`), its grants from
/// the running server, and its home where it lies.
fn cpanel(host: &dyn Host, user: &str) -> Result<Layout> {
    let top = format!("cpmove-{user}");
    let mut t = Settings::new();
    let cp_text = record_text(host, &format!("/var/cpanel/users/{user}"))?
        .ok_or_else(|| invalid(format!("cPanel has no account {}", clip(user, 64))))?;
    let cp = super::parse_cp_user_file(&cp_text);
    let mut cp_text = cp_text;
    if host
        .path(Path::new(&format!("/var/cpanel/suspended/{user}")))
        .exists()
        && !cp.contains_key("SUSPENDED")
    {
        cp_text.push_str("\nSUSPENDED=1\n");
    }
    t.add(&format!("{top}/cp/{user}"), cp_text.as_bytes())?;
    // The account's own disk limit in blocks of 1 KiB, or the package's, as pkgacct writes it in
    // megabytes.
    if let Some(blocks) = cp
        .get("DISK_BLOCK_LIMIT")
        .and_then(|b| b.parse::<u64>().ok())
        .filter(|b| *b > 0)
    {
        t.add(
            &format!("{top}/quota"),
            (blocks / 1024).to_string().as_bytes(),
        )?;
    } else if let Some(plan) = cp.get("PLAN").filter(|p| super::is_plan_name(p))
        && let Some(package) = record_text(host, &format!("/var/cpanel/packages/{plan}"))?
        && let Some(quota) = super::parse_cp_user_file(&package).get("QUOTA")
    {
        t.add(&format!("{top}/quota"), quota.as_bytes())?;
    }
    let userdata = format!("/var/cpanel/userdata/{user}");
    for name in names(host, &userdata) {
        let lower = name.to_ascii_lowercase();
        // `<record>.cache` is cPanel's own cache of a record, which pkgacct leaves out.
        if lower.ends_with(".cache") {
            continue;
        }
        if name == "main"
            || is_domain(&lower)
            // Either name of the record of `*.<domain>`, as the archive's reader takes it.
            || lower
                .strip_prefix("_wildcard_.")
                .or_else(|| lower.strip_prefix("*."))
                .is_some_and(is_domain)
        {
            t.copy(
                host,
                &format!("{top}/userdata/{name}"),
                &format!("{userdata}/{name}"),
            )?;
        }
    }
    let domains: Vec<String> = record_text(host, "/etc/userdomains")?
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (d, owner) = l.split_once(':')?;
            let d = d.trim().to_ascii_lowercase();
            (owner.trim() == user && is_domain(&d)).then_some(d)
        })
        .collect();
    let mut certificates = Vec::new();
    for d in &domains {
        t.copy(
            host,
            &format!("{top}/va/{d}"),
            &format!("/etc/valiases/{d}"),
        )?;
        t.copy(
            host,
            &format!("{top}/vad/{d}"),
            &format!("/etc/vdomainaliases/{d}"),
        )?;
        t.copy(
            host,
            &format!("{top}/vf/{d}"),
            &format!("/etc/vfilters/{d}"),
        )?;
        t.copy(
            host,
            &format!("{top}/dnszones/{d}.db"),
            &format!("/var/named/{d}.db"),
        )?;
        t.copy(
            host,
            &format!("{top}/domainkeys/private/{d}"),
            &format!("/var/cpanel/domain_keys/private/{d}"),
        )?;
        let pair = format!("/var/cpanel/ssl/apache_tls/{d}/combined");
        if t.copy(host, &format!("{top}/apache_tls/{d}"), &pair)? {
            certificates.push(PathBuf::from(pair));
        }
    }
    if let Some(hash) = shadow_hash(host, user)? {
        t.add(&format!("{top}/shadow"), hash.as_bytes())?;
    }
    let login = login(host, user)?
        .ok_or_else(|| invalid(format!("the system has no user {}", clip(user, 64))))?;
    t.add(&format!("{top}/shell"), login.shell.as_bytes())?;
    // The folder of Debian's cron, and that of the Red Hat family.
    for spool in ["/var/spool/cron/crontabs", "/var/spool/cron"] {
        if t.copy(
            host,
            &format!("{top}/cron/{user}"),
            &format!("{spool}/{user}"),
        )? {
            break;
        }
    }
    t.copy(
        host,
        &format!("{top}/proftpdpasswd"),
        &format!("/etc/proftpd/{user}"),
    )?;
    t.copy(host, &format!("{top}/meta/hostname"), "/etc/hostname")?;
    let client = client(host, Panel::Cpanel);
    let listed = cpanel_databases(host, user)?;
    let named = |engine: &str, what: &str| -> Vec<String> {
        listed[engine][what]
            .as_object()
            .map(|names| names.keys().cloned().collect())
            .unwrap_or_default()
    };
    let (grants, auth) = grants_of(host, &client, user, &named("MYSQL", "dbusers"))?;
    t.add(&format!("{top}/mysql.sql"), grants.as_bytes())?;
    t.add(&format!("{top}/mysql.sql-auth.json"), auth.as_bytes())?;
    let databases = if listed.is_null() {
        prefixed_databases(host, &client, user)?
    } else {
        named("MYSQL", "dbs")
    };
    for db in named("PGSQL", "dbs") {
        t.add(&format!("{top}/psql/{db}.tar"), b"")?;
    }
    for list in names_of_lists(host, &domains) {
        t.add(&format!("{top}/mm/{list}"), b"")?;
    }
    let server = cpanel_server(host, user, &domains)?;
    // pkgacct's own archive beside the homes, and the backups cPanel writes into the home.
    let packed = format!("cpmove-{user}.tar.gz");
    let in_home = format!("_{user}.tar.gz");
    let mut backups: Vec<(String, NameTest)> = vec![
        ("/home".into(), Box::new(move |n: &str| n == packed)),
        (
            login.home.to_string_lossy().into_owned(),
            Box::new(move |n: &str| n.starts_with("backup-") && n.ends_with(&in_home)),
        ),
    ];
    let backup_dir = record_text(host, "/var/cpanel/backups/config")?
        .and_then(|t| {
            let dir = t.lines().find_map(|l| l.strip_prefix("BACKUPDIR:"))?;
            let dir = dir.trim().trim_matches(['"', '\'']).trim_end_matches('/');
            dir.starts_with('/').then(|| dir.to_owned())
        })
        .unwrap_or_else(|| "/backup".to_owned());
    for day in names(host, &backup_dir) {
        let user = user.to_owned();
        backups.push((
            format!("{backup_dir}/{day}/accounts"),
            Box::new(move |n: &str| n == user || n.starts_with(&format!("{user}."))) as NameTest,
        ));
    }
    let logs = ["/usr/local/apache/domlogs", "/etc/apache2/logs/domlogs"]
        .into_iter()
        .flat_map(|dir| {
            domains
                .iter()
                .map(move |d| (dir.to_owned(), starts(d.clone())))
        })
        .collect();
    Ok(Layout {
        reader: None,
        settings: t.finish()?,
        roots: vec![Root::new(format!("{top}/homedir"), &login.home)],
        home: login.home,
        databases,
        client,
        certificates,
        backups,
        logs,
        notices: Vec::new(),
        server,
    })
}

/// What cPanel lists for the account in `/var/cpanel/databases/<user>.json`, or null where the
/// file is not there.
fn cpanel_databases(host: &dyn Host, user: &str) -> Result<Value> {
    let Some(text) = record_text(host, &format!("/var/cpanel/databases/{user}.json"))? else {
        return Ok(Value::Null);
    };
    serde_json::from_str(&text)
        .map_err(|e| invalid(format!("the database list of {user} is not readable: {e}")))
}

/// The Mailman lists on `domains`, which Mailman keeps as `<list>_<domain>`.
fn names_of_lists(host: &dyn Host, domains: &[String]) -> Vec<String> {
    names(host, "/usr/local/cpanel/3rdparty/mailman/lists")
        .into_iter()
        .filter(|n| {
            n.rsplit_once('_')
                .is_some_and(|(_, d)| domains.iter().any(|own| own == d))
        })
        .collect()
}

/// What the server says of the account outside its records, for [`super::read_live`].
fn cpanel_server(host: &dyn Host, user: &str, domains: &[String]) -> Result<Value> {
    use crate::cpanel_fetch::{NGINX_USER_DIR, WEB_USERDATA_DIR, own_web_files};
    let text = |path: &str| record_text(host, path).map(Option::unwrap_or_default);
    let selector = host.path(Path::new(super::source_php::SELECTOR)).exists();
    let php = format!(
        "{}\n{}\n{}\n{}",
        text("/etc/cpanel/ea4/php.conf")?,
        text("/etc/cl.selector/selector.conf")?,
        text("/etc/cl.selector/defaults.cfg")?,
        if selector {
            super::source_php::SELECTOR
        } else {
            ""
        }
    );
    let of = |list: &str| -> Result<Vec<String>> {
        Ok(text(list)?
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|d| domains.contains(d))
            .collect())
    };
    let mut folders = vec![format!("{NGINX_USER_DIR}/{user}")];
    for scheme in names(host, WEB_USERDATA_DIR) {
        for version in names(host, &format!("{WEB_USERDATA_DIR}/{scheme}")) {
            folders.push(format!("{WEB_USERDATA_DIR}/{scheme}/{version}/{user}"));
        }
    }
    let mut found = String::new();
    for own in folders {
        for name in names(host, &own) {
            let below = names(host, &format!("{own}/{name}"));
            let files = below.iter().map(|n| format!("{own}/{name}/{n}"));
            for file in files.chain([format!("{own}/{name}")]) {
                if file.ends_with(".conf") {
                    found.push_str(&file);
                    found.push('\n');
                }
            }
        }
    }
    Ok(json!({
        "php": super::source_php::server_versions(&php),
        "mail": super::mail_route::routes(
            &of(super::mail_route::REMOTE_LIST)?,
            &of(super::mail_route::BACKUP_LIST)?,
        ),
        "webFiles": own_web_files(&found, user),
    }))
}

/// Where DirectAdmin's own program and settings are; the program has this folder built in.
const DIRECTADMIN: &str = "/usr/local/directadmin";

/// DirectAdmin's settings: its file holds the changed ones, its program prints the defaults too.
fn da_settings(host: &dyn Host) -> Result<BTreeMap<String, String>> {
    let file = format!("{DIRECTADMIN}/conf/directadmin.conf");
    let mut set = formats::key_values(&record_text(host, &file)?.unwrap_or_default());
    let program = format!("{DIRECTADMIN}/directadmin");
    if let Ok(out) = host.run(&[&program, "c"], None)
        && out.ok()
    {
        set.extend(formats::key_values(&String::from_utf8_lossy(&out.stdout)));
    }
    Ok(set)
}

/// DirectAdmin: the account's records as its user backup lays them out (`backup/`), from the
/// folders its settings name, and what the server knows beside them (`backup/server/`); its home
/// where it lies.
fn directadmin(host: &dyn Host, user: &str) -> Result<Layout> {
    let set = da_settings(host)?;
    // A folder of the settings, `./` being DirectAdmin's own.
    let folder = |key: &str, usual: &str| {
        let named = set.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
        let named = named.unwrap_or(usual).trim_end_matches('/');
        match named.strip_prefix("./") {
            Some(own) => format!("{DIRECTADMIN}/{own}"),
            None => named.to_owned(),
        }
    };
    let data = format!("{}/{user}", folder("usersdir", "./data/users"));
    let mut t = Settings::new();
    let Some(conf) = record_text(host, &format!("{data}/user.conf"))? else {
        return Err(invalid(format!(
            "DirectAdmin has no account {}",
            clip(user, 64)
        )));
    };
    t.add("backup/user.conf", conf.as_bytes())?;
    let admins = da_admins(host, &folder("admindir", "./data/admin"))?;
    t.add("backup/server/admin.list", admins.as_bytes())?;
    let login = login(host, user)?
        .ok_or_else(|| invalid(format!("the system has no user {}", clip(user, 64))))?;
    let home = login.home.clone();
    t.add(
        "backup/server/passwd",
        format!(
            "{user}:x:{}:{}::{}:{}\n",
            login.uid,
            login.gid,
            home.display(),
            login.shell
        )
        .as_bytes(),
    )?;
    for file in super::directadmin::GENERATED {
        if let Some(text) = record(host, &format!("{data}/{file}"), super::GRANTS_CAP)? {
            t.add(&format!("backup/server/{file}"), &text)?;
        }
    }
    for file in names(host, &format!("{data}/php")) {
        if file.starts_with("php-fpm") && file.ends_with(".conf") {
            t.copy(
                host,
                &format!("backup/server/{file}"),
                &format!("{data}/php/{file}"),
            )?;
        }
    }
    let options = format!("{DIRECTADMIN}/custombuild/options.conf");
    t.copy(host, "backup/server/options.conf", &options)?;
    if let Some(selector) = set.get("dkim_selector") {
        t.add("backup/server/dkim_selector", selector.as_bytes())?;
    }
    t.copy(host, "backup/crontab.conf", &format!("{data}/crontab.conf"))?;
    if let Some(hash) = shadow_hash(host, user)? {
        t.add("backup/.shadow", hash.as_bytes())?;
    }
    // ProFTPD reads this file, and DirectAdmin makes Pure-FTPd's own database of it.
    let ftp = record_text(host, "/etc/proftpd.passwd")?.unwrap_or_default();
    let zones_dir = folder("nameddir", "/var/named");
    let mail_dir = folder("emailvirtual", "/etc/virtual");
    let local_mail: Option<BTreeSet<String>> = record_text(host, &format!("{mail_dir}/domains"))?
        .map(|t| {
            t.lines()
                .map(|l| l.trim().to_ascii_lowercase())
                .filter(|l| !l.is_empty())
                .collect()
        });
    let domains: Vec<String> = record_text(host, &format!("{data}/domains.list"))?
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|d| is_domain(d))
        .collect();
    let own_files = names(host, &format!("{data}/domains"));
    let mut certificates = Vec::new();
    for d in &domains {
        let own = format!("{data}/domains/{d}");
        if let Some(mut conf) = record_text(host, &format!("{own}.conf"))? {
            // The line DirectAdmin's backup adds: whether this server takes the domain's mail.
            if let Some(local) = &local_mail {
                let here = u8::from(local.contains(d));
                conf.push_str(&format!("\nlocal_domain={here}\n"));
            }
            t.add(&format!("backup/{d}/domain.conf"), conf.as_bytes())?;
        }
        let custom = own_files
            .iter()
            .filter_map(|n| n.strip_prefix(&format!("{d}.")))
            .filter(|n| n.starts_with("cust_"));
        let kept = [
            "subdomains.docroot.override",
            "php.ini",
            "ip_list",
            "key",
            "cacert",
        ];
        for f in kept.into_iter().chain(custom) {
            t.copy(
                host,
                &format!("backup/{d}/domain.{f}"),
                &format!("{own}.{f}"),
            )?;
        }
        t.copy(
            host,
            &format!("backup/{d}/subdomain.list"),
            &format!("{own}.subdomains"),
        )?;
        let pointers = record_text(host, &format!("{own}.pointers"))?.unwrap_or_default();
        t.add(&format!("backup/{d}/domain.pointers"), pointers.as_bytes())?;
        let zones = pointers
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(name, _)| name.trim().to_ascii_lowercase());
        for zone in zones.filter(|z| is_domain(z)).chain([d.clone()]) {
            t.copy(
                host,
                &format!("backup/{d}/{zone}.db"),
                &format!("{zones_dir}/{zone}.db"),
            )?;
        }
        t.add(
            &format!("backup/{d}/ftp.passwd"),
            da_ftp_logins(&ftp, user, d).as_bytes(),
        )?;
        if t.copy(
            host,
            &format!("backup/{d}/domain.cert"),
            &format!("{own}.cert"),
        )? {
            certificates.push(PathBuf::from(format!("{own}.cert")));
        }
        // DirectAdmin renames the mail folder of a domain it suspended.
        let mail = [format!("{mail_dir}/{d}"), format!("{mail_dir}/{d}_off")]
            .into_iter()
            .find(|dir| host.path(Path::new(dir)).is_dir())
            .unwrap_or_else(|| format!("{mail_dir}/{d}"));
        let in_folder = |folder: &str, wanted: &dyn Fn(&str) -> bool| -> Vec<String> {
            names(host, &format!("{mail}/{folder}"))
                .into_iter()
                .filter(|n| wanted(n))
                .map(|n| format!("{folder}/{n}"))
                .filter(|f| {
                    std::fs::symlink_metadata(host.path(Path::new(&format!("{mail}/{f}"))))
                        .is_ok_and(|m| m.is_file())
                })
                .collect()
        };
        let replies = in_folder("reply", &|n| {
            super::directadmin::REPLY_FILES
                .iter()
                .any(|end| n.ends_with(end))
        });
        let lists = in_folder("majordomo/lists", &|_| true);
        let files = [
            "passwd",
            "aliases",
            "quota",
            "autoresponder.conf",
            "vacation.conf",
            "dkim.private.key",
            "dkim.public.key",
        ];
        for f in files
            .map(str::to_owned)
            .into_iter()
            .chain(replies)
            .chain(lists)
        {
            t.copy(
                host,
                &format!("backup/{d}/email/{f}"),
                &format!("{mail}/{f}"),
            )?;
        }
        // A backup keeps the filters with the address for everyone else.
        t.copy(
            host,
            &format!("backup/{d}/email/email.conf"),
            &format!("{mail}/filter.conf"),
        )?;
    }
    let mut client = client(host, Panel::Directadmin);
    let own_login = format!("{DIRECTADMIN}/conf/my.cnf");
    if host.path(Path::new(&own_login)).exists() {
        client.insert(1, format!("--defaults-extra-file={own_login}"));
    }
    let databases = prefixed_databases(host, &client, user)?;
    for db in &databases {
        t.add(
            &format!("backup/{db}.conf"),
            da_database_conf(host, &client, db)?.as_bytes(),
        )?;
    }
    let mut notices = Vec::new();
    let other = da_other_databases(host, &client, user)?;
    if !other.is_empty() {
        notices.push((
            "databases-unassigned",
            format!("the account's database users may also use these databases, whose names are not the account's; move each one that belongs to its sites by hand: {}", clip(&other.join(", "), 400)),
        ));
    }
    let rest = Root::new("home", &home).leaving(|rel| {
        matches!(rel.split('/').next(), Some("domains" | "imap")).then_some(Left::Elsewhere)
    });
    let logs = [
        folder("apachelogdir", "/var/log/httpd/domains"),
        folder("nginxlogdir", "/var/log/nginx/domains"),
    ]
    .iter()
    .flat_map(|dir| {
        domains
            .iter()
            .map(|d| (dir.clone(), starts(format!("{d}."))))
    })
    .collect();
    let mut backups: Vec<(String, NameTest)> = vec![(
        home.join("backups").to_string_lossy().into_owned(),
        Box::new(|_: &str| true) as NameTest,
    )];
    for dir in da_backup_folders(host, &folder("admindir", "./data/admin"))? {
        let owner = user.to_owned();
        backups.push((
            dir,
            Box::new(move |n: &str| n.contains(&format!(".{owner}.tar"))) as NameTest,
        ));
    }
    Ok(Layout {
        reader: Some(Origin::DirectAdmin),
        settings: t.finish()?,
        roots: vec![
            Root::new("domains", home.join("domains")),
            Root::new("imap", home.join("imap")),
            rest,
        ],
        home,
        databases,
        client,
        certificates,
        backups,
        logs,
        notices,
        server: Value::Null,
    })
}

/// The databases outside the account's own prefix that its database users are granted.
fn da_other_databases(host: &dyn Host, client: &[String], user: &str) -> Result<Vec<String>> {
    let own = format!("{user}_");
    let rows = sql(
        host,
        client,
        &format!(
            "SELECT DISTINCT REPLACE(Db, CHAR(92), '') FROM mysql.db WHERE User = {} OR User LIKE {}",
            literal(user)?,
            prefix_pattern(user)?
        ),
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.into_iter().next())
        .filter(|db| !db.starts_with(&own) && !db.contains('%'))
        .collect())
}

/// The names of DirectAdmin's administrators, one on each line.
fn da_admins(host: &dyn Host, admin: &str) -> Result<String> {
    Ok(record_text(host, &format!("{admin}/admin.list"))?.unwrap_or_else(|| "admin".to_owned()))
}

/// Where the administrators keep the backups they make of accounts: the folders of their scheduled
/// backups, and the usual ones in their homes.
fn da_backup_folders(host: &dyn Host, admin: &str) -> Result<BTreeSet<String>> {
    let mut out: BTreeSet<String> = record_text(host, &format!("{admin}/backup_crons.list"))?
        .unwrap_or_default()
        .lines()
        .flat_map(|l| {
            url::form_urlencoded::parse(l.as_bytes())
                .into_owned()
                .collect::<Vec<_>>()
        })
        .filter(|(name, dir)| name == "local_path" && dir.starts_with('/'))
        .map(|(_, dir)| dir.trim_end_matches('/').to_owned())
        .collect();
    for name in da_admins(host, admin)?
        .lines()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        let home = login(host, name)?.map_or_else(|| Path::new("/home").join(name), |l| l.home);
        for folder in ["admin_backups", "user_backups"] {
            out.insert(home.join(folder).to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

/// The logins of account `user` and of its domain `d` in ProFTPD's
/// `<login>:<hash>:<uid>:<gid>:<type>:<folder>:<shell>` lines, as a backup's `ftp.passwd` writes
/// them.
fn da_ftp_logins(passwd: &str, user: &str, d: &str) -> String {
    let own = format!("@{d}");
    passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .filter(|f| f.len() >= 6 && (f[0] == user || f[0].ends_with(&own)))
        .map(|f| {
            let fields = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("passwd", f[1])
                .append_pair("path", f[5])
                .finish();
            format!("{}={fields}\n", f[0])
        })
        .collect()
}

/// A database's `backup/<db>.conf` as DirectAdmin writes it: its hosts and each user's grants
/// with its stored password.
fn da_database_conf(host: &dyn Host, client: &[String], db: &str) -> Result<String> {
    const PRIVILEGES: [&str; 19] = [
        "Select",
        "Insert",
        "Update",
        "Delete",
        "Create",
        "Drop",
        "Grant",
        "References",
        "Index",
        "Alter",
        "Create_tmp_table",
        "Lock_tables",
        "Create_view",
        "Show_view",
        "Create_routine",
        "Alter_routine",
        "Execute",
        "Event",
        "Trigger",
    ];
    let d = literal(db)?;
    let columns: Vec<String> = PRIVILEGES.iter().map(|p| format!("d.{p}_priv")).collect();
    let rows = sql(
        host,
        client,
        &format!(
            "SELECT d.User, d.Host, u.authentication_string, {} FROM mysql.db d JOIN mysql.user u ON u.User = d.User AND u.Host = d.Host WHERE REPLACE(d.Db, CHAR(92), '') = {d}",
            columns.join(", ")
        ),
    )?;
    let mut hosts = BTreeSet::new();
    let mut out = String::new();
    for r in &rows {
        let (Some(user), Some(at)) = (r.first(), r.get(1)) else {
            continue;
        };
        if literal(user).is_err() {
            continue;
        }
        hosts.insert(at.clone());
        let mut fields: Vec<String> = PRIVILEGES
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let on = r.get(3 + i).is_some_and(|v| v == "Y");
                format!(
                    "{}_priv={}",
                    p.to_ascii_lowercase(),
                    if on { "Y" } else { "N" }
                )
            })
            .collect();
        let hash = r.get(2).cloned().unwrap_or_default();
        fields.push(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("passwd", &hash)
                .finish(),
        );
        out.push_str(&format!("{user}={}\n", fields.join("&")));
    }
    for (i, at) in hosts.iter().enumerate() {
        out.push_str(&format!("accesshosts={i}={at}\n"));
    }
    Ok(out)
}

/// A private folder below the plan's folder that is removed with what it holds when it goes.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// HestiaCP, Plesk, CyberPanel and aaPanel: the records by the stream script's settings part, run on this
/// server with its scratch folder below `folder`; the content where the stream would take it.
fn streamed(host: &dyn Host, panel: Panel, account: &str, folder: &Path) -> Result<Layout> {
    let name = match panel {
        Panel::Hestia => "hestia",
        Panel::Plesk => "plesk",
        Panel::Aapanel => "aapanel",
        _ => "cyberpanel",
    };
    let scratch = Scratch(folder.join(format!("stream-{}", uuid::Uuid::new_v4().simple())));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch.0)
        .map_err(super::io_err)?;
    // The script runs on the server: its folder is the server's path of the scratch folder.
    let dir = Path::new("/").join(scratch.0.strip_prefix(host.root()).unwrap_or(&scratch.0));
    let dir_text = dir.to_string_lossy().into_owned();
    let out: Output = host
        .run(
            &[
                "/bin/bash",
                "-s",
                "--",
                name,
                account,
                &dir_text,
                "settings",
            ],
            Some(crate::cpanel_fetch::panel_stream_script().as_bytes()),
        )
        .map_err(|e| invalid(format!("the panel's records were not read: {e}")))?;
    if !out.ok() {
        let log = std::fs::read_to_string(scratch.0.join("log")).unwrap_or_default();
        return Err(invalid(format!(
            "the panel's records were not read: {}",
            clip(log.lines().last().unwrap_or("the script failed"), 300)
        )));
    }
    let mut settings = Vec::new();
    formats::unpacked(Cursor::new(out.stdout))?
        .read_to_end(&mut settings)
        .map_err(unreadable)?;
    let listed = |file: &str, sep: u8| -> Vec<String> {
        std::fs::read(scratch.0.join(file))
            .unwrap_or_default()
            .split(|b| *b == sep)
            .filter_map(|l| std::str::from_utf8(l).ok())
            .map(|l| l.trim_end_matches('\n').to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    };
    let databases: Vec<String> = listed("databases", b'\n')
        .into_iter()
        .filter(|d| formats::is_db_name(d))
        .collect();
    let mut certificates = Vec::new();
    let layout = match panel {
        Panel::Hestia => {
            let login = login(host, account)?
                .ok_or_else(|| invalid(format!("the system has no user {}", clip(account, 64))))?;
            let base = hestia_base(host)?;
            let data = format!("{base}/data/users/{account}");
            for f in names(host, &format!("{data}/ssl")) {
                if f.ends_with(".crt") {
                    certificates.push(PathBuf::from(format!("{data}/ssl/{f}")));
                }
            }
            let home = login.home.clone();
            let root = Root::new("home", &home).leaving(|rel| {
                let seg: Vec<&str> = rel.split('/').collect();
                match seg.as_slice() {
                    ["conf", ..] => Some(Left::Trash("panel-configuration")),
                    ["tmp", ..] => Some(Left::Trash("scratch-folder")),
                    ["web", _, "logs", _, ..] => Some(Left::Skip("web-log")),
                    _ => None,
                }
            });
            let site_logs = |dir: &str| {
                let dir = dir.to_owned();
                hestia_domains(&settings)
                    .into_iter()
                    .map(move |d| (dir.clone(), starts(format!("{d}."))))
            };
            let user = account.to_owned();
            Layout {
                reader: Some(Origin::Hestia),
                roots: vec![root],
                home,
                databases,
                client: client(host, panel),
                certificates,
                // HestiaCP writes `<user>.<date>.tar` there, beside its `<user>.log`.
                backups: vec![(
                    hestia_backups(host, &base)?,
                    Box::new(move |n: &str| {
                        n.starts_with(&format!("{user}.")) && n.ends_with(".tar")
                    }) as NameTest,
                )],
                logs: site_logs("/var/log/apache2/domains")
                    .chain(site_logs("/var/log/nginx/domains"))
                    .collect(),
                settings,
                notices: Vec::new(),
                server: Value::Null,
            }
        }
        Panel::Plesk => {
            let members = listed("members", 0);
            let conf = record_text(host, "/etc/psa/psa.conf")?.unwrap_or_default();
            let psa = |key: &str, usual: &str| {
                let mut lines = conf
                    .lines()
                    .map(|l| l.split_whitespace().collect::<Vec<_>>());
                let set = lines.find(|words| words.len() > 1 && words[0] == key);
                let folder = set.map_or(usual, |words| words[1]);
                folder.trim_end_matches('/').to_owned()
            };
            let vhosts = psa("HTTPD_VHOSTS_D", "/var/www/vhosts");
            // The script names the folder a link in its place leads to last.
            let home = listed("vhost", b'\n')
                .pop()
                .map_or_else(|| Path::new(&vhosts).join(account), PathBuf::from);
            let top: BTreeSet<String> = members
                .iter()
                .filter_map(|m| {
                    Path::new("/")
                        .join(m)
                        .strip_prefix(&home)
                        .ok()
                        .and_then(|r| {
                            r.components()
                                .next()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        })
                })
                .collect();
            let mail: Vec<(String, PathBuf)> = members
                .iter()
                .filter_map(|m| {
                    // Every member outside the folder is the mail of a domain.
                    let d = Path::new("/").join(m);
                    let domain = d.file_name()?.to_str()?.to_owned();
                    (!d.starts_with(&home) && is_domain(&domain)).then_some((domain, d))
                })
                .collect();
            let mut roots = vec![Root::new("home", &home).leaving(move |rel| {
                let first = rel.split('/').next().unwrap_or(rel);
                if first == "logs" {
                    Some(Left::Skip("web-log"))
                } else if !top.contains(first) {
                    Some(Left::Trash("not-the-subscription-user"))
                } else {
                    None
                }
            })];
            let mut domains: BTreeSet<String> = mail.iter().map(|(d, _)| d.clone()).collect();
            domains.insert(account.to_owned());
            for (d, dir) in mail {
                roots.push(Root::new(format!("mail/{d}"), dir));
            }
            let site = account.to_owned();
            Layout {
                reader: Some(Origin::Plesk),
                roots,
                home,
                databases,
                client: client(host, panel),
                certificates,
                backups: vec![(
                    format!("{}/domains", psa("DUMP_D", "/var/lib/psa/dumps")),
                    Box::new(move |n: &str| n == site) as NameTest,
                )],
                logs: domains
                    .into_iter()
                    .map(|d| {
                        (
                            format!("{vhosts}/system/{d}/logs"),
                            Box::new(|_: &str| true) as NameTest,
                        )
                    })
                    .collect(),
                settings,
                notices: Vec::new(),
                server: Value::Null,
            }
        }
        Panel::Aapanel => {
            // Named as the archive of a stream names it, without the first slash.
            let home = (listed("folder", b'\n').pop())
                .map(|f| Path::new("/").join(f))
                .ok_or_else(|| invalid("the panel's records name no folder of the site"))?;
            let folder = format!("/www/server/panel/vhost/cert/{account}");
            certificates.extend(
                (names(host, &folder).iter())
                    .filter(|n| n.as_str() == "fullchain.pem")
                    .map(|n| Path::new(&folder).join(n)),
            );
            let site = account.to_owned();
            let log = account.to_owned();
            let mail: Vec<(String, PathBuf)> = (listed("mail", b'\n').iter())
                .filter_map(|line| line.split_once('\t'))
                .filter(|(d, _)| is_domain(d))
                .map(|(d, folder)| (d.to_owned(), Path::new("/").join(folder)))
                .collect();
            let mut roots = Vec::new();
            // A mail domain without a site has no other folder than that of its mail.
            if !mail.iter().any(|(_, folder)| *folder == home) {
                roots.push(Root::new("home", &home));
            }
            roots.extend((mail.iter()).map(|(d, folder)| Root::new(format!("mail/{d}"), folder)));
            Layout {
                reader: Some(Origin::AaPanel),
                roots,
                home,
                databases,
                client: client(host, panel),
                certificates,
                backups: vec![(
                    "/www/backup/site".to_owned(),
                    Box::new(move |n: &str| n == site) as NameTest,
                )],
                logs: vec![(
                    "/www/wwwlogs".to_owned(),
                    Box::new(move |n: &str| {
                        n.strip_prefix(log.as_str()).is_some_and(|end| {
                            matches!(end, "-access_log" | "-error_log" | ".log" | ".error.log")
                        })
                    }) as NameTest,
                )],
                settings,
                notices: Vec::new(),
                server: Value::Null,
            }
        }
        _ => {
            // What the panel wrote into the home for itself: `<folder>`, or `<folder>/<name>` beside
            // the customer's own files.
            let excluded: Rc<BTreeSet<String>> =
                Rc::new(listed("excluded", b'\n').into_iter().collect());
            let written = |folder: &'static str, end: &'static str| {
                let excluded = Rc::clone(&excluded);
                Box::new(move |n: &str| {
                    let own =
                        excluded.contains(folder) || excluded.contains(&format!("{folder}/{n}"));
                    own && n.ends_with(end)
                }) as NameTest
            };
            let (archives, web_logs) = (written("backup", ".tar.gz"), written("logs", ""));
            let boxes = listed("childmail", b'\n');
            let boxes: Vec<(&str, &str)> =
                boxes.iter().filter_map(|l| l.split_once('\t')).collect();
            let main = boxes.iter().find(|(d, _)| *d == account);
            let main = main.map_or_else(
                || Path::new("/home/vmail").join(account),
                |(_, folder)| PathBuf::from(folder),
            );
            let home = Path::new("/home").join(account);
            // A home on another disk is a link in /home, which only root can write.
            let home = std::fs::read_link(host.path(&home))
                .ok()
                .filter(|to| to.is_absolute())
                .unwrap_or(home);
            certificates.extend(listed("certificates", b'\n').iter().map(PathBuf::from));
            let mut roots = vec![
                Root::new("public_html", &home).leaving(move |rel| {
                    excluded.contains(rel).then(|| match rel.split_once('/') {
                        Some(("logs", _)) => Left::Skip("web-log"),
                        None if rel == "logs" => Left::Skip("web-log"),
                        Some(("backup", name)) if name.ends_with(".tar.gz") => Left::Elsewhere,
                        _ => Left::Trash("source-excluded"),
                    })
                }),
                Root::new("vmail", main),
            ];
            for (d, folder) in boxes.iter().filter(|(d, _)| is_domain(d) && *d != account) {
                roots.push(Root::new(format!("child-vmail/{d}"), folder));
            }
            let site = account.to_owned();
            Layout {
                reader: Some(Origin::CyberPanel),
                roots,
                home: home.clone(),
                databases,
                client: client(host, panel),
                certificates,
                backups: vec![
                    (home.join("backup").to_string_lossy().into_owned(), archives),
                    (
                        "/home/backup".into(),
                        Box::new(move |n: &str| n == site) as NameTest,
                    ),
                ],
                logs: vec![(home.join("logs").to_string_lossy().into_owned(), web_logs)],
                settings,
                notices: Vec::new(),
                server: Value::Null,
            }
        }
    };
    drop(scratch);
    Ok(layout)
}

/// The folder HestiaCP is in, as its profile names it; VestaCP keeps the same records in its own.
fn hestia_base(host: &dyn Host) -> Result<String> {
    let mut places = Vec::new();
    for profile in ["/etc/profile.d/hestia.sh", "/etc/profile.d/vesta.sh"] {
        let text = record_text(host, profile)?.unwrap_or_default();
        let named = text.lines().find_map(|l| {
            let (name, value) = l.trim().strip_prefix("export ")?.split_once('=')?;
            matches!(name, "HESTIA" | "VESTA").then(|| value.trim_matches(['"', '\'']).to_owned())
        });
        places.extend(named.filter(|p| p.starts_with('/')));
    }
    places.extend(["/usr/local/hestia", "/usr/local/vesta"].map(str::to_owned));
    let there = |p: &&String| host.path(Path::new(&format!("{p}/data/users"))).is_dir();
    Ok(places
        .iter()
        .find(there)
        .unwrap_or(&places[places.len() - 2])
        .clone())
}

/// The folder HestiaCP writes its backups in: `BACKUP` of its settings.
fn hestia_backups(host: &dyn Host, base: &str) -> Result<String> {
    for name in ["hestia.conf", "vesta.conf"] {
        let text = record_text(host, &format!("{base}/conf/{name}"))?.unwrap_or_default();
        let set = text.lines().map(formats::quoted_pairs);
        if let Some(dir) = set.filter_map(|mut l| l.remove("BACKUP")).next()
            && dir.starts_with('/')
        {
            return Ok(dir.trim_end_matches('/').to_owned());
        }
    }
    Ok("/backup".to_owned())
}

/// The domains of a HestiaCP account's settings: each `web/<domain>/` folder.
fn hestia_domains(settings: &[u8]) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut archive = tar::Archive::new(settings);
    if let Ok(entries) = archive.entries() {
        for e in entries.flatten() {
            let path = String::from_utf8_lossy(&e.path_bytes()).into_owned();
            let mut seg = path.trim_start_matches("./").split('/');
            if seg.next() == Some("web")
                && let Some(d) = seg.next().filter(|d| is_domain(d))
            {
                out.insert(d.to_owned());
            }
        }
    }
    out.into_iter().collect()
}

// --- Recording what the copy would change --------------------------------------------------------

pub(super) type Recording = Arc<Mutex<Recorder>>;

pub(super) fn lock(r: &Recording) -> MutexGuard<'_, Recorder> {
    r.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ReadState {
    /// Lets the in-place read's recorder note what happened to an entry.
    pub(super) fn recorded(&self, f: impl FnOnce(&mut Recorder)) {
        if let Some(r) = &self.recorder {
            f(&mut lock(r));
        }
    }
}

/// An entry of the walk as it lies.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    server: PathBuf,
    mode: u32,
    size: u64,
    link: Option<String>,
    dev: u64,
    ino: u64,
}

/// What the reader made of each entry, as the edits that make the tree the copy would have
/// written.
pub(super) struct Recorder {
    root: PathBuf,
    /// The account's home where it lies now.
    home: PathBuf,
    /// The home it gets here, and the folder of that one which `home` becomes: empty where it
    /// becomes the home itself.
    new_home: PathBuf,
    place: String,
    panel: Panel,
    /// The archive path of each folder of the tree and the folder, longest first.
    places: Vec<(String, PathBuf)>,
    sidecars: PathBuf,
    /// The uid and gid of the account's login when it lives in the home; HestiaCP's homes are
    /// root's, so the home's own owner is not the account.
    login: Option<(u32, u32)>,
    written: usize,
    touched: Arc<AtomicBool>,
    current: Option<(Seen, bool)>,
    /// Entries the reader did not take, by server path.
    pending: BTreeMap<PathBuf, Seen>,
    edits: Vec<Value>,
    renamed: Vec<(PathBuf, PathBuf)>,
    maildirs: BTreeMap<String, (PathBuf, String)>,
    inbox: BTreeSet<String>,
    utf8: Vec<(PathBuf, PathBuf)>,
    dovecot: Vec<PathBuf>,
    texts: Vec<PathBuf>,
    owners: BTreeMap<(u32, u32), u64>,
}

pub(super) fn visit(s: &mut ReadState, e: &LiveEntry) {
    s.recorded(|r| r.visit(e));
}

pub(super) fn refuse(s: &mut ReadState, e: &LiveEntry) {
    match e.state {
        State::Refused(code, reason) => {
            s.skipped += 1;
            s.recorded(|r| r.edit_server(&e.server, "skip", code));
            let first = || (reason, e.entry.path.clone(), 0);
            s.refused.entry(code).or_insert_with(first).2 += 1;
        }
        State::Left(Left::Trash(reason)) => {
            s.recorded(|r| r.edit_server(&e.server, "trash", reason))
        }
        State::Left(Left::Skip(reason)) => s.recorded(|r| r.edit_server(&e.server, "skip", reason)),
        State::Left(Left::Elsewhere) | State::Read => {}
    }
}

/// Names the entries that [`refuse`] passed by, once for each reason: a site can have thousands.
pub(super) fn name_refused(s: &mut ReadState) {
    for (code, (reason, first, count)) in std::mem::take(&mut s.refused) {
        s.warn(code, format!("{reason} (entries: {count})"), Some(&first));
    }
}

/// Names the password file `file` that the `.htaccess` of `folder` asks by and this server does not
/// have. Nobody gets in there, and an import makes no such file.
pub(super) fn name_lost_passwords(s: &mut ReadState, folder: &str, file: &str) {
    let mut lost = false;
    s.recorded(|r| {
        let path = file.strip_prefix('/').map(|rel| r.root.join(rel));
        // Of a home that is yet to be made, the reader writes the file itself.
        let made = !r.new_home.as_os_str().is_empty() && Path::new(file).starts_with(&r.new_home);
        lost = !made && path.is_some_and(|p| !p.exists());
    });
    if lost {
        s.warn(
            "password-file-missing",
            format!("{folder} asks for a password by the file {file}, which is not on this server: nobody gets in there today, and that stays so"),
            None,
        );
    }
}

/// Dovecot's files that it rebuilds, which go to the quarantine (F5).
fn rebuilt_by_dovecot(name: &str) -> bool {
    name.starts_with("dovecot.index")
        || name.starts_with("dovecot.list.index")
        || matches!(
            name,
            "dovecot.mailbox.log" | "maildirsize" | "dovecot-quota"
        )
}

fn last(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// `mail/<domain>/<local>/...`: the mailbox's address and the store's path below the home.
fn mail_store(rel: &str) -> Option<(String, String)> {
    let mut seg = rel.split('/');
    let (Some("mail"), Some(domain), Some(local)) = (seg.next(), seg.next(), seg.next()) else {
        return None;
    };
    if matches!(domain, "cur" | "new" | "tmp") || domain.starts_with('.') {
        return None;
    }
    let address = format!(
        "{}@{}",
        local.to_ascii_lowercase(),
        domain.to_ascii_lowercase()
    );
    super::is_hosted_address(&address).then(|| (address, format!("mail/{domain}/{local}")))
}

impl Recorder {
    fn new(
        root: &Path,
        panel: Panel,
        home: &Path,
        places: Vec<(String, PathBuf)>,
        sidecars: PathBuf,
        login: Option<(u32, u32)>,
        touched: Arc<AtomicBool>,
    ) -> Self {
        let mut places = places;
        places.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Self {
            root: root.to_owned(),
            home: home.to_owned(),
            new_home: PathBuf::new(),
            place: String::new(),
            panel,
            places,
            sidecars,
            login,
            written: 0,
            touched,
            current: None,
            pending: BTreeMap::new(),
            edits: Vec::new(),
            renamed: Vec::new(),
            maildirs: BTreeMap::new(),
            inbox: BTreeSet::new(),
            utf8: Vec::new(),
            dovecot: Vec::new(),
            texts: Vec::new(),
            owners: BTreeMap::new(),
        }
    }

    /// Has `home` become the folder `place` of `new_home`.
    pub(super) fn put_home_at(&mut self, new_home: String, place: &str) {
        self.new_home = PathBuf::from(new_home);
        self.place = place.to_owned();
    }

    /// Where `rel`, a path below the home here, lies until the home is renamed. What lies beside
    /// the renamed folder has no place yet but its new one.
    fn lies(&self, rel: &str) -> PathBuf {
        if self.place.is_empty() {
            return self.home.join(rel);
        }
        match formats::under(rel, &self.place) {
            Some(rest) => self.home.join(rest),
            None if rel == self.place => self.home.clone(),
            None => self.new_home.join(rel),
        }
    }

    fn server_of(&self, path: &str) -> Option<PathBuf> {
        self.places.iter().find_map(|(prefix, dir)| {
            if path == prefix {
                return Some(dir.clone());
            }
            formats::under(path, prefix).map(|rest| dir.join(rest))
        })
    }

    fn visit(&mut self, e: &LiveEntry) {
        self.flush();
        *self.owners.entry((e.uid, e.gid)).or_default() += 1;
        self.current = Some((
            Seen {
                path: e.entry.path.clone(),
                server: e.server.clone(),
                mode: e.entry.mode,
                size: e.entry.size,
                link: e.entry.link.clone(),
                dev: e.dev,
                ino: e.ino,
            },
            false,
        ));
    }

    /// The entry before the one now walked was not taken by the reader: it waits for the end.
    fn flush(&mut self) {
        if let Some((seen, false)) = self.current.take() {
            self.pending.insert(seen.server.clone(), seen);
        }
    }

    /// The entry at archive path `path` as it lies, taken by the reader now; and whether it is
    /// the entry being walked.
    fn take(&mut self, path: &str) -> Option<(Seen, bool)> {
        let seen = match &mut self.current {
            Some((seen, taken)) if seen.path == path => {
                *taken = true;
                Some((seen.clone(), true))
            }
            _ => self
                .server_of(path)
                .and_then(|server| self.pending.remove(&server))
                .map(|seen| (seen, false)),
        }?;
        // A folder that holds what the reader takes is never left out.
        for up in seen.0.server.ancestors().skip(1) {
            if !up.starts_with(&self.home) {
                break;
            }
            self.pending.remove(up);
        }
        Some(seen)
    }

    pub(super) fn skip(&mut self, path: &str, code: &str) {
        if let Some((seen, _)) = self.take(path) {
            self.edit_server(&seen.server, "skip", code);
        }
    }

    pub(super) fn excluded(&mut self, path: &str, code: &str) {
        if let Some((seen, _)) = self.take(path) {
            self.edit_server(&seen.server, "trash", code);
        }
    }

    fn edit_server(&mut self, server: &Path, action: &str, reason: &str) {
        self.edits
            .push(json!({ "path": server.to_string_lossy(), "action": action, "reason": reason }));
    }

    fn sidecar(&mut self, bytes: &[u8]) -> Result<String> {
        self.written += 1;
        let path = self.sidecars.join(self.written.to_string());
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(super::io_err)?;
        f.write_all(bytes).map_err(super::io_err)?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// What lies at `seen` now, up to `cap` bytes; None when it is larger or gone.
    fn original(&self, seen: &Seen) -> Option<Vec<u8>> {
        let f = open_file(&self.root, &seen.server).ok()?;
        let st = f.metadata().ok()?;
        if st.dev() != seen.dev || st.ino() != seen.ino {
            return None;
        }
        let mut bytes = Vec::new();
        f.take(COMPARE_CAP + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= COMPARE_CAP).then_some(bytes)
    }

    /// Notes what the copy would write for a home entry the reader took (`store_home`).
    pub(super) fn stored(
        &mut self,
        s: &mut ReadState,
        e: &HomeEntry<'_>,
        link: Option<&str>,
        replaced: Option<&[u8]>,
        body: &mut dyn Read,
    ) -> Result<()> {
        let taken = self.take(e.path);
        let touched = taken
            .as_ref()
            .is_none_or(|(_, walking)| !walking || self.touched.load(Ordering::Relaxed));
        let fin = match (e.kind, replaced) {
            (Kind::File, Some(b)) => Some(b.to_vec()),
            (Kind::File, None) if touched => {
                let mut bytes = Vec::new();
                body.take(COMPARE_CAP + 1)
                    .read_to_end(&mut bytes)
                    .map_err(unreadable)?;
                (bytes.len() as u64 <= COMPARE_CAP).then_some(bytes)
            }
            _ => None,
        };
        let dest = maildir_on_disk(e.rel);
        let Some((seen, _)) = taken else {
            // Made by the reader: nothing lies there yet.
            if e.kind == Kind::File {
                let bytes = fin.unwrap_or_default();
                let sidecar = self.sidecar(&bytes)?;
                self.edits.push(json!({ "path": self.lies(&dest).to_string_lossy(), "action": "rewrite", "sidecar": sidecar, "mode": e.mode & 0o777, "reason": "created" }));
            }
            return Ok(());
        };
        let server = seen.server.clone();
        // The cutover writes a mailbox's `subscriptions` anew (`inplace_adopt::mail`). Outside the
        // home lie mailboxes alone, and it gives them their modes too: edits stay in the home.
        let in_home = server.starts_with(&self.home);
        let mailbox = mail_store(e.rel).is_some()
            || matches!(s.format, "cpmove" | "backup") && super::inbox::moves(e.rel);
        if let Some(bytes) = fin
            && !mailbox
            && self.original(&seen).is_none_or(|o| o != bytes)
        {
            let sidecar = self.sidecar(&bytes)?;
            let reason = match last(e.rel) {
                ".htaccess" => "htaccess",
                ".user.ini" => "user-ini",
                _ => "rewritten",
            };
            self.edits.push(json!({ "path": server.to_string_lossy(), "action": "rewrite", "sidecar": sidecar, "reason": reason }));
        }
        if e.kind == Kind::Symlink && link != seen.link.as_deref() && in_home {
            self.edits.push(json!({ "path": server.to_string_lossy(), "action": "rewrite", "link": link, "reason": "symlink-into-home" }));
        }
        if seen.mode & 0o7000 != 0 {
            s.warn_once(
                "special-mode-bits",
                "special-mode-bits",
                "files or folders with setuid, setgid or sticky bits are imported without those bits",
                None,
            );
            if in_home {
                self.edits.push(json!({ "path": server.to_string_lossy(), "action": "chmod", "mode": seen.mode & 0o777, "reason": "special-mode-bits" }));
            }
        }
        if e.rel.starts_with("mail/") {
            if e.kind == Kind::Dir && last(e.rel) != last(&dest) {
                self.utf8
                    .push((server.clone(), server.with_file_name(last(&dest))));
            }
            if e.kind == Kind::File && rebuilt_by_dovecot(last(e.rel)) {
                self.dovecot.push(server.clone());
            }
            if let Some((address, store)) = mail_store(e.rel) {
                let below = e.rel.split('/').count() - 3;
                if let Some(at) = server.ancestors().nth(below) {
                    self.maildirs
                        .entry(address)
                        .or_insert((at.to_owned(), store));
                }
            } else if matches!(s.format, "cpmove" | "backup")
                && super::inbox::moves(e.rel)
                && let Some(name) = e
                    .rel
                    .strip_prefix("mail/")
                    .and_then(|r| r.split('/').next())
            {
                self.inbox.insert(name.to_owned());
            }
            return Ok(());
        }
        let target = self.lies(&dest);
        if server != target && !self.inherited(&server, &target) {
            self.edits.push(json!({ "path": server.to_string_lossy(), "action": "rename", "to": target.to_string_lossy() }));
            if e.kind == Kind::Dir {
                self.renamed.push((server.clone(), target));
            }
        }
        let new = PathBuf::from(formats::join(&s.new_home(), &self.place));
        if self.home != new
            && e.kind == Kind::File
            && seen.size < TEXT_CAP
            && self.texts.len() < MAX_TEXT_REWRITES
        {
            let mut bytes = Vec::new();
            if !touched {
                body.take(TEXT_CAP)
                    .read_to_end(&mut bytes)
                    .map_err(unreadable)?;
            } else if let Some(o) = self.original(&seen) {
                bytes = o;
            }
            // Bytes, for old sites are written in the character sets of their time.
            if inplace_adopt::moved_paths(self.panel, &bytes, &self.home, &new) != Rehomed::Same {
                self.texts.push(server);
            }
        }
        Ok(())
    }

    /// Notes each `.user.ini` the reader made or merged, which the copy writes after the home.
    fn user_ini(&mut self, files: &[super::UserIniFile]) -> Result<()> {
        for f in files {
            let path = self.lies(&f.rel);
            self.pending.remove(&path);
            let now = open_file(&self.root, &path).and_then(|file| {
                let mut bytes = Vec::new();
                (file.take(f.body.len() as u64 + 1)).read_to_end(&mut bytes)?;
                Ok(bytes)
            });
            if now.is_ok_and(|b| b == f.body) {
                continue;
            }
            let sidecar = self.sidecar(&f.body)?;
            let reason = if f.made { "created" } else { "user-ini" };
            self.edits.push(json!({ "path": path.to_string_lossy(), "action": "rewrite", "sidecar": sidecar, "mode": f.mode & 0o777, "reason": reason }));
        }
        Ok(())
    }

    /// Whether `server` reaches `target` through a folder above it that is renamed already.
    fn inherited(&self, server: &Path, target: &Path) -> bool {
        self.renamed.iter().any(|(from, to)| {
            server
                .strip_prefix(from)
                .is_ok_and(|rest| to.join(rest) == target)
        })
    }

    /// The edits in the order they apply, and the rest of `adopt`.
    fn finish(&mut self, plan: &Value, new_home: &Path) -> Value {
        self.flush();
        let mut trashed: Vec<(PathBuf, Value)> = Vec::new();
        for item in plan["cleanup"].as_array().into_iter().flatten() {
            if item["kind"] == "file"
                && let Some(target) = item["target"].as_str()
            {
                trashed.push((
                    self.lies(target),
                    json!({ "action": "trash", "reason": item["reason"], "cleanup": target }),
                ));
            }
        }
        for (server, _) in std::mem::take(&mut self.pending) {
            if server.starts_with(&self.home) && server != self.home {
                trashed.push((
                    server,
                    json!({ "action": "trash", "reason": "not-carried" }),
                ));
            }
        }
        for e in &self.edits {
            if e["action"] == "trash"
                && let Some(p) = e["path"].as_str()
            {
                trashed.push((
                    PathBuf::from(p),
                    json!({ "action": "trash", "reason": e["reason"] }),
                ));
            }
        }
        trashed.sort_by(|a, b| a.0.cmp(&b.0));
        let mut gone: Vec<(PathBuf, Value)> = Vec::new();
        for (path, mut edit) in trashed {
            if gone.iter().any(|(g, _)| path.starts_with(g)) {
                continue;
            }
            edit["path"] = json!(path.to_string_lossy());
            gone.push((path, edit));
        }
        let gone_paths: Vec<PathBuf> = gone.iter().map(|(g, _)| g.clone()).collect();
        let below = |p: &str, tops: &[PathBuf]| tops.iter().any(|t| Path::new(p).starts_with(t));
        let named = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        // What the reader gave a place outside such a folder leaves it before the folder goes.
        let moved_out: Vec<PathBuf> = (self.edits.iter())
            .filter(|e| e["action"] == "rename" && !below(&named(&e["to"]), &gone_paths))
            .map(|e| PathBuf::from(named(&e["path"])))
            .collect();
        let below_gone = |p: &str| below(p, &gone_paths) && !below(p, &moved_out);
        let mut edits: Vec<Value> = self
            .edits
            .drain(..)
            .filter(|e| e["action"] != "trash")
            .filter(|e| !below_gone(e["path"].as_str().unwrap_or_default()))
            .collect();
        let rank = |e: &Value| match e["action"].as_str() {
            Some("rewrite" | "chmod") => 0,
            Some("rename") => 1,
            _ => 3,
        };
        let depth = |e: &Value| {
            Path::new(e["path"].as_str().unwrap_or_default())
                .components()
                .count()
        };
        edits.sort_by(|a, b| {
            rank(a).cmp(&rank(b)).then_with(|| match rank(a) {
                // A folder is renamed after what it holds.
                1 => depth(b).cmp(&depth(a)),
                _ => std::cmp::Ordering::Equal,
            })
        });
        let skips: Vec<Value> = edits.iter().filter(|e| rank(e) == 3).cloned().collect();
        edits.retain(|e| rank(e) != 3);
        edits.extend(gone.into_iter().map(|(_, e)| e));
        edits.extend(skips);

        let mut maildirs: Vec<Value> = self
            .maildirs
            .iter()
            .filter(|(_, (path, _))| !below_gone(&path.to_string_lossy()))
            .map(|(address, (path, store))| {
                json!({ "address": address, "path": path.to_string_lossy(), "target": new_home.join(store).to_string_lossy() })
            })
            .collect();
        if let Some(main) = plan["mailboxes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["mainInbox"] == true)
            && !self.inbox.is_empty()
        {
            maildirs.push(json!({
                "address": main["address"],
                "path": self.home.join("mail").to_string_lossy(),
                "target": new_home.join(main["maildir"].as_str().unwrap_or_default()).to_string_lossy(),
                "entries": self.inbox,
            }));
        }
        let mut utf8 = std::mem::take(&mut self.utf8);
        utf8.sort_by_key(|(from, _)| std::cmp::Reverse(from.components().count()));
        let (home_owner, others) = {
            let home = std::fs::symlink_metadata(host_path(&self.root, &self.home)).ok();
            let owner = self.login.or(home.map(|m| (m.uid(), m.gid())));
            let mut others: Vec<((u32, u32), u64)> = self
                .owners
                .iter()
                .filter(|(k, _)| Some(**k) != owner)
                .map(|(k, n)| (*k, *n))
                .collect();
            others.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
            (owner, others)
        };
        json!({
            "owners": {
                "uid": home_owner.map(|o| o.0),
                "gid": home_owner.map(|o| o.1),
                "others": others.iter().map(|((uid, gid), n)| json!({ "uid": uid, "gid": gid, "entries": n })).collect::<Vec<_>>(),
            },
            "maildirs": maildirs,
            "utf8Folders": utf8.iter().map(|(from, to)| json!({ "path": from.to_string_lossy(), "to": to.to_string_lossy() })).collect::<Vec<_>>(),
            "dovecotFiles": self.dovecot.iter().filter(|p| !below_gone(&p.to_string_lossy())).map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "edits": edits,
            "textRewrites": self.texts.iter().filter(|p| !below_gone(&p.to_string_lossy())).map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
        })
    }
}

// --- The read ------------------------------------------------------------------------------------

/// One account to read.
pub struct Request {
    pub panel: Panel,
    pub account: String,
    /// The account's name here; the reader finds one where there is none.
    pub user: Option<String>,
    /// The plan file; its folder must exist, and holds the new bytes of rewritten files.
    pub out: PathBuf,
}

fn panel_of(name: &str) -> Option<Panel> {
    Panel::ALL.into_iter().find(|p| panel_name(*p) == name)
}

/// A Linux user or a site's domain: one plain path segment.
fn check_account(name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && name.len() <= 253
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if plain {
        Ok(())
    } else {
        Err(invalid(format!(
            "{} is not an account name",
            clip(name, 80)
        )))
    }
}

fn device(root: &Path, server: &Path) -> Option<u64> {
    server
        .ancestors()
        .find_map(|p| std::fs::symlink_metadata(host_path(root, p)).ok())
        .map(|m| m.dev())
}

/// The path of each entry of `dir` that `test` names: an account's backup or web log. A folder
/// the account put a link in place of holds none of its own.
fn found(host: &dyn Host, dir: &str, test: &NameTest) -> Vec<Value> {
    names(host, dir)
        .into_iter()
        .filter(|n| test(n))
        .filter_map(|n| {
            let server = Path::new(dir).join(&n);
            let (_dir, entry) = safe_path::entry(&host_path(host.root(), &server), false).ok()?;
            let m = std::fs::symlink_metadata(entry).ok()?;
            (m.is_file() || m.is_dir()).then(|| json!(server.to_string_lossy()))
        })
        .collect()
}

/// The login aaPanel's site runs as: it is no login of the panel's, and no record names it.
fn shared_login(host: &dyn Host, account: &str, home: &Path) -> Result<String> {
    let owner = std::fs::symlink_metadata(host.path(home))
        .map_err(unreadable)?
        .uid();
    let text = record_text(host, "/etc/passwd")?.unwrap_or_default();
    text.lines()
        .find_map(|line| {
            let mut f = line.split(':');
            let name = f.next()?;
            (f.nth(1)?.parse() == Ok(owner)).then(|| name.to_owned())
        })
        .ok_or_else(|| {
            invalid(format!(
                "the folder of {} belongs to no login",
                clip(account, 80)
            ))
        })
}

/// What the server's PHP programs say while they still run ([`facts`]): the settings each gives
/// every site, its extensions, and the encoded files of the account's `home` it runs.
fn php_facts(host: &dyn Host, account: &str, home: &Path) -> Result<Value> {
    let script = facts::script(Some(&home.to_string_lossy()));
    let said = host
        .run(
            &["/bin/bash", "-s", "--", "linux", account],
            Some(script.as_bytes()),
        )
        .map_err(|e| invalid(format!("the server's PHP was not read: {e}")))?;
    let facts = facts::parse(&String::from_utf8_lossy(&said.stdout));
    if facts.is_null() {
        return Err(invalid("the PHP settings of the server were not read"));
    }
    Ok(facts)
}

/// Reads one account and writes its plan, with `adopt`, to `req.out` (mode 0600). Returns what
/// may be shown: counts, never a hash.
pub fn read(
    host: &dyn Host,
    req: &Request,
    now_iso: &str,
    ask: &mail_route::Ask<'_>,
) -> Result<Value> {
    check_account(&req.account)?;
    let folder = req
        .out
        .parent()
        .filter(|f| f.is_dir())
        .ok_or_else(|| invalid("the folder of --out is not there"))?;
    let sidecars = folder.join("edits");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&sidecars)
        .map_err(|e| invalid(format!("{} cannot be made: {e}", sidecars.display())))?;
    let layout = match req.panel {
        Panel::Cpanel => cpanel(host, &req.account)?,
        Panel::Directadmin => directadmin(host, &req.account)?,
        Panel::Hestia | Panel::Plesk | Panel::Cyberpanel | Panel::Aapanel => {
            streamed(host, req.panel, &req.account, folder)?
        }
        Panel::Generic => super::generic::layout(host, &req.account)?,
    };
    let facts = php_facts(host, &req.account, &layout.home)?;
    let mut databases = BTreeMap::new();
    for db in &layout.databases {
        databases.insert(db.clone(), database_facts(host, &layout.client, db)?);
    }
    let tree = Tree {
        settings: layout.settings,
        roots: layout.roots,
        databases,
        root: host.root().to_owned(),
        touched: Arc::new(AtomicBool::new(false)),
    };
    // A home stays on its filesystem: below /home when that is the same one, else beside it.
    let home_parent = layout.home.parent().unwrap_or(Path::new("/")).to_owned();
    let base = if device(host.root(), Path::new("/home")) == device(host.root(), &layout.home) {
        PathBuf::from("/home")
    } else {
        home_parent
    };
    let places = tree
        .roots
        .iter()
        .map(|r| (r.prefix.clone(), r.server.clone()))
        .collect();
    let account_login = login(host, &req.account)?;
    // Plesk and CyberPanel name an account by its domain: its login is the first that lives in
    // its home. The folder's own group is no answer: on Plesk it is the web server's.
    let ids = match &account_login {
        Some(l) if l.home == layout.home => Some((l.uid, l.gid)),
        // Its record may name the home through a link.
        _ => find_login(host, |_, l| {
            let real = |home: &Path| std::fs::canonicalize(host.path(home)).ok();
            l.home == layout.home || real(&l.home).is_some_and(|h| real(&layout.home) == Some(h))
        })?
        .map(|l| (l.uid, l.gid)),
    };
    let recording: Recording = Arc::new(Mutex::new(Recorder::new(
        host.root(),
        req.panel,
        &layout.home,
        places,
        sidecars,
        ids,
        tree.touched.clone(),
    )));
    let mut s = ReadState {
        recorder: Some(recording.clone()),
        old_homes: vec![layout.home.to_string_lossy().into_owned()],
        home_base: (base != Path::new("/home")).then(|| base.to_string_lossy().into_owned()),
        shell: account_login.map(|l| l.shell),
        server_php: facts["php"].clone(),
        ..ReadState::default()
    };
    for (code, message) in &layout.notices {
        s.warn(code, message.clone(), None);
    }
    let limits = Limits {
        max_entries: MAX_LIVE_ENTRIES,
        ..Limits::default()
    };
    let mut read: ReadResult = match layout.reader {
        None if req.user.is_some() => {
            return Err(invalid(
                "the accounts of this panel keep the names they have",
            ));
        }
        None => super::read_live(s, &tree, &layout.server, limits, now_iso)?,
        Some(origin) => {
            let (_, docs) = formats::survey_tar(Cursor::new(&tree.settings), limits)?;
            let mut w = Walk::new(limits, None);
            std::mem::swap(&mut w.s, &mut s);
            let user = req.user.as_deref();
            formats::read_walk(origin, Source::Live(&tree), w, &docs, user, now_iso)?
        }
    };
    let argv = ["/bin/bash", "-s", "--", "phtml"];
    let said = host
        .run(&argv, Some(facts::PHTML.as_bytes()))
        .map_err(|e| invalid(format!("the server's PHP was not read: {e}")))?;
    let ran = facts::runs_phtml(&String::from_utf8_lossy(&said.stdout));
    source_php::phtml(&mut read, ran);
    let (panel, mail) = (panel_name(req.panel), webmail::mail_domains(&read.plan));
    let argv = [
        "/bin/bash",
        "-s",
        "--",
        "webmail",
        panel,
        &req.account,
        "count",
    ];
    let said = host
        .run(&argv, Some(webmail::script(Some(&mail)).as_bytes()))
        .map_err(|e| invalid(format!("the server's webmail was not read: {e}")))?;
    webmail::settle_live(
        &mut read,
        panel,
        &req.account,
        &String::from_utf8_lossy(&said.stdout),
    );
    let own = host.run(&["hostname", "-I"], None).unwrap_or_default();
    let own = String::from_utf8_lossy(&own.stdout);
    let own = own.split_whitespace().map(str::to_owned).collect();
    mail_route::look_up(&mut read, &own, ask);
    if req.panel == Panel::Aapanel {
        read.plan["sourceUsername"] = json!(shared_login(host, &req.account, &layout.home)?);
    }
    // The largest upload of the old server becomes this server's own limit.
    source_php::inherit(&mut read, &facts["php"], MAX_UPLOAD_MB);
    source_php::encoded(&mut read, &facts);
    source_php::extensions(&mut read, &facts);
    // The database server that goes on, or takes over, keeps the character set of the old one.
    source_php::connections(&mut read, &facts, None);
    server_facts::unstarted(&mut read, &facts);
    // The versions of the sites are installed before their tasks run.
    let sites: BTreeSet<String> = read.plan["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["phpVersion"].as_str().map(str::to_owned))
        .collect();
    let os = xpanel_os::profiles::detect_os().ok();
    source_php::tasks(&mut read, &facts["phpCommands"], |version| {
        let program = os.as_ref()?.php_binary(version).ok()?;
        sites.contains(version).then_some(program)
    });
    if let Some(os) = &os {
        source_php::task_settings(&mut read, &facts["php"], os);
    }
    let username = read.plan["account"]["username"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let new_home = base.join(&username);
    lock(&recording).user_ini(&read.user_ini)?;
    let mut adopt = lock(&recording).finish(&read.plan, &new_home);
    if adopt["owners"]["uid"] == 0 {
        return Err(invalid(format!(
            "the home of {} belongs to root and no login of that name lives in it",
            clip(&req.account, 80)
        )));
    }
    adopt["home"] = json!(layout.home.to_string_lossy());
    adopt["homeTarget"] = json!(new_home.to_string_lossy());
    let place = lock(&recording).place.clone();
    if !place.is_empty() {
        adopt["place"] = json!(place);
    }
    adopt["databases"] = adopted_databases(tree.databases.keys(), &read.plan);
    adopt["certificates"] = json!(
        layout
            .certificates
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
    );
    let mut moved: Vec<PathBuf> = vec![layout.home.clone(), base.clone()];
    for m in adopt["maildirs"].as_array().into_iter().flatten() {
        moved.extend(m["path"].as_str().map(PathBuf::from));
    }
    adopt["filesystems"] = json!(
        moved
            .iter()
            .map(|p| json!({ "path": p.to_string_lossy(), "device": device(host.root(), p) }))
            .collect::<Vec<_>>()
    );
    adopt["backups"] = json!(
        layout
            .backups
            .iter()
            .flat_map(|(dir, test)| found(host, dir, test))
            .collect::<Vec<_>>()
    );
    adopt["logs"] = json!(
        layout
            .logs
            .iter()
            .flat_map(|(dir, test)| found(host, dir, test))
            .collect::<Vec<_>>()
    );
    let summary = json!({
        "out": req.out.to_string_lossy(),
        "account": username,
        "domains": read.plan["domains"].as_array().map_or(0, Vec::len),
        "mailboxes": read.plan["mailboxes"].as_array().map_or(0, Vec::len),
        "databases": read.plan["databases"].as_array().map_or(0, Vec::len),
        "edits": adopt["edits"].as_array().map_or(0, Vec::len),
        "warnings": read.plan["warnings"].as_array().map_or(0, Vec::len),
    });
    // Each certificate with its key, for the in-place import to install and bind: kept out of the
    // plan, which xPanel's state keeps.
    let pairs: Vec<Value> = read
        .certificates
        .iter()
        .filter_map(|c| {
            Some(json!({
                "domain": c.domain.as_ref()?,
                "fullchainPem": c.cert_pem,
                "privateKeyPem": c.key_pem.as_ref()?,
            }))
        })
        .collect();
    let file = json!({
        "bytes": 0, "plan": read.plan, "unmapped": read.unmapped, "adopt": adopt,
        "certificatePairs": pairs,
    });
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&req.out)
        .map_err(|e| invalid(format!("{} cannot be written: {e}", req.out.display())))?;
    f.write_all(file.to_string().as_bytes())
        .map_err(super::io_err)?;
    Ok(summary)
}

/// This server: its files below `root` and its programs, run without a shell.
struct LocalHost {
    root: PathBuf,
}

impl Host for LocalHost {
    fn root(&self) -> &Path {
        &self.root
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
        use std::process::Stdio;
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("no program to run"))?;
        let mut child = crate::executor::host_program(program)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let writer = match (input, child.stdin.take()) {
            (Some(input), Some(mut stdin)) => {
                let input = input.to_vec();
                Some(std::thread::spawn(move || stdin.write_all(&input)))
            }
            _ => None,
        };
        let out = child.wait_with_output()?;
        if let Some(w) = writer {
            w.join()
                .map_err(|_| io::Error::other("the input was not written"))??;
        }
        Ok(Output {
            status: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

/// The accounts of an aaPanel server, one name a line as [`Request::account`] takes it.
fn aapanel_accounts(host: &dyn Host) -> Result<String> {
    let said = host
        .run(
            &["/www/server/panel/pyenv/bin/python3", "-", "names"],
            Some(crate::cpanel_fetch::aapanel_script().as_bytes()),
        )
        .map_err(|e| invalid(format!("aaPanel's records were not read: {e}")))?;
    let why = String::from_utf8_lossy(&said.stderr);
    if !said.ok() {
        return Err(invalid(format!(
            "aaPanel's records were not read: {}",
            clip(why.lines().last().unwrap_or("its Python failed"), 300)
        )));
    }
    Ok(String::from_utf8_lossy(&said.stdout).into_owned())
}

const USAGE: &str = "usage: xpanel-agent inplace-read --panel <cpanel|directadmin|plesk|hestia|cyberpanel|aapanel|generic> --account <name> [--user <name here>] [--root DIR] --out FILE
       xpanel-agent inplace-read --panel aapanel --list";

/// `xpanel-agent inplace-read ...`: prints the read's counts, or its error on standard error.
/// Exit status 0 when the plan was written, 1 when the read failed, 2 for a usage error.
pub fn main(args: &[String]) -> u8 {
    let mut panel = None;
    let mut account = None;
    let mut user = None;
    let mut root = PathBuf::from("/");
    let mut out = None;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if words == ["--panel", panel_name(Panel::Aapanel), "--list"] {
        return match aapanel_accounts(&LocalHost { root }) {
            Ok(names) => {
                print!("{names}");
                0
            }
            Err(e) => {
                eprintln!("{}", e.message);
                1
            }
        };
    }
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next();
        match (flag.as_str(), value) {
            ("--panel", Some(v)) => panel = panel_of(v),
            ("--account", Some(v)) => account = Some(v.clone()),
            ("--user", Some(v)) => user = Some(v.clone()),
            ("--root", Some(v)) => root = PathBuf::from(v),
            ("--out", Some(v)) => out = Some(PathBuf::from(v)),
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    let (Some(panel), Some(account), Some(out)) = (panel, account, out) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let host = LocalHost { root };
    let now = super::now_iso();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("the reader cannot start: {e}");
            return 1;
        }
    };
    let executor = crate::executor::LinuxHostExecutor::default();
    let ask = |questions: &[(String, &'static str)]| {
        runtime.block_on(crate::network_tools::look_up_all(
            &executor,
            questions,
            mail_route::LIMIT,
        ))
    };
    match read(
        &host,
        &Request {
            panel,
            account,
            user,
            out,
        },
        &now,
        &ask,
    ) {
        Ok(summary) => {
            println!("{summary}");
            0
        }
        Err(e) => {
            eprintln!("{}", e.message);
            1
        }
    }
}

/// Each database of the account under its old name, with the name the plan settled for it when
/// that differs: the adoption renames it to that name.
fn adopted_databases<'a>(names: impl IntoIterator<Item = &'a String>, plan: &Value) -> Value {
    let settled = |old: &str| {
        plan["databases"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["sourceName"] == old)
            .and_then(|p| p["name"].as_str())
            .filter(|n| *n != old)
            .map(str::to_owned)
    };
    Value::Array(
        names
            .into_iter()
            .map(|d| match settled(d) {
                Some(n) => json!({ "name": d, "engine": "mariadb", "newName": n }),
                None => json!({ "name": d, "engine": "mariadb" }),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
