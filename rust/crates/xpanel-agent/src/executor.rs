//! Privileged Linux host command/file executor with strict argv allowlists,
//! atomic file writes, and cgroup v2 slice telemetry reading.

use crate::account_units::account_unit;
use crate::error::xpanel_err;
use crate::ports::is_valid_username;
use crate::reconciler::RenderedConfigFile;
use nix::{
    fcntl::{
        AT_FDCWD, AtFlags, OFlag, OpenHow, RenameFlags, ResolveFlag, openat, openat2, renameat2,
    },
    sys::stat::{FileStat, Mode, fstat, fstatat},
    unistd::{UnlinkatFlags, geteuid, unlinkat},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_lifecycle::safe_path::{self, in_account_folder};

pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;
/// The bound of one command whose time grows with an account's data: packing, copying,
/// extracting or comparing a home, loading a database. The default bound is for commands that
/// answer at once. An account of hundreds of gigabytes takes hours over one network connection.
pub const ACCOUNT_DATA_TIMEOUT: Duration = Duration::from_secs(12 * 3600);
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// The statements and the users one MariaDB command takes, so that the time and the output of
/// each stay far from the limits of a command on a server of any size.
const SQL_BATCH: usize = 500;
const GRANTS_BATCH: usize = 100;
/// What `systemctl` waits for: systemd ends a start that takes longer than its unit allows, so the
/// command gets the longest such limit of the units the panel writes, and the stop of a restart.
const UNIT_JOB_TIMEOUT: Duration =
    Duration::from_secs(crate::account_runtime::CONTAINER_START_SECS + 60);
/// What one step inside an account's home may take: it makes a folder or writes a small file.
const HOME_STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a change waits for the SELinux types of a folder's contents before they go on alone.
const RELABEL_WAIT: Duration = Duration::from_secs(20);
/// How long a reload waits for nginx to serve the new configuration, which it first reads whole.
const NGINX_TAKES_OVER: Duration = Duration::from_secs(10);
/// The longest list of an account's files a command may answer with.
pub static MAX_FILE_LISTING_BYTES: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| crate::host_info::parse_meminfo_kb(&text, "MemTotal"));
    file_listing_bytes(memory.unwrap_or(0))
});

/// The names of about two million files, or a sixteenth of the server's memory when that is more: a
/// large server holds accounts of several million files, and an import takes up to ten million.
fn file_listing_bytes(memory: u64) -> usize {
    (memory / 16).max(256 << 20) as usize
}

