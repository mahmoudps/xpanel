//! Restructures one account of an in-place migration where it lies, with no copy
//! (docs/planning/SERVER-MIGRATION.md 18.4, docs/planning/IN-PLACE-RESTRUCTURE.md O7 to O11): its
//! login and ids, its home, the owner of every file of its old uid, its Maildirs, the readers'
//! edits and its databases whose name changes. Homes and Maildirs are renamed on their own
//! filesystem and databases move with `RENAME TABLE`; a pair on two filesystems is refused before
//! anything changes.
//!
//! The engine's parts call it as a program, one account per job file:
//! - `list` decides the account's changes while the old panel still serves, changing nothing but
//!   the change list it keeps in the account's work folder, and prints each change with what
//!   undoes it ([`Adoption`]) and the review notices;
//! - `run` makes one change of the list; every change checks what is already true before it acts,
//!   so the engine may run it again after a crash;
//! - `undo` puts back a change whose undo is [`Undo::Adoption`]. The engine puts the other kinds
//!   back itself: renames, owners (from its snapshot's owner list), the identity files (from its
//!   archive) and databases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_lifecycle::account_calendars::STORE;
use xpanel_lifecycle::inplace::model::{DatabaseMove, Host, Notice, Output, Panel, Undo};
use xpanel_lifecycle::inplace::parts::{Adoption, AdoptionJob, AdoptionList};
use xpanel_lifecycle::inplace::system::set_aside;
use xpanel_lifecycle::safe_path;

use crate::cpanel_import::{Rehomed, rehome_file};
use crate::error::xpanel_err;

pub(crate) mod db;
mod mail;

/// The lowest uid an account's files may belong to; below it lie the system's own users.
const MIN_SOURCE_UID: u32 = 500;

/// Refuses a job whose names, numbers or paths the adoption cannot work with.
fn validate(job: &AdoptionJob) -> Result<()> {
    xpanel_core::validation::validate_username(&job.user)?;
    let source = job.account.as_bytes();
    let shared = job.shared_login.as_deref().map(str::as_bytes);
    let plain = |name: &[u8]| {
        !name.is_empty()
            && name.len() <= 32
            && name[0] != b'-'
            && name
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };
    if !plain(source) || !shared.is_none_or(plain) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the account's user on the old panel is not a plain user name",
        ));
    }
    let range = xpanel_state::validate::MIN_ACCOUNT_UID..=xpanel_state::validate::MAX_ACCOUNT_UID;
    if !range.contains(&job.uid) || !range.contains(&job.gid) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the account's uid and gid must lie in xPanel's range",
        ));
    }
    let home = job.home.to_str().ok_or_else(not_plain)?;
    xpanel_core::validation::validate_home(home, Some(&job.user))?;
    if uuid::Uuid::parse_str(&job.run).is_err() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the run id is not a UUID",
        ));
    }
    for path in [&job.plan, &job.snapshot, &job.work]
        .into_iter()
        .chain(&job.trees)
    {
        plain_absolute(path)?;
    }
    Ok(())
}

/// The plan file of `inplace-read`: the import plan and what in-place adoption needs.
#[derive(Debug, Deserialize)]
struct PlanFile {
    #[serde(default)]
    plan: PlanSites,
    adopt: Adopt,
}

/// What adoption reads of the import plan itself: where each site's files lie.
#[derive(Debug, Default, Deserialize)]
struct PlanSites {
    #[serde(default)]
    domains: Vec<PlanDomain>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanDomain {
    #[serde(default)]
    doc_root: Option<PathBuf>,
    #[serde(default)]
    wildcard_doc_root: Option<PathBuf>,
}

/// The `adopt` part of a plan file `inplace-read` wrote, with the document roots of its plan.
pub(crate) fn plan_adopt(bytes: &[u8]) -> Result<Adopt> {
    serde_json::from_slice::<PlanFile>(bytes)
        .map(|file| Adopt {
            doc_roots: file
                .plan
                .domains
                .into_iter()
                .flat_map(|d| d.doc_root.into_iter().chain(d.wildcard_doc_root))
                .collect(),
            ..file.adopt
        })
        .map_err(|_| {
            xpanel_err(
                ErrorCode::Validation,
                "the plan file holds no in-place adoption",
            )
        })
}

/// The plan's `adopt` part. Paths are server paths as the reader found them, below the old home
/// where they lie in it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Adopt {
    pub home: PathBuf,
    #[serde(default)]
    pub home_target: Option<PathBuf>,
    /// The folder of the new home that the old one becomes; None where it becomes the home.
    #[serde(default)]
    pub place: Option<PathBuf>,
    pub owners: SourceOwners,
    #[serde(default)]
    pub maildirs: Vec<MaildirPlan>,
    #[serde(default)]
    pub databases: Vec<DatabasePlan>,
    #[serde(default)]
    pub edits: Vec<Edit>,
    /// Files below the home that name the old home path (G13).
    #[serde(default)]
    pub text_rewrites: Vec<PathBuf>,
    /// The account's archives in folders the panel owns (G2).
    #[serde(default)]
    pub backups: Vec<PathBuf>,
    /// The account's web log files outside the home (G7).
    #[serde(default)]
    pub logs: Vec<PathBuf>,
    /// Each site's document root, relative to the home, as the plan's domains name it.
    #[serde(skip)]
    pub doc_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct SourceOwners {
    pub uid: u32,
    pub gid: u32,
}

/// One mailbox. Its folder names and Dovecot files are read again at the cutover, when mail is
/// stopped: the plan was read while the old server still served.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MaildirPlan {
    pub address: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DatabasePlan {
    pub name: String,
    pub engine: String,
    #[serde(default)]
    pub new_name: Option<String>,
}

/// A change a reader makes to a file below the home.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub(crate) enum Edit {
    /// The new bytes are in `sidecar`, a file in the plan's folder, or a link's new target is
    /// `link`. A file that is not there yet (`.user.ini`) is made with `mode`.
    Rewrite {
        path: PathBuf,
        #[serde(default)]
        sidecar: Option<PathBuf>,
        #[serde(default)]
        link: Option<PathBuf>,
        #[serde(default)]
        mode: Option<u32>,
    },
    /// The setuid, setgid and sticky bits dropped: `mode` is what stays.
    Chmod {
        path: PathBuf,
        mode: u32,
    },
    Rename {
        path: PathBuf,
        to: PathBuf,
    },
    /// The old panel's leftovers go to the account's Trash, where the customer can restore them.
    Trash {
        path: PathBuf,
    },
    /// Stays where it is and is named.
    Skip {
        path: PathBuf,
    },
}

/// The file metadata a change reads: never through a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub dev: u64,
    pub nlink: u64,
    pub size: u64,
}

impl Meta {
    fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT
    }

    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }

    pub fn is_file(&self) -> bool {
        self.kind() == libc::S_IFREG
    }

    pub fn is_link(&self) -> bool {
        self.kind() == libc::S_IFLNK
    }
}

/// What a change reads and changes on the server beyond running programs and plain file reads.
/// Paths are full paths, below `root()`.
pub trait Ops: Host {
    fn stat(&self, path: &Path) -> io::Result<Meta>;
    fn lchown(&self, path: &Path, uid: u32, gid: u32) -> io::Result<()>;
    /// The inode's attribute flags, as `lsattr` shows them (`FS_IOC_GETFLAGS`).
    fn flags(&self, path: &Path) -> io::Result<u32>;
    fn set_flags(&self, path: &Path, flags: u32) -> io::Result<()>;
}

/// The flags that keep a file or folder from being renamed or moved: immutable and append-only
/// (`chattr +i`, `+a`). HestiaCP sets the first on each account's `~/conf`.
const KEEP_IN_PLACE: u32 = 0x10 | 0x20;

/// The live server: `/`, its programs and its files.
pub struct SystemHost;

