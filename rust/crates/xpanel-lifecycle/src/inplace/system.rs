//! What the engine keeps in one place: its folders, the services every panel shares that it stops
//! and starts, the settings it keeps, the package tool of each system, the guards on the paths it
//! moves or removes, and the live [`Host`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::model::{Host, Output};
use crate::error::{LifecycleError, Result};
use crate::safe_path;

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
/// The temporary folder of the command that changes the server ([`super::lock`]): the system's own
/// may be small, shared, emptied by a timer or mounted so that no program runs from it. It lies
/// outside the journal's folder, which only root enters: a database server makes its first tables
/// as its own user.
pub const TEMP_DIR: &str = "/var/lib/xpanel-inplace-tmp";
/// Room for the packages the installer fetches and for the temporary folder, beside the snapshot.
pub const WORK_BYTES: u64 = 1 << 30;

/// The services every panel shares, in the order the cutover stops them after the panel's monitor
/// (section 10, O4): the scheduler first (stopped and left enabled, so the accounts' jobs run again
/// after it), then the panel's own daemons, mail ([`MAIL_UNITS`]), the web ([`WEB_UNITS`]), the
/// system's PHP-FPM units ([`php_units`]), FTP ([`FTP_UNITS`]) and DNS ([`DNS_UNITS`]) last, each
/// stopped and disabled so nothing changes while the accounts are adopted. The database server
/// keeps running.
pub const SCHEDULER_UNITS: &[&str] = &["cron.service", "crond.service"];

/// The system's own package updates, paused while a command changes the server
/// ([`without_updates`]).
const UPDATE_TIMERS: &[&str] = &[
    "apt-daily.timer",
    "apt-daily-upgrade.timer",
    "dnf-makecache.timer",
    "dnf-automatic.timer",
    "dnf-automatic-download.timer",
    "dnf-automatic-install.timer",
];
const UPDATE_SERVICES: &[&str] = &[
    "apt-daily.service",
    "apt-daily-upgrade.service",
    "dnf-makecache.service",
    "dnf-automatic.service",
    "dnf-automatic-download.service",
    "dnf-automatic-install.service",
];

/// How long the engine waits for an update that already runs, and a package command for the
/// package lock another program holds.
pub(super) const PACKAGE_WAIT: Duration = Duration::from_secs(600);
pub(super) const PACKAGE_POLL: Duration = Duration::from_millis(500);

/// Runs `f` while the system's own package updates are paused: an update holds the package lock and
/// changes packages the snapshot recorded, and a reload of systemd starts one that is due. One that
/// already runs ends first. They start again however `f` ends; what a killed command left paused,
/// the next one starts again with the others that are enabled.
pub fn without_updates<T>(host: &dyn Host, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let done = pause_updates(host).and_then(|()| f());
    for timer in UPDATE_TIMERS {
        let started = unit_state(host, timer).and_then(|now| {
            if now.loaded() && now.is_enabled() && !now.running() {
                run_ok(host, &["systemctl", "start", timer])?;
            }
            Ok(())
        });
        if let Err(e) = started {
            eprintln!("{timer} did not start again: {e}");
        }
    }
    done
}

fn pause_updates(host: &dyn Host) -> Result<()> {
    for timer in UPDATE_TIMERS {
        let now = unit_state(host, timer)?;
        if now.running() && now.is_enabled() {
            run_ok(host, &["systemctl", "stop", timer])?;
        }
    }
    let started = Instant::now();
    for unit in UPDATE_SERVICES {
        while unit_state(host, unit)?.running() {
            if started.elapsed() >= PACKAGE_WAIT {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_UPDATE_RUNS",
                    format!(
                        "the system's own package update ({unit}) still runs after 10 minutes; run the command again once it ended"
                    ),
                ));
            }
            std::thread::sleep(PACKAGE_POLL);
        }
    }
    Ok(())
}