pub const MAX_READ_FILE_BYTES: usize = 16 * 1024 * 1024;
/// The file `/etc/os-release` links to on every supported system; `read_file` follows no link.
pub(crate) const OS_RELEASE: &str = "/usr/lib/os-release";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResult {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// How a command ended, with what it printed as it is.
struct Ended {
    ok: bool,
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl Ended {
    fn failed(stderr: String) -> Self {
        Self {
            ok: false,
            code: -1,
            stdout: Vec::new(),
            stderr,
        }
    }
}

/// The error of a command that had to succeed.
pub(crate) fn command_failed(out: &CommandResult) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ConfigTestFailed,
        format!("command failed ({}): {}", out.code, out.stderr.trim()),
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSliceMetrics {
    pub uid: u32,
    pub cpu_usage_usec: u64,
    pub memory_current_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub io_read_ops: u64,
    pub io_write_ops: u64,
    pub pids_current: u64,
    pub io_max: Option<String>,
    pub memory_max: Option<String>,
    pub pids_max: Option<String>,
    pub cpu_max: Option<String>,
}

fn slice_usage(memory: &str, pids: &str) -> Option<(u64, u64)> {
    Some((memory.trim().parse().ok()?, pids.trim().parse().ok()?))
}

const SSHD: &str = "/usr/sbin/sshd";
/// Without this empty folder the sshd of Debian and Ubuntu refuses every check of its
/// configuration, and systemd keeps it only while the service runs: a server that starts SSH at
/// the first connection has none until someone signs in, and one with SSH stopped has none at all.
const SSHD_FOLDER: &str = "/run/sshd";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigTestSpec {
    pub name: String,
    pub argv: Vec<String>,
    /// The files the test reads when it reads only those, as an account's PHP-FPM test does.
    /// Empty for a test of a whole service.
    #[serde(default)]
    pub inputs: Vec<String>,
}

impl ConfigTestSpec {
    /// Whether the change of `changed` can alter the result: the files of an account the change
    /// leaves alone passed the same test when they were written.
    pub fn covers(&self, changed: &BTreeSet<&str>) -> bool {
        self.inputs.is_empty() || self.inputs.iter().any(|p| changed.contains(p.as_str()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HostAction {
    Systemd {
        verb: String,
        unit: String,
    },
    SystemdDaemonReload,
    /// Restarts `unit`. A generation's activation runs it only when one of `inputs` changed or
    /// the unit is not active, so one account's change never restarts another account's
    /// services; anywhere else it is a plain restart.
    RestartOnChange {
        unit: String,
        inputs: Vec<String>,
    },
    /// Opens the socket unit `socket` of `service` again when its file `path` is gone: the unit
    /// goes on listening on the removed name, which no client can reach.
    OpenSocket {
        socket: String,
        service: String,
        path: String,
    },
    EnsureGroup {
        name: String,
        gid: u32,
    },
    EnsureUser {
        name: String,
        uid: u32,
        gid: u32,
        home: String,
        shell: String,
    },
    EnsureDir {
        path: String,
        mode: u32,
        owner: String,
        group: String,
    },
    /// A folder the account makes itself, so nothing in its tree is root's. One that is there
    /// stays as it is.
    MakeAccountDir {
        path: String,
        user: String,
    },
    /// Lets the workers of OpenLiteSpeed, which run as one user for every site, read the account's
    /// web `folders` and pass the folders `above` them, through access lists: owner, group and mode
    /// stay, and a file only its owner reads stays so. As the account.
    LetEngineRead {
        home: String,
        above: Vec<String>,
        folders: Vec<String>,
        user: String,
    },
    /// Gives the account's own folders the SELinux types of the policy, and the contents of the
    /// ones for the web that still had the type a new folder is born with. As the account, as
    /// every relabel of a tree it can write to. Folders with another type stay as they are.
    LabelAccountDirs {
        home: String,
        paths: Vec<String>,
        user: String,
    },
    WriteFile {
        path: String,
        content: String,
        mode: u32,
        owner: String,
        group: String,
    },
    CopyFile {
        src: String,
        path: String,
        mode: u32,
        owner: String,
        group: String,
    },
    RemovePath {
        path: String,
    },
    Exec {
        argv: Vec<String>,
        #[serde(rename = "runAsUser", default)]
        run_as_user: Option<String>,
    },
    Sql {
        engine: String,
        statements: Vec<String>,
    },
    MariadbGrants {
        users: Vec<crate::mariadb_grants::UserGrants>,
    },
    SiteQuotas {
        sites: Vec<crate::site_quota::SiteQuota>,
    },
}

/// The error text of a command the executor stopped at its own time limit.
pub const TIMED_OUT: &str = "command timed out";

#[derive(Debug, Clone)]
pub struct LinuxHostExecutor {
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub(crate) names: bool,
    env: SecretEnv,
}

/// What a command is told by its environment, as restic takes the keys of a storage: a process
/// list does not show it, and neither does a log of the executor.
#[derive(Clone, Default)]
struct SecretEnv(Vec<(&'static str, String)>);

impl std::fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

/// Keep both descriptors until the configuration tests finish. The name alone
/// cannot prove that the file at rollback time is still the one we installed.
pub(crate) struct CreatedConfig {
    dir: File,
    file: File,
    name: String,
    content: String,
    stamp: FileStat,
}

impl CreatedConfig {
    fn publish(config: RenderedConfigFile, uid: u32, gid: u32) -> std::io::Result<Self> {
        let target = Path::new(&config.path);
        let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
        if !target.is_absolute()
            || config.path.contains("..")
            || config.content.len() > MAX_READ_FILE_BYTES
        {
            return Err(invalid());
        }
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?
            .to_owned();
        let dir = File::from(openat2(
            AT_FDCWD,
            target.parent().ok_or_else(invalid)?,
            OpenHow::new()
                .flags(OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC)
                .resolve(ResolveFlag::RESOLVE_NO_SYMLINKS),
        )?);
        let parent = fstat(&dir)?;
        if parent.st_uid != geteuid().as_raw() || parent.st_mode & 0o022 != 0 {
            return Err(invalid());
        }
        let tmp = format!(".xpanel-tmp-{}", uuid::Uuid::new_v4());
        let mut file = File::from(openat(
            &dir,
            tmp.as_str(),
            OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::S_IRUSR | Mode::S_IWUSR,
        )?);
        let mut publish = || -> std::io::Result<()> {
            file.write_all(config.content.as_bytes())?;
            fchown(&file, Some(uid), Some(gid))?;
            file.set_permissions(fs::Permissions::from_mode(config.mode))?;
            file.sync_all()?;
            renameat2(
                &dir,
                tmp.as_str(),
                &dir,
                name.as_str(),
                RenameFlags::RENAME_NOREPLACE,
            )?;
            Ok(())
        };
        if let Err(e) = publish() {
            let _ = unlinkat(&dir, tmp.as_str(), UnlinkatFlags::NoRemoveDir);
            return Err(e);
        }
        let stamp = fstat(&file)?;
        dir.sync_all()?;
        Ok(Self {
            dir,
            file,
            name,
            content: config.content,
            stamp,
        })
    }

    fn unchanged(&self, name: &str, moved: bool) -> bool {
        let Ok(current) = fstatat(&self.dir, name, AtFlags::AT_SYMLINK_NOFOLLOW) else {
            return false;
        };
        let saved = &self.stamp;
        if current.st_dev != saved.st_dev
            || current.st_ino != saved.st_ino
            || current.st_nlink != 1
            || current.st_mode != saved.st_mode
            || current.st_uid != saved.st_uid
            || current.st_gid != saved.st_gid
            || current.st_size != self.content.len() as i64
            || current.st_mtime != saved.st_mtime
            || current.st_mtime_nsec != saved.st_mtime_nsec
            || (!moved
                && (current.st_ctime != saved.st_ctime
                    || current.st_ctime_nsec != saved.st_ctime_nsec))
        {
            return false;
        }
        let mut block = [0; 8192];
        for (index, bytes) in self.content.as_bytes().chunks(block.len()).enumerate() {
            let offset = (index * block.len()) as u64;
            let buf = &mut block[..bytes.len()];
            if self.file.read_exact_at(buf, offset).is_err() || buf != bytes {
                return false;
            }
        }
        true
    }

    fn rollback_created(&self) -> bool {
        if !self.unchanged(&self.name, false) {
            return false;
        }
        // Never unlink the public path after a stat. Isolate the entry first
        // and recheck it in case the operator replaced it during the rename.
        let tmp = format!(".xpanel-tmp-{}", uuid::Uuid::new_v4());
        let move_entry = |from: &str, to: &str| {
            renameat2(
                &self.dir,
                from,
                &self.dir,
                to,
                RenameFlags::RENAME_NOREPLACE,
            )
        };
        if move_entry(&self.name, &tmp).is_err() {
            return false;
        }
        if !self.unchanged(&tmp, true)
            || unlinkat(&self.dir, tmp.as_str(), UnlinkatFlags::NoRemoveDir).is_err()
        {
            let _ = move_entry(&tmp, &self.name);
            return false;
        }
        self.dir.sync_all().is_ok()
            && matches!(
                fstatat(&self.dir, self.name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW),
                Err(nix::errno::Errno::ENOENT)
            )
    }

    pub(crate) async fn rollback(self) -> bool {
        tokio::task::spawn_blocking(move || self.rollback_created())
            .await
            .unwrap_or(false)
    }
}

impl Default for LinuxHostExecutor {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            names: false,
            env: SecretEnv::default(),
        }
    }
}

/// A program of one PHP version in the root its package has for it: Remi's on EL, and LiteSpeed's.
fn is_versioned_php(bin: &str) -> bool {
    [
        ("/opt/remi/php", "root/usr/bin/"),
        ("/opt/remi/php", "root/usr/sbin/"),
        ("/usr/local/lsws/lsphp", "bin/"),
    ]
    .iter()
    .any(|(root, dir)| {
        bin.strip_prefix(root)
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(version, path)| {
                !version.is_empty()
                    && version.bytes().all(|b| b.is_ascii_digit())
                    && path.starts_with(dir)
            })
    })
}

impl LinuxHostExecutor {
    /// This executor for commands that read or write a whole account: its home, its databases or
    /// an archive of them.
    pub fn for_account_data(&self) -> Self {
        Self {
            timeout: self.timeout.max(ACCOUNT_DATA_TIMEOUT),
            ..self.clone()
        }
    }

    /// This executor for a command that names every file of an account: one line a file, for as
    /// long as reading a whole archive takes. A home of 100 000 files answers with about 14 MiB.
    pub fn for_file_listing(&self) -> Self {
        Self {
            max_output_bytes: *MAX_FILE_LISTING_BYTES,
            ..self.for_account_data()
        }
    }

    pub fn with_limits(timeout_ms: u64, max_output_bytes: usize) -> Self {
        Self {
            timeout: Duration::from_millis(timeout_ms),
            max_output_bytes,
            names: false,
            env: SecretEnv::default(),
        }
    }

    /// This executor for commands that read `env` besides the few variables every command gets.
    pub(crate) fn with_env(&self, env: Vec<(&'static str, String)>) -> Self {
        Self {
            env: SecretEnv(env),
            ..self.clone()
        }
    }

    /// This executor for commands that read or print names of an account's files, which may hold
    /// any byte: written files and printed output are in the spelling of
    /// [`xpanel_core::file_names`], and the command sees the bytes of the disk.
    pub fn for_file_names(&self) -> Self {
        Self {
            names: true,
            ..self.clone()
        }
    }

    /// This executor for a start or restart someone waits for: it takes as long as the unit may,
    /// or a first start that downloads its image is cut in the middle.
    pub fn for_unit_job(&self) -> Self {
        Self {
            timeout: self.timeout.max(UNIT_JOB_TIMEOUT),
            ..self.clone()
        }
    }

    /// This executor for a job of `unit`. A change does not stand without a service that the server
    /// shares, so that one may take as long as its unit allows. The unit of one account keeps this
    /// executor's limit: it must not hold the changes of the others.
    pub fn for_unit(&self, unit: &str) -> Self {
        if account_unit(unit).is_none() {
            self.for_unit_job()
        } else {
            self.clone()
        }
    }

    /// This executor for a step inside an account's home, where the account can make a step hang.
    pub fn for_home_step(&self) -> Self {
        Self {
            timeout: self.timeout.min(HOME_STEP_TIMEOUT),
            ..self.clone()
        }
    }

    /// What a managed file holds now. One in a folder of an account that is not a plain file
    /// counts as absent: the account may put anything in its place.
    pub async fn read_managed(&self, path: &str) -> Result<Option<String>> {
        match self.read_file(path).await {
            Err(_) if in_account_folder(Path::new(path)) => Ok(None),
            read => read,
        }
    }

    pub fn validate_argv(argv: &[String]) -> Result<()> {
        if argv.is_empty() {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "argv must be a non-empty array",
            ));
        }
        let bin = &argv[0];
        if !bin.starts_with('/') || bin.contains("..") || bin.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "executable path must be canonical absolute path",
            ));
        }
        const ALLOWED_PREFIXES: &[&str] = &[
            "/usr/bin/",
            "/usr/sbin/",
            "/bin/",
            "/sbin/",
            "/usr/local/bin/",
            "/usr/local/sbin/",
            "/usr/local/lsws/bin/",
            "/opt/xpanel/bin/",
            // the running release's own helpers (the bind guard), root-owned like the rest
            "/opt/xpanel/current/rust/bin/",
        ];
        if !ALLOWED_PREFIXES.iter().any(|p| bin.starts_with(p)) && !is_versioned_php(bin) {
            return Err(xpanel_err(
                ErrorCode::Forbidden,
                format!("executable path not in allowlist: {bin}"),
            ));
        }
        for arg in argv {
            if arg.contains('\0') {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "command argument contains NUL byte",
                ));
            }
        }
        Ok(())
    }

    pub async fn run_command(&self, argv: &[String]) -> Result<CommandResult> {
        self.run_command_as(argv, None).await
    }

    /// Runs SQL as the MariaDB administrator and returns the raw output. Statements carry
    /// password hashes, so they go over stdin and never into the process list.
    pub async fn run_mariadb(&self, sql: &str) -> Result<String> {
        let Some(bin) = ["/usr/bin/mariadb", "/usr/bin/mysql", "/bin/mysql"]
            .into_iter()
            .find(|p| Path::new(p).exists())
        else {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the MariaDB client is not installed, so database changes cannot be applied",
            ));
        };
        let mut argv = vec![bin.to_string()];
        if Path::new("/etc/xpanel/mariadb-admin.cnf").exists() {
            argv.push("--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf".to_string());
        }
        argv.extend(
            [
                "--connect-timeout=10",
                "--batch",
                "--raw",
                "--skip-column-names",
                // A server that keeps an old server's default mode reads these statements as any other.
                "--init-command=SET SESSION sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION'",
            ]
            .map(str::to_string),
        );
        let res = self
            .run_command_input(&argv, None, Some(sql.as_bytes()))
            .await?;
        if !res.ok {
            return Err(mariadb_failure(res.stderr.trim()));
        }
        Ok(res.stdout)
    }

    /// `argv` run as the account `user` through `runuser`, or as is without one. Only account
    /// names are accepted, never system users.
    pub fn user_argv(argv: &[String], user: Option<&str>) -> Result<Vec<String>> {
        Self::validate_argv(argv)?;
        match user {
            Some(user) if is_valid_username(user) => Ok(["/usr/sbin/runuser", "-u", user, "--"]
                .into_iter()
                .map(str::to_string)
                .chain(argv.iter().cloned())
                .collect()),
            Some(_) => Err(xpanel_err(
                ErrorCode::Validation,
                "invalid runAsUser username",
            )),
            None => Ok(argv.to_vec()),
        }
    }

    /// Streams `reader`'s output into `writer` (`reader | writer`) without buffering it, so
    /// database dumps of any size pass through. `reader_user` runs the reader as that account,
    /// which limits it to files the account can read; `writer_user` runs the writer as that
    /// account, so everything it writes is the account's own. Fails unless both succeed.
    pub async fn run_pipeline(
        &self,
        reader: &[String],
        reader_user: Option<&str>,
        writer: &[String],
        writer_user: Option<&str>,
        timeout: Duration,
    ) -> Result<()> {
        self.run_pipeline_accepting(reader, reader_user, &[0], writer, writer_user, timeout)
            .await
    }

    /// `run_pipeline` where the reader may also end with one of `reader_codes`, such as GNU tar's
    /// 1 when a file changed while it was read (the archive is still complete).
    pub async fn run_pipeline_accepting(
        &self,
        reader: &[String],
        reader_user: Option<&str>,
        reader_codes: &[i32],
        writer: &[String],
        writer_user: Option<&str>,
        timeout: Duration,
    ) -> Result<()> {
        self.pipeline(
            reader,
            reader_user,
            reader_codes,
            writer,
            writer_user,
            None,
            timeout,
        )
        .await
        .map(|_| ())
    }

    /// `run_pipeline_accepting`, then what `last` prints of the writer's own output
    /// (`reader | writer | last`): a `tee` writer lets it sum a file while it is written. Answers
    /// that, and what a reader that ended with an accepted code other than 0 said.
    #[allow(clippy::too_many_arguments)]
    pub async fn pipeline(
        &self,
        reader: &[String],
        reader_user: Option<&str>,
        reader_codes: &[i32],
        writer: &[String],
        writer_user: Option<&str>,
        last: Option<&[String]>,
        timeout: Duration,
    ) -> Result<(String, String)> {
        let reader_argv = Self::user_argv(reader, reader_user)?;
        let writer = &Self::user_argv(writer, writer_user)?;
        let spawn_err =
            |e: std::io::Error| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string());
        let mut first = Self::piped(&reader_argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(spawn_err)?;
        let pipe: std::os::fd::OwnedFd = first
            .stdout
            .take()
            .ok_or_else(|| xpanel_err(ErrorCode::ServiceUnavailable, "reader has no output"))?
            .into_owned_fd()
            .map_err(spawn_err)?;
        let mut second = Self::piped(writer)
            .stdin(Stdio::from(pipe))
            .stdout(if last.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .map_err(spawn_err)?;
        let third = match (last, second.stdout.take()) {
            (Some(argv), Some(out)) => Some(
                Self::piped(argv)
                    .stdin(Stdio::from(out.into_owned_fd().map_err(spawn_err)?))
                    .stdout(Stdio::piped())
                    .spawn()
                    .map_err(spawn_err)?,
            ),
            _ => None,
        };
        let last_output = async {
            match third {
                Some(child) => child.wait_with_output().await.map(Some),
                None => Ok(None),
            }
        };
        let max = self.max_output_bytes;
        let stderr_of = |child: &mut tokio::process::Child| {
            let pipe = child.stderr.take();
            async move {
                match pipe {
                    Some(p) => String::from_utf8_lossy(&read_tail(p, max).await)
                        .trim()
                        .to_owned(),
                    None => String::new(),
                }
            }
        };
        let (err1, err2) = (stderr_of(&mut first), stderr_of(&mut second));
        let run = async { tokio::join!(first.wait(), second.wait(), err1, err2, last_output) };
        let (s1, s2, e1, e2, printed) = tokio::time::timeout(timeout, run).await.map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!(
                    "the operation did not finish within {} seconds",
                    timeout.as_secs()
                ),
            )
        })?;
        // A program that was killed, as when memory ran out, said nothing: how it ended is the reason.
        let why = |said: &str, status: &std::io::Result<std::process::ExitStatus>| match status {
            Ok(s) if said.is_empty() => s.to_string(),
            _ => said.to_owned(),
        };
        let (code, signal) = (s1.as_ref()).map_or((None, None), |s| (s.code(), s.signal()));
        // A writer that stops first ends its reader too; the writer's own error says why.
        let written = s2.as_ref().is_ok_and(|s| s.success());
        let cut_off =
            !written && (signal == Some(libc::SIGPIPE) || code == Some(128 + libc::SIGPIPE));
        if !cut_off && !code.is_some_and(|c| reader_codes.contains(&c)) {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("reading failed: {}", why(&e1, &s1)),
            ));
        }
        let said = if code == Some(0) { String::new() } else { e1 };
        if !written {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("loading failed: {}", why(&e2, &s2)),
            ));
        }
        match printed.map_err(spawn_err)? {
            Some(out) if !out.status.success() => Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "reading the written data failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            )),
            Some(out) => Ok((String::from_utf8_lossy(&out.stdout).into_owned(), said)),
            None => Ok((String::new(), said)),
        }
    }

    /// `argv` ready to start with its error output kept; dropping its process ends it.
    fn piped(argv: &[String]) -> Command {
        let argv = &crate::systemd_run::host_argv(argv);
        let mut cmd = Command::from(host_program(&argv[0]));
        account_umask(&mut cmd, argv);
        cmd.args(&argv[1..])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    /// What `argv` prints, in pieces, so output of any size passes through without being held. It answers
    /// once the first piece is full or the program has ended: one that fails before that gives its error.
    /// A later failure is the stream's last item, so that nobody takes a part for the whole.
    pub async fn stream_output(
        &self,
        argv: &[String],
    ) -> Result<impl futures::Stream<Item = std::io::Result<bytes::Bytes>> + Send + use<>> {
        Self::validate_argv(argv)?;
        let failed = |e: std::io::Error| xpanel_err(ErrorCode::PreconditionFailed, e.to_string());
        let mut program = Printing::start(argv).map_err(failed)?;
        let first = program.next().await.map_err(failed)?;
        if first.len() < PRINTED_PIECE {
            program.next().await.map_err(failed)?;
        }
        Ok(futures::stream::unfold(
            (Some(program), first),
            |(program, piece)| async move {
                if piece.is_empty() {
                    return None;
                }
                let mut program = program?;
                Some(match program.next().await {
                    Ok(next) => (Ok(piece.into()), (Some(program), next)),
                    Err(e) => (Err(e), (None, Vec::new())),
                })
            },
        ))
    }

    /// Drops each user at every host it exists at.
    pub async fn drop_mariadb_users(&self, users: &[&str]) -> Result<()> {
        let Some(query) = crate::mariadb_grants::user_hosts_query(users) else {
            return Ok(());
        };
        let rows = self.run_mariadb(&query).await?;
        let drops = crate::mariadb_grants::drop_rows(&rows, |_, _| false);
        if !drops.is_empty() {
            self.run_mariadb(&drops.join("\n")).await?;
        }
        Ok(())
    }

    pub async fn run_command_as(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
    ) -> Result<CommandResult> {
        self.run_command_input(argv, run_as_user, None).await
    }

    /// Runs a command with `input` on its standard input: the way to hand it secrets, which
    /// would otherwise show in the process list as arguments.
    pub async fn run_command_input(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
        input: Option<&[u8]>,
    ) -> Result<CommandResult> {
        self.run(argv, run_as_user, input, None).await
    }

    /// What a command that succeeded printed, byte for byte: a message may be in any encoding.
    pub async fn run_command_bytes(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
    ) -> Result<Option<Vec<u8>>> {
        let ended = self.run_raw(argv, run_as_user, None, None).await?;
        Ok(ended.ok.then_some(ended.stdout))
    }

    /// What the files under `folders`, absolute paths, hold; one with several names, or in a
    /// folder inside another one, counts once. A disk mounted below a folder counts, as `tar`
    /// packs it too. `du --bytes` adds the folders themselves on some of the supported systems
    /// and not on others. `None` when a folder cannot be read whole.
    pub async fn file_bytes(&self, folders: &[String], run_as_user: Option<&str>) -> Option<u64> {
        let mut argv = vec!["/usr/bin/find".to_owned()];
        let inside = |f: &str| folders.iter().any(|o| f.starts_with(&format!("{o}/")));
        argv.extend(folders.iter().filter(|f| !inside(f)).cloned());
        argv.extend(["-type", "f", "-printf", "%s %n %D:%i\\n"].map(str::to_owned));
        let mut linked = BTreeSet::new();
        let mut sum = Some(0u64);
        let mut add = |line: &str| {
            let mut fields = line.split(' ');
            let size = fields.next().and_then(|size| size.parse::<u64>().ok());
            let known = fields.next() != Some("1")
                && !linked.insert(fields.next().unwrap_or_default().to_owned());
            sum = sum
                .zip(size)
                .map(|(sum, size)| if known { sum } else { sum + size });
        };
        let read = self
            .run_command_lines_as(&argv, run_as_user, &mut add)
            .await
            .ok()?;
        read.ok.then_some(sum)?
    }

    /// `run_command_as` for a command that prints as much as the data it reads, such as a
    /// comparison that names every file. Each line of its standard output goes to `line` as it
    /// is printed and none is kept. Kept output stops at the bound and its pipe closes there,
    /// which ends a command that still prints by a signal, whatever it had found. The time limit is
    /// that of its silence: a home of any size may be unpacked while its files are named.
    pub async fn run_command_lines_as(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
        line: &mut (dyn FnMut(&str) + Send),
    ) -> Result<CommandResult> {
        self.run(argv, run_as_user, None, Some(line)).await
    }

    async fn run(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
        input: Option<&[u8]>,
        lines: Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<CommandResult> {
        let ended = self.run_raw(argv, run_as_user, input, lines).await?;
        Ok(CommandResult {
            ok: ended.ok,
            code: ended.code,
            stdout: if self.names {
                xpanel_core::file_names::printed(&ended.stdout)
            } else {
                String::from_utf8_lossy(&ended.stdout).into_owned()
            },
            stderr: ended.stderr,
        })
    }

    async fn run_raw(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
        input: Option<&[u8]>,
        lines: Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<Ended> {
        Self::validate_argv(argv)?;
        if argv[0] == SSHD && Path::new("/etc/debian_version").exists() {
            // One that cannot be made is named by the command itself.
            let _ = tokio::task::spawn_blocking(|| {
                safe_path::ensure_dir(Path::new(SSHD_FOLDER), 0o755, 0, 0)
            })
            .await;
        }
        let actual_argv: Vec<String> = if let Some(user) = run_as_user {
            if !is_valid_username(user) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "invalid runAsUser username",
                ));
            }
            let mut v = vec![
                "/usr/sbin/runuser".to_string(),
                "-u".to_string(),
                user.to_string(),
                "--".to_string(),
            ];
            v.extend(argv.iter().cloned());
            v
        } else {
            argv.to_vec()
        };

        let actual_argv = crate::systemd_run::host_argv(&actual_argv);
        let mut cmd = Command::from(host_program(&actual_argv[0]));
        account_umask(&mut cmd, &actual_argv);
        if matches!(
            actual_argv[0].as_str(),
            "/usr/bin/systemctl" | "/bin/systemctl"
        ) && !actual_argv.iter().any(|arg| arg == "--no-ask-password")
        {
            cmd.arg("--no-ask-password");
        }
        cmd.args(&actual_argv[1..])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("SYSTEMD_PAGER", "")
            .env("SYSTEMD_COLORS", "0")
            .envs(self.env.0.iter().map(|(name, value)| (name, value)))
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Ok(Ended::failed(e.to_string()));
            }
        };

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let input_owned = input.map(<[u8]>::to_vec);
        let write_input = async move {
            if let (Some(mut pipe), Some(bytes)) = (stdin_pipe, input_owned) {
                let _ = pipe.write_all(&bytes).await;
                // Dropping the pipe closes it, so the command sees end of input.
            }
        };
        let max_bytes = self.max_output_bytes;
        // One that names what it works on may take as long as there is something to name.
        let heard = std::sync::Mutex::new(tokio::time::Instant::now());
        let heard = &heard;

        let read_bounded = |pipe: Option<tokio::process::ChildStdout>| async move {
            let Some(mut p) = pipe else {
                return Vec::new();
            };
            let mut out = Vec::new();
            if let Some(line) = lines {
                let mut reader = tokio::io::BufReader::new(p);
                // A line longer than the bound is handed on in pieces.
                while let Ok(n) = (&mut reader)
                    .take(max_bytes as u64)
                    .read_until(b'\n', &mut out)
                    .await
                {
                    if n == 0 {
                        break;
                    }
                    line(String::from_utf8_lossy(&out).trim_end_matches('\n'));
                    *heard.lock().expect("time of a line") = tokio::time::Instant::now();
                    out.clear();
                }
                return out;
            }
            let mut chunk = [0u8; 8192];
            while out.len() < max_bytes {
                match p.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let take = (max_bytes - out.len()).min(n);
                        out.extend_from_slice(&chunk[..take]);
                    }
                }
            }
            out
        };

        let read_err_bounded = |pipe: Option<tokio::process::ChildStderr>| async move {
            let Some(mut p) = pipe else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut chunk = [0u8; 8192];
            while out.len() < max_bytes {
                match p.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let take = (max_bytes - out.len()).min(n);
                        out.extend_from_slice(&chunk[..take]);
                    }
                }
            }
            out
        };

        let fut = async {
            let ((), out_bytes, err_bytes, status) = tokio::join!(
                write_input,
                read_bounded(stdout_pipe),
                read_err_bounded(stderr_pipe),
                child.wait()
            );
            (out_bytes, err_bytes, status)
        };

        let silent = async {
            loop {
                let until = *heard.lock().expect("time of a line") + self.timeout;
                if until <= tokio::time::Instant::now() {
                    break;
                }
                tokio::time::sleep_until(until).await;
            }
        };
        let ended = tokio::select! {
            ended = fut => Ok(ended),
            () = silent => Err(()),
        };
        match ended {
            Ok((out_bytes, err_bytes, Ok(status))) => {
                let code = status.code().unwrap_or(-1);
                Ok(Ended {
                    ok: status.success(),
                    code,
                    stdout: out_bytes,
                    stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
                })
            }
            Ok((_out, _err, Err(e))) => Ok(Ended::failed(format!("wait error: {e}"))),
            Err(_) => {
                let _ = child.kill().await;
                Ok(Ended::failed(TIMED_OUT.to_string()))
            }
        }
    }

    pub async fn run_test(&self, test: &ConfigTestSpec) -> Result<CommandResult> {
        self.run_command(&test.argv).await
    }

    /// Reads a regular file of at most `MAX_READ_FILE_BYTES`. `Ok(None)` means only that the
    /// file does not exist: a symbolic link, a refused or failed read, a file that is not regular
    /// or one over the limit is an error, never an absent file.
    pub async fn read_file(&self, path: &str) -> Result<Option<String>> {
        let p = Path::new(path);
        if !p.is_absolute() || path.contains('\0') {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "readFile requires an absolute path",
            ));
        }
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || read_regular_file(Path::new(&path_owned)))
            .await
            .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "readFile task failed"))?
    }

    pub(crate) async fn create_missing_config(
        &self,
        config: &RenderedConfigFile,
    ) -> Result<CreatedConfig> {
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            let (uid, gid) = resolve_owner_group(&config.owner, &config.group)?;
            CreatedConfig::publish(config, uid, gid).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    xpanel_err(
                        ErrorCode::Conflict,
                        "the configuration changed since it was read; read it again",
                    )
                } else {
                    xpanel_err(ErrorCode::PreconditionFailed, "operation unavailable")
                }
            })
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "writeFile task failed"))?
    }

    /// Writes `content` whole or not at all. A file that already holds it with this mode and
    /// owner is left alone, so a change costs only the files it changes.
    pub async fn write_file(
        &self,
        path: &str,
        content: &str,
        mode: u32,
        owner: &str,
        group: &str,
    ) -> Result<()> {
        let p = Path::new(path);
        if !p.is_absolute() || path.contains("..") || path.contains('\0') {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "writeFile requires a canonical absolute path",
            ));
        }
        let path_owned = path.to_string();
        let content_owned = if self.names {
            xpanel_core::file_names::on_disk(content)
                .into_os_string()
                .into_vec()
        } else {
            content.as_bytes().to_vec()
        };
        let owner_owned = owner.to_string();
        let group_owned = group.to_string();
        tokio::task::spawn_blocking(move || {
            let (uid, gid) = resolve_owner_group(&owner_owned, &group_owned)?;
            replace_file(Path::new(&path_owned), mode, uid, gid, |entry| {
                if holds_already(entry, &content_owned, mode, uid, gid) {
                    return Ok(None);
                }
                Ok(Some(Box::new(content_owned.as_slice())))
            })
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "writeFile task failed"))?
    }

    pub async fn copy_file(
        &self,
        src: &str,
        path: &str,
        mode: u32,
        owner: &str,
        group: &str,
    ) -> Result<()> {
        let s = Path::new(src);
        let p = Path::new(path);
        if !s.is_absolute()
            || src.contains("..")
            || src.contains('\0')
            || !p.is_absolute()
            || path == "/"
            || path.contains("..")
            || path.contains('\0')
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "copyFile requires safe absolute paths",
            ));
        }
        let src_owned = src.to_string();
        let path_owned = path.to_string();
        let owner_owned = owner.to_string();
        let group_owned = group.to_string();
        tokio::task::spawn_blocking(move || {
            let (uid, gid) = resolve_owner_group(&owner_owned, &group_owned)?;
            replace_file(Path::new(&path_owned), mode, uid, gid, |_| {
                let source =
                    safe_path::entry(Path::new(&src_owned), false).and_then(|(_dir, src)| {
                        OpenOptions::new()
                            .read(true)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(src)
                    });
                let source = source.map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed opening source file {src_owned}: {e}"),
                    )
                })?;
                Ok(Some(Box::new(source)))
            })
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "copyFile task failed"))?
    }

    pub async fn remove_path(&self, path: &str) -> Result<()> {
        let p = Path::new(path);
        if !p.is_absolute() || path == "/" || path.contains("..") || path.contains('\0') {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "removePath requires a safe absolute path",
            ));
        }
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || {
            let p = Path::new(&path_owned);
            let removed = safe_path::entry(p, false).and_then(|(_dir, entry)| {
                if fs::symlink_metadata(&entry)?.is_dir() {
                    fs::remove_dir_all(&entry)
                } else {
                    fs::remove_file(&entry)
                }
            });
            match removed {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                removed => removed,
            }
            .map_err(|e| not_written(p, &e))
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "removePath task failed"))?
    }

    pub async fn run_action(&self, action: &HostAction) -> Result<()> {
        match action {
            HostAction::Systemd { verb, unit } => {
                if !matches!(
                    verb.as_str(),
                    "start"
                        | "stop"
                        | "restart"
                        | "reload"
                        | "enable"
                        | "disable"
                        | "try-restart"
                        | "reload-or-restart"
                        | "try-reload-or-restart"
                        | "reset-failed"
                ) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!("unsupported systemd verb: {verb}"),
                    ));
                }
                let nginx = verb.contains("reload") && unit.trim_end_matches(".service") == "nginx";
                let earlier = if nginx { nginx_workers() } else { Vec::new() };
                let res = self
                    .for_unit(unit)
                    .run_command(&[
                        "/usr/bin/systemctl".to_string(),
                        verb.clone(),
                        "--".to_string(),
                        unit.clone(),
                    ])
                    .await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        format!("systemctl {verb} {unit} failed: {}", res.stderr.trim()),
                    ));
                }
                nginx_takes_over(&earlier).await;
                Ok(())
            }
            HostAction::RestartOnChange { unit, .. } => {
                Box::pin(self.run_action(&HostAction::Systemd {
                    verb: "restart".to_string(),
                    unit: unit.clone(),
                }))
                .await
            }
            HostAction::OpenSocket {
                socket,
                service,
                path,
            } => {
                use std::os::unix::fs::FileTypeExt;
                if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                    return Ok(());
                }
                // The service holds the old socket too, so both stop before either starts.
                for (verb, unit) in [
                    ("stop", socket),
                    ("stop", service),
                    ("start", socket),
                    ("start", service),
                ] {
                    Box::pin(self.run_action(&HostAction::Systemd {
                        verb: verb.to_owned(),
                        unit: unit.clone(),
                    }))
                    .await?;
                }
                Ok(())
            }
            HostAction::SystemdDaemonReload => {
                let res = self
                    .run_command(&[
                        "/usr/bin/systemctl".to_string(),
                        "daemon-reload".to_string(),
                    ])
                    .await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        format!("systemctl daemon-reload failed: {}", res.stderr.trim()),
                    ));
                }
                Ok(())
            }
            HostAction::EnsureGroup { name, gid } => {
                if !is_valid_username(name) || *gid < 1000 {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "EnsureGroup requires valid account group name and gid >= 1000",
                    ));
                }
                if let Some(existing_gid) = lookup_gid(name) {
                    if existing_gid != *gid {
                        return Err(xpanel_err(
                            ErrorCode::Conflict,
                            format!(
                                "group {name} already exists with gid {existing_gid} (expected {gid})"
                            ),
                        ));
                    }
                    return Ok(());
                }
                let res = self
                    .run_command(&[
                        "/usr/sbin/groupadd".to_string(),
                        "-g".to_string(),
                        gid.to_string(),
                        name.clone(),
                    ])
                    .await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("groupadd {name} failed: {}", res.stderr.trim()),
                    ));
                }
                Ok(())
            }
            HostAction::EnsureUser {
                name,
                uid,
                gid,
                home,
                shell,
            } => {
                if !is_valid_username(name)
                    || *uid < 1000
                    || *gid < 1000
                    || !crate::ports::is_account_home(home, name)
                    || !shell.starts_with('/')
                    || shell.contains("..")
                {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        "EnsureUser requires valid account identity, home, and shell",
                    ));
                }
                if let Some(existing) = lookup_passwd_user(name) {
                    if let Some(argv) =
                        existing_user_change(name, *uid, *gid, home, shell, &existing)?
                    {
                        let res = self.run_command(&argv).await?;
                        if !res.ok {
                            return Err(xpanel_err(
                                ErrorCode::PreconditionFailed,
                                format!("usermod {name} failed: {}", res.stderr.trim()),
                            ));
                        }
                    }
                    return Ok(());
                }
                let res = self
                    .run_command(&[
                        "/usr/sbin/useradd".to_string(),
                        "-u".to_string(),
                        uid.to_string(),
                        "-g".to_string(),
                        gid.to_string(),
                        "-d".to_string(),
                        home.clone(),
                        "-s".to_string(),
                        shell.clone(),
                        "-M".to_string(),
                        "-N".to_string(),
                        name.clone(),
                    ])
                    .await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("useradd {name} failed: {}", res.stderr.trim()),
                    ));
                }
                Ok(())
            }
            HostAction::EnsureDir {
                path,
                mode,
                owner,
                group,
            } => {
                let p = path.clone();
                let mode = *mode;
                let owner_group = (owner.clone(), group.clone());
                let made = tokio::task::spawn_blocking(move || {
                    let (uid, gid) = resolve_owner_group(&owner_group.0, &owner_group.1)?;
                    let p = Path::new(&p);
                    safe_path::ensure_dir(p, mode, uid, gid).map_err(|e| not_written(p, &e))
                })
                .await
                .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "ensureDir task failed"))?;
                let (Err(_), Some(home)) = (&made, home_of(owner, path)) else {
                    return made;
                };
                // Where the account's own link leads out of its folders, only it may go.
                Box::pin(self.run_action(&HostAction::MakeAccountDir {
                    path: path.clone(),
                    user: owner.clone(),
                }))
                .await?;
                match safe_path::leads_out(&home, Path::new(path)) {
                    None => Ok(()),
                    Some(found) => Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!(
                            "the folder {path} is not set up: {} is a link that leads out of the account's folders",
                            found.display()
                        ),
                    )),
                }
            }
            HostAction::MakeAccountDir { path, user } => {
                if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
                    return Ok(());
                }
                let argv = ["/usr/bin/mkdir", "-p", "-m", "0750", "--", path].map(str::to_owned);
                let res = self.run_command_as(&argv, Some(user)).await?;
                if res.ok {
                    return Ok(());
                }
                let found = home_of(user, path)
                    .and_then(|home| safe_path::in_the_way(&home, Path::new(path)));
                Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    match found {
                        Some(found) => format!(
                            "the folder {path} cannot be made: {} is a file, or a link that leads to no folder",
                            found.display()
                        ),
                        None => {
                            let reason = last_reason(&res);
                            format!("the folder {path} cannot be made: {reason}")
                        }
                    },
                ))
            }
            HostAction::LetEngineRead {
                above,
                folders,
                user,
                ..
            } => {
                let grant = |args: &[&str], paths: &[&String]| -> Vec<String> {
                    let paths = paths.iter().map(|p| p.as_str());
                    ["/usr/bin/setfacl"]
                        .iter()
                        .chain(args)
                        .copied()
                        .chain(paths)
                        .map(str::to_owned)
                        .collect()
                };
                let engine = xpanel_os::web_backend::OLS_USER;
                let above: Vec<&String> = above.iter().collect();
                let argv = grant(&["-n", "-m", &format!("u:{engine}:--x"), "--"], &above);
                let res = self.run_command_as(&argv, Some(user)).await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!(
                            "the web engine cannot read the sites of {user}: {}",
                            last_reason(&res)
                        ),
                    ));
                }
                // A folder that has the entry gives it to all that is made in it.
                let entry = format!("default:user:{engine}:r-x");
                let mut new = Vec::new();
                for folder in folders {
                    let argv = ["/usr/bin/getfacl", "-cpE", "--", folder].map(str::to_owned);
                    let now = self.run_command_as(&argv, Some(user)).await?;
                    if now.ok && !now.stdout.lines().any(|line| line == entry) {
                        new.push(folder);
                    }
                }
                if new.is_empty() {
                    return Ok(());
                }
                let entries = format!("u:{engine}:rX,d:u:{engine}:rX");
                let argv = grant(&["-RPn", "-m", &entries, "--"], &new);
                let (long, user) = (self.for_account_data(), user.clone());
                let walk = tokio::spawn(async move {
                    let _ = long.run_command_as(&argv, Some(&user)).await;
                });
                // The changes of other accounts do not wait for a folder of any size.
                let _ = tokio::time::timeout(RELABEL_WAIT, walk).await;
                Ok(())
            }
            HostAction::LabelAccountDirs { home, paths, user } => {
                // One that could not be made is reported by its own step.
                let paths: Vec<&String> = paths.iter().filter(|p| Path::new(p).is_dir()).collect();
                if paths.is_empty() {
                    return Ok(());
                }
                let born: Vec<&str> = paths
                    .iter()
                    .map(|path| (path, home_entry(home, path)))
                    .filter(|(path, entry)| inherited_type(selinux_type(path).as_deref(), entry))
                    .map(|(_, entry)| entry)
                    .collect();
                if born.is_empty() {
                    return Ok(());
                }
                Box::pin(
                    self.run_action(&HostAction::Exec {
                        argv: ["/usr/sbin/restorecon", "-F", "--"]
                            .map(str::to_owned)
                            .into_iter()
                            .chain(paths.iter().map(|p| p.to_string()))
                            .collect(),
                        run_as_user: Some(user.clone()),
                    }),
                )
                .await?;
                // What was written before the folder had its type, and the folders above it.
                let trees: BTreeSet<&str> = born.into_iter().filter(|e| web_entry(e)).collect();
                let trees: Vec<String> = trees.iter().map(|e| format!("{home}/{e}")).collect();
                let long = self.for_account_data();
                let user = user.clone();
                let relabel = tokio::spawn(async move {
                    for tree in trees {
                        let argv = crate::selinux::relabel_argv(&tree);
                        let _ = long.run_command_as(&argv, Some(&user)).await;
                    }
                });
                // The changes of other accounts do not wait for a folder of any size.
                let _ = tokio::time::timeout(RELABEL_WAIT, relabel).await;
                Ok(())
            }
            HostAction::WriteFile {
                path,
                content,
                mode,
                owner,
                group,
            } => self.write_file(path, content, *mode, owner, group).await,
            HostAction::CopyFile {
                src,
                path,
                mode,
                owner,
                group,
            } => self.copy_file(src, path, *mode, owner, group).await,
            HostAction::RemovePath { path } => self.remove_path(path).await,
            HostAction::Exec { argv, run_as_user } => {
                let loads_table = crate::firewall_hits::loads_table(argv);
                if loads_table {
                    crate::protection::write_down(self).await;
                }
                let res = self.run_command_as(argv, run_as_user.as_deref()).await?;
                if !res.ok {
                    return Err(command_failed(&res));
                }
                if loads_table {
                    crate::bad_addresses::reload(self).await;
                }
                Ok(())
            }
            HostAction::Sql { engine, statements } => {
                if statements.is_empty() {
                    return Ok(());
                }
                if engine != "mariadb" {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!("unsupported SQL engine: {engine}"),
                    ));
                }
                for some in statements.chunks(SQL_BATCH) {
                    self.run_mariadb(&some.join("\n")).await?;
                }
                Ok(())
            }
            HostAction::SiteQuotas { sites } => {
                crate::site_quota::apply(self, sites).await;
                Ok(())
            }
            HostAction::MariadbGrants { users } => {
                for some in users.chunks(GRANTS_BATCH) {
                    // A host removed from remote access leaves its user row behind: drop it first.
                    let names: Vec<&str> = some.iter().map(|u| u.user.as_str()).collect();
                    if let Some(query) = crate::mariadb_grants::user_hosts_query(&names) {
                        let rows = self.run_mariadb(&query).await?;
                        let drops = crate::mariadb_grants::drop_rows(&rows, |user, host| {
                            users.iter().any(|u| u.user == user && u.host == host)
                        });
                        if !drops.is_empty() {
                            self.run_mariadb(&drops.join("\n")).await?;
                        }
                    }
                    let held = self
                        .run_mariadb(&crate::mariadb_grants::show_grants_query(some).join("\n"))
                        .await?;
                    let changes = crate::mariadb_grants::grant_changes(some, &held);
                    if !changes.is_empty() {
                        self.run_mariadb(&changes.join("\n")).await?;
                    }
                }
                Ok(())
            }
        }
    }

    pub async fn read_slice_metrics(&self, uid: u32) -> Result<Option<AccountSliceMetrics>> {
        let base = format!("/sys/fs/cgroup/xpanel.slice/xpanel-{uid}.slice");
        if !Path::new(&base).exists() {
            return Ok(None);
        }
        let cpu_stat = self
            .read_file(&format!("{base}/cpu.stat"))
            .await?
            .unwrap_or_default();
        let mem_cur = self
            .read_file(&format!("{base}/memory.current"))
            .await?
            .unwrap_or_default();
        let pids_cur = self
            .read_file(&format!("{base}/pids.current"))
            .await?
            .unwrap_or_default();
        let io_stat = self
            .read_file(&format!("{base}/io.stat"))
            .await?
            .unwrap_or_default();

        let cpu_usage_usec = cpu_stat
            .lines()
            .find_map(|l| l.strip_prefix("usage_usec "))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let Some((memory_current_bytes, pids_current)) = slice_usage(&mem_cur, &pids_cur) else {
            return Ok(None);
        };

        let io_total = |field: &str| -> u64 {
            io_stat
                .split_whitespace()
                .filter_map(|t| {
                    t.strip_prefix(field)?
                        .strip_prefix('=')?
                        .parse::<u64>()
                        .ok()
                })
                .sum()
        };

        let io_max = self
            .read_file(&format!("{base}/io.max"))
            .await?
            .map(|s| s.trim().to_string());
        let memory_max = self
            .read_file(&format!("{base}/memory.max"))
            .await?
            .map(|s| s.trim().to_string());
        let pids_max = self
            .read_file(&format!("{base}/pids.max"))
            .await?
            .map(|s| s.trim().to_string());
        let cpu_max = self
            .read_file(&format!("{base}/cpu.max"))
            .await?
            .map(|s| s.trim().to_string());

        Ok(Some(AccountSliceMetrics {
            uid,
            cpu_usage_usec,
            memory_current_bytes,
            io_read_bytes: io_total("rbytes"),
            io_write_bytes: io_total("wbytes"),
            io_read_ops: io_total("rios"),
            io_write_ops: io_total("wios"),
            pids_current,
            io_max,
            memory_max,
            pids_max,
            cpu_max,
        }))
    }
}

