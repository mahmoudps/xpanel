//! What the engine keeps in one place: its folders, the services every panel shares that it stops
//! and starts, the settings it keeps, the package tool of each system, the guards on the paths it
//! moves or removes, and the live [`Host`].

use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::model::{Host, Output};
use crate::error::{LifecycleError, Result};

/// The journal's folder (0700); it exists before xPanel is installed.
pub const JOURNAL_DIR: &str = "/var/lib/xpanel-inplace";
pub const JOURNAL_FILE: &str = "/var/lib/xpanel-inplace/journal.sqlite";
pub const LOCK_FILE: &str = "/run/xpanel-inplace.lock";
/// `<base>/<run>/`: the run's settings archive, unit states, package files and owner lists.
pub const SNAPSHOT_BASE: &str = "/var/backups/xpanel-inplace";
/// `<base>/<run>/<path>`: the old panel's folders, moved by a rename at the cutover.
pub const QUARANTINE_BASE: &str = "/var/lib/xpanel-inplace/quarantine";
/// The quarantine at the mount point of a path on another filesystem than the journal's.
pub const MOUNT_QUARANTINE: &str = ".xpanel-inplace-quarantine";
/// `<base>/<run>/`: files the parts stage for a run (rendered settings checked before use).
pub const WORK_BASE: &str = "/var/lib/xpanel-inplace/work";

/// The services every panel shares, in the order the cutover stops them after the panel's monitor
/// (section 10, O4): the scheduler first (stopped and left enabled, so the accounts' jobs run again
/// after it), then the panel's own daemons, mail ([`MAIL_UNITS`]), the web ([`WEB_UNITS`]), the
/// system's PHP-FPM units ([`php_units`]), FTP ([`FTP_UNITS`]) and DNS ([`DNS_UNITS`]) last, each
/// stopped and disabled so nothing changes while the accounts are adopted. The database server
/// keeps running.
pub const SCHEDULER_UNITS: &[&str] = &["cron.service", "crond.service"];
/// The MTA first, then IMAP and POP.
pub const MAIL_UNITS: &[&str] = &[
    "exim.service",
    "exim4.service",
    "postfix.service",
    "qmail.service",
    "sendmail.service",
    "dovecot.service",
    "courier-imap.service",
    "courier-authdaemon.service",
];
pub const WEB_UNITS: &[&str] = &[
    "nginx.service",
    "httpd.service",
    "apache2.service",
    "lsws.service",
    "lshttpd.service",
];
pub const FTP_UNITS: &[&str] = &["pure-ftpd.service", "proftpd.service", "vsftpd.service"];
pub const DNS_UNITS: &[&str] = &["named.service", "bind9.service", "pdns.service"];

/// The servers xPanel runs, started in this order after the install where installed and enabled
/// (section 10, O14): the database server (it kept running), DNS, DKIM signing and mail; then each
/// account's PHP-FPM unit ([`xpanel_php_units`]), then [`START_SITES`].
pub const START_SERVERS: &[&str] = &[
    "mariadb.service",
    "mysql.service",
    "mysqld.service",
    "pdns.service",
    "opendkim.service",
    "postfix.service",
    "dovecot.service",
];

/// Started after the accounts' PHP-FPM units: the web servers (Apache and OpenLiteSpeed before
/// nginx, which sends requests to them), FTP and the scheduler.
pub const START_SITES: &[&str] = &[
    "apache2.service",
    "httpd.service",
    "lsws.service",
    "nginx.service",
    "pure-ftpd.service",
    "cron.service",
    "crond.service",
];

/// A database server's unit: never restarted by the engine, only started when it is stopped.
pub fn is_database_unit(name: &str) -> bool {
    START_SERVERS[..3].contains(&name)
}

/// Where systemd reads unit files, the administrator's first.
pub const UNIT_FOLDERS: &[&str] = &[
    "/etc/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// The unit files in [`UNIT_FOLDERS`] whose name passes `keep`, each name once, sorted.
fn unit_files_named(host: &dyn Host, folders: &[&str], keep: impl Fn(&str) -> bool) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(host.path(Path::new(folder))) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if keep(&name) && valid_unit(&name).is_ok() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names.sort();
    names
}

/// The PHP-FPM units the source runs (`php8.1-fpm`, `ea-php81-php-fpm`, `plesk-php81-fpm`), read
/// from the unit files, since their names follow the PHP versions installed.
pub fn php_units(host: &dyn Host) -> Vec<String> {
    unit_files_named(host, UNIT_FOLDERS, |n| {
        n.ends_with(".service")
            && n.contains("php")
            && n.contains("fpm")
            && !n.contains('@')
            && !n.starts_with("xpanel")
    })
}