impl Host for SystemHost {
    fn root(&self) -> &Path {
        Path::new("/")
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
        use std::process::Stdio;
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no program"))?;
        let mut child = crate::executor::host_program(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // The input goes from its own thread, so a program that answers before it has read all
        // of it cannot block on a full pipe.
        let writer = match (input, child.stdin.take()) {
            (Some(bytes), Some(mut stdin)) => {
                let bytes = bytes.to_vec();
                Some(std::thread::spawn(move || stdin.write_all(&bytes)))
            }
            _ => None,
        };
        let out = child.wait_with_output()?;
        if let Some(writer) = writer {
            writer
                .join()
                .map_err(|_| io::Error::other("the input writer stopped"))??;
        }
        Ok(Output {
            status: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

impl Ops for SystemHost {
    fn stat(&self, path: &Path) -> io::Result<Meta> {
        let m = fs::symlink_metadata(path)?;
        Ok(Meta {
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode(),
            dev: m.dev(),
            nlink: m.nlink(),
            size: m.size(),
        })
    }

    fn lchown(&self, path: &Path, uid: u32, gid: u32) -> io::Result<()> {
        std::os::unix::fs::lchown(path, Some(uid), Some(gid))
    }

    fn flags(&self, path: &Path) -> io::Result<u32> {
        let file = flags_handle(path)?;
        let mut flags: libc::c_int = 0;
        // SAFETY: the descriptor is open, and the kernel writes one int to the pointer.
        if unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(flags as u32)
    }

    fn set_flags(&self, path: &Path, flags: u32) -> io::Result<()> {
        let file = flags_handle(path)?;
        let flags = flags as libc::c_int;
        // SAFETY: the descriptor is open, and the kernel reads one int from the pointer.
        if unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_SETFLAGS, &flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// A read-only handle of a file or folder itself, never of what a link names.
fn flags_handle(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

/// One change of the account, as `list` decided it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Change {
    pub name: String,
    pub action: Action,
}

/// What one change does. Paths are server paths, named where they lie after the home is renamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub(crate) enum Action {
    /// O7: the login and group renamed where xPanel's rules need it, then the new ids.
    Identity(Identity),
    /// O8 and the readers' renames: a rename on one filesystem that must happen.
    Rename { from: PathBuf, to: PathBuf },
    /// A folder the account owns, 0700.
    MakeDir { path: PathBuf },
    /// Nothing lies at `path` until xPanel makes it for the account. The way back sets it aside
    /// with all that came into it.
    Fresh { path: PathBuf },
    /// O9: below each tree, the old uid becomes the new one. The new gid goes to the entries of
    /// the old gid when that group was the account's own, else to every entry of the old uid: a
    /// login of a shared group has files of the panel's other groups too (Plesk's `psaserv`).
    #[serde(rename_all = "camelCase")]
    Renumber {
        trees: Vec<PathBuf>,
        old_uid: u32,
        old_gid: u32,
        own_group: bool,
    },
    /// Everything below `trees` and each of `entries` becomes the account's; with `modes`,
    /// folders 0700 and files only their owner's bits, as Dovecot keeps a Maildir here. Each
    /// entry's owner and mode go to `list` before they change.
    Give {
        list: PathBuf,
        trees: Vec<PathBuf>,
        entries: Vec<PathBuf>,
        modes: bool,
    },
    /// The file's old bytes and mtime go to `saved` before it changes; its inode, owner, mode and
    /// mtime stay.
    Rewrite {
        path: PathBuf,
        saved: PathBuf,
        with: Content,
    },
    /// An entry locked against every change (aaPanel's `.user.ini`): without its flags `kept`, and
    /// the account's own. Its undo gives it back to `uid` and `gid` and locks it.
    Unlock {
        path: PathBuf,
        uid: u32,
        gid: u32,
        kept: u32,
    },
    /// A link whose target named the old home.
    Relink {
        path: PathBuf,
        from: PathBuf,
        to: PathBuf,
    },
    /// A file the reader adds, the account's, with `mode`; its undo removes it.
    Create {
        path: PathBuf,
        with: PathBuf,
        mode: u32,
    },
    /// The mode bits `from` become `to`.
    Chmod { path: PathBuf, from: u32, to: u32 },
    /// Moved to the account's Trash in the layout of the account file helper. `made`: the home
    /// had no Trash folder before, so putting the last item back removes the empty folder.
    /// `kept`: the immutable and append-only flags it had, cleared for the move and set again
    /// when it is put back.
    Trash {
        path: PathBuf,
        id: String,
        made: bool,
        kept: u32,
    },
    /// An ACL entry removed from `path`, as `getfacl` wrote it.
    Acl { path: PathBuf, entry: String },
    /// O10 at the cutover: the inbox's folders moved into its new place (cPanel's default
    /// mailbox), folders named in UTF-8 renamed to modified UTF-7 with `subscriptions` rewritten,
    /// and Dovecot's indexes moved to the quarantine. What it moves is written to `record` first.
    Mailbox {
        address: String,
        maildir: PathBuf,
        inbox: Option<PathBuf>,
        record: PathBuf,
    },
    /// Renames done when their file is still there (log files, which rotate).
    Moves { moves: Vec<Move> },
    /// Edits of single files, folders and links, made in this order and put back in the reverse
    /// one: a step of its own for each would read the whole list again for each.
    Edits { edits: Vec<Action> },
    /// O11.
    Database(DatabaseMove),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Move {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// Where the new bytes of a rewrite come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "from")]
pub(crate) enum Content {
    Sidecar {
        path: PathBuf,
    },
    /// The old home path replaced by the new one.
    HomePath,
    /// A Maildir's `subscriptions` with each name in IMAP modified UTF-7.
    Subscriptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GroupChange {
    /// The account's own group, renamed to the new login.
    Renamed,
    /// The account's own group, already named as the login.
    Kept,
    /// The login's group was shared (Plesk's `psacln`): a group of its own is made.
    Created,
}

/// What becomes of the account's login on the old panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "is")]
pub(crate) enum LoginChange {
    /// It is the account's own and gets the new name.
    #[default]
    Renamed,
    /// Other accounts have it too: it stays, and the account gets one of its own with its shell.
    Shared { shell: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    pub old_login: String,
    pub new_login: String,
    pub old_uid: u32,
    pub old_gid: u32,
    pub new_uid: u32,
    pub new_gid: u32,
    pub old_group: String,
    pub group: GroupChange,
    #[serde(default)]
    pub login: LoginChange,
    pub new_home: PathBuf,
}

/// The change list of one account, kept in its work folder.
#[derive(Debug, Serialize, Deserialize)]
struct Changes {
    changes: Vec<Change>,
    notices: Vec<Notice>,
}

/// The notices of the adoption, as the import review gives them.
#[derive(Debug, Default)]
pub(crate) struct Notes(pub Vec<Notice>);

impl Notes {
    pub fn warn(&mut self, code: &str, message: &str, subject: Option<String>) {
        self.0.push(Notice {
            code: code.to_owned(),
            message: message.to_owned(),
            subject,
        });
    }
}

/// One account's job, its plan and the server it works on.
pub(crate) struct Ctx<'a> {
    pub ops: &'a dyn Ops,
    pub job: &'a AdoptionJob,
    pub adopt: Adopt,
}

impl<'a> Ctx<'a> {
    fn load(ops: &'a dyn Ops, job: &'a AdoptionJob) -> Result<Self> {
        let adopt = plan_adopt(&read_file(ops, &job.plan)?)?;
        plain_absolute(&adopt.home)?;
        let plain = |p: &PathBuf| {
            !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
        };
        if !adopt.place.as_ref().is_none_or(plain) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the place of the old home in the new one is not a plain folder of it",
            ));
        }
        if adopt.home_target.as_ref().is_some_and(|t| *t != job.home) {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "the plan names another home than the one xPanel allocated",
            ));
        }
        Ok(Ctx { ops, job, adopt })
    }

    pub fn host(&self) -> &dyn Host {
        self.ops
    }

    pub fn full(&self, path: &Path) -> PathBuf {
        self.ops.path(path)
    }

    /// The entry `path` in its opened folder, to work with in place of `path`: no link the
    /// account puts in the way leads a change to what is not its own.
    pub fn entry(&self, path: &Path) -> io::Result<(File, PathBuf)> {
        safe_path::entry(&self.full(path), false)
    }

    pub fn stat(&self, path: &Path) -> io::Result<Meta> {
        let (_dir, entry) = self.entry(path)?;
        self.ops.stat(&entry)
    }

    fn flags(&self, path: &Path) -> io::Result<u32> {
        let (_dir, entry) = self.entry(path)?;
        self.ops.flags(&entry)
    }

    fn set_flags(&self, path: &Path, flags: u32) -> io::Result<()> {
        let (_dir, entry) = self.entry(path)?;
        self.ops.set_flags(&entry, flags)
    }

    pub fn exists(&self, path: &Path) -> bool {
        self.stat(path).is_ok()
    }

    pub fn old_home(&self) -> &Path {
        &self.adopt.home
    }

    pub fn home(&self) -> &Path {
        &self.job.home
    }

    /// Where the old home goes: the new one, or its folder `place`.
    fn moved_home(&self) -> PathBuf {
        match &self.adopt.place {
            Some(place) => self.home().join(place),
            None => self.home().to_path_buf(),
        }
    }

    /// `path` with the old home replaced by its new place.
    pub fn rebase(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.old_home()) {
            Ok(rest) if rest.as_os_str().is_empty() => self.moved_home(),
            Ok(rest) => self.moved_home().join(rest),
            Err(_) => path.to_path_buf(),
        }
    }

    fn unbase(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(self.moved_home()) {
            Ok(rest) if rest.as_os_str().is_empty() => self.old_home().to_path_buf(),
            Ok(rest) => self.old_home().join(rest),
            Err(_) => path.to_path_buf(),
        }
    }

    /// Where `path`, named as it lies after the home is renamed, lies now.
    pub fn now(&self, path: &Path) -> PathBuf {
        if self.exists(&self.moved_home()) || !self.exists(self.old_home()) {
            path.to_path_buf()
        } else {
            self.unbase(path)
        }
    }

    /// The file under the snapshot that keeps the old bytes of `path`.
    pub fn saved(&self, path: &Path) -> PathBuf {
        self.job
            .snapshot
            .join("files")
            .join(path.strip_prefix("/").unwrap_or(path))
    }

    /// The filesystem `path` will lie on: that of its nearest folder there now.
    pub fn device_of(&self, path: &Path) -> Result<u64> {
        for p in path.ancestors() {
            let p = self.now(p);
            match self.stat(&p) {
                Ok(m) => return Ok(m.dev),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(unreadable(&p, &e)),
            }
        }
        Err(xpanel_err(
            ErrorCode::NotFound,
            "the server's root could not be read",
        ))
    }

    /// Refuses a path whose folders include a link that root did not make: a root change must not
    /// write through a link a customer placed.
    pub fn no_foreign_link(&self, path: &Path) -> Result<()> {
        let mut at = PathBuf::from("/");
        let parts: Vec<Component<'_>> = path.components().collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if let Component::Normal(name) = part {
                at.push(name);
                if let Ok(m) = self.stat(&at)
                    && m.is_link()
                    && m.uid != 0
                {
                    let shown = path.display();
                    return Err(xpanel_err(
                        ErrorCode::Forbidden,
                        format!("{shown} lies behind a link the account made; it was not changed"),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Parses the command line after `inplace-adopt` and prints the result as JSON.
pub fn cli(args: &[String]) -> ExitCode {
    const USAGE: &str = "usage: xpanel-agent inplace-adopt list --job <file>\n       \
         xpanel-agent inplace-adopt run --job <file> --change <name>\n       \
         xpanel-agent inplace-adopt undo --job <file> --change <name>";
    let (mut job, mut change) = (None, None);
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--job" => job = rest.next(),
            "--change" => change = rest.next(),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(job) = job else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let host = SystemHost;
    let result = load_job(&host, Path::new(job)).and_then(|job| {
        match (args.first().map(String::as_str), change) {
            (Some("list"), None) => list(&host, &job),
            (Some("run"), Some(name)) => run_change(&host, &job, name),
            (Some("undo"), Some(name)) => undo_change(&host, &job, name),
            _ => Err(xpanel_err(ErrorCode::Validation, USAGE)),
        }
    });
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!(
                "{}",
                json!({"error": {"code": err.code.as_str(), "message": err.message}})
            );
            ExitCode::FAILURE
        }
    }
}

pub fn load_job(ops: &dyn Ops, path: &Path) -> Result<AdoptionJob> {
    let job: AdoptionJob = serde_json::from_slice(&read_file(ops, path)?)
        .map_err(|_| xpanel_err(ErrorCode::Validation, "the job file is not an in-place job"))?;
    validate(&job)?;
    Ok(job)
}

/// The account's changes, each with what undoes it, decided once and kept in the work folder.
pub fn list(ops: &dyn Ops, job: &AdoptionJob) -> Result<Value> {
    let ctx = Ctx::load(ops, job)?;
    let path = job.work.join("changes.json");
    let changes = match fs::read(ctx.full(&path)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| broken(&path))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut notes = Notes::default();
            let changes = Changes {
                changes: name_changes(together(decide(&ctx, &mut notes)?)),
                notices: notes.0,
            };
            let bytes = serde_json::to_vec_pretty(&changes).map_err(|_| broken(&path))?;
            write_private(ops, &path, &bytes)?;
            changes
        }
        Err(e) => return Err(unreadable(&path, &e)),
    };
    let list = AdoptionList {
        changes: changes
            .changes
            .iter()
            .map(|c| Adoption {
                name: c.name.clone(),
                undo: undo_of(&ctx, c),
            })
            .collect(),
        notices: changes.notices,
    };
    serde_json::to_value(list).map_err(|_| broken(&path))
}

/// Makes one change of the list.
pub fn run_change(ops: &dyn Ops, job: &AdoptionJob, name: &str) -> Result<Value> {
    let ctx = Ctx::load(ops, job)?;
    let change = find_change(&ctx, name)?;
    let mut notes = Notes::default();
    act(&ctx, &change.action, &mut notes)?;
    Ok(json!({ "change": change.name, "notices": notes.0 }))
}

/// Puts back a change whose undo is [`Undo::Adoption`], as far as it was made.
pub fn undo_change(ops: &dyn Ops, job: &AdoptionJob, name: &str) -> Result<Value> {
    let ctx = Ctx::load(ops, job)?;
    let change = find_change(&ctx, name)?;
    if !matches!(undo_of(&ctx, &change), Undo::Adoption { .. }) {
        return Err(engine_undoes());
    }
    unact(&ctx, &change.action)?;
    Ok(json!({ "change": change.name, "undone": true }))
}

fn engine_undoes() -> XpanelError {
    xpanel_err(
        ErrorCode::Validation,
        "the engine puts this change back itself",
    )
}

fn find_change(ctx: &Ctx<'_>, name: &str) -> Result<Change> {
    let path = ctx.job.work.join("changes.json");
    let bytes = fs::read(ctx.full(&path)).map_err(|e| unreadable(&path, &e))?;
    let changes: Changes = serde_json::from_slice(&bytes).map_err(|_| broken(&path))?;
    changes
        .changes
        .into_iter()
        .find(|c| c.name == name)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::NotFound,
                format!("the account has no change named {name}"),
            )
        })
}

/// What undoes a change, as the engine journals it before the change is made.
fn undo_of(ctx: &Ctx<'_>, change: &Change) -> Undo {
    match &change.action {
        // The snapshot's settings, which hold the identity files, are put back after the
        // packages the install brought are gone: their removal needs the users it made.
        Action::Identity(_) => Undo::None,
        Action::Rename { from, to } => Undo::Rename {
            from: from.clone(),
            to: to.clone(),
        },
        Action::Renumber { trees, .. } => Undo::Owners {
            paths: trees.clone(),
        },
        Action::Database(record) => db::undo_of(record),
        Action::MakeDir { .. }
        | Action::Fresh { .. }
        | Action::Give { .. }
        | Action::Rewrite { .. }
        | Action::Unlock { .. }
        | Action::Relink { .. }
        | Action::Create { .. }
        | Action::Chmod { .. }
        | Action::Trash { .. }
        | Action::Acl { .. }
        | Action::Mailbox { .. }
        | Action::Moves { .. }
        | Action::Edits { .. } => Undo::Adoption {
            account: ctx.job.account.clone(),
            change: change.name.clone(),
        },
    }
}

/// Names each change after its kind and subject: unique, at most 200 characters, no control
/// character, so the engine can name its journal step after it.
fn name_changes(actions: Vec<Action>) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::with_capacity(actions.len());
    for action in actions {
        let (kind, subject) = match &action {
            Action::Identity(_) => ("identity", None),
            Action::Rename { from, .. } => ("rename", Some(from.display().to_string())),
            Action::MakeDir { path } => ("make-folder", Some(path.display().to_string())),
            Action::Fresh { path } => ("fresh", Some(path.display().to_string())),
            Action::Renumber { .. } => ("owners", None),
            Action::Give { trees, entries, .. } => (
                "give",
                trees
                    .first()
                    .or(entries.first())
                    .map(|p| p.display().to_string()),
            ),
            Action::Rewrite { path, .. } => ("rewrite", Some(path.display().to_string())),
            Action::Unlock { path, .. } => ("unlock", Some(path.display().to_string())),
            Action::Relink { path, .. } => ("relink", Some(path.display().to_string())),
            Action::Create { path, .. } => ("create", Some(path.display().to_string())),
            Action::Chmod { path, .. } => ("mode", Some(path.display().to_string())),
            Action::Trash { path, .. } => ("trash", Some(path.display().to_string())),
            Action::Acl { path, .. } => ("acl", Some(path.display().to_string())),
            Action::Mailbox { address, .. } => ("mailbox", Some(address.clone())),
            Action::Moves { moves } => {
                ("moves", moves.first().map(|m| m.from.display().to_string()))
            }
            Action::Edits { edits } => ("edits", Some(edits.len().to_string())),
            Action::Database(record) => ("database", Some(record.from.clone())),
        };
        let mut name = match subject {
            Some(subject) => format!("{kind} {subject}")
                .chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .take(180)
                .collect(),
            None => kind.to_owned(),
        };
        if out.iter().any(|c| c.name == name) {
            name = format!("{name} #{}", out.len() + 1);
        }
        out.push(Change { name, action });
    }
    out
}