fn resolve_owner_group(owner: &str, group: &str) -> Result<(u32, u32)> {
    let uid = if owner == "root" {
        0
    } else if let Ok(n) = owner.parse::<u32>() {
        n
    } else {
        lookup_uid(owner).ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unknown owner user: {owner}"),
            )
        })?
    };
    let gid = if group == "root" {
        0
    } else if let Ok(n) = group.parse::<u32>() {
        n
    } else {
        lookup_gid(group).ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unknown owner group: {group}"),
            )
        })?
    };
    Ok((uid, gid))
}

fn lookup_uid(name: &str) -> Option<u32> {
    lookup_passwd_user(name).map(|(uid, ..)| uid)
}

/// The `usermod` that gives the existing user `name` (`existing`: its uid, gid, home and shell)
/// the shell and home xPanel saved, or None when both already match. Only the passwd entry
/// changes, never a file: an adopted user keeps its home tree as it is. A user with another uid or
/// gid is refused, since its files belong to someone else.
fn existing_user_change(
    name: &str,
    uid: u32,
    gid: u32,
    home: &str,
    shell: &str,
    existing: &(u32, u32, String, String),
) -> Result<Option<Vec<String>>> {
    let (existing_uid, existing_gid, existing_home, existing_shell) = existing;
    if *existing_uid != uid || *existing_gid != gid {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("user {name} exists with {existing_uid}:{existing_gid} (expected {uid}:{gid})"),
        ));
    }
    let mut argv = vec!["/usr/sbin/usermod".to_string()];
    if existing_shell != shell {
        argv.extend(["-s".to_string(), shell.to_string()]);
    }
    if existing_home != home {
        argv.extend(["-d".to_string(), home.to_string()]);
    }
    if argv.len() == 1 {
        return Ok(None);
    }
    argv.push(name.to_string());
    Ok(Some(argv))
}