/// The accounts' PHP-FPM units xPanel wrote (`xpanel-php-fpm-<user>-<version>.service`).
pub fn xpanel_php_units(host: &dyn Host) -> Vec<String> {
    unit_files_named(host, &UNIT_FOLDERS[..1], |n| {
        n.starts_with("xpanel-php") && n.contains("fpm") && n.ends_with(".service")
    })
}

/// xPanel's own units, started last, as its installer enables them.
pub const XPANEL_START: &[&str] = &[
    "xpanel-lifecycle.socket",
    "xpanel-agent.service",
    "xpanel-api.service",
];

/// What xPanel's installer puts in place outside the system's packages; a rollback moves each one
/// aside with xPanel's unit files and its links in `/usr/local/bin`.
pub const XPANEL_PATHS: &[&str] = &[
    "/opt/xpanel",
    "/etc/xpanel",
    "/var/lib/xpanel",
    "/var/lib/xpanel-agent",
    "/var/lib/xpanel-lifecycle",
    "/var/log/xpanel",
    "/etc/tmpfiles.d/xpanel-account-probe.conf",
];

/// The settings folders of the servers every panel shares, kept in the snapshot's archive.
pub const SERVICE_SETTINGS: &[&str] = &[
    "/etc/nginx",
    "/etc/apache2",
    "/etc/httpd",
    "/etc/php",
    "/etc/php.ini",
    "/etc/php.d",
    "/etc/php-fpm.conf",
    "/etc/php-fpm.d",
    "/etc/exim4",
    "/etc/exim",
    "/etc/exim.conf",
    "/etc/postfix",
    "/etc/dovecot",
    "/etc/bind",
    "/etc/named",
    "/etc/named.conf",
    "/etc/powerdns",
    "/etc/pdns",
    "/etc/pure-ftpd",
    "/etc/pure-ftpd.conf",
    "/etc/proftpd",
    "/etc/proftpd.conf",
    "/etc/vsftpd",
    "/etc/vsftpd.conf",
    "/etc/mysql",
    "/etc/my.cnf",
    "/etc/my.cnf.d",
    "/etc/firewalld",
    "/etc/csf",
    "/etc/ufw",
    "/etc/nftables.conf",
    "/etc/sysconfig/iptables",
];

/// The system files xPanel's installer and agent change (disk quotas, the jail shell, kernel
/// settings, package sources, the identity files' backups, Postfix's alias database), kept in the
/// snapshot's archive too; one the server lacked is set aside by the rollback.
pub const SYSTEM_SETTINGS: &[&str] = &[
    "/etc/fstab",
    "/etc/shells",
    "/etc/passwd-",
    "/etc/group-",
    "/etc/shadow-",
    "/etc/gshadow-",
    "/etc/aliases.db",
    "/etc/sysctl.d",
    "/etc/apt/sources.list.d",
    "/etc/apt/trusted.gpg.d",
];

/// Units the installer enables that the cutover neither stops nor starts: their states are
/// recorded, so the rollback sets them back.
pub const SYSTEM_UNITS: &[&str] = &["nftables.service"];

/// Folders whose mode the installer sets (`/home` 0711): recorded, so the rollback sets each back.
pub const RECORDED_MODES: &[&str] = &["/home"];

pub const IDENTITY_FILES: &[&str] = &["/etc/passwd", "/etc/group", "/etc/shadow", "/etc/gshadow"];
pub const CRON_SPOOL: &str = "/var/spool/cron";
/// Root's schedule on EL and on Debian.
pub const ROOT_CRONTABS: &[&str] = &["/var/spool/cron/root", "/var/spool/cron/crontabs/root"];

/// The database servers' data: adopted where it lies, never moved or removed.
pub const DATA_PATHS: &[&str] = &["/var/lib/mysql", "/var/lib/pgsql", "/var/lib/postgresql"];

/// Folders of the system itself: never moved or removed whole.
const SYSTEM_FOLDERS: &[&str] = &[
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/etc/systemd",
    "/etc/systemd/system",
    "/home",
    "/lib",
    "/lib/systemd/system",
    "/lib64",
    "/media",
    "/mnt",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/usr/bin",
    "/usr/lib",
    "/usr/lib/systemd",
    "/usr/lib/systemd/system",
    "/usr/lib64",
    "/usr/local",
    "/usr/local/bin",
    "/usr/local/lib",
    "/usr/sbin",
    "/usr/share",
    "/var",
    "/var/backups",
    "/var/cache",
    "/var/lib",
    "/var/log",
    "/var/mail",
    "/var/spool",
    "/var/tmp",
    "/var/www",
];