/// How many edits one step makes at most: its line in the log shows the run goes on.
const EDITS_IN_A_STEP: usize = 1000;

/// The same changes with the edits that follow each other put together.
fn together(actions: Vec<Action>) -> Vec<Action> {
    let mut out: Vec<Action> = Vec::new();
    for action in actions {
        match (out.last_mut(), action) {
            (
                Some(Action::Edits { edits }),
                action @ (Action::Rewrite { .. } | Action::Relink { .. } | Action::Chmod { .. }),
            ) if edits.len() < EDITS_IN_A_STEP => edits.push(action),
            (
                _,
                action @ (Action::Rewrite { .. } | Action::Relink { .. } | Action::Chmod { .. }),
            ) => {
                out.push(Action::Edits {
                    edits: vec![action],
                });
            }
            (_, action) => out.push(action),
        }
    }
    out
}

/// Every change of the account, in the order the engine makes them, after every refusal: a pair
/// on two filesystems, a name or id another user holds, a database that cannot move.
fn decide(ctx: &Ctx<'_>, notes: &mut Notes) -> Result<Vec<Action>> {
    let identity = resolve_identity(ctx)?;
    let (old, new) = (ctx.old_home(), ctx.moved_home());
    if old != new {
        rename_pair(ctx, old, &new, &new)?;
    }
    let beside = new != ctx.home();
    if beside && ctx.exists(ctx.home()) {
        let shown = ctx.home().display();
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{shown} already exists, so the account's home cannot be made there"),
        ));
    }
    let mail = mail::decide(ctx, notes)?;
    let edits = edits(ctx, notes)?;
    let databases = db::decide(ctx, notes)?;
    let mut out = vec![Action::Identity(identity.clone())];
    if beside {
        let path = ctx.home().to_path_buf();
        out.push(Action::Fresh { path: path.clone() });
        out.push(Action::MakeDir { path });
        make_way(ctx, &new, &mut out);
    }
    if old != new {
        out.push(Action::Rename {
            from: old.to_path_buf(),
            to: new.clone(),
        });
    }
    out.extend(locked(ctx, &identity, &edits)?);
    out.push(Action::Renumber {
        trees: std::iter::once(new)
            .chain(ctx.job.trees.iter().cloned())
            .collect(),
        old_uid: identity.old_uid,
        old_gid: identity.old_gid,
        own_group: identity.group != GroupChange::Created,
    });
    out.extend(site_folders(ctx, &identity)?);
    out.extend(roots_files(ctx)?);
    // The folders above a place in the home are made already.
    let mail =
        (mail.into_iter()).filter(|a| !matches!(a, Action::MakeDir { .. }) || !out.contains(a));
    out.extend(mail.collect::<Vec<_>>());
    out.extend(edits);
    out.extend(calendar_store(ctx, notes));
    out.extend(databases);
    Ok(out)
}

/// The entries of the home the account's new numbers or an edit must reach, but a flag keeps from
/// every change.
fn locked(ctx: &Ctx<'_>, identity: &Identity, edits: &[Action]) -> Result<Vec<Action>> {
    let edited: BTreeSet<&Path> = (edits.iter())
        .filter_map(|a| match a {
            Action::Rewrite { path, .. } => Some(path.as_path()),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    visit_tree(ctx, &[ctx.now(&ctx.moved_home())], &[], |path, entry, m| {
        let path = ctx.rebase(path);
        let reached = m.uid == identity.old_uid || edited.contains(path.as_path());
        if !reached || !(m.is_file() || m.is_dir()) {
            return Ok(());
        }
        // A filesystem without attribute flags has none.
        let kept = ctx.ops.flags(entry).unwrap_or(0) & KEEP_IN_PLACE;
        if kept != 0 {
            out.push(Action::Unlock {
                path,
                uid: m.uid,
                gid: m.gid,
                kept,
            });
        }
        Ok(())
    })?;
    Ok(out)
}

/// The folders on the way from the home to each site's document root that are not the account's
/// (HestiaCP's `web/` is root's, mode 0751): xPanel makes a site's folders in them as the account.
/// Each is given to the account with its owner and mode recorded, and both are given back.
fn site_folders(ctx: &Ctx<'_>, identity: &Identity) -> Result<Option<Action>> {
    let mut entries = BTreeSet::new();
    for rel in &ctx.adopt.doc_roots {
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!(
                    "the document root {} is not a path below the home",
                    rel.display()
                ),
            ));
        }
        let mut path = ctx.home().to_path_buf();
        for part in rel.components() {
            path.push(part);
            match ctx.stat(&ctx.now(&path)) {
                Ok(m) if m.is_dir() => {
                    if m.uid != identity.old_uid && m.uid != identity.new_uid {
                        entries.insert(path.clone());
                    }
                }
                // A folder not made yet is made by xPanel; a file or a link is not walked through.
                _ => break,
            }
        }
    }
    Ok((!entries.is_empty()).then(|| Action::Give {
        list: ctx.job.snapshot.join("owners-site-folders.list"),
        trees: Vec::new(),
        entries: entries.into_iter().collect(),
        modes: false,
    }))
}

/// What root owns in a site of aaPanel, whose file manager and tasks work as root: here both work
/// as the account, which could not change it. An entry locked against every change stays root's.
fn roots_files(ctx: &Ctx<'_>) -> Result<Option<Action>> {
    let mut entries = Vec::new();
    if ctx.job.panel == Panel::Aapanel {
        visit_tree(ctx, &[ctx.now(&ctx.moved_home())], &[], |path, entry, m| {
            if m.uid == 0
                && (m.is_file() || m.is_dir())
                && ctx.ops.flags(entry).unwrap_or(0) & KEEP_IN_PLACE == 0
            {
                entries.push(ctx.rebase(path));
            }
            Ok(())
        })?;
    }
    Ok((!entries.is_empty()).then(|| Action::Give {
        list: ctx.job.snapshot.join("owners-root.list"),
        trees: Vec::new(),
        entries,
        modes: false,
    }))
}

/// A rename from `from` to `to` (where both lie now), `target` being where `to` lies once the home
/// is renamed: refused when `to` is taken, when `from` is a mount point, and when the two lie on
/// different filesystems, since a rename there would be a copy.
pub(crate) fn rename_pair(ctx: &Ctx<'_>, from: &Path, to: &Path, target: &Path) -> Result<()> {
    let (shown_from, shown_to) = (from.display(), target.display());
    let m = ctx.stat(from).map_err(|e| unreadable(from, &e))?;
    if ctx.exists(to) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{shown_to} already exists, so {shown_from} cannot be renamed to it"),
        ));
    }
    let parent = from.parent().unwrap_or(from);
    if ctx.stat(parent).map_err(|e| unreadable(parent, &e))?.dev != m.dev {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{shown_from} is a mount point; it cannot be renamed in place"),
        ));
    }
    if ctx.device_of(target.parent().unwrap_or(target))? != m.dev {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "{shown_from} and {shown_to} are on different filesystems; a rename there would be a copy"
            ),
        ));
    }
    Ok(())
}