/// The home of the account `owner` when `path` is inside it.
fn home_of(owner: &str, path: &str) -> Option<PathBuf> {
    let (uid, _, home, _) = lookup_passwd_user(owner)?;
    let home = PathBuf::from(home);
    (uid >= 1000 && path != home.as_os_str() && Path::new(path).starts_with(&home)).then_some(home)
}

pub(crate) const MARIADB_STOPPED: &str =
    "MariaDB is not running on this server. The administrator starts it on the Services page.";

const MARIADB_SILENT: &str = "MariaDB runs on this server but does not answer. The administrator restarts it on the Services page.";

/// How much of a program's output [`LinuxHostExecutor::stream_output`] hands on at once.
const PRINTED_PIECE: usize = 64 * 1024;

/// A running program whose output is read in pieces.
struct Printing {
    child: tokio::process::Child,
    out: tokio::process::ChildStdout,
    said: tokio::task::JoinHandle<Vec<u8>>,
}

impl Printing {
    fn start(argv: &[String]) -> std::io::Result<Self> {
        let mut child = LinuxHostExecutor::piped(argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(std::io::Error::other("the program has no output"));
        };
        let said = tokio::spawn(read_tail(err, DEFAULT_MAX_OUTPUT_BYTES));
        Ok(Self { child, out, said })
    }