/// A database server's packages stay through a rollback: the newer server keeps the data folder
/// it opened (section 18.4), so they are neither cached nor installed again.
pub fn is_database_server_package(name: &str) -> bool {
    [
        "mariadb",
        "MariaDB",
        "mysql",
        "MySQL",
        "galera",
        "percona",
        "Percona",
        "postgresql",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// A database name the engine puts into a statement: what MariaDB and the panels allow without
/// quoting tricks.
pub fn valid_database(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
}

/// Keeps each path that is not inside another of the list, sorted.
pub fn outermost(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths.dedup();
    let mut kept: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !kept.iter().any(|k| p.starts_with(k)) {
            kept.push(p);
        }
    }
    kept
}

/// `name` as a quoted identifier.
pub fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Runs SQL statements with the server's client as root, given on standard input so no statement
/// shows in the process list. Returns the rows, one line each, columns split by tabs.
pub fn sql(host: &dyn Host, statements: &str) -> Result<Vec<Vec<String>>> {
    let client = if exists(host, Path::new("/usr/bin/mariadb")) {
        "mariadb"
    } else {
        "mysql"
    };
    // The texts a rollback makes again (views, routines) are UTF-8 as the server gave them.
    let argv = [
        client,
        "--default-character-set=utf8mb4",
        "--batch",
        "--skip-column-names",
    ];
    let out = host
        .run(&argv, Some(statements.as_bytes()))
        .map_err(|e| LifecycleError::io(format!("run {client}"), e))?;
    if !out.ok() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said: String = said.trim().chars().take(300).collect();
        return Err(LifecycleError::prerequisite(
            "INPLACE_COMMAND_FAILED",
            format!("{client} ended with status {}: {said}", out.status),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.split('\t').map(unescape_batch).collect())
        .collect())
}

/// A value as the client's batch mode writes it, with `\t`, `\n`, `\0` and `\\` escaped.
fn unescape_batch(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Whether two server paths, or the nearest folders above them that exist, lie on one
/// filesystem: only then is a rename between them a rename and not a copy.
pub fn same_filesystem(host: &dyn Host, a: &Path, b: &Path) -> Result<bool> {
    Ok(nearest_device(host, a)? == nearest_device(host, b)?)
}

/// A package source of the database server (MariaDB's own repository): the server keeps it, as it
/// keeps the server (F7).
pub fn is_database_server_source(host: &dyn Host, path: &Path) -> bool {
    let named = |t: &str| {
        let t = t.to_ascii_lowercase();
        t.contains("mariadb") || t.contains("mysql")
    };
    path.file_name()
        .is_some_and(|n| named(&n.to_string_lossy()))
        || fs::read_to_string(host.path(path)).is_ok_and(|t| named(&t))
}

/// The mount points of the local filesystems, from `/proc/self/mounts`, each once.
pub fn local_mounts(host: &dyn Host) -> Result<Vec<PathBuf>> {
    const LOCAL: &[&str] = &[
        "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "jfs", "reiserfs", "tmpfs",
    ];
    let table = Path::new("/proc/self/mounts");
    let text = fs::read_to_string(host.path(table))
        .map_err(|e| LifecycleError::io(format!("read {}", table.display()), e))?;
    let mut mounts: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let mut cols = line.split(' ');
        let (Some(_), Some(at), Some(kind)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        // The table writes a space in a path as `\040`.
        let at = PathBuf::from(at.replace("\\040", " "));
        if LOCAL.contains(&kind) && at.is_absolute() && !mounts.contains(&at) {
            mounts.push(at);
        }
    }
    mounts.sort();
    Ok(mounts)
}

pub fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// A server path taken from a panel's files or the plan: absolute, normal, not `/`.
pub fn server_path(path: &Path) -> Result<PathBuf> {
    let bytes = path.as_os_str().as_bytes();
    // Read the bytes, not `components()`, which drops `.` and repeated slashes.
    let normal = bytes.len() > 1
        && bytes.len() <= 4096
        && bytes[0] == b'/'
        && !bytes.iter().any(|b| *b < 0x20 || *b == 0x7f)
        && bytes[1..]
            .split(|b| *b == b'/')
            .all(|s| !s.is_empty() && s != b"." && s != b"..");
    if !normal {
        return Err(LifecycleError::usage(
            "INPLACE_INVALID_PATH",
            format!("{} is not a valid server path", path.display()),
        ));
    }
    Ok(path.to_path_buf())
}

/// Whether one path is the other or lies inside it.
pub fn related(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Refuses a path the engine would move or remove when it is a folder of the system or holds, or
/// lies inside, a protected path (a home, a mail folder, a database's data, xPanel's own files).
pub fn guard(path: &Path, protected: &[PathBuf]) -> Result<()> {
    server_path(path)?;
    if SYSTEM_FOLDERS.iter().any(|f| path == Path::new(f)) {
        return Err(LifecycleError::prerequisite(
            "INPLACE_SYSTEM_FOLDER",
            format!("{} is a folder of the system", path.display()),
        ));
    }
    if let Some(kept) = protected.iter().find(|p| related(path, p)) {
        return Err(LifecycleError::prerequisite(
            "INPLACE_PROTECTED_PATH",
            format!(
                "{} holds or lies inside {}, which the migration keeps",
                path.display(),
                kept.display()
            ),
        ));
    }
    Ok(())
}

pub fn valid_unit(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'@' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(LifecycleError::usage(
            "INPLACE_INVALID_UNIT",
            format!("{name} is not a valid unit name"),
        ))
    }
}

pub fn valid_package(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 200
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(LifecycleError::usage(
            "INPLACE_INVALID_PACKAGE",
            format!("{name} is not a valid package name"),
        ))
    }
}

/// The paths a fact names: itself when present, or, for a pattern ending in `*`, each entry of its
/// folder whose name starts with the rest, in name order.
pub fn expand(host: &dyn Host, pattern: &Path) -> Result<Vec<PathBuf>> {
    let bytes = pattern.as_os_str().as_bytes();
    let Some(prefix) = bytes.strip_suffix(b"*") else {
        server_path(pattern)?;
        return Ok(exists(host, pattern)
            .then(|| pattern.to_path_buf())
            .into_iter()
            .collect());
    };
    let invalid = || {
        LifecycleError::usage(
            "INPLACE_INVALID_PATH",
            format!("{} is not a valid server path", pattern.display()),
        )
    };
    let at = prefix
        .iter()
        .rposition(|b| *b == b'/')
        .ok_or_else(invalid)?;
    let folder = Path::new(std::ffi::OsStr::from_bytes(&prefix[..at.max(1)]));
    let start = &prefix[at + 1..];
    if prefix.contains(&b'*') || (folder != Path::new("/") && server_path(folder).is_err()) {
        return Err(invalid());
    }
    let mut found = Vec::new();
    match fs::read_dir(host.path(folder)) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(LifecycleError::io_with("read a folder"))?;
                let name = entry.file_name();
                if name.as_bytes().starts_with(start) {
                    found.push(folder.join(name));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(LifecycleError::io(format!("read {}", folder.display()), e)),
    }
    found.sort();
    Ok(found)
}

/// Whether a server path is present, a dangling link included.
pub fn exists(host: &dyn Host, path: &Path) -> bool {
    fs::symlink_metadata(host.path(path)).is_ok()
}

pub fn run(host: &dyn Host, argv: &[&str]) -> Result<Output> {
    host.run(argv, None)
        .map_err(|e| LifecycleError::io(format!("run {}", argv[0]), e))
}

/// Runs a program and fails with its own last words when it does not succeed.
pub fn run_ok(host: &dyn Host, argv: &[&str]) -> Result<Output> {
    let out = run(host, argv)?;
    if out.ok() {
        return Ok(out);
    }
    let said = last_line(&out.stderr);
    let command = argv[..argv.len().min(2)].join(" ");
    Err(LifecycleError::prerequisite(
        "INPLACE_COMMAND_FAILED",
        format!(
            "{command} ended with status {status}: {said}",
            status = out.status
        ),
    ))
}

/// A program's last words: its last line of output that is not blank, at most 300 characters.
pub fn last_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .chars()
        .take(300)
        .collect()
}