fn act(ctx: &Ctx<'_>, action: &Action, notes: &mut Notes) -> Result<()> {
    match action {
        Action::Identity(i) => apply_identity(ctx, i),
        Action::Rename { from, to } => rename_once(ctx, from, to),
        Action::MakeDir { path } => make_dir(ctx, path),
        Action::Fresh { .. } => Ok(()),
        Action::Renumber {
            trees,
            old_uid,
            old_gid,
            own_group,
        } => {
            let (uid, gid) = (ctx.job.uid, ctx.job.gid);
            let ours = |id: u32| id == *old_uid || id == uid;
            visit_tree(ctx, trees, &[], |path, entry, m| {
                let linked = m.is_link() && !ours(m.uid) && names_own(ctx, path, entry, ours);
                let new_uid = if m.uid == *old_uid || linked {
                    uid
                } else {
                    m.uid
                };
                let regroup = linked
                    || if *own_group {
                        m.gid == *old_gid
                    } else {
                        m.uid == *old_uid
                    };
                let new_gid = if regroup { gid } else { m.gid };
                if (new_uid, new_gid) != (m.uid, m.gid) {
                    ctx.ops
                        .lchown(entry, new_uid, new_gid)
                        .map_err(|e| unchangeable(path, &e))?;
                }
                Ok(())
            })
        }
        Action::Give {
            list,
            trees,
            entries,
            modes,
        } => give(ctx, list, trees, entries, *modes),
        Action::Rewrite { path, saved, with } => rewrite(ctx, path, saved, with),
        Action::Unlock { path, kept, .. } => {
            let now = ctx.flags(path).map_err(|e| unreadable(path, &e))?;
            if now & kept != 0 {
                ctx.set_flags(path, now & !kept)
                    .map_err(|e| unchangeable(path, &e))?;
            }
            own(ctx, path, ctx.job.uid, ctx.job.gid)
        }
        Action::Relink { path, from, to } => relink(ctx, path, from, to),
        Action::Create { path, with, mode } => create(ctx, path, with, *mode),
        Action::Chmod { path, from, to } => chmod_once(ctx, path, *from, *to),
        Action::Trash { path, id, kept, .. } => trash(ctx, path, id, *kept),
        Action::Acl { path, entry } => {
            if acl_entry(ctx, path)?.as_deref() == Some(entry.as_str()) {
                let name = entry.rsplit_once(':').map_or(entry.as_str(), |(n, _)| n);
                run_ok(ctx, &["/usr/bin/setfacl", "-x", name, path_str(path)?])?;
            }
            Ok(())
        }
        Action::Mailbox {
            maildir,
            inbox,
            record,
            ..
        } => mail::restructure(ctx, maildir, inbox.as_deref(), record, notes),
        Action::Moves { moves } => {
            for m in moves {
                if !ctx.exists(&m.from) && !ctx.exists(&m.to) {
                    notes.warn(
                        "file-gone",
                        "this file is no longer there; nothing of it was moved",
                        Some(m.from.display().to_string()),
                    );
                    continue;
                }
                make_parents(ctx, &m.to)?;
                rename_once(ctx, &m.from, &m.to)?;
            }
            Ok(())
        }
        Action::Edits { edits } => edits.iter().try_for_each(|e| act(ctx, e, notes)),
        Action::Database(record) => db::restructure(ctx, record, notes),
    }
}

/// Whether the link at `path` names something of the account. The web server follows a site's
/// link only when both have one owner, so a link that root made to the account's own files has to
/// be the account's too.
fn names_own(ctx: &Ctx<'_>, path: &Path, entry: &Path, ours: impl Fn(u32) -> bool) -> bool {
    let Ok(to) = fs::read_link(entry) else {
        return false;
    };
    // A link into the old home counts for what lies there now.
    let to = ctx.rebase(&path.parent().unwrap_or(path).join(to));
    fs::canonicalize(ctx.full(&to))
        .and_then(|to| ctx.ops.stat(&to))
        .is_ok_and(|to| ours(to.uid))
}

/// Puts back a change whose undo is [`Undo::Adoption`].
fn unact(ctx: &Ctx<'_>, action: &Action) -> Result<()> {
    match action {
        Action::MakeDir { path } => match ctx.entry(path).and_then(|(_dir, e)| fs::remove_dir(e)) {
            Ok(()) => Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(unchangeable(path, &e)),
        },
        Action::Fresh { path } if ctx.exists(path) => aside(ctx, path),
        Action::Fresh { .. } => Ok(()),
        Action::Give { list, trees, .. } => {
            owners_back(ctx, list)?;
            newer_back(ctx, trees)
        }
        Action::Rewrite { path, saved, .. } => restore(ctx, path, saved),
        Action::Unlock {
            path,
            uid,
            gid,
            kept,
        } => {
            // A locked file has its owner back already.
            let now = ctx.flags(path).map_err(|e| unreadable(path, &e))?;
            if now & kept != *kept {
                own(ctx, path, *uid, *gid)?;
            }
            add_flags(ctx, path, *kept)
        }
        Action::Relink { path, from, to } => relink(ctx, path, to, from),
        Action::Create { path, with, .. } => uncreate(ctx, path, with),
        Action::Chmod { path, from, to } => chmod_once(ctx, path, *to, *from),
        Action::Trash {
            path,
            id,
            made,
            kept,
        } => {
            let (item, meta) = trash_paths(ctx, id);
            if ctx.exists(&item) {
                put_back(ctx, &item, path)?;
            }
            add_flags(ctx, path, *kept)?;
            match ctx.entry(&meta).and_then(|(_dir, e)| fs::remove_file(e)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(unchangeable(&meta, &e)),
            }
            if *made {
                // Only an empty folder goes; another item in it keeps it.
                let trash = ctx.entry(&trash_folder(ctx));
                let _ = trash.and_then(|(_dir, e)| fs::remove_dir(e));
            }
            Ok(())
        }
        Action::Acl { path, entry } => {
            if acl_entry(ctx, path)?.is_none() {
                run_ok(ctx, &["/usr/bin/setfacl", "-m", entry, path_str(path)?])?;
            }
            Ok(())
        }
        Action::Mailbox {
            maildir, record, ..
        } => mail::put_back(ctx, maildir, record),
        Action::Edits { edits } => {
            // One that cannot be put back does not keep the others.
            let failed: Vec<XpanelError> = (edits.iter().rev())
                .filter_map(|e| unact(ctx, e).err())
                .collect();
            match failed.first() {
                None => Ok(()),
                Some(first) => Err(xpanel_err(
                    first.code,
                    (failed.iter().map(|e| e.message.as_str()))
                        .collect::<Vec<_>>()
                        .join("; "),
                )),
            }
        }
        Action::Moves { moves } => {
            for m in moves.iter().rev() {
                if ctx.exists(&m.to) {
                    put_back(ctx, &m.to, &m.from)?;
                }
            }
            Ok(())
        }
        Action::Identity(_)
        | Action::Rename { .. }
        | Action::Renumber { .. }
        | Action::Database(_) => Err(engine_undoes()),
    }
}

// --- Identity (O7) ------------------------------------------------------------------------------

/// `/etc/passwd` or `/etc/group` as rows of fields.
struct Table(Vec<Vec<String>>);

impl Table {
    fn read(ctx: &Ctx<'_>, file: &str) -> Result<Table> {
        let text = fs::read_to_string(ctx.full(Path::new(file)))
            .map_err(|e| unreadable(Path::new(file), &e))?;
        Ok(Table(
            text.lines()
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l.split(':').map(str::to_owned).collect())
                .collect(),
        ))
    }

    fn row(&self, name: &str) -> Option<&Vec<String>> {
        self.0.iter().find(|r| r[0] == name)
    }

    fn id(row: &[String]) -> Option<u32> {
        row.get(2).and_then(|v| v.parse().ok())
    }

    fn holder(&self, id: u32) -> Option<&str> {
        self.0
            .iter()
            .find(|r| Table::id(r) == Some(id))
            .map(|r| r[0].as_str())
    }
}

/// The account's identity change, read from `/etc/passwd` and `/etc/group`. Every refusal of
/// the identity change is decided here.
fn resolve_identity(ctx: &Ctx<'_>) -> Result<Identity> {
    let passwd = Table::read(ctx, "/etc/passwd")?;
    let group = Table::read(ctx, "/etc/group")?;
    let (job, owners) = (ctx.job, ctx.adopt.owners);
    let shared = job.shared_login.is_some();
    let login = job.shared_login.as_ref().unwrap_or(&job.account);
    let Some(row) = passwd.row(login) else {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            format!("user {login} is not in /etc/passwd"),
        ));
    };
    let old_gid = row.get(3).and_then(|g| g.parse().ok());
    if Table::id(row) != Some(owners.uid) || old_gid != Some(owners.gid) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("the ids of user {login} changed since the plan was read; read it again"),
        ));
    }
    // aaPanel gives the user of its mail one, and the folder of a mail domain holds only mail.
    let mail = shared && (ctx.adopt.place.as_ref()).is_some_and(|p| p.starts_with("mail"));
    if owners.uid == 0 || (owners.uid < MIN_SOURCE_UID && !mail) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("user {login} has a system uid; its files are not adopted"),
        ));
    }
    let old_group = group.holder(owners.gid).map(str::to_owned);
    let own = !shared && old_group.as_deref() == Some(login.as_str());
    let user = &job.user;
    let refuse = |message: String| Err(xpanel_err(ErrorCode::Conflict, message));
    if user != login && passwd.row(user).is_some() {
        return refuse(format!("a user named {user} already exists"));
    }
    if passwd.holder(job.uid).is_some_and(|h| shared || h != login) {
        let uid = job.uid;
        return refuse(format!("uid {uid} is held by another user"));
    }
    if group
        .holder(job.gid)
        .is_some_and(|h| !(own && Some(h) == old_group.as_deref()))
    {
        let gid = job.gid;
        return refuse(format!("gid {gid} is held by another group"));
    }
    if group.row(user).is_some() && !(own && old_group.as_deref() == Some(user.as_str())) {
        return refuse(format!("a group named {user} already exists"));
    }
    Ok(Identity {
        old_login: login.clone(),
        new_login: user.clone(),
        old_uid: owners.uid,
        old_gid: owners.gid,
        new_uid: job.uid,
        new_gid: job.gid,
        group: match (own, old_group.as_deref() == Some(user.as_str())) {
            (true, true) => GroupChange::Kept,
            (true, false) => GroupChange::Renamed,
            (false, _) => GroupChange::Created,
        },
        old_group: old_group.unwrap_or_default(),
        login: match shared {
            true => LoginChange::Shared {
                shell: row.get(6).cloned().unwrap_or_default(),
            },
            false => LoginChange::Renamed,
        },
        new_home: job.home.clone(),
    })
}