    /// The next piece; an empty one once the program has ended well.
    async fn next(&mut self) -> std::io::Result<Vec<u8>> {
        let mut piece = Vec::new();
        let mut out = (&mut self.out).take(PRINTED_PIECE as u64);
        out.read_to_end(&mut piece).await?;
        if piece.is_empty() {
            let status = self.child.wait().await?;
            if !status.success() {
                let said = (&mut self.said).await.unwrap_or_default();
                let said = String::from_utf8_lossy(&said).trim().to_owned();
                // One that was killed said nothing: how it ended is the reason.
                let why = if said.is_empty() {
                    status.to_string()
                } else {
                    said
                };
                return Err(std::io::Error::other(why));
            }
        }
        Ok(piece)
    }
}

/// The last `max` bytes of what a program says. It says why it failed at the end, and a database
/// client repeats the whole statement before that.
async fn read_tail(mut pipe: impl tokio::io::AsyncRead + Unpin, max: usize) -> Vec<u8> {
    let (mut out, mut chunk) = (Vec::new(), [0; 8192]);
    while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
        out.extend_from_slice(&chunk[..n]);
        if out.len() > 2 * max {
            out.drain(..out.len() - max);
        }
    }
    out.split_off(out.len().saturating_sub(max))
}

/// Why the client failed. A client that found no server to talk to answers 2002, and one whose
/// server took the connection and sent no greeting names the first packet.
fn mariadb_failure(stderr: &str) -> XpanelError {
    if stderr.contains("ERROR 2002") {
        return xpanel_err(ErrorCode::PreconditionFailed, MARIADB_STOPPED);
    }
    if stderr.contains("reading initial communication packet") {
        return xpanel_err(ErrorCode::PreconditionFailed, MARIADB_SILENT);
    }
    xpanel_err(
        ErrorCode::PreconditionFailed,
        format!("mariadb sql failed: {stderr}"),
    )
}

/// The system's own words at the end of what a failed command said.
fn last_reason(res: &CommandResult) -> String {
    let said = res.stderr.trim().lines().last().unwrap_or_default();
    let reason = said.rsplit(": ").next().unwrap_or(said);
    reason.chars().take(200).collect()
}

/// The user's uid, gid, home and shell.
fn lookup_passwd_user(name: &str) -> Option<(u32, u32, String, String)> {
    let content = fs::read_to_string("/etc/passwd").ok()?;
    for line in content.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 7
            && parts[0] == name
            && let (Ok(uid), Ok(gid)) = (parts[2].parse::<u32>(), parts[3].parse::<u32>())
        {
            return Some((uid, gid, parts[5].to_string(), parts[6].to_string()));
        }
    }
    None
}

fn lookup_gid(name: &str) -> Option<u32> {
    let content = fs::read_to_string("/etc/group").ok()?;
    for line in content.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 3 && parts[0] == name {
            return parts[2].parse().ok();
        }
    }
    None
}