/// A unit's state as `systemctl show` gives it, recorded in the snapshot's `units.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitState {
    pub unit: String,
    /// `loaded`, `not-found`, `masked`.
    pub load: String,
    /// `active`, `inactive`, `failed` ...
    pub active: String,
    /// `enabled`, `disabled`, `static`, `masked`; empty when there is no unit file.
    pub enabled: String,
}

impl UnitState {
    pub fn loaded(&self) -> bool {
        self.load == "loaded"
    }

    pub fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "reloading" | "activating")
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled == "enabled"
    }
}

pub fn unit_state(host: &dyn Host, unit: &str) -> Result<UnitState> {
    valid_unit(unit)?;
    let out = run_ok(
        host,
        &[
            "systemctl",
            "show",
            "--property=LoadState,ActiveState,UnitFileState",
            unit,
        ],
    )?;
    let text = String::from_utf8_lossy(&out.stdout);
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    Ok(UnitState {
        unit: unit.to_owned(),
        load: value("LoadState"),
        active: value("ActiveState"),
        enabled: value("UnitFileState"),
    })
}

/// The unit a name stands for: itself, or the unit it is an alias of (`bind9.service` of
/// `named.service`).
pub fn unit_id(host: &dyn Host, unit: &str) -> Result<String> {
    valid_unit(unit)?;
    let out = run_ok(
        host,
        &["systemctl", "show", "--property=Id", "--value", unit],
    )?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok(if id.is_empty() { unit.to_owned() } else { id })
}