fn apply_identity(ctx: &Ctx<'_>, i: &Identity) -> Result<()> {
    // Nothing of the account may run while its login and its files change. What runs as a login that
    // stays need not be the account's: the engine has stopped the servers and services of the sites.
    let old_uid = i.old_uid.to_string();
    let flags: &[&str] = match i.login {
        LoginChange::Renamed => &["-u", "-U"],
        LoginChange::Shared { .. } => &[],
    };
    for flag in flags {
        let out = run(ctx, &["/usr/bin/pkill", "-KILL", flag, &old_uid])?;
        if !matches!(out.status, 0 | 1) {
            return Err(failed("/usr/bin/pkill", &out));
        }
    }
    let passwd = Table::read(ctx, "/etc/passwd")?;
    if i.login == LoginChange::Renamed
        && i.old_login != i.new_login
        && passwd.row(&i.old_login).is_some()
        && passwd.row(&i.new_login).is_none()
    {
        run_ok(
            ctx,
            &["/usr/sbin/usermod", "-l", &i.new_login, &i.old_login],
        )?;
    }
    let group = Table::read(ctx, "/etc/group")?;
    match i.group {
        GroupChange::Renamed
            if group.row(&i.old_group).is_some() && group.row(&i.new_login).is_none() =>
        {
            run_ok(
                ctx,
                &["/usr/sbin/groupmod", "-n", &i.new_login, &i.old_group],
            )?;
        }
        GroupChange::Created if group.row(&i.new_login).is_none() => {
            let gid = i.new_gid.to_string();
            run_ok(ctx, &["/usr/sbin/groupadd", "-g", &gid, &i.new_login])?;
        }
        _ => {}
    }
    if let LoginChange::Shared { shell } = &i.login
        && passwd.row(&i.new_login).is_none()
    {
        make_login(ctx, i, shell)?;
    }
    // `usermod -u` is not used: it gives only the home to the new uid; the owners change gives
    // every file.
    set_fields(
        ctx,
        "/etc/passwd",
        &i.new_login,
        &[
            (2, i.new_uid.to_string()),
            (3, i.new_gid.to_string()),
            (5, path_str(&i.new_home)?.to_owned()),
        ],
    )?;
    if i.group != GroupChange::Created {
        set_fields(
            ctx,
            "/etc/group",
            &i.new_login,
            &[(2, i.new_gid.to_string())],
        )?;
    }
    if ctx.exists(Path::new("/usr/sbin/nscd")) {
        for table in ["passwd", "group"] {
            run(ctx, &["/usr/sbin/nscd", "-i", table])?;
        }
    }
    Ok(())
}

/// Makes the login of an account that had none of its own, without its home.
fn make_login(ctx: &Ctx<'_>, i: &Identity, shell: &str) -> Result<()> {
    let (uid, gid) = (i.new_uid.to_string(), i.new_gid.to_string());
    let shell = match shell {
        "" => "/sbin/nologin",
        shell => shell,
    };
    let (home, name) = (path_str(&i.new_home)?, i.new_login.as_str());
    run_ok(
        ctx,
        &[
            "/usr/sbin/useradd",
            "-u",
            &uid,
            "-g",
            &gid,
            "-d",
            home,
            "-s",
            shell,
            "-M",
            "-N",
            name,
        ],
    )?;
    // Enterprise Linux gives each new login a file for local mail, which the way back would leave.
    let spool = Path::new("/var/spool/mail").join(name);
    if ctx.stat(&spool).is_ok_and(|m| m.is_file() && m.size == 0) {
        ctx.entry(&spool)
            .and_then(|(_dir, entry)| fs::remove_file(entry))
            .map_err(|e| unchangeable(&spool, &e))?;
    }
    Ok(())
}

/// Sets fields of the row `name` of `file` and writes the file whole by a rename, keeping its
/// mode, owner and SELinux label.
fn set_fields(ctx: &Ctx<'_>, file: &str, name: &str, changes: &[(usize, String)]) -> Result<()> {
    let server = Path::new(file);
    let full = ctx.full(server);
    let text = fs::read_to_string(&full).map_err(|e| unreadable(server, &e))?;
    let (mut found, mut changed) = (false, false);
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, end) = line
            .strip_suffix('\n')
            .map_or((line, ""), |body| (body, "\n"));
        let mut fields: Vec<String> = body.split(':').map(str::to_owned).collect();
        if fields[0] != name {
            out.push_str(line);
            continue;
        }
        found = true;
        for (at, value) in changes {
            if let Some(field) = fields.get_mut(*at)
                && field != value
            {
                field.clone_from(value);
                changed = true;
            }
        }
        out.push_str(&fields.join(":"));
        out.push_str(end);
    }
    if !found {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            format!("{name} was not found in {file}"),
        ));
    }
    if !changed {
        return Ok(());
    }
    let meta = fs::metadata(&full).map_err(|e| unreadable(server, &e))?;
    let tmp = full.with_file_name(format!(".{}.xpanel-inplace", file_name(&full)));
    let written = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(out.as_bytes())?;
        std::os::unix::fs::fchown(&f, Some(meta.uid()), Some(meta.gid()))?;
        f.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o7777))?;
        f.sync_all()?;
        fs::rename(&tmp, &full)?;
        sync_parent(&full)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(unchangeable(server, &e));
    }
    if ctx.exists(Path::new("/sys/fs/selinux/enforce"))
        && ctx.exists(Path::new("/usr/sbin/restorecon"))
    {
        run_ok(ctx, &["/usr/sbin/restorecon", file])?;
    }
    Ok(())
}

// --- Renames, owners, rewrites ------------------------------------------------------------------

/// Renames `from` to `to` unless that is already done; never replaces what `to` holds.
pub(crate) fn rename_once(ctx: &Ctx<'_>, from: &Path, to: &Path) -> Result<()> {
    let (shown_from, shown_to) = (from.display(), to.display());
    match (ctx.stat(from), ctx.stat(to)) {
        (Ok(_), Err(e)) if e.kind() == io::ErrorKind::NotFound => {
            use nix::fcntl::{AT_FDCWD, RenameFlags, renameat2};
            let (_from_dir, old) = ctx.entry(from).map_err(|e| unchangeable(from, &e))?;
            let (_to_dir, new) = ctx.entry(to).map_err(|e| unchangeable(to, &e))?;
            renameat2(
                AT_FDCWD,
                &old,
                AT_FDCWD,
                &new,
                RenameFlags::RENAME_NOREPLACE,
            )
            .map_err(|e| unchangeable(from, &io::Error::from(e)))
        }
        (Err(e), Ok(_)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        (Ok(_), Ok(_)) => Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{shown_to} already exists, so {shown_from} cannot be renamed to it"),
        )),
        (Err(e), _) => Err(unreadable(from, &e)),
        (_, Err(e)) => Err(unreadable(to, &e)),
    }
}

/// Puts `from` back at `to`, where it lay before the run. What lies there now, made since the
/// cutover (a folder xPanel gives each home, Dovecot's new indexes), is set aside first.
pub(crate) fn put_back(ctx: &Ctx<'_>, from: &Path, to: &Path) -> Result<()> {
    if ctx.exists(from) && ctx.exists(to) {
        aside(ctx, to)?;
    }
    rename_once(ctx, from, to)
}

/// Moves what came to `path` since the cutover to the run's quarantine of such things.
pub(crate) fn aside(ctx: &Ctx<'_>, path: &Path) -> Result<()> {
    set_aside(ctx.host(), &ctx.job.run, path)
        .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, e.to_string()))
}

/// Makes the missing folders above `path`, each 0700 and root's.
pub(crate) fn make_parents(ctx: &Ctx<'_>, path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    match safe_path::folder(&ctx.full(parent), false) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(ctx.full(parent))
            .map_err(|e| unchangeable(parent, &e)),
        Err(e) => Err(unchangeable(parent, &e)),
    }
}

fn make_dir(ctx: &Ctx<'_>, path: &Path) -> Result<()> {
    let done = (|| -> io::Result<()> {
        let (_dir, entry) = ctx.entry(path)?;
        match fs::DirBuilder::new().mode(0o700).create(&entry) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return safe_path::folder(&ctx.full(path), false).map(|_| ());
            }
            Err(e) => return Err(e),
        }
        ctx.ops.lchown(&entry, ctx.job.uid, ctx.job.gid)?;
        safe_path::set_mode(&entry, 0o700)
    })();
    done.map_err(|e| unchangeable(path, &e))
}

/// Gives `each` every one of `entries` there and every entry below `trees`, without following a
/// link or crossing into another filesystem: its path, the entry in its opened folder, and what it
/// is.
fn visit_tree(
    ctx: &Ctx<'_>,
    trees: &[PathBuf],
    entries: &[PathBuf],
    mut each: impl FnMut(&Path, &Path, Meta) -> Result<()>,
) -> Result<()> {
    for path in entries {
        if let Ok((_dir, entry)) = ctx.entry(path)
            && let Ok(m) = ctx.ops.stat(&entry)
        {
            each(path, &entry, m)?;
        }
    }
    for root in trees {
        let opened = ctx.entry(root).and_then(|(dir, entry)| {
            let top = ctx.ops.stat(&entry)?;
            Ok((dir, entry, top))
        });
        let (_dir, entry, top) = match opened {
            Ok(opened) => opened,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(unreadable(root, &e)),
        };
        each(root, &entry, top)?;
        if !top.is_dir() {
            continue;
        }
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let listed = safe_path::folder(&ctx.full(&dir), false)
                .and_then(|open| safe_path::names_in(&open).map(|names| (open, names)));
            let (open, names) = match listed {
                Ok(listed) => listed,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(unreadable(&dir, &e)),
            };
            for name in names {
                let path = dir.join(&name);
                let entry = safe_path::at(&open).join(&name);
                let m = match ctx.ops.stat(&entry) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(unreadable(&path, &e)),
                };
                if m.dev != top.dev {
                    continue;
                }
                each(&path, &entry, m)?;
                if m.is_dir() {
                    stack.push(path);
                }
            }
        }
    }
    Ok(())
}

/// Gives every entry below `trees` and each of `entries` to the account. Each entry's owner and
/// mode go to `list` (records `uid:gid:mode:path` ended by NUL), synced, before any changes; run
/// again, it lists and changes only what is left.
fn give(
    ctx: &Ctx<'_>,
    list: &Path,
    trees: &[PathBuf],
    entries: &[PathBuf],
    modes: bool,
) -> Result<()> {
    let (uid, gid) = (ctx.job.uid, ctx.job.gid);
    let mut planned = Vec::new();
    visit_tree(ctx, trees, entries, |path, _, m| {
        // A second name of a file of root is not the account's to have.
        if m.is_file() && m.nlink > 1 && m.uid == 0 {
            return Ok(());
        }
        let mode = (modes && !m.is_link())
            .then(|| if m.is_dir() { 0o700 } else { m.mode & 0o700 })
            .filter(|mode| *mode != m.mode & 0o7777);
        if (uid, gid) != (m.uid, m.gid) || mode.is_some() {
            planned.push((path.to_path_buf(), m, mode));
        }
        Ok(())
    })?;
    let mut bytes = Vec::new();
    for (path, m, _) in &planned {
        bytes.extend_from_slice(format!("{}:{}:{}:", m.uid, m.gid, m.mode & 0o7777).as_bytes());
        bytes.extend_from_slice(path.as_os_str().as_bytes());
        bytes.push(0);
    }
    make_parents(ctx, list)?;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(ctx.full(list))
        .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_data()))
        .map_err(|e| unchangeable(list, &e))?;
    for (path, m, mode) in planned {
        let (_dir, entry) = ctx.entry(&path).map_err(|e| unchangeable(&path, &e))?;
        if (uid, gid) != (m.uid, m.gid) {
            ctx.ops
                .lchown(&entry, uid, gid)
                .map_err(|e| unchangeable(&path, &e))?;
        }
        if let Some(mode) = mode {
            safe_path::set_mode(&entry, mode).map_err(|e| unchangeable(&path, &e))?;
        }
    }
    Ok(())
}

