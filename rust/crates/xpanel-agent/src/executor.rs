//! Privileged Linux host command/file executor with strict argv allowlists,
//! atomic file writes, and cgroup v2 slice telemetry reading.

use crate::error::xpanel_err;
use crate::ports::is_valid_username;
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use xpanel_core::{ErrorCode, Result};

pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_READ_FILE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResult {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSliceMetrics {
    pub uid: u32,
    pub cpu_usage_usec: u64,
    pub memory_current_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub pids_current: u64,
    pub io_max: Option<String>,
    pub memory_max: Option<String>,
    pub pids_max: Option<String>,
    pub cpu_max: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigTestSpec {
    pub name: String,
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HostAction {
    Systemd {
        verb: String,
        unit: String,
    },
    SystemdDaemonReload,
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
    SetQuota {
        user: String,
        filesystem: String,
        #[serde(rename = "blockSoftKb")]
        block_soft_kb: u64,
        #[serde(rename = "blockHardKb")]
        block_hard_kb: u64,
    },
    Sql {
        engine: String,
        statements: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct LinuxHostExecutor {
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

impl Default for LinuxHostExecutor {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(DEFAULT_COMMAND_TIMEOUT_MS),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl LinuxHostExecutor {
    pub fn with_limits(timeout_ms: u64, max_output_bytes: usize) -> Self {
        Self {
            timeout: Duration::from_millis(timeout_ms),
            max_output_bytes,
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
        ];
        if !ALLOWED_PREFIXES.iter().any(|p| bin.starts_with(p)) {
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

    pub async fn run_command_as(
        &self,
        argv: &[String],
        run_as_user: Option<&str>,
    ) -> Result<CommandResult> {
        Self::validate_argv(argv)?;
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

        let mut cmd = Command::new(&actual_argv[0]);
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
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Ok(CommandResult {
                    ok: false,
                    code: -1,
                    stdout: String::new(),
                    stderr: format!("{e}"),
                });
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let max_bytes = self.max_output_bytes;

        let read_bounded = |pipe: Option<tokio::process::ChildStdout>| async move {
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
            let (out_bytes, err_bytes, status) = tokio::join!(
                read_bounded(stdout_pipe),
                read_err_bounded(stderr_pipe),
                child.wait()
            );
            (out_bytes, err_bytes, status)
        };

        match tokio::time::timeout(self.timeout, fut).await {
            Ok((out_bytes, err_bytes, Ok(status))) => {
                let code = status.code().unwrap_or(-1);
                Ok(CommandResult {
                    ok: status.success(),
                    code,
                    stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
                    stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
                })
            }
            Ok((_out, _err, Err(e))) => Ok(CommandResult {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: format!("wait error: {e}"),
            }),
            Err(_) => {
                let _ = child.kill().await;
                Ok(CommandResult {
                    ok: false,
                    code: -1,
                    stdout: String::new(),
                    stderr: "command timed out".to_string(),
                })
            }
        }
    }

    pub async fn run_test(&self, test: &ConfigTestSpec) -> Result<CommandResult> {
        self.run_command(&test.argv).await
    }

    pub async fn read_file(&self, path: &str) -> Result<Option<String>> {
        let p = Path::new(path);
        if !p.is_absolute() || path.contains('\0') {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "readFile requires an absolute path",
            ));
        }
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || {
            let mut opts = OpenOptions::new();
            opts.read(true).custom_flags(libc::O_NOFOLLOW);
            let mut f = match opts.open(&path_owned) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Ok(None),
            };
            let meta = match f.metadata() {
                Ok(m) => m,
                Err(_) => return Ok(None),
            };
            if !meta.is_file() || meta.len() > MAX_READ_FILE_BYTES as u64 {
                return Ok(None);
            }
            let mut buf = Vec::with_capacity(meta.len() as usize);
            if f.read_to_end(&mut buf).is_err() {
                return Ok(None);
            }
            Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "readFile task failed"))?
    }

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
        let content_owned = content.to_string();
        let owner_owned = owner.to_string();
        let group_owned = group.to_string();
        tokio::task::spawn_blocking(move || {
            let target = Path::new(&path_owned);
            let parent = target.parent().ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    "target path requires parent directory",
                )
            })?;
            fs::create_dir_all(parent).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed creating parent directory {}: {e}", parent.display()),
                )
            })?;
            let (uid, gid) = resolve_owner_group(&owner_owned, &group_owned)?;
            let tmp = parent.join(format!(".xpanel-tmp-{}", uuid::Uuid::new_v4()));
            {
                let mut opts = OpenOptions::new();
                opts.write(true)
                    .create_new(true)
                    .mode(mode)
                    .custom_flags(libc::O_NOFOLLOW);
                let mut f = opts.open(&tmp).map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed creating staged file {}: {e}", tmp.display()),
                    )
                })?;
                if let Err(e) = f
                    .write_all(content_owned.as_bytes())
                    .and_then(|_| f.sync_all())
                {
                    let _ = fs::remove_file(&tmp);
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed writing staged file: {e}"),
                    ));
                }
            }
            chown_path(&tmp, uid, gid)?;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("chmod failed on {}: {e}", tmp.display()),
                )
            })?;
            if let Err(e) = fs::rename(&tmp, target) {
                let _ = fs::remove_file(&tmp);
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("rename failed into {}: {e}", target.display()),
                ));
            }
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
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
            let source_path = Path::new(&src_owned);
            let target = Path::new(&path_owned);
            let parent = target.parent().ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    "target path requires parent directory",
                )
            })?;
            fs::create_dir_all(parent).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed creating parent directory {}: {e}", parent.display()),
                )
            })?;
            let (uid, gid) = resolve_owner_group(&owner_owned, &group_owned)?;
            let mut src_opts = OpenOptions::new();
            src_opts.read(true).custom_flags(libc::O_NOFOLLOW);
            let mut reader = src_opts.open(source_path).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed opening source file {}: {e}", source_path.display()),
                )
            })?;
            let tmp = parent.join(format!(".xpanel-tmp-{}", uuid::Uuid::new_v4()));
            {
                let mut opts = OpenOptions::new();
                opts.write(true)
                    .create_new(true)
                    .mode(mode)
                    .custom_flags(libc::O_NOFOLLOW);
                let mut f = opts.open(&tmp).map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed creating staged file {}: {e}", tmp.display()),
                    )
                })?;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = match reader.read(&mut buf) {
                        Ok(n) => n,
                        Err(e) => {
                            let _ = fs::remove_file(&tmp);
                            return Err(xpanel_err(
                                ErrorCode::PreconditionFailed,
                                format!(
                                    "failed reading source file {}: {e}",
                                    source_path.display()
                                ),
                            ));
                        }
                    };
                    if n == 0 {
                        break;
                    }
                    if let Err(e) = f.write_all(&buf[..n]) {
                        let _ = fs::remove_file(&tmp);
                        return Err(xpanel_err(
                            ErrorCode::PreconditionFailed,
                            format!("failed writing staged file: {e}"),
                        ));
                    }
                }
                if let Err(e) = f.sync_all() {
                    let _ = fs::remove_file(&tmp);
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("failed syncing staged file: {e}"),
                    ));
                }
            }
            chown_path(&tmp, uid, gid)?;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("chmod failed on {}: {e}", tmp.display()),
                )
            })?;
            if let Err(e) = fs::rename(&tmp, target) {
                let _ = fs::remove_file(&tmp);
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("rename failed into {}: {e}", target.display()),
                ));
            }
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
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
            match fs::symlink_metadata(p) {
                Ok(m) if m.is_dir() && !m.file_type().is_symlink() => fs::remove_dir_all(p),
                Ok(_) => fs::remove_file(p),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
            .map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed removing {}: {e}", p.display()),
                )
            })
        })
        .await
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "removePath task failed"))?
    }

    pub async fn run_action(&self, action: &HostAction) -> Result<()> {
        match action {
            HostAction::Systemd { verb, unit } => {
                if !matches!(
                    verb.as_str(),
                    "start" | "stop" | "restart" | "reload" | "enable" | "disable"
                ) {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!("unsupported systemd verb: {verb}"),
                    ));
                }
                let res = self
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
                if let Some((existing_uid, existing_gid, existing_shell)) = lookup_passwd_user(name)
                {
                    if existing_uid != *uid || existing_gid != *gid {
                        return Err(xpanel_err(
                            ErrorCode::Conflict,
                            format!(
                                "user {name} exists with {existing_uid}:{existing_gid} (expected {uid}:{gid})"
                            ),
                        ));
                    }
                    if existing_shell != *shell {
                        let res = self
                            .run_command(&[
                                "/usr/sbin/usermod".to_string(),
                                "-s".to_string(),
                                shell.clone(),
                                name.clone(),
                            ])
                            .await?;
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
                let owner = owner.clone();
                let group = group.clone();
                tokio::task::spawn_blocking(move || {
                    fs::create_dir_all(&p).map_err(|e| {
                        xpanel_err(
                            ErrorCode::PreconditionFailed,
                            format!("mkdir {p} failed: {e}"),
                        )
                    })?;
                    let (uid, gid) = resolve_owner_group(&owner, &group)?;
                    chown_path(Path::new(&p), uid, gid)?;
                    fs::set_permissions(&p, fs::Permissions::from_mode(mode)).map_err(|e| {
                        xpanel_err(
                            ErrorCode::PreconditionFailed,
                            format!("chmod {p} failed: {e}"),
                        )
                    })?;
                    Ok(())
                })
                .await
                .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "ensure-dir task failed"))?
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
                let res = self.run_command_as(argv, run_as_user.as_deref()).await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::ConfigTestFailed,
                        format!("command failed ({}): {}", res.code, res.stderr.trim()),
                    ));
                }
                Ok(())
            }
            HostAction::SetQuota {
                user,
                filesystem,
                block_soft_kb,
                block_hard_kb,
            } => {
                let res = self
                    .run_command(&[
                        "/usr/sbin/setquota".to_string(),
                        "-u".to_string(),
                        user.clone(),
                        block_soft_kb.to_string(),
                        block_hard_kb.to_string(),
                        "0".to_string(),
                        "0".to_string(),
                        filesystem.clone(),
                    ])
                    .await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        format!("setquota failed: {}", res.stderr.trim()),
                    ));
                }
                Ok(())
            }
            HostAction::Sql { engine, statements } => {
                if statements.is_empty() || engine != "mariadb" {
                    return Ok(());
                }
                let bin = ["/usr/bin/mariadb", "/usr/bin/mysql", "/bin/mysql"]
                    .into_iter()
                    .find(|p| Path::new(p).exists());
                let Some(bin) = bin else {
                    return Ok(());
                };
                let mut argv = vec![bin.to_string()];
                if Path::new("/etc/xpanel/mariadb-admin.cnf").exists() {
                    argv.push("--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf".to_string());
                }
                let sql_batch = statements.join("\n");
                argv.extend(["--batch".to_string(), "-e".to_string(), sql_batch]);
                let res = self.run_command(&argv).await?;
                if !res.ok {
                    return Err(xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("mariadb reconcile sql failed: {}", res.stderr.trim()),
                    ));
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
        let memory_current_bytes = mem_cur.trim().parse::<u64>().unwrap_or(0);
        let pids_current = pids_cur.trim().parse::<u64>().unwrap_or(0);

        let mut io_read_bytes = 0u64;
        let mut io_write_bytes = 0u64;
        for line in io_stat.lines() {
            for token in line.split_whitespace() {
                if let Some(v) = token
                    .strip_prefix("rbytes=")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    io_read_bytes = io_read_bytes.saturating_add(v);
                }
                if let Some(v) = token
                    .strip_prefix("wbytes=")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    io_write_bytes = io_write_bytes.saturating_add(v);
                }
            }
        }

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
            io_read_bytes,
            io_write_bytes,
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
    lookup_passwd_user(name).map(|(uid, _, _)| uid)
}

fn lookup_passwd_user(name: &str) -> Option<(u32, u32, String)> {
    let content = fs::read_to_string("/etc/passwd").ok()?;
    for line in content.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 7
            && parts[0] == name
            && let (Ok(uid), Ok(gid)) = (parts[2].parse::<u32>(), parts[3].parse::<u32>())
        {
            return Some((uid, gid, parts[6].to_string()));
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

fn chown_path(path: &Path, uid: u32, gid: u32) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| xpanel_err(ErrorCode::Validation, "invalid path for chown"))?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
    if rc != 0 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("chown failed on {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::LinuxHostExecutor;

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
    }
}