/// The system's package tool, by `ID` of `/etc/os-release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packager {
    Apt,
    Dnf,
}

impl Packager {
    pub fn of(os_id: &str) -> Result<Self> {
        match os_id {
            "debian" | "ubuntu" => Ok(Packager::Apt),
            "rhel" | "almalinux" | "rocky" | "centos" | "ol" | "cloudlinux" | "fedora" => {
                Ok(Packager::Dnf)
            }
            other => Err(LifecycleError::prerequisite(
                "INPLACE_UNKNOWN_PACKAGER",
                format!("the package tool of {other} is not known"),
            )),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Packager::Apt => "deb",
            Packager::Dnf => "rpm",
        }
    }

    /// Every package the package database holds by name, with whether it is installed: `false`
    /// is a Debian package of which only its settings files are left. Fails rather than answer
    /// with nothing, since the rollback removes each package this list lacks.
    pub fn records(self, host: &dyn Host) -> Result<Vec<(String, bool)>> {
        let argv: &[&str] = match self {
            Packager::Apt => &["dpkg-query", "-W", "-f=${db:Status-Abbrev}\t${Package}\n"],
            Packager::Dnf => &["rpm", "-qa", "--qf", "ii \t%{NAME}\n"],
        };
        let out = run_ok(host, argv)?;
        let mut records: Vec<(String, bool)> = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((status, name)) = line.split_once('\t') else {
                continue;
            };
            // The second letter of the status is the state: not installed, settings files only,
            // installed, half-installed ...
            let installed = match status.chars().nth(1) {
                Some('n') | None => continue,
                Some('c') => false,
                Some(_) => true,
            };
            if valid_package(name).is_ok() {
                match records.iter_mut().find(|(n, _)| n == name) {
                    Some(r) => r.1 |= installed,
                    None => records.push((name.to_owned(), installed)),
                }
            }
        }
        if !records.iter().any(|(_, installed)| *installed) {
            return Err(LifecycleError::prerequisite(
                "INPLACE_PACKAGES_UNREAD",
                "the package database lists no installed package",
            ));
        }
        records.sort();
        Ok(records)
    }

    /// The installed ones of `names`, each with the exact version to fetch again.
    pub fn installed(self, host: &dyn Host, names: &[String]) -> Result<Vec<(String, String)>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut argv: Vec<&str> = match self {
            Packager::Apt => vec![
                "dpkg-query",
                "-W",
                "-f=${Package}\t${Version}\t${db:Status-Status}\n",
            ],
            Packager::Dnf => vec![
                "rpm",
                "-q",
                "--qf",
                "%{NAME}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\tinstalled\n",
            ],
        };
        for name in names {
            valid_package(name)?;
            argv.push(name);
        }
        // Both tools end with status 1 when one of the names is not installed.
        let out = run(host, &argv)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut found = Vec::new();
        for line in text.lines() {
            let mut cols = line.split('\t');
            if let (Some(name), Some(version), Some("installed")) =
                (cols.next(), cols.next(), cols.next())
                && names.iter().any(|n| n == name)
                && !version.is_empty()
            {
                found.push((name.to_owned(), version.to_owned()));
            }
        }
        Ok(found)
    }

    /// Fetches each package at its installed version into `dir` (a server path).
    pub fn download(self, host: &dyn Host, dir: &Path, list: &[(String, String)]) -> Result<()> {
        if list.is_empty() {
            return Ok(());
        }
        let real = host.path(dir).to_string_lossy().into_owned();
        let specs: Vec<String> = list
            .iter()
            .map(|(name, version)| match self {
                Packager::Apt => format!("{name}={version}"),
                Packager::Dnf => format!("{name}-{version}"),
            })
            .collect();
        let mut argv: Vec<&str> = match self {
            Packager::Apt => vec!["env", "-C", &real, "apt-get", "-q", "download"],
            Packager::Dnf => vec!["dnf", "-q", "download", "--destdir", &real],
        };
        argv.extend(specs.iter().map(String::as_str));
        run_ok(host, &argv).map(|_| ())
    }

    pub fn remove(self, host: &dyn Host, names: &[String]) -> Result<()> {
        self.take_away(host, names, "remove")
    }

    /// Removes packages with their settings files (`dpkg --purge`); dnf removes them as
    /// [`Packager::remove`] does.
    pub fn purge(self, host: &dyn Host, names: &[String]) -> Result<()> {
        self.take_away(host, names, "purge")
    }

    fn take_away(self, host: &dyn Host, names: &[String], verb: &'static str) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        self.without_services(host, || self.take_away_now(host, names, verb))
    }

    fn take_away_now(self, host: &dyn Host, names: &[String], verb: &'static str) -> Result<()> {
        let mut argv: Vec<&str> = match self {
            Packager::Apt => vec![
                "env",
                "DEBIAN_FRONTEND=noninteractive",
                "apt-get",
                "-y",
                "-q",
                verb,
            ],
            Packager::Dnf => vec![
                "dnf",
                "-y",
                "-q",
                "--setopt=clean_requirements_on_remove=False",
                "remove",
            ],
        };
        for name in names {
            valid_package(name)?;
            argv.push(name);
        }
        run_ok(host, &argv).map(|_| ())
    }

    /// What removing `names` would take with it besides them, changing nothing: apt's simulated
    /// removal, or the installed packages rpm names as needing one of them (dnf would remove those
    /// too).
    pub fn removal_takes(self, host: &dyn Host, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut argv: Vec<&str> = match self {
            Packager::Apt => vec!["apt-get", "-s", "-q", "remove"],
            Packager::Dnf => vec!["rpm", "-e", "--test"],
        };
        for name in names {
            valid_package(name)?;
            argv.push(name);
        }
        let out = run(host, &argv)?;
        let text = String::from_utf8_lossy(match self {
            Packager::Apt => &out.stdout,
            Packager::Dnf => &out.stderr,
        });
        let mut taken: Vec<String> = text
            .lines()
            .filter_map(|line| match self {
                Packager::Apt => line.strip_prefix("Remv ")?.split(' ').next(),
                Packager::Dnf => line
                    .split_once("is needed by (installed) ")?
                    .1
                    .split(' ')
                    .next(),
            })
            .filter(|p| !names.iter().any(|n| n == p))
            .map(str::to_owned)
            .collect();
        taken.sort();
        taken.dedup();
        if self == Packager::Apt && !out.ok() {
            return Err(LifecycleError::prerequisite(
                "INPLACE_REMOVAL_SIMULATION",
                format!(
                    "the simulated removal of the old panel's packages failed: {}",
                    last_line(&out.stderr)
                ),
            ));
        }
        Ok(taken)
    }

    /// Installs package files (server paths) again, older versions included, keeping the settings
    /// files that are there and laying the package's own back where the run moved them aside: the
    /// quarantine's put-back then sets those aside and moves the old panel's own back.
    pub fn reinstall(self, host: &dyn Host, files: &[PathBuf]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let real: Vec<String> = files
            .iter()
            .map(|f| host.path(f).to_string_lossy().into_owned())
            .collect();
        let mut argv: Vec<&str> = match self {
            Packager::Apt => vec![
                "env",
                "DEBIAN_FRONTEND=noninteractive",
                "dpkg",
                "-i",
                "--force-confold",
                "--force-confmiss",
            ],
            Packager::Dnf => vec!["rpm", "-Uvh", "--replacepkgs", "--oldpackage"],
        };
        argv.extend(real.iter().map(String::as_str));
        self.without_services(host, || run_ok(host, &argv).map(|_| ()))
    }

    /// Runs `f` while Debian's package scripts start and restart no service: a `policy-rc.d` of
    /// the engine's answers 101 to all but `stop`. The units are the engine's to set (stop-units,
    /// start-units, the rollback's), and a script that restarted a server would read settings the
    /// quarantine still holds. An administrator's own `policy-rc.d` stays as it is.
    fn without_services<T>(self, host: &dyn Host, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self != Packager::Apt {
            return f();
        }
        let real = host.path(Path::new(POLICY_RC));
        let context = || format!("write {POLICY_RC}");
        match fs::read(&real) {
            Ok(body) if body != POLICY_RC_BODY.as_bytes() => return f(),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::write(&real, POLICY_RC_BODY)
                    .and_then(|_| fs::set_permissions(&real, fs::Permissions::from_mode(0o755)))
                    .map_err(|e| LifecycleError::io(context(), e))?;
            }
            Err(e) => return Err(LifecycleError::io(format!("read {POLICY_RC}"), e)),
        }
        let done = f();
        let removed = fs::remove_file(&real)
            .map_err(|e| LifecycleError::io(format!("remove {POLICY_RC}"), e));
        let value = done?;
        removed.map(|_| value)
    }
}