/// Gives every entry of `list` its uid, gid and mode back, newest first. A file gets no
/// set-user-ID or set-group-ID bit back: the account had it since and may have put its own there.
fn owners_back(ctx: &Ctx<'_>, list: &Path) -> Result<()> {
    let bytes = match fs::read(ctx.full(list)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unreadable(list, &e)),
    };
    for record in bytes.split(|b| *b == 0).filter(|r| !r.is_empty()).rev() {
        let mut parts = record.splitn(4, |b| *b == b':');
        let mut number = || {
            parts
                .next()
                .and_then(|p| std::str::from_utf8(p).ok())
                .and_then(|p| p.parse::<u32>().ok())
        };
        let (Some(uid), Some(gid), Some(mode)) = (number(), number(), number()) else {
            return Err(broken(list));
        };
        let Some(path) = parts.next() else {
            return Err(broken(list));
        };
        let path = Path::new(std::ffi::OsStr::from_bytes(path));
        let Ok((_dir, entry)) = ctx.entry(path) else {
            continue;
        };
        let Ok(m) = ctx.ops.stat(&entry) else {
            continue;
        };
        if (m.uid, m.gid) != (uid, gid) {
            ctx.ops
                .lchown(&entry, uid, gid)
                .map_err(|e| unchangeable(path, &e))?;
        }
        let mode = if m.is_file() { mode & 0o1777 } else { mode };
        if !m.is_link() && m.mode & 0o7777 != mode {
            safe_path::set_mode(&entry, mode).map_err(|e| unchangeable(path, &e))?;
        }
    }
    Ok(())
}

/// Gives what came into `trees` since they were the account's, a new letter for one, to the owner
/// of the folder it lies in: the list of the old owners does not have it, and the old mail server
/// could not read it. A folder comes before what it holds, so its owner is the old one by then.
fn newer_back(ctx: &Ctx<'_>, trees: &[PathBuf]) -> Result<()> {
    visit_tree(ctx, trees, &[], |path, entry, m| {
        if m.uid != ctx.job.uid || trees.iter().any(|t| t == path) {
            return Ok(());
        }
        let folder = path.parent().unwrap_or(path);
        let owner = ctx.stat(folder).map_err(|e| unreadable(folder, &e))?;
        if (m.uid, m.gid) == (owner.uid, owner.gid) {
            return Ok(());
        }
        ctx.ops
            .lchown(entry, owner.uid, owner.gid)
            .map_err(|e| unchangeable(path, &e))
    })
}

/// Writes the new bytes of `path`, its old bytes and mtime saved first. The new bytes are made
/// from the saved ones, so a resumed run writes the same.
pub(crate) fn rewrite(ctx: &Ctx<'_>, path: &Path, saved: &Path, with: &Content) -> Result<()> {
    let m = ctx.stat(path).map_err(|e| unreadable(path, &e))?;
    if !m.is_file() {
        let shown = path.display();
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{shown} is no longer a regular file; it was not rewritten"),
        ));
    }
    ctx.no_foreign_link(path)?;
    let full_saved = ctx.full(saved);
    if !full_saved.exists() {
        let (old, mtime) = open_file(ctx, path, false)
            .and_then(|mut f| {
                let mut old = Vec::new();
                f.read_to_end(&mut old)?;
                Ok((old, f.metadata()?.modified()?))
            })
            .map_err(|e| unreadable(path, &e))?;
        write_private(ctx.ops, saved, &old)?;
        File::options()
            .write(true)
            .open(&full_saved)
            .and_then(|f| f.set_modified(mtime))
            .map_err(|e| unchangeable(saved, &e))?;
    }
    let old = fs::read(&full_saved).map_err(|e| unreadable(saved, &e))?;
    let mtime = fs::symlink_metadata(&full_saved)
        .and_then(|m| m.modified())
        .map_err(|e| unreadable(saved, &e))?;
    let new = match with {
        Content::Sidecar { path: sidecar } => {
            let given = fs::read(ctx.full(sidecar)).map_err(|e| unreadable(sidecar, &e))?;
            match rehomed(ctx, &given) {
                Rehomed::New(new) => new,
                _ => given,
            }
        }
        Content::HomePath => match rehomed(ctx, &old) {
            Rehomed::New(new) => new,
            _ => old.clone(),
        },
        Content::Subscriptions => match std::str::from_utf8(&old) {
            Ok(text) => crate::cpanel_import::subscribed_on_disk(text).into_bytes(),
            Err(_) => old.clone(),
        },
    };
    write_in_place(ctx, path, &new, mtime)
}

/// Writes the bytes and mtime `saved` keeps back into `path`; nothing when it was never saved.
pub(crate) fn restore(ctx: &Ctx<'_>, path: &Path, saved: &Path) -> Result<()> {
    match fs::read(ctx.full(saved)) {
        Ok(old) => {
            let mtime = fs::symlink_metadata(ctx.full(saved))
                .and_then(|m| m.modified())
                .map_err(|e| unreadable(saved, &e))?;
            write_in_place(ctx, path, &old, mtime)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(unreadable(saved, &e)),
    }
}

/// Opens the regular file `path` itself, to write as well when `write` is set. A second name of a
/// file of root is refused.
fn open_file(ctx: &Ctx<'_>, path: &Path, write: bool) -> io::Result<File> {
    let (_dir, entry) = ctx.entry(path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry)?;
    let m = file.metadata()?;
    if !m.is_file() || (m.nlink() > 1 && m.uid() == 0) {
        return Err(io::Error::other("not a regular file of the account"));
    }
    Ok(file)
}

/// Gives the entry `path` itself to `uid` and `gid`.
fn own(ctx: &Ctx<'_>, path: &Path, uid: u32, gid: u32) -> Result<()> {
    ctx.entry(path)
        .and_then(|(_dir, entry)| ctx.ops.lchown(&entry, uid, gid))
        .map_err(|e| unchangeable(path, &e))
}

/// Writes `bytes` into `path` in place, so its inode, owner, mode and links stay, then sets its
/// mtime.
fn write_in_place(ctx: &Ctx<'_>, path: &Path, bytes: &[u8], mtime: SystemTime) -> Result<()> {
    let done = (|| -> io::Result<()> {
        let mut f = open_file(ctx, path, true)?;
        let mut now = Vec::new();
        f.read_to_end(&mut now)?;
        if now != bytes {
            f.rewind()?;
            f.set_len(0)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        f.set_modified(mtime)
    })();
    done.map_err(|e| unchangeable(path, &e))
}

/// The socket of aaPanel's own database server, which old code names itself, and that of the
/// system's MariaDB. A site here has a `/tmp` of its own, so no link there can lead it on.
const PANEL_SOCKET: [&str; 2] = ["/tmp/mysql.sock", "/run/mysqld/mysqld.sock"];

/// What becomes of `text` when the conversion of a `panel` server moves the home `old` to `new`.
pub(crate) fn moved_paths(panel: Panel, text: &[u8], old: &Path, new: &Path) -> Rehomed {
    let name = |path: &Path| path.to_string_lossy().into_owned();
    let home = rehome_file(text, &[name(old)], &name(new));
    if panel != Panel::Aapanel || home == Rehomed::Unsure {
        return home;
    }
    let text = match &home {
        Rehomed::New(new) => new,
        _ => text,
    };
    let [old, new] = PANEL_SOCKET;
    match rehome_file(text, &[old.to_owned()], new) {
        Rehomed::Same => home,
        moved => moved,
    }
}

/// What becomes of `text` when the home gets its new path.
fn rehomed(ctx: &Ctx<'_>, text: &[u8]) -> Rehomed {
    moved_paths(ctx.job.panel, text, ctx.old_home(), &ctx.moved_home())
}

/// Points the link `path` at `to` where it pointed at `from`, keeping its owner.
fn relink(ctx: &Ctx<'_>, path: &Path, from: &Path, to: &Path) -> Result<()> {
    let (_dir, full) = ctx.entry(path).map_err(|e| unreadable(path, &e))?;
    let target = fs::read_link(&full).map_err(|e| unreadable(path, &e))?;
    if target == to {
        return Ok(());
    }
    if target != from {
        let shown = path.display();
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{shown} changed since it was read; it was not changed"),
        ));
    }
    let m = ctx.ops.stat(&full).map_err(|e| unreadable(path, &e))?;
    let tmp = full.with_file_name(format!(".{}.xpanel-inplace", file_name(&full)));
    let _ = fs::remove_file(&tmp);
    let done = (|| -> io::Result<()> {
        std::os::unix::fs::symlink(to, &tmp)?;
        ctx.ops.lchown(&tmp, m.uid, m.gid)?;
        fs::rename(&tmp, &full)
    })();
    if let Err(e) = done {
        let _ = fs::remove_file(&tmp);
        return Err(unchangeable(path, &e));
    }
    Ok(())
}

/// Makes a file the reader adds, never through a link. A file there that holds the same bytes is
/// this change's, made before a stop.
fn create(ctx: &Ctx<'_>, path: &Path, with: &Path, mode: u32) -> Result<()> {
    ctx.no_foreign_link(path)?;
    let bytes = fs::read(ctx.full(with)).map_err(|e| unreadable(with, &e))?;
    let (_dir, full) = ctx.entry(path).map_err(|e| unchangeable(path, &e))?;
    let made = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&full);
    let mut f = match made {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if same_file_bytes(&full, &bytes) {
                return Ok(());
            }
            let shown = path.display();
            return Err(xpanel_err(
                ErrorCode::Conflict,
                format!("{shown} is there already; the reader's new file was not made"),
            ));
        }
        Err(e) => return Err(unchangeable(path, &e)),
    };
    let (uid, gid) = (ctx.job.uid, ctx.job.gid);
    let done = (|| -> io::Result<()> {
        f.write_all(&bytes)?;
        f.sync_all()?;
        ctx.ops.lchown(&full, uid, gid)?;
        f.set_permissions(fs::Permissions::from_mode(mode))
    })();
    done.map_err(|e| unchangeable(path, &e))
}

/// Removes the file [`create`] made while it still holds what was written; a file the customer
/// changed since stays.
fn uncreate(ctx: &Ctx<'_>, path: &Path, with: &Path) -> Result<()> {
    let (Ok((_dir, full)), Ok(bytes)) = (ctx.entry(path), fs::read(ctx.full(with))) else {
        return Ok(());
    };
    if same_file_bytes(&full, &bytes) {
        match fs::remove_file(&full) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(unchangeable(path, &e)),
        }
    }
    Ok(())
}

/// Whether `full` is a regular file, not a link, that holds `bytes`.
fn same_file_bytes(full: &Path, bytes: &[u8]) -> bool {
    let read = (|| -> io::Result<Vec<u8>> {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(full)?;
        if !f.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut out = Vec::new();
        io::Read::read_to_end(&mut f, &mut out)?;
        Ok(out)
    })();
    read.is_ok_and(|b| b == bytes)
}

/// Sets the mode bits `to` on a file or folder whose bits are `from`. It opens the entry without
/// following a link or reading it, and changes it through that descriptor, so a link put in its
/// place is never followed and a device is never opened.
fn chmod_once(ctx: &Ctx<'_>, path: &Path, from: u32, to: u32) -> Result<()> {
    ctx.no_foreign_link(path)?;
    let (_dir, full) = ctx.entry(path).map_err(|e| unchangeable(path, &e))?;
    let done = (|| -> io::Result<Option<u32>> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(&full)?;
        let m = f.metadata()?;
        let now = m.permissions().mode() & 0o7777;
        if !(m.is_file() || m.is_dir()) {
            return Ok(Some(now));
        }
        if now == from {
            let by_fd = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&f));
            fs::set_permissions(by_fd, fs::Permissions::from_mode(to))?;
        }
        Ok((now != from && now != to).then_some(now))
    })();
    match done {
        Ok(None) => Ok(()),
        Ok(Some(_)) => {
            let shown = path.display();
            Err(xpanel_err(
                ErrorCode::Conflict,
                format!("{shown} changed since it was read; its mode was not changed"),
            ))
        }
        Err(e) => Err(unchangeable(path, &e)),
    }
}