/// The refusal of a write on this server, in words the reader can act on; the system's own words
/// where there are none for it.
fn not_written(path: &Path, e: &std::io::Error) -> XpanelError {
    use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    // A refusal of our own (a link that leads out) has no code of the system and says why itself.
    let of_system = e.raw_os_error().is_some();
    let message = match (xpanel_core::no_room(e), e.kind()) {
        (Some(full), _) => full.message,
        (None, PermissionDenied) if of_system => format!(
            "{} takes no changes: it or its folder is locked (chattr +i), or a security rule of this server closes it",
            path.display()
        ),
        (None, ReadOnlyFilesystem) => format!(
            "{} is on a disk that takes no changes now; check the server's disk",
            path.display()
        ),
        (None, _) => format!("{} cannot be written: {e}", path.display()),
    };
    xpanel_err(ErrorCode::PreconditionFailed, message)
}

/// Puts what `source` gives at `target`, whole or not at all; nothing when it gives `None`. The
/// folder is opened once and the new file is given away by descriptor, so an account that can
/// write there cannot lead root anywhere else.
fn replace_file<'a>(
    target: &Path,
    mode: u32,
    uid: u32,
    gid: u32,
    source: impl FnOnce(&Path) -> Result<Option<Box<dyn Read + 'a>>>,
) -> Result<()> {
    let parent = target.parent().unwrap_or(target);
    let (dir, entry) = safe_path::entry(target, true).map_err(|e| not_written(parent, &e))?;
    let Some(mut source) = source(&entry)? else {
        return Ok(());
    };
    let tmp = safe_path::at(&dir).join(format!(".xpanel-tmp-{}", uuid::Uuid::new_v4()));
    let mut staged = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| not_written(parent, &e))?;
    let placed = std::io::copy(&mut source, &mut staged)
        .and_then(|_| fchown(&staged, Some(uid), Some(gid)))
        .and_then(|()| staged.set_permissions(fs::Permissions::from_mode(mode)))
        .and_then(|()| staged.sync_all())
        .and_then(|()| fs::rename(&tmp, &entry))
        .map_err(|e| not_written(target, &e));
    if placed.is_err() {
        let _ = fs::remove_file(&tmp);
        return placed;
    }
    if let Ok(dir) = File::open(safe_path::at(&dir)) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// A program the agent starts. The kernel ends the agent last when memory is short
/// (`OOMScoreAdjust` in its unit), and a dump or an archive it runs would inherit that; it is an
/// ordinary candidate again.
pub(crate) fn host_program(path: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(path);
    // SAFETY: the hook uses only async-signal-safe operations in the forked child.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || write_oom_score(b"0"));
    }
    cmd
}

// procfs consumes a score as a single record. A short write cannot be continued as a second one.
fn write_oom_score(value: &[u8]) -> std::io::Result<()> {
    // SAFETY: the path is terminated and the slice stays readable throughout write. Capture errno
    // before closing our descriptor, without allocating or taking any locks after fork.
    unsafe {
        let fd = loop {
            let fd = libc::open(
                c"/proc/self/oom_score_adj".as_ptr(),
                libc::O_WRONLY | libc::O_CLOEXEC,
            );
            if fd >= 0 {
                break fd;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINTR) {
                return Err(err);
            }
        };
        let result = loop {
            let written = libc::write(fd, value.as_ptr().cast(), value.len());
            if written >= 0 {
                break if written as usize == value.len() {
                    Ok(())
                } else {
                    Err(std::io::Error::from_raw_os_error(libc::EIO))
                };
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINTR) {
                break Err(err);
            }
        };
        libc::close(fd);
        result
    }
}

/// A command run as an account creates files with 0027, like the account's own file tools
/// (`xpanel-account-files`), never with the agent's group-writable 0007.
fn account_umask(cmd: &mut Command, argv: &[String]) {
    if argv.first().map(String::as_str) == Some("/usr/sbin/runuser") {
        // SAFETY: umask(2) is async-signal-safe and changes only the forked child.
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o027);
                Ok(())
            });
        }
    }
}

/// The SELinux type of `path` itself, or `None` where it has no label.
fn selinux_type(path: &str) -> Option<String> {
    let path = CString::new(path).ok()?;
    let mut label = [0u8; 256];
    let len = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            c"security.selinux".as_ptr(),
            label.as_mut_ptr().cast(),
            label.len(),
        )
    };
    let label = std::str::from_utf8(label.get(..usize::try_from(len).ok()?)?).ok()?;
    label
        .trim_end_matches('\0')
        .split(':')
        .nth(2)
        .map(str::to_owned)
}

/// The first folder of `path` below `home`; empty for the home itself.
fn home_entry<'a>(home: &str, path: &'a str) -> &'a str {
    path.strip_prefix(home)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
}

/// Whether `scripts/selinux-account-homes.sh` gives this folder of a home the type web programs use.
fn web_entry(entry: &str) -> bool {
    !entry.is_empty()
        && !entry.starts_with('.')
        && !matches!(entry, "mail" | "etc" | "ssl" | "backups")
}

/// Whether a folder of an account still has the type it was created with: `/home`'s own, for a
/// folder below the home the home's or the one its content is born with, or none. A label that
/// cannot be read counts, so the folder is relabelled as before.
fn inherited_type(label: Option<&str>, entry: &str) -> bool {
    match label {
        None | Some("home_root_t" | "default_t" | "unlabeled_t") => true,
        Some("user_home_dir_t") => !entry.is_empty(),
        Some("user_home_t") => web_entry(entry),
        Some(_) => false,
    }
}

/// Whether `path` is a file of its own (no link of any kind) with this content, mode and owner.
fn holds_already(path: &Path, content: &[u8], mode: u32, uid: u32, gid: u32) -> bool {
    let held = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    held.is_ok_and(|mut file| {
        let mut held = Vec::new();
        file.metadata().is_ok_and(|m| {
            m.is_file()
                && m.nlink() == 1
                && m.mode() & 0o7777 == mode
                && (m.uid(), m.gid()) == (uid, gid)
                && m.len() == content.len() as u64
        }) && file.read_to_end(&mut held).is_ok()
            && held == content
    })
}

fn read_regular_file(path: &Path) -> Result<Option<String>> {
    let unreadable = |why: &str| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("{} could not be read: {why}", path.display()),
        )
    };
    let opened = safe_path::entry(path, false).and_then(|(_dir, entry)| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry)
    });
    let mut f = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(unreadable("it is a symbolic link"));
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(unreadable("permission denied"));
        }
        Err(_) => return Err(unreadable("it could not be opened")),
    };
    let meta = f
        .metadata()
        .map_err(|_| unreadable("its metadata could not be read"))?;
    if !meta.is_file() {
        return Err(unreadable("it is not a regular file"));
    }
    let limit = MAX_READ_FILE_BYTES as u64;
    let too_large = || unreadable(&format!("it is larger than {} MiB", limit >> 20));
    if meta.len() > limit {
        return Err(too_large());
    }
    // /proc and cgroup files report a length of 0, so the limit also holds on the bytes read.
    let mut buf = Vec::with_capacity(meta.len() as usize);
    (&mut f)
        .take(limit + 1)
        .read_to_end(&mut buf)
        .map_err(|_| unreadable("the read failed"))?;
    if buf.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// The command line of a process, which nginx writes its state into; empty once it ended.
fn title(pid: u32) -> Vec<u8> {
    fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
}

/// Whether the process of this command line is an nginx worker that was not told to end.
fn takes_connections(cmdline: &[u8]) -> bool {
    cmdline.split(|b| *b == 0).next() == Some(b"nginx: worker process".as_slice())
}