const POLICY_RC: &str = "/usr/sbin/policy-rc.d";
/// Written whole and compared whole, so a file left by a stopped run is known for the engine's.
/// A server may stop (a removed package's server must not run on), never start or restart.
const POLICY_RC_BODY: &str = r#"#!/bin/sh
# xPanel in-place: package scripts stop servers and start none while the engine changes packages.
while [ "${1#-}" != "$1" ]; do shift; done
case " $2 " in *" stop "*) exit 0 ;; esac
exit 101
"#;

/// Creates a folder of the engine's own with mode 0700; missing folders above it are made as the
/// system makes them.
pub fn private_dir(host: &dyn Host, dir: &Path) -> Result<()> {
    let real = host.path(dir);
    let context = || format!("create {}", dir.display());
    if let Some(parent) = real.parent() {
        fs::create_dir_all(parent).map_err(|e| LifecycleError::io(context(), e))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(&real) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && real.is_dir() => {}
        Err(e) => return Err(LifecycleError::io(context(), e)),
    }
    fs::set_permissions(&real, fs::Permissions::from_mode(0o700))
        .map_err(|e| LifecycleError::io(format!("protect {}", dir.display()), e))
}

/// Writes a file only root reads (0600).
pub fn write_private(real: &Path, bytes: &[u8]) -> Result<()> {
    let context = || format!("write {}", real.display());
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(real)
        .map_err(|e| LifecycleError::io(context(), e))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|_| file.write_all(bytes))
        .and_then(|_| file.sync_all())
        .map_err(|e| LifecycleError::io(context(), e))
}