// --- Edits ----------------------------------------------------------------------------------------

/// The readers' edits, the home path in text files (G13), backups (G2), logs (G7) and HestiaCP's
/// ACL entry on the home (G23).
fn edits(ctx: &Ctx<'_>, notes: &mut Notes) -> Result<Vec<Action>> {
    let mut out = Vec::new();
    let home = ctx.home();
    let plan_dir = ctx.job.plan.parent().unwrap_or(Path::new("/"));
    // Before the folder that holds them goes to the Trash (CyberPanel's `~/backup`).
    backups(ctx, notes, &mut out)?;
    // Before the first item that goes to the Trash, and after what the reader moves out of it.
    let mut old_trash = old_trash(ctx).map(|to| Action::Rename {
        from: trash_folder(ctx),
        to,
    });
    for edit in &ctx.adopt.edits {
        match edit {
            Edit::Rewrite {
                path,
                sidecar: None,
                link: Some(link),
                ..
            } => {
                let path = below_home(ctx, path)?;
                let there = ctx.entry(&ctx.now(&path));
                match there.and_then(|(_dir, e)| fs::read_link(e)) {
                    Ok(from) => out.push(Action::Relink {
                        path,
                        from,
                        to: link.clone(),
                    }),
                    Err(_) => notes.warn(
                        "edit-skipped",
                        "this link is no longer there, so the reader's change was not made",
                        Some(path.display().to_string()),
                    ),
                }
            }
            Edit::Rewrite {
                path,
                sidecar: Some(sidecar),
                link: None,
                mode,
            } => {
                let path = below_home(ctx, path)?;
                let sidecar = if sidecar.is_absolute() {
                    sidecar.clone()
                } else {
                    plan_dir.join(sidecar)
                };
                plain_absolute(&sidecar)?;
                if !sidecar.starts_with(plan_dir) || !ctx.stat(&sidecar).is_ok_and(|m| m.is_file())
                {
                    let shown = sidecar.display();
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!(
                            "the new bytes of a rewrite must be a file beside the plan: {shown}"
                        ),
                    ));
                }
                let now = ctx.stat(&ctx.now(&path));
                match (now, mode) {
                    (Ok(m), _) if m.is_file() => out.push(Action::Rewrite {
                        saved: ctx.saved(&path),
                        path,
                        with: Content::Sidecar { path: sidecar },
                    }),
                    (Err(e), Some(mode)) if e.kind() == io::ErrorKind::NotFound => {
                        make_way(ctx, &path, &mut out);
                        out.push(Action::Create {
                            path,
                            with: sidecar,
                            mode: mode & 0o777,
                        });
                    }
                    _ => notes.warn(
                        "edit-skipped",
                        "this file is no longer a regular file, so the reader's change was not made",
                        Some(path.display().to_string()),
                    ),
                }
            }
            Edit::Rewrite { path, .. } => {
                let shown = path.display();
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!("a rewrite names either its new bytes or a link's new target: {shown}"),
                ));
            }
            Edit::Chmod { path, mode } => {
                let path = below_home(ctx, path)?;
                match ctx.stat(&ctx.now(&path)) {
                    Ok(m) if m.is_file() || m.is_dir() => {
                        let (from, to) = (m.mode & 0o7777, mode & 0o777);
                        if from != to {
                            out.push(Action::Chmod { path, from, to });
                        }
                    }
                    _ => notes.warn(
                        "edit-skipped",
                        "this item is no longer a file or a folder, so its mode was not changed",
                        Some(path.display().to_string()),
                    ),
                }
            }
            Edit::Rename { path, to } => {
                let (path, to) = (below_home(ctx, path)?, below_home(ctx, to)?);
                if !ctx.exists(&ctx.now(&path)) {
                    notes.warn(
                        "edit-skipped",
                        "this file is no longer there, so the reader's rename was not made",
                        Some(path.display().to_string()),
                    );
                } else if ctx.exists(&ctx.now(&to)) {
                    let shown = to.display();
                    return Err(xpanel_err(
                        ErrorCode::Conflict,
                        format!("{shown} already exists; the reader's rename cannot be made"),
                    ));
                } else {
                    make_way(ctx, &to, &mut out);
                    out.push(Action::Rename { from: path, to });
                }
            }
            Edit::Trash { path } => {
                out.extend(old_trash.take());
                out.extend(to_trash(ctx, below_home(ctx, path)?, notes));
            }
            Edit::Skip { path } => notes.warn(
                "edit-skipped",
                "this item stays where it is and is not adopted",
                Some(ctx.rebase(path).display().to_string()),
            ),
        }
    }
    out.extend(old_trash);
    if ctx.old_home() != ctx.moved_home() {
        home_path_rewrites(ctx, notes, &mut out)?;
    }
    logs(ctx, notes, &mut out)?;
    if ctx.job.panel == Panel::Hestia
        && let Some(entry) = acl_entry(ctx, ctx.old_home())?
    {
        out.push(Action::Acl {
            path: home.to_path_buf(),
            entry,
        });
    }
    Ok(out)
}

/// The account's Trash, as xPanel's file manager keeps it.
fn trash_folder(ctx: &Ctx<'_>) -> PathBuf {
    ctx.home().join(".trash")
}

/// Where the Trash of the old panel is renamed to, or None where `~/.trash` can stay: cPanel keeps
/// its own under the same name, so it could only go to the Trash into itself, and a link or a file
/// of that name leaves the account without a Trash.
fn old_trash(ctx: &Ctx<'_>) -> Option<PathBuf> {
    let trash = trash_folder(ctx);
    let goes = |e: &Edit| matches!(e, Edit::Trash { path } if ctx.rebase(path) == trash);
    let there = ctx.stat(&ctx.now(&trash)).ok()?;
    if there.is_dir() && !ctx.adopt.edits.iter().any(goes) {
        return None;
    }
    std::iter::once("old-trash".to_owned())
        .chain((2..).map(|n| format!("old-trash-{n}")))
        .map(|name| ctx.home().join(name))
        .find(|p| !ctx.exists(&ctx.now(p)))
}

/// The move of `path` to the account's Trash, or None with a notice where it cannot go there.
fn to_trash(ctx: &Ctx<'_>, path: PathBuf, notes: &mut Notes) -> Option<Action> {
    let (trash, renamed) = (trash_folder(ctx), old_trash(ctx));
    let now = ctx.now(&path);
    let made = renamed.is_some() || !ctx.exists(&ctx.now(&trash));
    let path = match renamed {
        Some(to) if path == trash => to,
        _ => path,
    };
    match ctx.stat(&now) {
        Ok(m) if m.is_dir() || (m.is_file() && m.nlink == 1) => Some(Action::Trash {
            made,
            // A filesystem without attribute flags has none to keep.
            kept: ctx.flags(&now).unwrap_or(0) & KEEP_IN_PLACE,
            id: uuid::Uuid::new_v4().to_string(),
            path,
        }),
        _ => {
            notes.warn(
                "edit-skipped",
                "only a folder or a file with one link goes to the Trash; this one stays where it is",
                Some(path.display().to_string()),
            );
            None
        }
    }
}

/// The place of the account's calendars and address books, beside those of cPanel where it has
/// some. What an earlier conversion left there belongs to mailboxes that are no more: the calendar
/// server would delete it at its first start, so it goes to the Trash.
fn calendar_store(ctx: &Ctx<'_>, notes: &mut Notes) -> Vec<Action> {
    let store = ctx.home().join(STORE);
    let folder = ctx.home().join(".caldav");
    if !ctx.exists(&ctx.now(&folder)) {
        return vec![Action::Fresh { path: folder }];
    }
    let mut out = Vec::new();
    if ctx.exists(&ctx.now(&store)) {
        let Some(moved) = to_trash(ctx, store.clone(), notes) else {
            return out;
        };
        notes.warn(
            "calendars-in-trash",
            "these calendars and contacts came with an earlier conversion of this server; they go to the account's Trash, since its mailboxes get new ones",
            Some(store.display().to_string()),
        );
        out.push(moved);
    }
    out.push(Action::Fresh { path: store });
    let lock = folder.join(".Radicale.lock");
    if !ctx.exists(&ctx.now(&lock)) {
        out.push(Action::Fresh { path: lock });
    }
    out
}

/// Has the missing folders above `path` made for the account before what comes next.
fn make_way(ctx: &Ctx<'_>, path: &Path, out: &mut Vec<Action>) {
    let made = |d: &Path| {
        out.iter()
            .any(|a| matches!(a, Action::MakeDir { path } if path == d))
    };
    let missing: Vec<PathBuf> = path
        .ancestors()
        .skip(1)
        // The home itself is there by then: renamed, or made for the folder that is.
        .take_while(|d| *d != ctx.home() && !ctx.exists(&ctx.now(d)) && !made(d))
        .map(Path::to_path_buf)
        .collect();
    out.extend(
        missing
            .into_iter()
            .rev()
            .map(|path| Action::MakeDir { path }),
    );
}

const TEXT_REWRITE_CAP: u64 = 1024 * 1024;