/// Waits until the `earlier` workers take no more connections. A reload only sends nginx a signal:
/// until its master has read the files, they answer with the configuration that was replaced. One
/// that lives on to end a long answer is not waited for.
async fn nginx_takes_over(earlier: &[u32]) {
    let limit = tokio::time::Instant::now() + NGINX_TAKES_OVER;
    while earlier.iter().any(|pid| takes_connections(&title(*pid))) {
        if tokio::time::Instant::now() >= limit {
            tracing::warn!("nginx was reloaded and still answers with its earlier configuration");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The workers of the running nginx, by the process file its configuration names.
fn nginx_workers() -> Vec<u32> {
    let children = fs::read_to_string("/run/nginx.pid").and_then(|master| {
        let master = master.trim();
        fs::read_to_string(format!("/proc/{master}/task/{master}/children"))
    });
    children
        .unwrap_or_default()
        .split_ascii_whitespace()
        .filter_map(|pid| pid.parse().ok())
        .filter(|pid| takes_connections(&title(*pid)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{LinuxHostExecutor, mariadb_failure, takes_connections};

    #[test]
    fn a_reload_of_nginx_waits_for_the_workers_that_still_take_connections() {
        assert!(takes_connections(b"nginx: worker process\0\0\0"));
        assert!(takes_connections(b"nginx: worker process"));
        for done in [
            "",
            "nginx: worker process is shutting down\0",
            "nginx: cache manager process\0",
            "/usr/bin/nginx: worker process\0",
        ] {
            assert!(!takes_connections(done.as_bytes()), "{done}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_that_brings_no_new_workers_is_waited_for_only_so_long() {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        let mut worker = std::process::Command::new("/bin/sh")
            .arg0("nginx: worker process")
            .args(["-c", "echo; read -r line"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The kernel can still show an empty command line when `spawn` returns, so the child says it runs.
        let said = worker.stdout.as_mut().unwrap().read_exact(&mut [0]);
        said.unwrap();
        let began = tokio::time::Instant::now();
        super::nginx_takes_over(&[]).await;
        assert!(began.elapsed().is_zero());
        super::nginx_takes_over(&[worker.id()]).await;
        let waited = began.elapsed();
        worker.kill().unwrap();
        worker.wait().unwrap();
        assert!(waited >= super::NGINX_TAKES_OVER, "{waited:?}");
        let began = tokio::time::Instant::now();
        super::nginx_takes_over(&[worker.id()]).await;
        assert!(began.elapsed().is_zero());
    }

    #[test]
    fn a_stopped_database_server_is_named_with_the_next_step() {
        let stopped = mariadb_failure(
            "ERROR 2002 (HY000): Can't connect to local server through socket '/run/mysqld/mysqld.sock' (2)",
        );
        assert!(stopped.message.starts_with("MariaDB is not running"));
        let arabic = xpanel_core::translator(xpanel_core::Locale::Ar);
        assert!(arabic.translation(&stopped.message).is_some());
        let silent = mariadb_failure(
            "ERROR 2013 (HY000): Lost connection to server at 'handshake: reading initial communication packet', system error: 110",
        );
        assert!(silent.message.contains("does not answer"));
        let other = mariadb_failure("ERROR 1064 (42000): You have an error in your SQL syntax");
        assert!(other.message.contains("ERROR 1064"));
    }

    #[tokio::test]
    async fn the_files_of_a_folder_are_added_up_without_the_folders() {
        let dir = crate::test_dir::TestDir::new("xpanel-file-bytes");
        let ex = LinuxHostExecutor::default();
        let folders = [dir.join("cur"), dir.join("new")].map(|f| {
            std::fs::create_dir(&f).unwrap();
            f.to_string_lossy().into_owned()
        });
        assert_eq!(ex.file_bytes(&folders, None).await, Some(0));
        std::fs::write(dir.join("cur/a"), vec![b'x'; 5000]).unwrap();
        std::fs::write(dir.join("new/b"), b"seven b").unwrap();
        std::fs::hard_link(dir.join("cur/a"), dir.join("new/a")).unwrap();
        std::os::unix::fs::symlink(dir.join("cur/a"), dir.join("new/link")).unwrap();
        assert_eq!(ex.file_bytes(&folders, None).await, Some(5007));
        let [cur, new] = folders;
        let whole = dir.to_string_lossy().into_owned();
        assert_eq!(ex.file_bytes(&[cur, whole, new], None).await, Some(5007));
        let gone = [dir.join("gone").to_string_lossy().into_owned()];
        assert_eq!(ex.file_bytes(&gone, None).await, None);
    }

    #[tokio::test]
    async fn a_file_is_never_written_read_or_removed_through_a_link() {
        use std::os::unix::fs::symlink;

        let dir = crate::test_dir::TestDir::new("xpanel-home-write");
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let ex = LinuxHostExecutor::default();
        let name = |rel: &str| dir.join(rel).to_string_lossy().into_owned();
        let write = async |rel: &str| {
            let owner = (uid.to_string(), gid.to_string());
            ex.write_file(&name(rel), "new", 0o600, &owner.0, &owner.1)
                .await
        };
        std::fs::write(dir.join("other"), "kept").unwrap();
        symlink("other", dir.join("rules")).unwrap();
        symlink("/etc", dir.join("out")).unwrap();
        assert!(ex.read_file(&name("rules")).await.is_err());
        assert!(ex.read_managed(&name("rules")).await.unwrap().is_none());
        write("rules").await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("other")).unwrap(), "kept");
        assert_eq!(ex.read_file(&name("rules")).await.unwrap().unwrap(), "new");
        for refused in ["out/passwd", "out/new/a"] {
            let err = write(refused).await.unwrap_err();
            assert!(err.message.contains("a link leads out"), "{}", err.message);
            assert!(ex.read_file(&name(refused)).await.is_err());
            assert!(ex.remove_path(&name(refused)).await.is_err());
        }
        std::fs::create_dir(dir.join("folder")).unwrap();
        assert!(write("folder").await.is_err(), "a folder is not replaced");
        let left = std::fs::read_dir(&dir).unwrap().flatten();
        assert!(
            !left
                .into_iter()
                .any(|e| e.file_name().to_string_lossy().starts_with(".xpanel-tmp"))
        );
        ex.remove_path(&name("out")).await.unwrap();
        assert!(!dir.join("out").is_symlink());
    }

    #[test]
    fn a_start_someone_waits_for_may_take_as_long_as_the_unit() {
        let limit = LinuxHostExecutor::default().for_unit_job().timeout;
        assert!(limit.as_secs() > crate::account_runtime::CONTAINER_START_SECS);
    }

    #[test]
    fn a_service_the_server_shares_gets_its_time_and_a_unit_of_one_account_does_not_hold_the_others()
     {
        let executor = LinuxHostExecutor::default();
        let limit = |unit: &str| executor.for_unit(unit).timeout;
        for shared in ["httpd.service", "nginx", "postfix", "mariadb.service"] {
            assert_eq!(limit(shared), executor.for_unit_job().timeout, "{shared}");
        }
        assert_eq!(limit("xpanel-ctr-alice-web.service"), executor.timeout);
    }

    #[tokio::test]
    async fn a_file_that_holds_the_content_already_is_left_alone() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = crate::test_dir::TestDir::new("xpanel-write");
        let path = dir.join("a.conf");
        let name = path.to_string_lossy().into_owned();
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let ex = LinuxHostExecutor::default();
        let write = async |content: &str, mode: u32| {
            ex.write_file(&name, content, mode, &uid.to_string(), &gid.to_string())
                .await
                .unwrap();
            let meta = std::fs::metadata(&name).unwrap();
            (meta.ino(), meta.mode() & 0o7777)
        };
        let (first, _) = write("one", 0o640).await;
        // The inode stays while a second file holds every free number below it.
        let _held = std::fs::File::create(dir.join("other")).unwrap();
        assert_eq!(write("one", 0o640).await, (first, 0o640));
        let (second, _) = write("two", 0o640).await;
        assert_ne!(second, first);
        assert_eq!(std::fs::read_to_string(&name).unwrap(), "two");
        // A wrong mode or a second name of the file is put right by a new file.
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o666)).unwrap();
        let (third, mode) = write("two", 0o640).await;
        assert!(third != second && mode == 0o640);
        std::fs::hard_link(&name, dir.join("second-name")).unwrap();
        assert_ne!(write("two", 0o640).await.0, third);
    }

    #[test]
    fn only_a_folder_with_the_type_it_was_born_with_is_relabelled() {
        use super::{home_entry, inherited_type};

        for (path, entry) in [
            ("/home/alice", ""),
            ("/home/alice/public_html", "public_html"),
            ("/home/alice/sites/blog", "sites"),
        ] {
            assert_eq!(home_entry("/home/alice", path), entry);
        }
        for born in [None, Some("home_root_t"), Some("default_t")] {
            assert!(
                inherited_type(born, "") && inherited_type(born, "logs"),
                "{born:?}"
            );
        }
        // Right for the home, and what a folder made directly in it inherits.
        assert!(!inherited_type(Some("user_home_dir_t"), ""));
        assert!(inherited_type(Some("user_home_dir_t"), "logs"));
        // What the account's own `mkdir` gives a document root, and right for its mail.
        assert!(inherited_type(Some("user_home_t"), "blog.example"));
        for private in ["mail", "etc", "ssl", "backups", ".trash"] {
            assert!(!inherited_type(Some("user_home_t"), private), "{private}");
        }
        assert!(!inherited_type(
            Some("httpd_sys_rw_content_t"),
            "public_html"
        ));
    }

    #[test]
    fn a_test_of_one_account_covers_only_a_change_of_its_files() {
        use super::ConfigTestSpec;
        use std::collections::BTreeSet;

        let test = |inputs: &[&str]| ConfigTestSpec {
            name: "t".to_owned(),
            argv: Vec::new(),
            inputs: inputs.iter().map(|p| (*p).to_owned()).collect(),
        };
        let changed = BTreeSet::from(["/etc/a/pool.conf", "/etc/nginx.conf"]);
        assert!(test(&["/etc/a/pool.conf", "/etc/a/master.conf"]).covers(&changed));
        assert!(!test(&["/etc/b/pool.conf"]).covers(&changed));
        assert!(test(&[]).covers(&changed) && test(&[]).covers(&BTreeSet::new()));
    }

    #[test]
    fn an_existing_user_with_its_own_uid_and_gid_is_kept_and_only_its_passwd_entry_changes() {
        let adopted = (
            45_678,
            45_678,
            "/srv/home/bob".to_string(),
            "/usr/sbin/nologin".to_string(),
        );
        let same = super::existing_user_change(
            "bob",
            45_678,
            45_678,
            "/srv/home/bob",
            "/usr/sbin/nologin",
            &adopted,
        );
        assert_eq!(same.unwrap(), None);
        let shell = super::existing_user_change(
            "bob",
            45_678,
            45_678,
            "/srv/home/bob",
            "/usr/local/bin/xpanel-jail-shell",
            &adopted,
        );
        assert_eq!(
            shell.unwrap().unwrap(),
            [
                "/usr/sbin/usermod",
                "-s",
                "/usr/local/bin/xpanel-jail-shell",
                "bob"
            ]
        );
        for (uid, gid) in [(45_679, 45_678), (45_678, 45_679)] {
            let other = super::existing_user_change(
                "bob",
                uid,
                gid,
                "/srv/home/bob",
                "/usr/sbin/nologin",
                &adopted,
            );
            assert_eq!(other.unwrap_err().code, xpanel_core::ErrorCode::Conflict);
        }
    }

    #[tokio::test]
    async fn only_a_missing_file_reads_as_absent() {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };
        let dir = std::env::temp_dir().join(format!("xpanel-read-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        fs::write(dir.join("plain"), "value").unwrap();
        symlink(dir.join("plain"), dir.join("link")).unwrap();
        fs::File::create(dir.join("large"))
            .unwrap()
            .set_len(super::MAX_READ_FILE_BYTES as u64 + 1)
            .unwrap();
        fs::write(dir.join("locked"), "secret").unwrap();
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let exec = LinuxHostExecutor::default();

        assert_eq!(
            exec.read_file(&path("plain")).await.unwrap().as_deref(),
            Some("value")
        );
        assert_eq!(exec.read_file(&path("absent")).await.unwrap(), None);
        assert!(
            exec.read_file(super::OS_RELEASE)
                .await
                .unwrap()
                .unwrap()
                .contains("PRETTY_NAME=")
        );
        for refused in ["link", "large", "."] {
            let err = exec.read_file(&path(refused)).await.unwrap_err();
            assert_eq!(
                err.code,
                xpanel_core::ErrorCode::ServiceUnavailable,
                "{refused}"
            );
        }
        if !nix::unistd::geteuid().is_root() {
            let err = exec.read_file(&path("locked")).await.unwrap_err();
            assert!(err.message.contains("permission denied"), "{}", err.message);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn missing_config_publishes_once_and_rolls_back_only_its_own_file() {
        use std::{
            fs,
            os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
        };
        let dir = std::env::temp_dir().join(format!("xpanel-repair-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let target = dir.join("config");
        let config = super::RenderedConfigFile {
            path: target.to_str().unwrap().into(),
            content: "managed".into(),
            mode: 0o640,
            owner: nix::unistd::geteuid().to_string(),
            group: nix::unistd::getegid().to_string(),
        };
        let exec = LinuxHostExecutor::default();
        let create = || exec.create_missing_config(&config);
        let (first, second) = tokio::join!(create(), create());
        let (file, conflict) = match (first, second) {
            (Ok(file), Err(err)) | (Err(err), Ok(file)) => (file, err),
            _ => panic!("exactly one create must succeed"),
        };
        assert_eq!(conflict.code, xpanel_core::ErrorCode::Conflict);
        assert_eq!(fs::read_to_string(&target).unwrap(), "managed");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(file.rollback().await);
        assert!(dir.read_dir().unwrap().next().is_none());

        let file = create().await.unwrap();
        fs::write(&target, "changed").unwrap();
        assert!(!file.rollback().await);
        assert_eq!(fs::read_to_string(&target).unwrap(), "changed");
        fs::remove_file(&target).unwrap();

        let file = create().await.unwrap();
        let replacement = dir.join("replacement");
        fs::write(&replacement, "managed").unwrap();
        fs::rename(&replacement, &target).unwrap();
        assert!(!file.rollback().await);
        assert_eq!(fs::read_to_string(&target).unwrap(), "managed");
        fs::remove_file(&target).unwrap();

        symlink(&replacement, &target).unwrap();
        assert_eq!(
            create().await.err().unwrap().code,
            xpanel_core::ErrorCode::Conflict
        );
        assert!(target.is_symlink() && !replacement.exists());
        fs::remove_file(&target).unwrap();
        symlink(&dir, &replacement).unwrap();
        let indirect = super::RenderedConfigFile {
            path: replacement.join("config").to_str().unwrap().into(),
            ..config.clone()
        };
        assert!(exec.create_missing_config(&indirect).await.is_err());
        assert!(!target.exists());
        fs::remove_file(&replacement).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn account_usage_distinguishes_empty_slices_from_missing_counters() {
        assert_eq!(super::slice_usage("0\n", "0\n"), Some((0, 0)));
        assert_eq!(super::slice_usage("524288\n", "3"), Some((524288, 3)));
        assert_eq!(super::slice_usage("", "2"), None);
        assert_eq!(super::slice_usage("1024", "max"), None);
    }

    #[test]
    fn a_large_server_reads_the_list_of_an_account_with_millions_of_files() {
        assert_eq!(super::file_listing_bytes(1 << 30), 256 << 20);
        assert_eq!(super::file_listing_bytes(64 << 30), 4 << 30);
    }

    #[tokio::test]
    async fn a_command_that_names_its_work_is_bounded_by_its_silence() {
        let executor = LinuxHostExecutor::with_limits(1500, 4096);
        let run = async |script: &str| {
            let argv = ["/bin/sh", "-c", script].map(str::to_owned);
            executor
                .run_command_lines_as(&argv, None, &mut |_| {})
                .await
                .unwrap()
        };
        let (busy, silent) = tokio::join!(
            run("for i in 1 2 3 4 5; do echo file; sleep 0.4; done"),
            run("echo file; exec sleep 5")
        );
        assert!(busy.ok, "{busy:?}");
        assert_eq!(silent.stderr, super::TIMED_OUT);
    }

    #[tokio::test]
    async fn a_command_that_prints_past_the_bound_ends_by_itself_when_its_lines_are_handed_on() {
        let executor = LinuxHostExecutor::with_limits(30_000, 4096);
        // 20,000 lines, as a comparison of 20,000 files prints: far past the bound.
        let argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "i=0; while [ $i -lt 20000 ]; do echo \"./tree/f$i.txt: Uid differs\"; i=$((i+1)); done; \
             echo './tree/last.txt: Contents differ'; exit 1"
                .to_owned(),
        ];
        // Kept output closes the pipe at the bound: the command dies by a signal.
        let kept = executor.run_command_as(&argv, None).await.unwrap();
        assert_eq!((kept.code, kept.stdout.len()), (-1, 4096));

        let (mut count, mut last) = (0, String::new());
        let handed = executor
            .run_command_lines_as(&argv, None, &mut |line| {
                count += 1;
                last = line.to_owned();
            })
            .await
            .unwrap();
        assert_eq!((handed.code, handed.stdout.as_str()), (1, ""));
        assert_eq!(
            (count, last.as_str()),
            (20001, "./tree/last.txt: Contents differ")
        );
    }

    #[test]
    fn a_started_program_does_not_inherit_the_agents_memory_protection() {
        use std::os::unix::process::CommandExt;

        const PROBE: &str = "XPANEL_TEST_OOM_CHILD";
        const SCORE: &str = "/proc/self/oom_score_adj";
        if std::env::var_os(PROBE).is_some() {
            assert_eq!(std::fs::read_to_string(SCORE).unwrap().trim(), "300");
            let shown = super::host_program("/bin/cat").arg(SCORE).output().unwrap();
            assert!(shown.status.success());
            assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), "0");
            assert_eq!(std::fs::read_to_string(SCORE).unwrap().trim(), "300");
            println!("checked child score");
            return;
        }

        // A score is shared by every thread of the test process. Give just this probe a
        // nonzero score and let it exercise the same command constructor the agent uses.
        let mut probe = std::process::Command::new(std::env::current_exe().unwrap());
        probe
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(PROBE, "1");
        // SAFETY: only the forked child changes its score, using async-signal-safe operations.
        unsafe { probe.pre_exec(|| super::write_oom_score(b"300")) };
        let result = probe.output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("checked child score"));
    }

    #[test]
    fn the_program_does_not_start_if_the_kernel_rejects_the_score() {
        use std::os::unix::process::CommandExt;

        let mut cmd = super::host_program("/bin/true");
        // SAFETY: only the forked child attempts the invalid procfs write.
        unsafe { cmd.pre_exec(|| super::write_oom_score(b"invalid")) };
        let err = cmd.output().unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
    }

    #[tokio::test]
    async fn account_commands_create_files_without_group_write() {
        let probe = |argv0: &str| {
            let mut cmd = tokio::process::Command::new("/bin/sh");
            // Simulate the agent's mask in the child, independently of the test runner.
            // SAFETY: umask is async-signal-safe and the parent remains untouched.
            unsafe {
                cmd.pre_exec(|| {
                    libc::umask(0o007);
                    Ok(())
                });
            }
            super::account_umask(&mut cmd, &[argv0.to_owned()]);
            cmd.args(["-c", "umask"]).output()
        };
        let account = probe("/usr/sbin/runuser").await.unwrap();
        assert_eq!(String::from_utf8_lossy(&account.stdout).trim(), "0027");
        let root = probe("/usr/bin/tar").await.unwrap();
        assert_eq!(String::from_utf8_lossy(&root.stdout).trim(), "0007");
    }

    #[tokio::test]
    async fn output_of_any_size_is_streamed_and_a_program_that_fails_never_ends_it_well() {
        use futures::StreamExt as _;
        let run = async |script: &str| {
            let argv = ["/bin/sh", "-c", script].map(str::to_owned);
            let stream = LinuxHostExecutor::default().stream_output(&argv).await?;
            Ok::<_, xpanel_core::XpanelError>(stream.collect::<Vec<_>>().await)
        };
        let whole = run("head -c 9000000 /dev/zero").await.unwrap();
        let sizes = whole.iter().map(|piece| piece.as_ref().unwrap().len());
        assert_eq!(sizes.sum::<usize>(), 9_000_000);
        assert!(run("true").await.unwrap().is_empty());

        // Before the first piece is handed on, the error is the answer.
        let refused = run("echo begun; echo no such database >&2; exit 2").await;
        assert_eq!(refused.unwrap_err().message, "no such database");
        let cut = run("head -c 200000 /dev/zero; echo server gone >&2; exit 2")
            .await
            .unwrap();
        let (last, before) = cut.split_last().unwrap();
        assert_eq!(last.as_ref().unwrap_err().to_string(), "server gone");
        assert!(!before.is_empty() && before.iter().all(Result::is_ok));
    }

    #[tokio::test]
    async fn a_pipeline_accepts_only_the_reader_codes_it_names() {
        let exec = LinuxHostExecutor::default();
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let reader = v(&["/bin/sh", "-c", "echo data; exit 1"]);
        let writer = v(&["/usr/bin/cat"]);
        let t = std::time::Duration::from_secs(10);
        assert!(
            exec.run_pipeline(&reader, None, &writer, None, t)
                .await
                .is_err()
        );
        exec.run_pipeline_accepting(&reader, None, &[0, 1], &writer, None, t)
            .await
            .unwrap();
        let worse = v(&["/bin/sh", "-c", "exit 2"]);
        assert!(
            exec.run_pipeline_accepting(&worse, None, &[0, 1], &writer, None, t)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_pipeline_names_the_writer_that_stopped_and_not_the_reader_it_cut_off() {
        let exec = LinuxHostExecutor::default();
        let sh = |script: &str| ["/bin/bash", "-o", "pipefail", "-c", script].map(str::to_owned);
        let t = std::time::Duration::from_secs(10);
        let writer = sh("head -c 10 > /dev/null; echo ERROR 1062 >&2; exit 1");
        // Ended by the broken pipe itself, and through a shell that hands the signal on.
        for reader in ["exec yes", "yes | sed s/y/n/"] {
            let e = exec
                .run_pipeline(&sh(reader), None, &writer, None, t)
                .await
                .unwrap_err();
            assert_eq!(e.message, "loading failed: ERROR 1062", "{reader}");
        }
        let e = exec
            .run_pipeline(&sh("exec yes"), None, &sh("kill -KILL $$"), None, t)
            .await
            .unwrap_err();
        assert_eq!(e.message, "loading failed: signal: 9 (SIGKILL)");
        let e = exec
            .run_pipeline(&sh("echo gone >&2; exit 2"), None, &writer, None, t)
            .await
            .unwrap_err();
        assert_eq!(e.message, "reading failed: gone");
        // The client repeats a long statement before it says what was wrong with it.
        let exec = LinuxHostExecutor::with_limits(10_000, 64);
        let long = sh("head -c 300000 /dev/zero | tr '\\0' x >&2; echo ' ERROR 1153' >&2; exit 1");
        let e = exec
            .run_pipeline(&sh("echo a"), None, &long, None, t)
            .await
            .unwrap_err();
        assert!(e.message.ends_with("x ERROR 1153"), "{}", e.message);
        assert!(e.message.len() < 100, "{}", e.message.len());
    }

    #[tokio::test]
    async fn command_input_reaches_stdin_not_argv() {
        let exec = LinuxHostExecutor::default();
        let argv = vec!["/usr/bin/cat".to_string()];
        let out = exec
            .run_command_input(&argv, None, Some(b"SET PASSWORD secret"))
            .await
            .unwrap();
        assert!(out.ok);
        assert_eq!(out.stdout, "SET PASSWORD secret");
    }

    #[test]
    fn every_php_program_of_a_supported_system_may_run() {
        use xpanel_core::OsFamily;
        use xpanel_os::{SupportedOs, SupportedOsId};
        let may_run = |bin: &str| LinuxHostExecutor::validate_argv(&[bin.to_owned()]).is_ok();
        for (id, family, version) in [
            (SupportedOsId::Ubuntu, OsFamily::Debian, "24.04"),
            (SupportedOsId::Almalinux, OsFamily::Rhel, "9.6"),
        ] {
            let os = xpanel_os::profile_for_supported_os(&SupportedOs {
                id,
                family,
                version_id: version.to_owned(),
                major: version.split('.').next().unwrap().parse().unwrap(),
                codename: String::new(),
            })
            .unwrap();
            for php in xpanel_os::validate::SUPPORTED_PHP_VERSIONS {
                for bin in [
                    os.php_binary(php),
                    os.php_fpm_binary(php),
                    os.lsphp_binary(php),
                ] {
                    let bin = bin.unwrap();
                    assert!(may_run(&bin), "{bin}");
                }
            }
        }
        for other in [
            "/opt/remi/php84/root/var/tmp/php",
            "/opt/remi/php/root/usr/bin/php",
            "/opt/remi/phpx/root/usr/bin/php",
            "/usr/local/lsws/lsphp84/lib/php",
        ] {
            assert!(!may_run(other), "{other}");
        }
    }

    #[test]
    fn validate_argv_allows_usr_local_sbin_host_programs() {
        assert!(
            LinuxHostExecutor::validate_argv(&[
                "/usr/local/sbin/xpanel-sieve-execute/xpanel-boxtrapper".to_string(),
                "lists".to_string(),
            ])
            .is_ok()
        );
        assert!(
            LinuxHostExecutor::validate_argv(&[
                "/usr/local/sbin/xpanel-sieve-execute/xpanel-list-gate".to_string(),
                "queue".to_string(),
            ])
            .is_ok()
        );
        assert!(
            LinuxHostExecutor::validate_argv(&[
                "/usr/local/sbin/xpanel-host-task".to_string(),
                "task-1".to_string(),
            ])
            .is_ok()
        );
        assert!(
            LinuxHostExecutor::validate_argv(&["/usr/local/sbin/../bin/sh".to_string(),]).is_err()
        );
        assert!(LinuxHostExecutor::validate_argv(&["/tmp/untrusted-bin".to_string(),]).is_err());
        assert!(
            LinuxHostExecutor::validate_argv(&[
                crate::compiler::BIND_GUARD.to_string(),
                "--abi".to_string(),
            ])
            .is_ok()
        );
        assert!(
            LinuxHostExecutor::validate_argv(&["/opt/xpanel/current/apps/x".to_string()]).is_err()
        );
    }
}