pub fn sha256_file(real: &Path) -> Result<String> {
    let mut file = fs::File::open(real)
        .map_err(|e| LifecycleError::io(format!("read {}", real.display()), e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| LifecycleError::io(format!("read {}", real.display()), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn device(host: &dyn Host, path: &Path) -> Result<u64> {
    fs::symlink_metadata(host.path(path))
        .map(|m| m.dev())
        .map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))
}

/// The device of the nearest present folder at or above `path`.
fn nearest_device(host: &dyn Host, path: &Path) -> Result<u64> {
    let mut at = Some(path);
    while let Some(p) = at {
        if exists(host, p) {
            return device(host, p);
        }
        at = p.parent();
    }
    device(host, Path::new("/"))
}

/// Where `path` goes in the quarantine folder `folder` (the run's id, or `<id>.replaced` for what a
/// rollback moves aside): below the journal's quarantine on the same filesystem, else at the mount
/// point of its own, so that the move is a rename. A mount point itself is refused.
pub fn quarantine_target(host: &dyn Host, folder: &str, path: &Path) -> Result<PathBuf> {
    server_path(path)?;
    let dev = device(host, path)?;
    let parent = path.parent().unwrap_or(Path::new("/"));
    if device(host, parent)? != dev {
        return Err(LifecycleError::prerequisite(
            "INPLACE_MOUNT_POINT",
            format!("{} is a mount point", path.display()),
        ));
    }
    let rel = path.strip_prefix("/").unwrap_or(path);
    if nearest_device(host, Path::new(QUARANTINE_BASE))? == dev {
        return Ok(Path::new(QUARANTINE_BASE).join(folder).join(rel));
    }
    let mut mount = parent;
    while let Some(up) = mount.parent() {
        if device(host, up)? != dev {
            break;
        }
        mount = up;
    }
    let inside = path.strip_prefix(mount).unwrap_or(rel);
    Ok(mount.join(MOUNT_QUARANTINE).join(folder).join(inside))
}

/// `path`, or `path.1`, `path.2` ... the first that is not there.
pub fn unique(host: &dyn Host, path: &Path) -> PathBuf {
    if !exists(host, path) {
        return path.to_path_buf();
    }
    (1u32..)
        .map(|n| {
            let mut name = path.as_os_str().to_owned();
            name.push(format!(".{n}"));
            PathBuf::from(name)
        })
        .find(|p| !exists(host, p))
        .unwrap_or_else(|| path.to_path_buf())
}

/// Renames `from` to `to` (server paths), creating `to`'s folder first. A quarantine at a mount
/// point is made 0700.
pub fn move_path(host: &dyn Host, from: &Path, to: &Path) -> Result<()> {
    if let Some(q) = to
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == MOUNT_QUARANTINE))
    {
        private_dir(host, q)?;
    }
    if let Some(parent) = to.parent() {
        private_dir(host, parent)?;
    }
    fs::rename(host.path(from), host.path(to))
        .map_err(|e| LifecycleError::io(format!("move {} to {}", from.display(), to.display()), e))
}

/// Walks a tree below `real` without following links or crossing into another filesystem, in name
/// order, giving each entry's path relative to `real` (empty for the top) and its metadata.
pub fn walk(real: &Path, each: impl FnMut(&Path, &fs::Metadata) -> Result<()>) -> Result<()> {
    walk_pruned(real, |_| false, each)
}