/// G13: each text file that names the old home names the new one, each link into the old home
/// points into the new one. A file the reader gave new bytes for is written once, with both.
fn home_path_rewrites(ctx: &Ctx<'_>, notes: &mut Notes, out: &mut Vec<Action>) -> Result<()> {
    const UNSURE: &str = "this file names the old home beside serialized values whose length cannot be told; correct the path there by hand";
    let written: BTreeMap<PathBuf, Content> = out
        .iter()
        .filter_map(|a| match a {
            Action::Rewrite { path, with, .. } => Some((path.clone(), with.clone())),
            _ => None,
        })
        .collect();
    let renamed: Vec<(PathBuf, PathBuf)> = out
        .iter()
        .filter_map(|a| match a {
            Action::Rename { from, to } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect();
    // These changes come after the reader's renames.
    let placed = |path: PathBuf| {
        let found = renamed.iter().find_map(|(from, to)| {
            let rest = path.strip_prefix(from).ok()?;
            Some(to.components().chain(rest.components()).collect())
        });
        found.unwrap_or(path)
    };
    let mut left = |path: &Path, why: &str| {
        notes.warn(
            "text-rewrite-skipped",
            why,
            Some(path.display().to_string()),
        );
    };
    for path in &ctx.adopt.text_rewrites {
        let path = below_home(ctx, path)?;
        if let Some(with) = written.get(&path) {
            if let Content::Sidecar { path: given } = with {
                let text = fs::read(ctx.full(given)).map_err(|e| unreadable(given, &e))?;
                if rehomed(ctx, &text) == Rehomed::Unsure {
                    left(&path, UNSURE);
                }
            }
            continue;
        }
        let now = ctx.now(&path);
        let Ok(m) = ctx.stat(&now) else { continue };
        if m.is_link() {
            let target = (ctx.entry(&now))
                .and_then(|(_dir, e)| fs::read_link(e))
                .map_err(|e| unreadable(&now, &e))?;
            if target.starts_with(ctx.old_home()) {
                let to = ctx.rebase(&target);
                out.push(Action::Relink {
                    path: placed(path),
                    from: target,
                    to,
                });
            }
        } else if m.is_file() && m.size <= TEXT_REWRITE_CAP {
            let text = safe_path::read(&ctx.full(&now), TEXT_REWRITE_CAP)
                .map_err(|e| unreadable(&now, &e))?;
            match rehomed(ctx, &text) {
                Rehomed::New(_) => {
                    let path = placed(path);
                    out.push(Action::Rewrite {
                        saved: ctx.saved(&path),
                        path,
                        with: Content::HomePath,
                    });
                }
                Rehomed::Unsure => left(&path, UNSURE),
                Rehomed::Same => {}
            }
        } else {
            left(
                &path,
                "this file names the old home but is not a text file under 1 MB; check it by hand",
            );
        }
    }
    Ok(())
}

/// The account's archives renamed into `~/backups/<panel>/` where they lie on the home's
/// filesystem; the others stay and are named.
fn backups(ctx: &Ctx<'_>, notes: &mut Notes, out: &mut Vec<Action>) -> Result<()> {
    let panel = serde_json::to_value(ctx.job.panel)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let folder = ctx.home().join("backups");
    let into = folder.join(&panel);
    let mut renames = Vec::new();
    for archive in &ctx.adopt.backups {
        plain_absolute(archive)?;
        let now = ctx.now(&ctx.rebase(archive));
        let name = file_name(archive);
        let archive_like = [
            ".tar", ".tar.gz", ".tgz", ".tar.zst", ".tar.bz2", ".tar.xz", ".zip", ".gz", ".zst",
        ]
        .iter()
        .any(|ext| name.ends_with(ext));
        let to = into.join(&name);
        let lone_file = ctx.stat(&now).is_ok_and(|m| m.is_file() && m.nlink == 1);
        if !archive_like || !lone_file {
            notes.warn(
                "backup-skipped",
                "this backup is not a single archive file; it stays where it is",
                Some(archive.display().to_string()),
            );
        } else if ctx.device_of(&ctx.rebase(archive))? != ctx.device_of(&into)?
            || ctx.exists(&ctx.now(&to))
            || renames.iter().any(|(_, t)| *t == to)
        {
            notes.warn(
                "backup-left-in-place",
                "this backup stays where it is: its folder is on another filesystem or the name is taken",
                Some(archive.display().to_string()),
            );
        } else {
            renames.push((ctx.rebase(archive), to));
        }
    }
    if renames.is_empty() {
        return Ok(());
    }
    for dir in [&folder, &into] {
        if !ctx.exists(&ctx.now(dir)) {
            out.push(Action::MakeDir {
                path: dir.to_path_buf(),
            });
        }
    }
    let entries = renames.iter().map(|(_, to)| to.clone()).collect();
    out.extend(
        renames
            .into_iter()
            .map(|(from, to)| Action::Rename { from, to }),
    );
    out.push(Action::Give {
        list: ctx.job.snapshot.join("owners-backups.list"),
        trees: Vec::new(),
        entries,
        modes: false,
    });
    Ok(())
}

/// The account's web logs renamed below `/var/log/xpanel/accounts/<user>/` and
/// given to it: the old panel gave them the group of the login as it was numbered before.
fn logs(ctx: &Ctx<'_>, notes: &mut Notes, out: &mut Vec<Action>) -> Result<()> {
    let folder = Path::new(&xpanel_os::account_logs::part_dir(
        &ctx.job.user,
        xpanel_os::account_logs::Part::Nginx,
    ))
    .join("previous");
    let mut moves = Vec::new();
    for log in &ctx.adopt.logs {
        plain_absolute(log)?;
        let log_like = log.components().any(|c| {
            c.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("log")
        });
        let to = folder.join(log.strip_prefix("/").unwrap_or(log));
        if !log_like || !ctx.stat(log).is_ok_and(|m| m.is_file()) {
            notes.warn(
                "log-skipped",
                "this is not a log file of the account; it stays where it is",
                Some(log.display().to_string()),
            );
        } else if ctx.device_of(log)? != ctx.device_of(&folder)? {
            notes.warn(
                "log-left-in-place",
                "this log stays where it is: the account's log folder is on another filesystem",
                Some(log.display().to_string()),
            );
        } else {
            moves.push(Move {
                from: ctx.rebase(log),
                to,
            });
        }
    }
    if !moves.is_empty() {
        let entries = moves.iter().map(|m| m.to.clone()).collect();
        out.push(Action::Moves { moves });
        out.push(Action::Give {
            list: ctx.job.snapshot.join("owners-logs.list"),
            trees: Vec::new(),
            entries,
            modes: false,
        });
    }
    Ok(())
}

/// `path` of the plan as it lies after the home is renamed; refused outside the home.
fn below_home(ctx: &Ctx<'_>, path: &Path) -> Result<PathBuf> {
    plain_absolute(path)?;
    let path = ctx.rebase(path);
    if !path.starts_with(ctx.home()) || path == ctx.home() {
        let shown = path.display();
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{shown} is not below the account's home"),
        ));
    }
    ctx.no_foreign_link(&ctx.now(&path))?;
    Ok(path)
}

/// HestiaCP's entry for `hestia-users` in the ACL of `path`, as `getfacl` writes it.
fn acl_entry(ctx: &Ctx<'_>, path: &Path) -> Result<Option<String>> {
    if !ctx.exists(Path::new("/usr/bin/getfacl")) {
        return Ok(None);
    }
    let out = run_ok(
        ctx,
        &[
            "/usr/bin/getfacl",
            "--omit-header",
            "--absolute-names",
            path_str(path)?,
        ],
    )?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| l.starts_with("group:hestia-users:"))
        .and_then(|l| l.split(['\t', ' ', '#']).next())
        .map(str::to_owned))
}

fn trash_paths(ctx: &Ctx<'_>, id: &str) -> (PathBuf, PathBuf) {
    let trash = trash_folder(ctx);
    (
        trash.join(format!("{id}.item")),
        trash.join(format!("{id}.meta")),
    )
}

/// Moves `path` to the account's Trash as the account file helper lays it out
/// (`xpanel-account-files` `op_trash`): `.trash/<id>.meta` first, then `.trash/<id>.item`. The
/// flags `kept` names are cleared first, so the item can move and the account can delete it.
fn trash(ctx: &Ctx<'_>, path: &Path, id: &str, kept: u32) -> Result<()> {
    let (item, meta) = trash_paths(ctx, id);
    if ctx.exists(&item) && !ctx.exists(path) {
        return Ok(());
    }
    ctx.no_foreign_link(path)?;
    make_dir(ctx, &trash_folder(ctx))?;
    let m = ctx.stat(path).map_err(|e| unreadable(path, &e))?;
    if !ctx.exists(&meta) {
        let epoch = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let original = path
            .strip_prefix(ctx.home())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let body = json!({
            "id": id,
            "originalPath": original,
            "name": file_name(path),
            "sizeBytes": if m.is_file() { m.size } else { 0 },
            "deletedAt": crate::ports::now_iso_millis_utc(),
            "deletedEpoch": epoch,
        });
        let mut bytes = serde_json::to_vec(&body).map_err(|_| broken(&meta))?;
        bytes.push(b'\n');
        write_private(ctx.ops, &meta, &bytes)?;
        ctx.entry(&meta)
            .and_then(|(_dir, e)| ctx.ops.lchown(&e, ctx.job.uid, ctx.job.gid))
            .map_err(|e| unchangeable(&meta, &e))?;
    }
    if kept != 0 {
        let now = ctx.flags(path).map_err(|e| unreadable(path, &e))?;
        if now & kept != 0 {
            ctx.set_flags(path, now & !kept)
                .map_err(|e| unchangeable(path, &e))?;
        }
    }
    rename_once(ctx, path, &item)
}

/// Sets the flags `kept` names on `path` again, where it lacks them.
fn add_flags(ctx: &Ctx<'_>, path: &Path, kept: u32) -> Result<()> {
    if kept == 0 || !ctx.exists(path) {
        return Ok(());
    }
    let now = ctx.flags(path).map_err(|e| unreadable(path, &e))?;
    if now & kept == kept {
        return Ok(());
    }
    ctx.set_flags(path, now | kept)
        .map_err(|e| unchangeable(path, &e))
}

// --- Files and programs -------------------------------------------------------------------------

/// Writes `bytes` to `path` whole (0600, its folders 0700) by a rename, synced.
pub(crate) fn write_private(ops: &dyn Ops, path: &Path, bytes: &[u8]) -> Result<()> {
    let full = ops.path(path);
    let done = (|| -> io::Result<()> {
        let (_dir, full) = match safe_path::entry(&full, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(full.parent().unwrap_or(&full))?;
                safe_path::entry(&full, false)?
            }
            opened => opened?,
        };
        let tmp = full.with_file_name(format!(".{}.tmp", file_name(&full)));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, &full)?;
        sync_parent(&full)
    })();
    done.map_err(|e| unchangeable(path, &e))
}

fn sync_parent(full: &Path) -> io::Result<()> {
    match full.parent() {
        Some(parent) => File::open(parent)?.sync_all(),
        None => Ok(()),
    }
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_file(ops: &dyn Ops, path: &Path) -> Result<Vec<u8>> {
    fs::read(ops.path(path)).map_err(|e| unreadable(path, &e))
}

pub(crate) fn run(ctx: &Ctx<'_>, argv: &[&str]) -> Result<Output> {
    ctx.ops.run(argv, None).map_err(|e| {
        let program = argv.first().copied().unwrap_or_default();
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("{program} could not be started: {e}"),
        )
    })
}

pub(crate) fn run_ok(ctx: &Ctx<'_>, argv: &[&str]) -> Result<Output> {
    let out = run(ctx, argv)?;
    if out.ok() {
        Ok(out)
    } else {
        Err(failed(argv.first().copied().unwrap_or_default(), &out))
    }
}

fn failed(program: &str, out: &Output) -> XpanelError {
    let detail = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    xpanel_err(
        ErrorCode::PreconditionFailed,
        format!("{program} failed: {detail}"),
    )
}

pub(crate) fn path_str(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(not_plain)
}

/// Absolute, with no `.`, `..` or empty part.
pub(crate) fn plain_absolute(path: &Path) -> Result<()> {
    let plain = path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    if plain { Ok(()) } else { Err(not_plain()) }
}

fn not_plain() -> XpanelError {
    xpanel_err(
        ErrorCode::Validation,
        "every path of an in-place job must be absolute, in UTF-8 and without . or ..",
    )
}

pub(crate) fn broken(path: &Path) -> XpanelError {
    let shown = path.display();
    xpanel_err(
        ErrorCode::ConfigTestFailed,
        format!("{shown} cannot be read; nothing was changed"),
    )
}

pub(crate) fn unreadable(path: &Path, e: &io::Error) -> XpanelError {
    let shown = path.display();
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("{shown} could not be read: {e}"),
    )
}

pub(crate) fn unchangeable(path: &Path, e: &io::Error) -> XpanelError {
    let shown = path.display();
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("{shown} could not be changed: {e}"),
    )
}

#[cfg(test)]
mod tests;