/// Runs a command that changes packages, again while another program holds Debian's package lock:
/// `dpkg` has no option to wait for it. dnf waits by itself for another dnf.
fn change_packages(host: &dyn Host, argv: &[&str]) -> Result<()> {
    let started = Instant::now();
    loop {
        let out = run(host, argv)?;
        let said = String::from_utf8_lossy(&out.stderr);
        let locked = said.contains("Could not get lock") || said.contains("lock was locked by");
        if out.ok() || !locked || started.elapsed() >= PACKAGE_WAIT {
            return succeeded(argv, out).map(|_| ());
        }
        std::thread::sleep(PACKAGE_POLL);
    }
}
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
/// (section 10, O14): the database server (it kept running), DNS and mail; then
/// [`XPANEL_START`] and the agent's first apply; then each account's PHP-FPM unit
/// ([`xpanel_php_units`]) and [`START_SITES`] that are still stopped.
pub const START_SERVERS: &[&str] = &[
    "mariadb.service",
    "mysql.service",
    "mysqld.service",
    "pdns.service",
    "postfix.service",
    "dovecot.service",
];

/// Started after the agent's first apply, which writes the DKIM signer's settings (those of EL's
/// package name a key it does not make) and the web servers' base files and starts each server it
/// configured, and after the accounts' PHP-FPM units: the signer, the web servers (Apache and
/// OpenLiteSpeed before nginx, which sends requests to them), FTP and the scheduler.
pub const START_SITES: &[&str] = &[
    "opendkim.service",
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

/// A unit that starts another. It stops and comes back before the services, which it would start
/// again, and it is started, never restarted: systemd refuses that while its service runs.
pub fn is_trigger_unit(name: &str) -> bool {
    [".socket", ".timer", ".path"]
        .iter()
        .any(|kind| name.ends_with(kind))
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

/// xPanel's own units, as its installer enables them: started before the web servers, whose
/// configuration their agent compiles.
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
    "/etc/tmpfiles.d/xpanel.conf",
    "/etc/tmpfiles.d/xpanel-account-probe.conf",
    "/root/xpanel-root-password",
];

/// The system's folders in which the installer and the agent put entries named after xPanel.
const XPANEL_PARENTS: &[&str] = &[
    "/usr/local/bin",
    "/usr/local/libexec",
    "/usr/local/sbin",
    "/usr/share",
    "/var/cache",
    "/var/lib",
    "/var/log",
    "/var/log/nginx",
];

/// What xPanel put on this server outside the system's packages: [`XPANEL_PATHS`] and each entry
/// of [`XPANEL_PARENTS`] named `xpanel` or `xpanel-...`, without this engine's own folders.
pub fn xpanel_paths(host: &dyn Host) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = XPANEL_PATHS.iter().map(PathBuf::from).collect();
    for parent in XPANEL_PARENTS.iter().map(Path::new) {
        let entries = fs::read_dir(host.path(parent)).into_iter().flatten();
        for name in entries.flatten().map(|e| e.file_name()) {
            let path = parent.join(&name);
            let named = name.to_string_lossy();
            if (named == "xpanel" || named.starts_with("xpanel-"))
                && ![JOURNAL_DIR, TEMP_DIR].contains(&&*path.to_string_lossy())
                && !paths.contains(&path)
            {
                paths.push(path);
            }
        }
    }
    paths
}

/// The system's settings, kept whole in the snapshot's archive: the servers' settings with every
/// system file the install, a package script or the agent changes, what the packages of Apache
/// and PHP note of the modules turned on, PowerDNS's own files, which its purge leaves, the
/// schedules, which program each of the system's alternatives stands for, and what
/// `add-apt-repository` keeps for root.
pub const SETTINGS: &[&str] = &[
    "/etc",
    ALTERNATIVES[0],
    ALTERNATIVES[1],
    CRON_SPOOL,
    "/root/.launchpadlib",
    "/var/lib/apache2",
    "/var/lib/php/modules",
    "/var/lib/powerdns",
    "/var/spool/powerdns",
];