/// [`walk`], without entering a folder `prune` names (by its path below `real`).
pub fn walk_pruned(
    real: &Path,
    prune: impl Fn(&Path) -> bool,
    mut each: impl FnMut(&Path, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    let top = fs::symlink_metadata(real)
        .map_err(|e| LifecycleError::io(format!("read {}", real.display()), e))?;
    each(Path::new(""), &top)?;
    if !top.is_dir() {
        return Ok(());
    }
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = real.join(&rel);
        let mut names: Vec<_> = fs::read_dir(&dir)
            .map_err(|e| LifecycleError::io(format!("read {}", dir.display()), e))?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<_>>()
            .map_err(|e| LifecycleError::io(format!("read {}", dir.display()), e))?;
        names.sort();
        let mut folders = Vec::new();
        for name in names {
            let child = rel.join(&name);
            if prune(&child) {
                continue;
            }
            let meta = match fs::symlink_metadata(real.join(&child)) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(LifecycleError::io(format!("read {}", child.display()), e)),
            };
            if meta.dev() != top.dev() {
                continue;
            }
            each(&child, &meta)?;
            if meta.is_dir() {
                folders.push(child);
            }
        }
        stack.extend(folders.into_iter().rev());
    }
    Ok(())
}

/// The live server: its own root and its own programs, run with no shell.
pub struct SystemHost;

impl Host for SystemHost {
    fn root(&self) -> &Path {
        Path::new("/")
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> std::io::Result<Output> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::other("an empty command"))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(bytes)?;
        }
        let out = child.wait_with_output()?;
        let status = out.status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            128 + out.status.signal().unwrap_or(0)
        });
        Ok(Output {
            status,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_path_is_absolute_and_normal() {
        for good in ["/usr/local/cpanel", "/etc/apt/sources.list.d/x.list"] {
            assert!(server_path(Path::new(good)).is_ok(), "{good}");
        }
        for bad in [
            "relative",
            "/",
            "/a/../etc",
            "/a/./b",
            "/a//b",
            "/a/",
            "/a\nb",
            "",
        ] {
            assert!(server_path(Path::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_guard_refuses_system_folders_and_whatever_holds_or_lies_in_a_kept_path() {
        let kept = [PathBuf::from("/home/bob"), PathBuf::from("/var/lib/mysql")];
        assert!(guard(Path::new("/usr/local/cpanel"), &kept).is_ok());
        for bad in [
            "/etc",
            "/home",
            "/home/bob",
            "/home/bob/public_html/x",
            "/var/lib/mysql/psa",
            "/var/lib",
        ] {
            assert!(guard(Path::new(bad), &kept).is_err(), "{bad}");
        }
        assert!(!related(Path::new("/home/bo"), Path::new("/home/bob")));
    }

    #[test]
    fn names_given_to_programs_are_checked() {
        assert!(valid_unit("cpanel.service").is_ok());
        assert!(valid_unit("getty@tty1.service").is_ok());
        assert!(valid_unit("-x").is_err());
        assert!(valid_unit("a b").is_err());
        assert!(valid_unit("cpanel*").is_err());
        assert!(valid_package("ea-apache24-mod_ssl").is_ok());
        assert!(valid_package("libstdc++6").is_ok());
        assert!(valid_package("-y").is_err());
        assert!(valid_package("cpanel-*").is_err());
        assert!(valid_package("a;b").is_err());
    }

    #[test]
    fn a_rename_is_allowed_only_within_one_filesystem() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-fs");
        let here = dir.join("a");
        fs::write(&here, "x").unwrap();
        let host = SystemHost;
        assert!(same_filesystem(&host, &here, &dir.join("missing/below")).unwrap());
        // procfs is never the filesystem of a folder on the disk.
        assert!(!same_filesystem(&host, &here, Path::new("/proc/self/status")).unwrap());
    }

    #[test]
    fn the_database_client_batch_output_is_read_back_as_written() {
        assert_eq!(unescape_batch("a\\tb\\nc\\\\d"), "a\tb\nc\\d");
        assert_eq!(ident("a`b"), "`a``b`");
    }

    #[test]
    fn the_package_tool_follows_the_system() {
        assert_eq!(Packager::of("ubuntu").unwrap(), Packager::Apt);
        assert_eq!(Packager::of("almalinux").unwrap(), Packager::Dnf);
        assert!(Packager::of("arch").is_err());
        assert!(is_database_server_package("MariaDB-server"));
        assert!(is_database_server_package("mariadb-server-10.11"));
        assert!(!is_database_server_package("cpanel-perl-536"));
    }
}