/// Those of `names` that a package which stays needs `now` and did not need `before` (both as
/// [`Packager::needs`] gives them), with what they need themselves: the install brought it to a
/// newer version, as the system's kernel package, and it stays at that.
pub fn needed_anew(before: &str, now: &str, names: &[String]) -> Vec<String> {
    fn read(text: &str) -> BTreeMap<&str, BTreeSet<&str>> {
        let mut out: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for line in text.lines() {
            let mut fields = line.split('\t');
            let (Some(status), Some(name), Some(needs)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if matches!(status.chars().nth(1), Some('n' | 'c') | None) {
                continue;
            }
            // Where one of several serves (`a | b`), another may come back with the old panel.
            let single = needs.split(',').filter(|n| !n.contains('|'));
            out.entry(name)
                .or_default()
                .extend(single.filter_map(|n| n.trim().split([' ', ':']).next()));
        }
        out
    }
    let (before, now) = (read(before), read(now));
    let goes = |name: &str| names.iter().any(|n| n == name);
    let mut stay: Vec<&str> = now.keys().copied().filter(|n| !goes(n)).collect();
    let mut at = 0;
    while let Some(name) = stay.get(at).copied() {
        at += 1;
        for need in now.get(name).into_iter().flatten() {
            let old = before.get(name).is_some_and(|b| b.contains(need));
            if goes(need) && !old && !stay.contains(need) {
                stay.push(need);
            }
        }
    }
    stay.retain(|n| goes(n));
    stay.into_iter().map(str::to_owned).collect()
}

/// Where Debian and Enterprise Linux note the system's alternatives, one file each.
const ALTERNATIVES: [&str; 2] = ["/var/lib/dpkg/alternatives", "/var/lib/alternatives"];

/// Makes the links of the alternatives again that are missing: a package that leaves takes its
/// alternative's link with it, and the link lies outside the [`SETTINGS`].
pub fn relink_alternatives(host: &dyn Host) -> Result<()> {
    for folder in ALTERNATIVES {
        for note in fs::read_dir(host.path(Path::new(folder)))
            .into_iter()
            .flatten()
            .flatten()
        {
            let text = fs::read_to_string(note.path())
                .map_err(|e| LifecycleError::io(format!("read {}", note.path().display()), e))?;
            let main = note.file_name().to_string_lossy().into_owned();
            // `auto` or `manual`, the link, then each further name with its link, up to a blank line.
            let head: Vec<&str> = text.lines().skip(1).take_while(|l| !l.is_empty()).collect();
            let further = head.get(1..).unwrap_or_default();
            let pairs = further
                .as_chunks()
                .0
                .iter()
                .map(|[name, link]| (*name, *link));
            for (name, link) in head.first().map(|l| (&*main, *l)).into_iter().chain(pairs) {
                let to = Path::new("/etc/alternatives").join(name);
                let (link, real) = (Path::new(link), host.path(Path::new(link)));
                let place = real.parent().is_some_and(Path::is_dir);
                if link.is_absolute() && place && exists(host, &to) && !exists(host, link) {
                    std::os::unix::fs::symlink(&to, &real)
                        .map_err(|e| LifecycleError::io(format!("link {}", link.display()), e))?;
                }
            }
        }
    }
    Ok(())
}

/// Whether `path` lies in the [`SETTINGS`], which the undo of `settings` puts back whole after
/// every rename: one gone from there is not lost.
pub fn is_setting(path: &Path) -> bool {
    SETTINGS.iter().any(|s| path.starts_with(s))
}

/// What the system makes itself from the libraries installed: neither kept nor put back.
pub const GENERATED_SETTINGS: &[&str] = &["/etc/ld.so.cache"];

/// Units the installer enables or whose settings the agent writes, that the cutover neither stops
/// nor starts: their states are recorded, so the rollback sets them back and starts them again
/// with the settings it put back.
pub const SYSTEM_UNITS: &[&str] = &["nftables.service", "ssh.service", "sshd.service"];

/// The folder whose mode the installer sets (0711).
pub const HOMES: &str = "/home";
/// The folders the agent makes in each account's home, and whose modes it sets with the home's.
pub const HOME_FOLDERS: &[&str] = &["public_html", "tmp", "logs", "mail"];
/// Folders of the system the install makes where the server has none: the one for xPanel's hooks,
/// and one of the nginx package's.
pub const SYSTEM_MADE: &[&str] = &["/usr/local/libexec", "/var/cache/nginx/proxy_temp"];
/// What the install puts on a server and the removal of its packages leaves there: the data of the
/// servers it sets up, which dnf keeps, and the programs it builds itself on EL
/// (`scripts/el-source-builds.sh`). A rollback sets aside each one the server lacked.
pub const INSTALL_LEAVES: &[&str] = &[
    "/opt/remi",
    "/usr/bin/webalizer",
    "/usr/lib64/dovecot/lib21_fts_xapian_plugin.so",
    "/usr/lib64/httpd",
    "/usr/lib64/httpd/modules/mpm_itk.so",
    "/usr/share/awstats",
    "/var/lib/nginx",
    "/var/lib/pgsql",
    "/var/lib/postfix",
    "/var/lib/redis",
    "/var/opt/remi",
    "/var/spool/postfix",
];
pub const SSHD_CONFIG: &str = "/etc/ssh/sshd_config";
pub const DNF_CONFIG: &str = "/etc/dnf/dnf.conf";
/// Where the installer and the agent write the kernel settings they set.
pub const SYSCTL_FOLDER: &str = "/etc/sysctl.d";
/// The folder each account's PHP-FPM unit makes in its home.
pub const PROBE_FOLDER: &str = ".xpanel-probe";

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

/// Where xPanel's quota setup makes its user quota file: at the top of the homes' filesystem.
pub fn quota_file(host: &dyn Host) -> Result<PathBuf> {
    Ok(local_mounts(host)?
        .into_iter()
        .filter(|m| Path::new(HOMES).starts_with(m))
        .max_by_key(|m| m.as_os_str().len())
        .unwrap_or_else(|| PathBuf::from("/"))
        .join("aquota.user"))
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
            .all(|b| b.is_ascii_alphanumeric() || b":_.@-\\".contains(&b));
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
    succeeded(argv, run(host, argv)?)
}

/// [`run_ok`] with `input` on the program's standard input.
pub fn run_input(host: &dyn Host, argv: &[&str], input: &[u8]) -> Result<Output> {
    let out = host
        .run(argv, Some(input))
        .map_err(|e| LifecycleError::io(format!("run {}", argv[0]), e))?;
    succeeded(argv, out)
}

fn succeeded(argv: &[&str], out: Output) -> Result<Output> {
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

/// The units systemd holds in memory that match `pattern`: running ones without a unit file of
/// their own (instances of a template, transient units) among them.
pub fn loaded_units(host: &dyn Host, pattern: &str) -> Result<Vec<String>> {
    let out = run_ok(
        host,
        &[
            "systemctl",
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--full",
            pattern,
        ],
    )?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|n| valid_unit(n).is_ok())
        .map(str::to_owned)
        .collect())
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

/// The one name rpm gives every signing key it imported.
pub(super) const RPM_KEY: &str = "gpg-pubkey";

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
            Packager::Dnf => &[
                "rpm",
                "-qa",
                "--qf",
                "ii \t%{NAME}\t%{VERSION}-%{RELEASE}\n",
            ],
        };
        let out = run_ok(host, argv)?;
        let mut records: Vec<(String, bool)> = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut fields = line.split('\t');
            let (Some(status), Some(name)) = (fields.next(), fields.next()) else {
                continue;
            };
            // rpm keeps each signing key it imported as one more package of this name.
            let name = match fields.next() {
                Some(version) if name == RPM_KEY => format!("{name}-{version}"),
                _ => name.to_owned(),
            };
            // The second letter of the status is the state: not installed, settings files only,
            // installed, half-installed ...
            let installed = match status.chars().nth(1) {
                Some('n') | None => continue,
                Some('c') => false,
                Some(_) => true,
            };
            if valid_package(&name).is_ok() {
                match records.iter_mut().find(|(n, _)| *n == name) {
                    Some(r) => r.1 |= installed,
                    None => records.push((name, installed)),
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

    /// Fetches Debian packages at their installed versions into `dir` (a server path).
    pub fn download(host: &dyn Host, dir: &Path, list: &[(String, String)]) -> Result<()> {
        if list.is_empty() {
            return Ok(());
        }
        let real = host.path(dir).to_string_lossy().into_owned();
        let specs: Vec<String> = list
            .iter()
            .map(|(name, version)| format!("{name}={version}"))
            .collect();
        let mut argv = vec!["env", "-C", &real, "apt-get", "-q", "download"];
        argv.extend(specs.iter().map(String::as_str));
        run_ok(host, &argv).map(|_| ())
    }

    /// The version of a Debian package its sources offer now, by apt's own choice among them. The
    /// installed one counts for nothing: apt would name it when it is the newer.
    pub fn offered(host: &dyn Host, name: &str) -> Result<Option<String>> {
        valid_package(name)?;
        let status = "Dir::State::status=/dev/null";
        let argv = ["env", "LC_ALL=C", "apt-cache", "-o", status, "policy", name];
        let out = run_ok(host, &argv)?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(|l| l.trim().strip_prefix("Candidate: "))
            .filter(|v| *v != "(none)")
            .map(str::to_owned))
    }

    /// Brings RPM packages, each named with its whole version, back to that older one. One no
    /// source offers any more stays as it is, and so do all where nothing can be fetched.
    pub fn downgrade(host: &dyn Host, packages: &[String]) -> Result<()> {
        // Without a name dnf would change every package.
        if packages.is_empty() {
            return Ok(());
        }
        let mut argv = vec!["dnf", "-y", "-q", "--setopt=strict=0", "downgrade"];
        argv.extend(packages.iter().map(String::as_str));
        let mut fetch = argv.clone();
        fetch.insert(4, "--downloadonly");
        if run(host, &fetch)?.ok() {
            change_packages(host, &argv)?;
        }
        Ok(())
    }

    /// Takes RPM packages away without their scripts ([`super::held`]).
    pub fn erase(self, host: &dyn Host, names: &[String]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let mut argv = vec!["rpm", "-e", "--noscripts"];
        for name in names {
            valid_package(name)?;
            argv.push(name);
        }
        run_ok(host, &argv).map(|_| ())
    }

    /// Removes packages, one held at its version too: CyberPanel holds its web server.
    pub fn remove(self, host: &dyn Host, names: &[String]) -> Result<()> {
        let held = "--allow-change-held-packages";
        self.take_away(host, names, &["apt-get", "-y", "-q", held, "remove"])
    }

    /// Takes away what a run installed, an install that stopped half-way too: `verb` is `--purge`,
    /// with the settings files, or `--remove`. dpkg does it itself, since apt refuses every change
    /// while a package lacks one it needs; dnf removes them as [`Packager::remove`] does.
    pub fn take_back(self, host: &dyn Host, names: &[String], verb: &str) -> Result<()> {
        let force = ["--force-depends", "--force-remove-reinstreq"];
        let argv = ["dpkg", force[0], force[1], verb];
        let done = self.take_away(host, names, &argv);
        if done.is_ok() || self == Packager::Dnf {
            return done;
        }
        // A package whose own script fails goes without its scripts: the snapshot puts back the
        // settings they would have changed.
        let mut left = self.records(host)?;
        left.retain(|(name, installed)| *installed && names.contains(name));
        let left: Vec<String> = left.into_iter().map(|(name, _)| name).collect();
        super::held::drop_scripts(host, &left)?;
        self.take_away(host, &left, &argv)
    }

    /// What each installed package needs, with its version, a line each. An RPM package's needs are
    /// left out: dnf takes the packages that need a removed one with it.
    pub fn needs(self, host: &dyn Host) -> Result<String> {
        let argv = match self {
            Packager::Apt => [
                "dpkg-query",
                "-W",
                "-f=${db:Status-Abbrev}\t${Package}\t${Pre-Depends}, ${Depends}\t${Version}\n",
            ]
            .as_slice(),
            Packager::Dnf => &[
                "rpm",
                "-qa",
                "--qf",
                "ii \t%{NAME}\t\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}.%{ARCH}\n",
            ],
        };
        let out = run_ok(host, argv)?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The packages an administrator, or a panel, holds at their version.
    pub fn holds(self, host: &dyn Host) -> Result<String> {
        if self == Packager::Dnf {
            return Ok(String::new());
        }
        let out = run_ok(host, &["apt-mark", "showhold"])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn take_away(self, host: &dyn Host, names: &[String], debian: &[&str]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        self.without_services(host, || self.take_away_now(host, names, debian))
    }

    fn take_away_now(self, host: &dyn Host, names: &[String], debian: &[&str]) -> Result<()> {
        let mut argv: Vec<&str> = match self {
            Packager::Apt => ["env", "DEBIAN_FRONTEND=noninteractive", "LC_ALL=C"]
                .iter()
                .chain(debian)
                .copied()
                .collect(),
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
        change_packages(host, &argv)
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

    /// Installs Debian package files (server paths) again, older versions included, keeping the
    /// settings files that are there and laying the package's own back where the run moved them
    /// aside: the quarantine's put-back then sets those aside and moves the old panel's own back.
    pub fn install_files(host: &dyn Host, files: &[PathBuf]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let real: Vec<String> = files
            .iter()
            .map(|f| host.path(f).to_string_lossy().into_owned())
            .collect();
        let mut argv = vec![
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "LC_ALL=C",
            "dpkg",
            "-i",
            "--force-confold",
            "--force-confmiss",
        ];
        argv.extend(real.iter().map(String::as_str));
        Packager::Apt.without_services(host, || change_packages(host, &argv))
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
    let made = safe_path::entry(&real, true).and_then(|(_dir, entry)| {
        match fs::DirBuilder::new().mode(0o700).create(entry) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let open = safe_path::folder(&real, false)?;
        fs::set_permissions(safe_path::at(&open), fs::Permissions::from_mode(0o700))
    });
    made.map_err(|e| LifecycleError::io(format!("create {}", dir.display()), e))
}

/// Gives a settings file another text in one step, with the mode and owner it has.
pub fn replace_file(host: &dyn Host, path: &Path, text: impl AsRef<[u8]>) -> Result<()> {
    let real = host.path(path);
    let mut temp = real.as_os_str().to_owned();
    temp.push(".xpanel-inplace");
    let temp = PathBuf::from(temp);
    let meta = fs::metadata(&real)
        .map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))?;
    write_private(&temp, text.as_ref())?;
    std::os::unix::fs::lchown(&temp, Some(meta.uid()), Some(meta.gid()))
        .and_then(|_| fs::set_permissions(&temp, fs::Permissions::from_mode(meta.mode() & 0o7777)))
        .and_then(|_| fs::rename(&temp, &real))
        .map_err(|e| LifecycleError::io(format!("write {}", path.display()), e))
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
    let moved = safe_path::entry(&host.path(from), false).and_then(|(_from_dir, old)| {
        let (_to_dir, new) = safe_path::entry(&host.path(to), false)?;
        fs::rename(old, new)
    });
    moved.map_err(|e| LifecycleError::io(format!("move {} to {}", from.display(), to.display()), e))
}

/// The one rule for what lies where a rollback puts an original back (xPanel's own files, what a
/// reinstalled package made): it moves to the run's `<run>.replaced` quarantine, never deleted,
/// and its path is named in the list the run's report shows.
pub fn set_aside(host: &dyn Host, run: &str, path: &Path) -> Result<()> {
    let folder = format!("{run}.replaced");
    let aside = unique(host, &quarantine_target(host, &folder, path)?);
    let list = Path::new(QUARANTINE_BASE).join(format!("{folder}.list"));
    private_dir(host, Path::new(QUARANTINE_BASE))?;
    let mut line = path.as_os_str().as_bytes().to_vec();
    line.push(b'\n');
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(host.path(&list))
        .and_then(|mut f| f.write_all(&line))
        .map_err(|e| LifecycleError::io(format!("write {}", list.display()), e))?;
    move_path(host, path, &aside)
}

/// The paths [`set_aside`] moved in the run `run`, in order.
pub fn set_aside_paths(host: &dyn Host, run: &str) -> Vec<String> {
    let list = Path::new(QUARANTINE_BASE).join(format!("{run}.replaced.list"));
    fs::read(host.path(&list))
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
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
        let listed = safe_path::folder(&dir, false)
            .and_then(|open| safe_path::names_in(&open).map(|names| (open, names)));
        let (open, mut names) = match listed {
            Ok(listed) => listed,
            // The account changed it since its own folder was listed.
            Err(_) if safe_path::in_account_folder(&dir) => continue,
            Err(e) => return Err(LifecycleError::io(format!("read {}", dir.display()), e)),
        };
        names.sort();
        let mut folders = Vec::new();
        for name in names {
            let child = rel.join(&name);
            if prune(&child) {
                continue;
            }
            let meta = match fs::symlink_metadata(safe_path::at(&open).join(&name)) {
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

/// Whether [`TEMP_DIR`] is this process's to use.
pub(super) static OWN_TEMP: AtomicBool = AtomicBool::new(false);

fn command(program: &str, own_temp: bool) -> Command {
    let mut command = Command::new(program);
    if own_temp {
        command.env("TMPDIR", TEMP_DIR);
    }
    command
}

impl Host for SystemHost {
    fn root(&self) -> &Path {
        Path::new("/")
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> std::io::Result<Output> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::other("an empty command"))?;
        let mut child = command(program, OWN_TEMP.load(Ordering::Relaxed))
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
    use super::super::panels::fixture::Fixture;
    use super::*;
    use std::cell::Cell;

    /// Answers `prefix` with `first` once, then with `then`.
    fn first_then(host: &mut Fixture, prefix: &[&str], first: Output, then: Output) {
        let asked = Cell::new(false);
        host.answer_with(prefix, move |_, _| {
            if asked.replace(true) {
                then.clone()
            } else {
                first.clone()
            }
        });
    }

    #[test]
    fn a_rollback_moves_and_walks_nothing_behind_a_link_out_of_a_home() {
        let host = Fixture::new();
        let home = host.path(Path::new("/home/bob"));
        fs::create_dir_all(home.join("site")).unwrap();
        fs::write(home.join("site/index.php"), "").unwrap();
        std::os::unix::fs::symlink("/etc", home.join("out")).unwrap();
        let mut seen = Vec::new();
        walk(&home, |rel, _| {
            seen.push(rel.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            seen,
            ["", "out", "site", "site/index.php"].map(PathBuf::from)
        );
        for (from, to) in [
            ("/home/bob/out/hosts", "/home/bob/hosts"),
            ("/home/bob/site/index.php", "/home/bob/out/index.php"),
        ] {
            let refused = move_path(&host, Path::new(from), Path::new(to)).unwrap_err();
            assert!(
                refused.to_string().contains("a link leads out"),
                "{refused}"
            );
        }
        assert!(home.join("site/index.php").exists());
    }

    #[test]
    fn a_package_command_waits_for_the_lock_another_program_holds() {
        let said = "dpkg: error: dpkg frontend lock was locked by another process with pid 7\n\
                    Note: removing the lock file is always wrong\n";
        let failed = |stderr: &str| Output {
            status: 2,
            stderr: stderr.into(),
            ..Output::default()
        };
        let files = [PathBuf::from("/var/backups/exim4_4.95_amd64.deb")];
        let mut host = Fixture::new();
        host.dir("/usr/sbin");
        first_then(&mut host, &["env"], failed(said), Output::default());
        Packager::install_files(&host, &files).unwrap();
        assert_eq!(host.calls().len(), 2);
        // Any other failure is the command's own.
        let mut host = Fixture::new();
        host.dir("/usr/sbin");
        host.answer_with(&["env"], move |_, _| failed("dpkg: error: no such file\n"));
        assert!(Packager::install_files(&host, &files).is_err());
        assert_eq!(host.calls().len(), 1);
    }

    /// Pure-FTPd's own script fails where a program it calls is missing.
    #[test]
    fn a_package_whose_own_script_fails_is_taken_back_without_its_scripts() {
        let mut host = Fixture::new();
        host.dir("/usr/sbin")
            .file("/var/lib/dpkg/info/pure-ftpd.prerm", "update-inetd\n")
            .file("/var/lib/dpkg/info/pure-ftpd.list", "/usr/sbin/pure-ftpd\n")
            .file("/var/lib/dpkg/info/nginx.prerm", "");
        let script = host.path(Path::new("/var/lib/dpkg/info/pure-ftpd.prerm"));
        let fails = script.clone();
        host.answer_with(&["env"], move |_, _| Output {
            status: i32::from(fails.exists()),
            ..Output::default()
        });
        host.answer(&["dpkg-query"], "ii \tnginx\npF \tpure-ftpd\nrc \tacl\n");
        let names = ["acl".to_owned(), "pure-ftpd".to_owned()];
        Packager::Apt.take_back(&host, &names, "--purge").unwrap();
        let last = host.calls().pop().unwrap();
        assert_eq!(last[last.len() - 2..], ["--purge", "pure-ftpd"]);
        assert!(!script.exists());
        assert!(exists(&host, Path::new("/var/lib/dpkg/info/nginx.prerm")));
        assert!(exists(
            &host,
            Path::new("/var/lib/dpkg/info/pure-ftpd.list")
        ));
    }

    #[test]
    fn what_a_package_at_its_newer_version_needs_stays_with_it() {
        let before = "ii \tlinux-image-virtual\tlinux-image-155\n\
                      ii \tpanel-web\tlibapache2-mod-fcgid\n\
                      ii \tmailx\tdefault-mta | mail-transport-agent\n";
        let now = "ii \tlinux-image-virtual\tlinux-image-163 (= 6.8), linux-base:any\n\
                   ii \tlinux-image-163\tlinux-modules-163, linux-base\n\
                   iU \tlinux-modules-163\t, \n\
                   ii \tpanel-web\tlibapache2-mod-fcgid\n\
                   ii \tlibapache2-mod-fcgid\tapache2\n\
                   ii \tmailx\tpostfix | mail-transport-agent\n\
                   ii \tpostfix\tssl-cert\n\
                   rc \texim4\tssl-cert\n\
                   ii \tssl-cert\t, \n";
        let names = [
            "libapache2-mod-fcgid",
            "linux-image-163",
            "linux-modules-163",
            "postfix",
            "ssl-cert",
        ]
        .map(str::to_owned);
        assert_eq!(
            needed_anew(before, now, &names),
            ["linux-image-163", "linux-modules-163"]
        );
    }

    #[test]
    fn a_missing_link_of_an_alternative_is_made_again_and_one_that_is_there_stays() {
        let host = Fixture::new();
        host.dir("/usr/lib/apache2")
            .dir("/usr/share/man/man8")
            .file("/etc/alternatives/suexec", "")
            .file("/etc/alternatives/suexec.8.gz", "")
            .file("/etc/alternatives/pager", "")
            .file("/usr/bin/pager", "the administrator's own")
            .file(
                "/var/lib/dpkg/alternatives/suexec",
                "manual\n/usr/lib/apache2/suexec\nsuexec.8.gz\n/usr/share/man/man8/suexec.8.gz\nsuexec.1.gz\n/usr/share/man/man8/suexec.1.gz\n\n/usr/lib/panel/suexec\n90\n/usr/lib/panel/suexec.8.gz\n\n",
            )
            .file(
                "/var/lib/alternatives/pager",
                "auto\n/usr/bin/pager\n\n/usr/bin/less\n77\n",
            );
        relink_alternatives(&host).unwrap();
        relink_alternatives(&host).unwrap();
        let to = |link: &str| fs::read_link(host.path(Path::new(link))).ok();
        let made = |name: &str| Some(Path::new("/etc/alternatives").join(name));
        assert_eq!(to("/usr/lib/apache2/suexec"), made("suexec"));
        assert_eq!(to("/usr/share/man/man8/suexec.8.gz"), made("suexec.8.gz"));
        assert_eq!(
            to("/usr/share/man/man8/suexec.1.gz"),
            None,
            "its program has none"
        );
        assert_eq!(to("/usr/bin/pager"), None);
    }

    #[test]
    fn a_command_waits_for_an_update_that_already_runs_and_starts_the_timers_again() {
        let state = |active: &str, enabled: &str| Output {
            stdout: format!("LoadState=loaded\nActiveState={active}\nUnitFileState={enabled}\n")
                .into(),
            ..Output::default()
        };
        let mut host = Fixture::new();
        let show = |unit: &'static str| {
            [
                "systemctl",
                "show",
                "--property=LoadState,ActiveState,UnitFileState",
                unit,
            ]
        };
        let (timer, service) = (show("apt-daily.timer"), show("apt-daily.service"));
        first_then(
            &mut host,
            &timer,
            state("active", "enabled"),
            state("inactive", "enabled"),
        );
        first_then(
            &mut host,
            &service,
            state("activating", "static"),
            state("inactive", "static"),
        );
        host.answer(&["systemctl"], "");
        let failed = without_updates(&host, || -> Result<()> {
            Err(LifecycleError::attention("TEST", "the command failed"))
        });
        assert!(failed.is_err());
        let calls = host.calls();
        let calls: Vec<String> = calls.iter().map(|c| c.join(" ")).collect();
        let at = |c: &str| calls.iter().position(|x| x == c).unwrap();
        let waited = calls.iter().filter(|c| **c == service.join(" ")).count();
        assert_eq!(waited, 2);
        assert!(at("systemctl stop apt-daily.timer") < at(&service.join(" ")));
        assert_eq!(
            calls.last().unwrap(),
            &show("dnf-automatic-install.timer").join(" ")
        );
        assert!(at("systemctl start apt-daily.timer") > at(&service.join(" ")));
    }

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
    fn a_program_gets_the_runs_temporary_folder_only_while_there_is_one() {
        let given = |own| {
            let command = command("true", own);
            let envs: Vec<_> = command
                .get_envs()
                .map(|(_, v)| v.unwrap().to_owned())
                .collect();
            envs
        };
        assert_eq!(given(true), [TEMP_DIR]);
        assert!(given(false).is_empty());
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
