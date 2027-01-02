//! Distribution packages: the reviewed software catalog and PHP versions.
//!
//! Only names from the shipped catalog or the OS profile's PHP package set are ever installed
//! or removed, with fixed apt-get/dnf argv and an explicit `--` before the names. A change is
//! previewed by the package manager's own simulation, bound to the observed package revision,
//! and applied as a background host job.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage, msgid};
use xpanel_os::profiles::{extension_package, extension_packages};
use xpanel_os::validate::{
    IONCUBE_LOADER, IONCUBE_LOADER_VERSION, PHP_FROM_SOURCE, PHP_FROM_SOURCE_BUILD,
    SUPPORTED_PHP_VERSIONS, ioncube_loader_made_for,
};
use xpanel_os::{PackageRole, XpanelOsProfile, profile_for_supported_os};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::ports::now_iso_millis_utc;
use crate::release_packages::INSTALLER;
use crate::routes::AgentAppState;

const CONF: [&str; 4] = [
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
];

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Debian policy 5.6.1 names; RPM names also allow upper case and underscore.
pub fn valid_package_name(family: OsFamily, name: &str) -> bool {
    let len_ok = (2..=64).contains(&name.len());
    let first_ok = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    let rest_ok = name.bytes().all(|b| match family {
        OsFamily::Debian => {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')
        }
        OsFamily::Rhel => b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'_' | b'-'),
    });
    len_ok && first_ok && rest_ok
}

fn with_names(prefix: &[&str], names: &[String]) -> Vec<String> {
    let mut argv = owned(prefix);
    argv.extend(names.iter().cloned());
    argv
}

/// A package source that does not answer is left out, as apt does: dnf would refuse every change for
/// one that nothing here needs. A package that only it has is named by the change itself.
const SOURCE_AWAY: &str = "--setopt=*.skip_if_unavailable=1";

pub fn install_argv(family: OsFamily, names: &[String]) -> Vec<String> {
    match family {
        OsFamily::Debian => {
            let mut prefix = vec![
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--no-install-recommends",
            ];
            prefix.extend(CONF);
            prefix.push("--");
            with_names(&prefix, names)
        }
        OsFamily::Rhel => with_names(
            &["/usr/bin/dnf", "-y", "-q", SOURCE_AWAY, "install", "--"],
            names,
        ),
    }
}

pub fn remove_argv(family: OsFamily, names: &[String]) -> Vec<String> {
    match family {
        OsFamily::Debian => with_names(&["/usr/bin/apt-get", "remove", "-y", "-q", "--"], names),
        OsFamily::Rhel => with_names(&["/usr/bin/dnf", "-y", "-q", "remove", "--"], names),
    }
}

/// Configures what a failed change left unpacked: the packages of the same change that are whole
/// would otherwise stay installed and not usable.
fn configure_unpacked(family: OsFamily) -> Vec<JobStep> {
    if family != OsFamily::Debian {
        return Vec::new();
    }
    let argv = owned(&[
        "/usr/bin/dpkg",
        "--force-confdef",
        "--force-confold",
        "--configure",
        "-a",
    ]);
    let title = StoredMessage::new("Configure the unpacked packages", json!({}));
    vec![JobStep::new("configure-packages", title, argv, 900).with_env(PACKAGE_ENV)]
}

/// Upgrades only the named, already installed packages.
pub fn upgrade_argv(family: OsFamily, names: &[String]) -> Vec<String> {
    match family {
        OsFamily::Debian => {
            let mut prefix = vec![
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--only-upgrade",
                "--no-remove",
            ];
            prefix.extend(CONF);
            prefix.push("--");
            with_names(&prefix, names)
        }
        OsFamily::Rhel => with_names(&["/usr/bin/dnf", "-y", "-q", "upgrade", "--"], names),
    }
}

/// Installed packages by name with their versions.
pub async fn installed_packages(
    executor: &LinuxHostExecutor,
    family: OsFamily,
) -> Result<BTreeMap<String, String>> {
    let argv = match family {
        OsFamily::Debian => owned(&[
            "/usr/bin/dpkg-query",
            "-W",
            "-f=${Package}\t${Version}\t${db:Status-Status}\n",
        ]),
        OsFamily::Rhel => owned(&[
            "/usr/bin/rpm",
            "-qa",
            "--qf",
            "%{NAME}\t%{VERSION}-%{RELEASE}\tinstalled\n",
        ]),
    };
    if !Path::new(&argv[0]).exists() {
        return Err(host_gated(format!(
            "{} is not installed on this host",
            argv[0]
        )));
    }
    let res = executor.run_command(&argv).await?;
    if !res.ok {
        return Err(host_gated("the package database could not be read"));
    }
    Ok(parse_installed(&res.stdout))
}

fn parse_installed(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let (name, version, status) = (cols.next()?, cols.next()?, cols.next()?);
            // A package whose trigger has still to run is installed: adding an extension leaves the
            // PHP-FPM package so until the change ends.
            matches!(
                status.trim(),
                "installed" | "triggers-awaited" | "triggers-pending"
            )
            .then(|| (name.to_owned(), version.to_owned()))
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Simulation {
    pub install: Vec<(String, Option<String>)>,
    pub upgrade: Vec<(String, Option<String>)>,
    pub remove: Vec<String>,
}

/// Parses `apt-get -s` output: `Inst name [old] (new ...)` and `Remv name [old]`.
fn parse_apt_simulation(stdout: &str) -> Simulation {
    let mut sim = Simulation::default();
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("Inst ") {
            let name = rest.split_whitespace().next().unwrap_or("").to_owned();
            let to = rest
                .split_once('(')
                .and_then(|(_, v)| v.split_whitespace().next())
                .map(str::to_owned);
            if rest
                .split_whitespace()
                .nth(1)
                .is_some_and(|w| w.starts_with('['))
            {
                sim.upgrade.push((name, to));
            } else {
                sim.install.push((name, to));
            }
        } else if let Some(rest) = line.strip_prefix("Remv ") {
            sim.remove
                .push(rest.split_whitespace().next().unwrap_or("").to_owned());
        }
    }
    sim
}

/// The packages apt installed for `names` alone, which nothing needs once these are gone. dnf
/// removes them itself.
async fn brought_by(
    executor: &LinuxHostExecutor,
    family: OsFamily,
    names: &[String],
) -> Result<BTreeSet<String>> {
    if family != OsFamily::Debian {
        return Ok(BTreeSet::new());
    }
    let simulated = async |prefix: &[&str], names: &[String]| {
        let res = executor.run_command(&with_names(prefix, names)).await?;
        Ok::<String, xpanel_core::XpanelError>(res.stdout)
    };
    let auto = [
        "/usr/bin/apt-get",
        "-s",
        "-q",
        "--auto-remove",
        "remove",
        "--",
    ];
    Ok(newly_unneeded(
        &simulated(&["/usr/bin/apt-get", "-s", "-q", "autoremove"], &[]).await?,
        &simulated(&["/usr/bin/apt-get", "-s", "-q", "remove", "--"], names).await?,
        &simulated(&auto, names).await?,
    ))
}

/// Of what apt would remove as unneeded with a removal, the packages that were needed `before`
/// and that the removal `alone` does not take.
fn newly_unneeded(before: &str, alone: &str, with_unneeded: &str) -> BTreeSet<String> {
    let removed = |out: &str| BTreeSet::from_iter(parse_apt_simulation(out).remove);
    let more = &removed(with_unneeded) - &removed(before);
    &more - &removed(alone)
}

/// The package manager's own view of the change. Debian simulates the exact transaction;
/// RHEL removal is checked with `rpm -e --test`, which refuses when another package needs it.
pub(crate) async fn simulate(
    executor: &LinuxHostExecutor,
    family: OsFamily,
    install: bool,
    names: &[String],
) -> std::result::Result<Simulation, String> {
    match family {
        OsFamily::Debian => {
            let prefix: &[&str] = if install {
                &[
                    "/usr/bin/apt-get",
                    "-s",
                    "-q",
                    "install",
                    "--no-install-recommends",
                    "--",
                ]
            } else {
                &["/usr/bin/apt-get", "-s", "-q", "remove", "--"]
            };
            let res = executor
                .run_command(&with_names(prefix, names))
                .await
                .map_err(|e| e.message)?;
            if !res.ok {
                return Err(last_line(&res.stderr));
            }
            Ok(parse_apt_simulation(&res.stdout))
        }
        OsFamily::Rhel if install => {
            let missing = not_offered(executor, names).await;
            if !missing.is_empty() {
                return Err(format!(
                    "no package source of this server offers {}",
                    missing.join(", ")
                ));
            }
            Ok(Simulation {
                install: names.iter().map(|n| (n.clone(), None)).collect(),
                ..Simulation::default()
            })
        }
        OsFamily::Rhel => {
            let res = executor
                .run_command(&with_names(&["/usr/bin/rpm", "-e", "--test", "--"], names))
                .await
                .map_err(|e| e.message)?;
            if !res.ok {
                return Err(last_line(&res.stderr));
            }
            Ok(Simulation {
                remove: names.to_vec(),
                ..Simulation::default()
            })
        }
    }
}

/// The packages this server neither has nor finds in a package source. When dnf does not answer
/// within the time a preview has, the installation itself gives the answer.
async fn not_offered(executor: &LinuxHostExecutor, names: &[String]) -> Vec<String> {
    let query = [
        "/usr/bin/dnf",
        "-q",
        SOURCE_AWAY,
        "repoquery",
        "--queryformat",
        "%{name} ",
        "--",
    ];
    let quick = LinuxHostExecutor::with_limits(15_000, MAX_OFFERED_BYTES);
    let (Ok(offered), Ok(installed)) = (
        quick.run_command(&with_names(&query, names)).await,
        installed_packages(executor, OsFamily::Rhel).await,
    ) else {
        return Vec::new();
    };
    if !offered.ok {
        return Vec::new();
    }
    missing(names, &offered.stdout, &installed)
}

const MAX_OFFERED_BYTES: usize = 256 * 1024;

fn missing(names: &[String], offered: &str, installed: &BTreeMap<String, String>) -> Vec<String> {
    let offered: BTreeSet<&str> = offered.split_whitespace().collect();
    names
        .iter()
        .filter(|n| !offered.contains(n.as_str()) && !installed.contains_key(*n))
        .cloned()
        .collect()
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("the package manager refused the change")
        .to_owned()
}

pub(crate) fn profile(state: &AgentAppState) -> Result<XpanelOsProfile> {
    profile_for_supported_os(&state.os)
}

pub(crate) fn family_name(family: OsFamily) -> &'static str {
    match family {
        OsFamily::Debian => "debian",
        OsFamily::Rhel => "rhel",
    }
}

fn expected_revision(body: &Value) -> Result<&str> {
    body.get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the observed revision is required"))
}

fn stale(current: &str) -> xpanel_core::XpanelError {
    crate::error::xpanel_err_detail(
        ErrorCode::Conflict,
        "the installed packages changed since they were reviewed",
        &[("currentRevision", json!(current))],
    )
}

fn sim_rows(list: &[(String, Option<String>)], installed: &BTreeMap<String, String>) -> Vec<Value> {
    list.iter()
        .map(|(n, to)| json!({ "name": n, "from": installed.get(n), "to": to }))
        .collect()
}

// --- Catalog -----------------------------------------------------------------------------------

struct Component {
    id: &'static str,
    page: &'static str,
    category: &'static str,
    name: &'static str,
    description: &'static str,
    debian: &'static [&'static str],
    rhel: Option<&'static [&'static str]>,
    memory_mb: u32,
    disk_mb: u32,
    services: &'static [&'static str],
    requires: &'static [&'static str],
}

macro_rules! component {
    ($id:expr, $page:expr, $cat:expr, $name:expr, $desc:expr, $deb:expr, $rhel:expr, $mem:expr, $disk:expr) => {
        component!(
            $id,
            $page,
            $cat,
            $name,
            $desc,
            $deb,
            $rhel,
            $mem,
            $disk,
            &[],
            &[]
        )
    };
    ($id:expr, $page:expr, $cat:expr, $name:expr, $desc:expr, $deb:expr, $rhel:expr, $mem:expr, $disk:expr, $svc:expr, $req:expr) => {
        Component {
            id: $id,
            page: $page,
            category: $cat,
            name: $name,
            description: $desc,
            debian: $deb,
            rhel: $rhel,
            memory_mb: $mem,
            disk_mb: $disk,
            services: $svc,
            requires: $req,
        }
    };
}

/// The catalog entry whose package the running nginx configuration loads.
const MODSECURITY: &str = "modsecurity";
const RABBITMQ: &str = "rabbitmq-server";
const PODMAN: &str = "podman";
const RSPAMD: &str = "rspamd";
/// The services a server can be installed without: `(entry, packages, option of the installer)`. They
/// become part of the panel's own stack, so nothing takes them off again.
const SERVICES: [(&str, &[PackageRole], &str); 2] = [
    (
        "mail",
        &[
            PackageRole::Postfix,
            PackageRole::Opendkim,
            PackageRole::Dovecot,
        ],
        "--add-service=mail",
    ),
    ("ftp", &[PackageRole::Ftp], "--add-service=ftp"),
];

fn service(id: &str) -> Option<&'static (&'static str, &'static [PackageRole], &'static str)> {
    SERVICES.iter().find(|(name, ..)| *name == id)
}

const MODSECURITY_IN_USE: &str =
    "nginx uses ModSecurity now; turn it off on the firewall page, then remove it";

/// The shipped reviewed catalog: distribution repository names only, never caller input. A name
/// that describes rather than names a product is a `msgid`, served in the reader's language.
const CATALOG: &[Component] = &[
    // The packages of both come from the system's profile (`SERVICES`).
    component!(
        "mail",
        "catalog",
        "server",
        msgid("Mail service"),
        "Mailboxes, sending and receiving: Postfix, Dovecot and OpenDKIM.",
        &[],
        None,
        120,
        60,
        &["postfix.service", "dovecot.service", "opendkim.service"],
        &[]
    ),
    component!(
        "ftp",
        "catalog",
        "server",
        msgid("FTP service"),
        "File transfer accounts: Pure-FTPd.",
        &[],
        None,
        10,
        2,
        &["pure-ftpd.service"],
        &[]
    ),
    component!(
        "memcached",
        "catalog",
        "cache",
        "Memcached",
        "In-memory key-value cache server for application sessions and objects.",
        &["memcached"],
        Some(&["memcached"]),
        64,
        1,
        &["memcached.service"],
        &[]
    ),
    component!(
        "imagemagick",
        "catalog",
        "media",
        "ImageMagick",
        "Command-line image conversion and resizing tools.",
        &["imagemagick"],
        Some(&["ImageMagick"]),
        0,
        30
    ),
    component!(
        "ffmpeg",
        "catalog",
        "media",
        "FFmpeg",
        "Audio and video conversion toolkit.",
        &["ffmpeg"],
        None,
        0,
        80
    ),
    component!(
        "ghostscript",
        "catalog",
        "media",
        "Ghostscript",
        "PostScript and PDF interpreter used for document thumbnails.",
        &["ghostscript"],
        Some(&["ghostscript"]),
        0,
        40
    ),
    component!(
        "fail2ban",
        "catalog",
        "security",
        "Fail2ban",
        "Log-driven ban service for repeated failed sign-ins.",
        &["fail2ban"],
        Some(&["fail2ban-server"]),
        40,
        10,
        &["fail2ban.service"],
        &[]
    ),
    component!(
        "clamav",
        "catalog",
        "security",
        "ClamAV",
        "Antivirus scanner with signature updates. A scan can use about 1 GB of memory.",
        &["clamav"],
        Some(&["clamav", "clamav-freshclam"]),
        1000,
        400,
        &["clamav-freshclam.service"],
        &[]
    ),
    // No supported Enterprise Linux release packages it, nor does EPEL.
    component!(
        RSPAMD,
        "catalog",
        "security",
        "Rspamd",
        "Spam filter for incoming mail: it marks spam, delays unknown senders and learns from Junk. It works with the mail server at once.",
        &["rspamd"],
        None,
        180,
        160,
        &["rspamd.service"],
        &[]
    ),
    component!(
        MODSECURITY,
        "catalog",
        "security",
        "ModSecurity",
        "Web application firewall engine for nginx. It starts in detection mode; rule sets load from the firewall page.",
        // Named by the system profile's ModSecurity role (`catalog_rows`).
        &[],
        None,
        100,
        10
    ),
    component!(
        "git",
        "catalog",
        "developer",
        "Git",
        "Distributed version control client.",
        &["git"],
        Some(&["git"]),
        0,
        40
    ),
    component!(
        "composer",
        "catalog",
        "developer",
        "Composer",
        "PHP dependency manager from the distribution repository.",
        &["composer"],
        Some(&["composer"]),
        0,
        20
    ),
    component!(
        "sqlite",
        "catalog",
        "developer",
        msgid("SQLite CLI"),
        "Command-line shell for SQLite databases.",
        &["sqlite3"],
        Some(&["sqlite"]),
        0,
        2
    ),
    component!(
        "zip-tools",
        "catalog",
        "utilities",
        msgid("Zip and Unzip"),
        "Create and extract zip archives.",
        &["zip", "unzip"],
        Some(&["zip", "unzip"]),
        0,
        2
    ),
    component!(
        "python-pillow",
        "catalog",
        "media",
        "Python Pillow",
        "Image library behind the account Images tool.",
        &["python3-pil"],
        Some(&["python3-pillow"]),
        0,
        15
    ),
    component!(
        "cpanminus",
        "catalog",
        "developer",
        "cpanminus",
        "CPAN client and make, behind the account Perl Modules tool.",
        &["cpanminus", "make"],
        Some(&["perl-App-cpanminus", "make"]),
        0,
        5
    ),
    component!(
        "diagnostics",
        "catalog",
        "utilities",
        msgid("Diagnostic tools"),
        "htop, strace, lsof, tcpdump, mtr, iotop and ncdu.",
        &[
            "htop", "strace", "lsof", "tcpdump", "mtr-tiny", "iotop", "ncdu"
        ],
        Some(&["htop", "strace", "lsof", "tcpdump", "mtr", "iotop", "ncdu"]),
        0,
        11
    ),
    component!(
        "phpmyadmin",
        "catalog",
        "developer",
        "phpMyAdmin",
        "Web client for MariaDB. Its access is set on the phpMyAdmin page.",
        &["phpmyadmin"],
        Some(&["phpMyAdmin"]),
        30,
        60
    ),
    component!(
        "supervisor",
        "catalog",
        "utilities",
        "Supervisor",
        "Process control system for long-running application workers.",
        &["supervisor"],
        Some(&["supervisor"]),
        30,
        5,
        &["supervisor.service"],
        &[]
    ),
    component!(
        "nfs-server",
        "catalog",
        "utilities",
        msgid("NFS server"),
        "Kernel NFS server for the shares on the file sharing page.",
        &["nfs-kernel-server"],
        Some(&["nfs-utils"]),
        10,
        10,
        &["nfs-server.service"],
        &[]
    ),
    component!(
        "rabbitmq",
        "catalog",
        "utilities",
        "RabbitMQ",
        "Message broker for application queues. The distribution package includes its Erlang runtime.",
        &["rabbitmq-server"],
        None,
        150,
        60,
        &["rabbitmq-server.service"],
        &[]
    ),
    component!(
        "podman",
        "catalog",
        "developer",
        "Podman",
        "Daemonless container engine that can also run rootless containers.",
        // Rootless containers map ids through newuidmap and reach the network through
        // slirp4netns, and `--init` runs catatonit as each container's PID 1; EL ships newuidmap
        // in shadow-utils and podman requires its network helper and catatonit.
        &["podman", "uidmap", "slirp4netns", "catatonit"],
        Some(&["podman"]),
        0,
        120
    ),
    component!(
        "nodejs",
        "runtime",
        "nodejs",
        "Node.js",
        "Distribution Node.js runtime. The version is the one your repositories provide.",
        &["nodejs"],
        Some(&["nodejs"]),
        0,
        60
    ),
    component!(
        "npm",
        "runtime",
        "nodejs",
        "npm",
        "Node.js package manager from the distribution repository.",
        &["npm"],
        Some(&["npm"]),
        0,
        150,
        &[],
        &["nodejs"]
    ),
    component!(
        "python311",
        "runtime",
        "python",
        "Python 3.11",
        "A second interpreter from the distribution repository, for named environments.",
        &["python3.11", "python3.11-venv"],
        Some(&["python3.11"]),
        0,
        60
    ),
    component!(
        "python312",
        "runtime",
        "python",
        "Python 3.12",
        "A second interpreter from the distribution repository, for named environments.",
        &["python3.12", "python3.12-venv"],
        Some(&["python3.12"]),
        0,
        60
    ),
    component!(
        "python313",
        "runtime",
        "python",
        "Python 3.13",
        "A second interpreter from the distribution repository, for named environments.",
        &["python3.13", "python3.13-venv"],
        Some(&["python3.13"]),
        0,
        60
    ),
    component!(
        "python3-pip",
        "runtime",
        "python",
        msgid("pip for Python 3"),
        "Python package installer for the system Python 3.",
        &["python3-pip"],
        Some(&["python3-pip"]),
        0,
        20
    ),
    component!(
        "python3-venv",
        "runtime",
        "python",
        msgid("Python 3 venv"),
        "Virtual environment support. RHEL-family Python 3 includes venv already.",
        &["python3-venv"],
        None,
        0,
        5
    ),
    component!(
        "python3-dev",
        "runtime",
        "python",
        msgid("Python 3 headers"),
        "Headers for building native Python extensions.",
        &["python3-dev"],
        Some(&["python3-devel"]),
        0,
        30
    ),
    component!(
        "golang",
        "runtime",
        "go",
        "Go",
        "Distribution Go toolchain.",
        &["golang-go"],
        Some(&["golang"]),
        0,
        400
    ),
    component!(
        "openjdk-17",
        "runtime",
        "java",
        msgid("OpenJDK 17 runtime"),
        "Headless Java 17 runtime.",
        &["openjdk-17-jre-headless"],
        Some(&["java-17-openjdk-headless"]),
        0,
        200
    ),
    component!(
        "openjdk-21",
        "runtime",
        "java",
        msgid("OpenJDK 21 runtime"),
        "Headless Java 21 runtime.",
        &["openjdk-21-jre-headless"],
        Some(&["java-21-openjdk-headless"]),
        0,
        210
    ),
    component!(
        "perl-dbi",
        "module",
        "perl",
        "Perl DBI",
        "Perl database interface.",
        &["libdbi-perl"],
        Some(&["perl-DBI"]),
        0,
        3
    ),
    component!(
        "perl-dbd-mariadb",
        "module",
        "perl",
        "Perl DBD::MariaDB",
        "MariaDB driver for Perl DBI.",
        &["libdbd-mariadb-perl"],
        None,
        0,
        2,
        &[],
        &["perl-dbi"]
    ),
    component!(
        "perl-libwww",
        "module",
        "perl",
        "Perl LWP",
        "Perl web client library.",
        &["libwww-perl"],
        Some(&["perl-libwww-perl"]),
        0,
        3
    ),
    component!(
        "perl-json",
        "module",
        "perl",
        "Perl JSON",
        "JSON encoder and decoder for Perl.",
        &["libjson-perl"],
        Some(&["perl-JSON"]),
        0,
        1
    ),
    component!(
        "perl-net-ssleay",
        "module",
        "perl",
        "Perl Net::SSLeay",
        "OpenSSL bindings for Perl.",
        &["libnet-ssleay-perl"],
        Some(&["perl-Net-SSLeay"]),
        0,
        2
    ),
];

/// PHP extension packages offered per installed version: (key, name, description, debian, rhel).
const PHP_MODULES: &[(&str, &str, &str, &str, Option<&str>)] = &[
    (
        "redis",
        "redis",
        "PHP client extension for Redis.",
        "redis",
        None,
    ),
    (
        "imagick",
        "imagick",
        "ImageMagick bindings for PHP.",
        "imagick",
        None,
    ),
    (
        "memcached",
        "memcached",
        "PHP client extension for Memcached.",
        "memcached",
        Some("pecl-memcached"),
    ),
    (
        "apcu",
        "APCu",
        "In-process user data cache for PHP.",
        "apcu",
        Some("pecl-apcu"),
    ),
    (
        "igbinary",
        "igbinary",
        "Compact binary serializer for PHP.",
        "igbinary",
        Some("pecl-igbinary"),
    ),
    (
        "ldap",
        "LDAP",
        "LDAP directory functions for PHP.",
        "ldap",
        Some("ldap"),
    ),
    (
        "pgsql",
        "PostgreSQL",
        "PostgreSQL drivers for PHP.",
        "pgsql",
        Some("pgsql"),
    ),
    (
        "gmp",
        "GMP",
        "Arbitrary-precision arithmetic for PHP.",
        "gmp",
        Some("gmp"),
    ),
];

/// The base system that runs the panel; never removed from here.
const SYSTEM_PROTECTED: &[&str] = &[
    "apt",
    "dpkg",
    "libc6",
    "systemd",
    "systemd-sysv",
    "init",
    "bash",
    "coreutils",
    "util-linux",
    "login",
    "passwd",
    "sudo",
    "openssl",
    "python3",
    "nginx-common",
    "nginx-core",
    "apache2-bin",
    "mariadb-server-core",
    "mariadb-client",
    "mariadb-common",
    "postgresql-common",
    "dnf",
    "rpm",
    "glibc",
    "shadow-utils",
    "pam",
    "nginx-filesystem",
    "httpd-core",
    "httpd-filesystem",
    "mariadb",
    "postgresql",
];

/// Every package the panel's own stack is built from on this OS, plus the base system. The web
/// application firewall engine is an extra the operator may take off again.
fn protected(profile: &XpanelOsProfile) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = SYSTEM_PROTECTED.iter().map(|s| (*s).to_owned()).collect();
    let own = profile.packages.iter();
    let own = own.filter(|(role, _)| **role != PackageRole::Modsecurity);
    names.extend(own.flat_map(|(_, packages)| packages.clone()));
    names.extend(profile.bootstrap_packages.iter().cloned());
    names.insert(profile.php_source_package().to_owned());
    for v in SUPPORTED_PHP_VERSIONS {
        names.extend(profile.php_packages(v).unwrap_or_default());
        names.extend(profile.lsphp_packages(v).unwrap_or_default());
    }
    names
}

struct Row {
    id: String,
    page: &'static str,
    category: &'static str,
    name: String,
    description: &'static str,
    php_version: Option<String>,
    packages: Option<Vec<String>>,
    memory_mb: u32,
    disk_mb: u32,
    services: &'static [&'static str],
    requires: &'static [&'static str],
}

/// The package of one program of a PHP version, such as `fpm` or `cli`.
fn php_program_package(family: OsFamily, version: &str, program: &str) -> String {
    match family {
        OsFamily::Debian => format!("php{version}-{program}"),
        OsFamily::Rhel => format!("php{}-php-{program}", version.replace('.', "")),
    }
}

pub(crate) fn installed_php_versions(
    installed: &BTreeMap<String, String>,
    family: OsFamily,
) -> Vec<String> {
    SUPPORTED_PHP_VERSIONS
        .iter()
        .filter(|v| installed.contains_key(&php_program_package(family, v, "fpm")))
        .map(|v| (*v).to_owned())
        .collect()
}

fn catalog_rows(profile: &XpanelOsProfile, php_versions: &[String]) -> Vec<Row> {
    let family = profile.family;
    let mut rows: Vec<Row> = CATALOG
        .iter()
        .map(|c| Row {
            id: c.id.to_owned(),
            page: c.page,
            category: c.category,
            name: c.name.to_owned(),
            description: c.description,
            php_version: None,
            // A system whose archive builds no nginx connector has no ModSecurity role: not offered.
            packages: if let Some((_, roles, _)) = service(c.id) {
                let names = roles.iter().flat_map(|role| profile.role_packages(*role));
                Some(names.cloned().collect())
            } else if c.id == MODSECURITY {
                Some(profile.role_packages(PackageRole::Modsecurity).to_vec())
                    .filter(|names| !names.is_empty())
            } else {
                match family {
                    OsFamily::Debian => Some(owned(c.debian)),
                    OsFamily::Rhel => c.rhel.map(owned),
                }
            },
            memory_mb: c.memory_mb,
            disk_mb: c.disk_mb,
            services: c.services,
            requires: c.requires,
        })
        .collect();
    // No package source has a module for the version this server builds itself.
    for v in php_versions.iter().filter(|v| *v != PHP_FROM_SOURCE) {
        let compact = v.replace('.', "");
        for (key, name, description, debian, rhel) in PHP_MODULES {
            rows.push(Row {
                id: format!("php{compact}-{key}"),
                page: "module",
                category: "php",
                name: format!("PHP {v} {name}"),
                description,
                php_version: Some(v.clone()),
                packages: match family {
                    OsFamily::Debian => Some(vec![format!("php{v}-{debian}")]),
                    OsFamily::Rhel => rhel.map(|r| vec![format!("php{compact}-php-{r}")]),
                },
                memory_mb: 1,
                disk_mb: 2,
                services: &[],
                requires: &[],
            });
        }
    }
    rows
}

fn row_view(row: &Row, installed: Option<&BTreeMap<String, String>>) -> Value {
    let present: Vec<Value> = row
        .packages
        .iter()
        .flatten()
        .filter_map(|p| {
            installed?
                .get(p)
                .map(|v| json!({ "name": p, "versions": [v] }))
        })
        .collect();
    let count = row.packages.as_ref().map_or(0, Vec::len);
    let state = match (&row.packages, present.len()) {
        _ if installed.is_none() => "unavailable",
        (None, _) => "unavailable",
        (_, 0) => "absent",
        (_, n) if n == count => "installed",
        // The installer adds what is missing of a service as a whole.
        _ if service(&row.id).is_some() => "absent",
        _ => "partial",
    };
    json!({
        "id": row.id, "page": row.page, "category": row.category, "name": row.name,
        "description": row.description, "phpVersion": row.php_version,
        "packages": row.packages.clone().unwrap_or_default(), "state": state,
        "permanent": service(&row.id).is_some(), "needsReview": state == "partial", "installed": present, "candidates": Value::Null,
        "services": row.services, "requires": row.requires, "conflicts": [], "requiredBy": [],
        "estimate": { "memoryMb": row.memory_mb, "diskMb": row.disk_mb },
    })
}

pub(crate) fn packages_revision(family: OsFamily, installed: &BTreeMap<String, String>) -> String {
    sha256_hex(format!("packages:{}:{}", family_name(family), json!(installed)).as_bytes())
}

fn center_components(
    profile: &XpanelOsProfile,
    page: Option<&str>,
    installed: Option<&BTreeMap<String, String>>,
    php: &[String],
    active: &HashMap<String, Value>,
) -> Vec<Value> {
    // The manager can temporarily lock inventory while its job is running.
    // Keep that job visible, even if its runtime is no longer detected.
    let versions = if active.is_empty() {
        php.to_vec()
    } else {
        owned(SUPPORTED_PHP_VERSIONS)
    };
    catalog_rows(profile, &versions)
        .iter()
        .filter(|r| page.is_none_or(|p| p.is_empty() || r.page == p))
        .filter(|r| {
            active.contains_key(&r.id)
                || (installed.is_some() && r.php_version.as_ref().is_none_or(|v| php.contains(v)))
        })
        .map(|r| {
            let mut row = row_view(r, installed);
            row["activeJob"] = active.get(&r.id).cloned().unwrap_or(Value::Null);
            row
        })
        .collect()
}

/// `GET /host/software-center?page=` and `GET /host/software/distro-packages?page=`.
pub async fn center_view(state: &AgentAppState, page: Option<&str>) -> Result<Value> {
    let family = state.os.family;
    let observed_at = now_iso_millis_utc();
    let inventory = installed_packages(&state.executor, family).await;
    let active = state.jobs.active_packages();
    let installed = inventory.as_ref().ok();
    let php = installed
        .map(|i| installed_php_versions(i, family))
        .unwrap_or_default();
    let components = center_components(&profile(state)?, page, installed, &php, &active);
    Ok(json!({
        "state": if installed.is_some() { "read" } else { "unavailable" },
        "page": page.unwrap_or("catalog"), "observedAt": observed_at,
        "reason": inventory.as_ref().err().map(|e| &e.message), "family": family_name(family),
        "revision": installed.map(|i| packages_revision(family, i)), "phpVersions": php,
        "components": components, "actions": { "manage": installed.is_some(), "cancel": !active.is_empty() },
    }))
}

struct CenterChange {
    action: &'static str,
    ids: Vec<String>,
    names: Vec<String>,
    estimate: (u32, u32),
}

fn read_change(body: &Value, profile: &XpanelOsProfile, php: &[String]) -> Result<CenterChange> {
    let family = profile.family;
    let action = match body.get("action").and_then(Value::as_str) {
        Some("install") => "install",
        Some("remove") => "remove",
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "action must be install or remove",
            ));
        }
    };
    let ids: Vec<String> = serde_json::from_value(body["componentIds"].clone()).unwrap_or_default();
    if ids.is_empty() || ids.len() > 16 || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "choose 1 to 16 different components",
        ));
    }
    let rows = catalog_rows(profile, php);
    let mut names = Vec::new();
    let mut estimate = (0, 0);
    for id in &ids {
        let row = rows
            .iter()
            .find(|r| &r.id == id)
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, format!("unknown component {id}")))?;
        let pkgs = row.packages.clone().ok_or_else(|| {
            host_gated(format!(
                "{} has no reviewed package for this system",
                row.name
            ))
        })?;
        estimate = (estimate.0 + row.memory_mb, estimate.1 + row.disk_mb);
        names.extend(pkgs);
    }
    names.sort();
    names.dedup();
    if names.iter().any(|n| !valid_package_name(family, n)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid package name in the catalog",
        ));
    }
    // A package can only narrow a single catalog component. Keep the names from the
    // catalog as command arguments, including when a caller sends a reordered subset.
    if let Some(selected) = body.get("packageNames") {
        let selection = selected
            .as_array()
            .filter(|a| ids.len() == 1 && !a.is_empty());
        names.retain(|name| selection.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name))));
        if selection.is_none_or(|a| a.len() != names.len()) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "select different packages from a single component",
            ));
        }
    }
    Ok(CenterChange {
        action,
        ids,
        names,
        estimate,
    })
}

struct CenterPreview {
    view: Value,
    names: Vec<String>,
    action: &'static str,
    extras_fingerprint: Option<String>,
}

async fn center_preview_inner(state: &AgentAppState, body: &Value) -> Result<CenterPreview> {
    let family = state.os.family;
    let expected = expected_revision(body)?;
    let installed = installed_packages(&state.executor, family).await?;
    let revision = packages_revision(family, &installed);
    if revision != expected {
        return Err(stale(&revision));
    }
    let php = installed_php_versions(&installed, family);
    let os = profile(state)?;
    let change = read_change(body, &os, &php)?;
    let protected = protected(&os);
    let mut names = change.names.clone();
    if change.action == "remove" {
        // A package another component of the centre offers stays: it may be in use on its own.
        let offered: BTreeSet<String> = catalog_rows(&os, &php)
            .into_iter()
            .flat_map(|row| row.packages.unwrap_or_default())
            .collect();
        let brought = brought_by(&state.executor, family, &names).await?;
        names.extend(brought.into_iter().filter(|n| {
            valid_package_name(family, n) && !protected.contains(n) && !offered.contains(n)
        }));
    }
    let mut blockers = Vec::new();
    if change.action == "remove" {
        for n in &change.names {
            if protected.contains(n) {
                blockers.push(format!("{n} is part of the panel's own stack"));
            }
        }
        // nginx would not start again: its configuration still names the module's directives.
        let nginx = std::fs::read_to_string(format!("{}/nginx.conf", os.paths.nginx_root));
        if change.ids.iter().any(|id| id == MODSECURITY)
            && nginx.is_ok_and(|text| crate::waf::nginx_uses_rules(&text))
        {
            blockers.push(MODSECURITY_IN_USE.to_owned());
        }
    }
    let (sim, reason) = if blockers.is_empty() {
        match simulate(&state.executor, family, change.action == "install", &names).await {
            Ok(sim) => (sim, None),
            Err(why) => (Simulation::default(), Some(why)),
        }
    } else {
        (Simulation::default(), Some("protected-package".to_owned()))
    };
    let own: BTreeSet<&String> = change.names.iter().collect();
    let extras: Vec<String> = sim
        .remove
        .iter()
        .filter(|n| !own.contains(&n.split(':').next().unwrap_or(n).to_owned()))
        .cloned()
        .collect();
    for n in &sim.remove {
        if protected.contains(n.split(':').next().unwrap_or(n))
            && !blockers.iter().any(|b| b.starts_with(n.as_str()))
        {
            blockers.push(format!("{n} is part of the panel's own stack"));
        }
    }
    let extras_fingerprint = (!extras.is_empty()).then(|| {
        sha256_hex(
            json!([revision, change.action, change.ids, change.names, extras])
                .to_string()
                .as_bytes(),
        )
    });
    let state_s = if reason.is_some() || !blockers.is_empty() {
        "refused"
    } else {
        "ready"
    };
    let removed: Vec<Value> = sim
        .remove
        .iter()
        .map(|n| json!({ "name": n, "from": installed.get(n), "to": Value::Null }))
        .collect();
    let view = json!({
        "state": state_s,
        "reason": reason.or_else(|| (!blockers.is_empty()).then(|| "protected-package".to_owned())),
        "message": blockers.iter().any(|b| b == MODSECURITY_IN_USE).then_some(MODSECURITY_IN_USE),
        "blockers": blockers, "action": change.action, "revision": revision,
        "componentIds": change.ids, "packageNames": change.names,
        "packages": { "install": sim_rows(&sim.install, &installed), "upgrade": sim_rows(&sim.upgrade, &installed), "remove": removed },
        "extraRemovals": extras, "extraRemovalsFingerprint": extras_fingerprint,
        "estimate": { "memoryMb": change.estimate.0, "diskMb": change.estimate.1 },
    });
    Ok(CenterPreview {
        view,
        names,
        action: change.action,
        extras_fingerprint,
    })
}

pub async fn center_preview(state: &AgentAppState, body: &Value) -> Result<Value> {
    Ok(json!({ "preview": center_preview_inner(state, body).await?.view }))
}

fn center_argv(family: OsFamily, install: bool, names: &[String]) -> Vec<String> {
    let mut argv = if install {
        install_argv(family, names)
    } else {
        remove_argv(family, names)
    };
    match family {
        OsFamily::Debian => {
            argv.splice(1..1, owned(&["-o", "APT::Status-Fd=1"]));
        }
        OsFamily::Rhel => argv.retain(|arg| arg != "-q"),
    }
    argv
}

/// The package change, then for each PHP version whose modules it changes a test and a reload of
/// the account pools: a pool reads its modules when it starts.
fn center_steps(
    profile: &XpanelOsProfile,
    install: bool,
    ids: &[String],
    names: &[String],
) -> Result<Vec<JobStep>> {
    let (id, title) = if install {
        (
            "install-packages",
            StoredMessage::new("Install the packages", json!({})),
        )
    } else {
        (
            "remove-packages",
            StoredMessage::new("Remove the packages", json!({})),
        )
    };
    // A service comes with the settings and open ports a new server gets, from the one place that has them.
    let (services, plain): (Vec<_>, Vec<_>) = ids.iter().partition(|id| service(id).is_some());
    let mut steps = Vec::new();
    if !plain.is_empty() {
        let argv = center_argv(profile.family, install, names);
        steps.push(JobStep::new(id, title, argv, 1800).with_env(PACKAGE_ENV));
    }
    for (name, _, option) in services.iter().filter_map(|id| service(id)) {
        steps.push(JobStep::new(
            &format!("add-{name}"),
            StoredMessage::new("Install the packages", json!({})),
            owned(&["/bin/bash", INSTALLER, option]),
            1800,
        ));
    }
    if !install && ids.iter().any(|id| id == PODMAN) {
        let systemctl = |id, title, verb, units| {
            JobStep::new(
                id,
                StoredMessage::new(title, json!({})),
                owned(&["/usr/bin/systemctl", verb, "--", units]),
                120,
            )
        };
        // A finished image clean-up keeps its unit, and Podman's holder process with it.
        steps.insert(
            0,
            systemctl(
                "stop-image-cleanups",
                "Stop the image clean-ups of the accounts",
                "stop",
                "xpanel-podclean-*.service",
            ),
        );
        steps.push(systemctl(
            "forget-failed-units",
            "Clear the failed state of the removed services",
            "reset-failed",
            "podman*",
        ));
    }
    for version in SUPPORTED_PHP_VERSIONS {
        let module = format!("php{}-", version.replace('.', ""));
        if ids.iter().any(|id| id.starts_with(&module)) {
            steps.push(fpm_test_step("test-config", profile, version)?);
            steps.push(pool_reload_step(version));
        }
    }
    Ok(steps)
}

/// Queues the reviewed package change; extra removals the simulation found need their
/// fingerprint acknowledged.
pub async fn center_apply(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let preview = center_preview_inner(state, body).await?;
    if preview.view["state"] != "ready" {
        return Err(crate::error::xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the reviewed package change can no longer be applied",
            &[("reason", preview.view["reason"].clone())],
        ));
    }
    if let Some(fp) = &preview.extras_fingerprint
        && body.get("acceptExtraRemovals").and_then(Value::as_str) != Some(fp.as_str())
    {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the change removes other packages; review and accept them first",
        ));
    }
    let family = state.os.family;
    let want_installed = preview.action == "install";
    let names = preview.names;
    let ids: Vec<String> =
        serde_json::from_value(preview.view["componentIds"].clone()).unwrap_or_default();
    let steps = center_steps(&profile(state)?, want_installed, &ids, &names)?;
    // One that runs already keeps its listeners: other servers may use them.
    if want_installed
        && names.iter().any(|n| n == RABBITMQ)
        && !installed_packages(&state.executor, family)
            .await?
            .contains_key(RABBITMQ)
    {
        crate::host_php_software::keep_rabbitmq_local(&state.executor).await?;
    }
    let executor = state.executor.clone();
    let edge = want_installed && ids.iter().any(|id| id == MODSECURITY);
    let settings = names.iter().any(|n| n == RSPAMD) || ids.iter().any(|id| service(id).is_some());
    let after = (state.clone(), actor.to_owned());
    let plan = JobPlan {
        kind: format!("packages.{}", preview.action),
        summary: StoredMessage::new(
            "{action, select, install {Install {packages}} other {Remove {packages}}}",
            json!({ "action": preview.action, "packages": names.join(" ") }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(family), "packages": names, "componentIds": preview.view["componentIds"] }),
        steps,
        on_failure: configure_unpacked(family),
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let seen = verify_packages(&executor, family, &names, want_installed).await?;
                let (state, actor) = after;
                if edge {
                    crate::waf_vendors::start_engine(&state, &actor).await?;
                }
                if settings {
                    crate::mail_policy::follow_filter(&state, &actor).await?;
                }
                Ok(seen)
            })
        })),
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": job, "preview": preview.view }))
}

pub(crate) async fn verify_packages(
    executor: &Arc<LinuxHostExecutor>,
    family: OsFamily,
    names: &[String],
    want_installed: bool,
) -> std::result::Result<Value, String> {
    let installed = installed_packages(executor, family)
        .await
        .map_err(|e| e.message)?;
    let wrong: Vec<&String> = names
        .iter()
        .filter(|n| installed.contains_key(*n) != want_installed)
        .collect();
    if wrong.is_empty() {
        Ok(json!({ "packages": names, "installed": want_installed }))
    } else {
        Err(format!(
            "{} still {}",
            wrong
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            if want_installed {
                "missing"
            } else {
                "installed"
            }
        ))
    }
}

// --- PHP versions ------------------------------------------------------------------------------

/// The packages of one PHP version. None without its FPM or CLI program: packages of other
/// versions bring shared ones such as `php8.4-common` along, which make no version.
fn php_own_packages(
    installed: &BTreeMap<String, String>,
    family: OsFamily,
    version: &str,
) -> Vec<String> {
    if !["fpm", "cli"]
        .iter()
        .any(|p| installed.contains_key(&php_program_package(family, version, p)))
    {
        return Vec::new();
    }
    let compact = version.replace('.', "");
    installed
        .keys()
        .filter(|n| match family {
            OsFamily::Debian => {
                *n == &format!("php{version}") || n.starts_with(&format!("php{version}-"))
            }
            OsFamily::Rhel => n.starts_with(&format!("php{compact}-php")),
        })
        .cloned()
        .collect()
}

// --- PHP extensions ----------------------------------------------------------------------------

/// Extensions offered by package; installing the package enables the module on Debian.
const CURATED_PHP_EXTENSIONS: [(&str, &str); 17] = [
    ("opcache", "opcache"),
    ("mysqli", "mysql"),
    ("pdo_mysql", "mysql"),
    ("pgsql", "pgsql"),
    ("pdo_pgsql", "pgsql"),
    ("curl", "curl"),
    ("gd", "gd"),
    ("imagick", "imagick"),
    ("intl", "intl"),
    ("mbstring", "mbstring"),
    ("xml", "xml"),
    ("zip", "zip"),
    ("bcmath", "bcmath"),
    ("soap", "soap"),
    ("redis", "redis"),
    ("xdebug", "xdebug"),
    (IONCUBE_LOADER, "ioncube-loader"),
];
const PHPENMOD: &str = "/usr/sbin/phpenmod";
const PHPDISMOD: &str = "/usr/sbin/phpdismod";
const MV: &str = "/usr/bin/mv";

fn is_module_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Which of `names` a package source of this server offers.
async fn offered(
    family: OsFamily,
    names: &[String],
) -> std::result::Result<BTreeSet<String>, String> {
    let query: &[&str] = match family {
        OsFamily::Debian => &["/usr/bin/apt-cache", "madison", "--"],
        OsFamily::Rhel => &[
            "/usr/bin/dnf",
            "-q",
            SOURCE_AWAY,
            "repoquery",
            "--queryformat",
            "%{name} ",
            "--",
        ],
    };
    let res = LinuxHostExecutor::with_limits(60_000, MAX_OFFERED_BYTES)
        .run_command(&with_names(query, names))
        .await
        .map_err(|e| e.message)?;
    if !res.ok {
        return Err(last_line(&res.stderr));
    }
    let said: BTreeSet<&str> = res.stdout.split_whitespace().collect();
    let here = |n: &&String| said.contains(n.as_str());
    Ok(names.iter().filter(here).cloned().collect())
}

/// Where PHP-FPM loads module ini files: the FPM SAPI's conf.d on Debian, php.d on Remi.
fn php_conf_dir(family: OsFamily, ini_file: &str) -> String {
    let dir = ini_file.rsplit_once('/').map_or("", |(d, _)| d);
    match family {
        OsFamily::Debian => format!("{dir}/conf.d"),
        OsFamily::Rhel => format!("{dir}/php.d"),
    }
}

/// `NN-name.ini` (on) or `NN-name.ini.disabled` (switched off here, Remi) to the module name.
fn priority_module(file: &str) -> Option<(&str, bool)> {
    let (prio, rest) = file.split_once('-')?;
    if !(1..=3).contains(&prio.len()) || !prio.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (name, on) = match rest.strip_suffix(".ini.disabled") {
        Some(n) => (n, false),
        None => (rest.strip_suffix(".ini")?, true),
    };
    is_module_name(name).then_some((name, on))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhpExtension {
    module: String,
    package: Option<&'static str>,
    installed: bool,
    enabled: bool,
    /// Remi: the module's own file in php.d, as it is named now.
    file: Option<String>,
}

impl PhpExtension {
    fn view(&self) -> Value {
        json!({ "module": self.module, "package": self.package, "installed": self.installed, "enabled": self.enabled })
    }
}

/// The modules of one PHP version from its directory listings; curated modules that are not
/// present are listed as installable when their package is known.
pub(crate) fn extension_rows(
    family: OsFamily,
    version: &str,
    conf_listing: &[String],
    mods_listing: &[String],
    packages: &[String],
) -> Vec<PhpExtension> {
    // The version this server builds itself has all its modules in one package.
    let packaged = version != PHP_FROM_SOURCE;
    let curated = |m: &str| {
        CURATED_PHP_EXTENSIONS
            .iter()
            .find(|(module, _)| packaged && *module == m)
            .map(|(_, p)| *p)
    };
    let mut rows: BTreeMap<String, PhpExtension> = BTreeMap::new();
    match family {
        OsFamily::Debian => {
            let enabled: BTreeSet<&str> = conf_listing
                .iter()
                .filter_map(|f| priority_module(f).filter(|(_, on)| *on).map(|(m, _)| m))
                .collect();
            for module in mods_listing
                .iter()
                .filter_map(|f| f.strip_suffix(".ini").filter(|m| is_module_name(m)))
            {
                rows.insert(
                    module.to_owned(),
                    PhpExtension {
                        module: module.to_owned(),
                        package: curated(module),
                        installed: true,
                        enabled: enabled.contains(module),
                        file: None,
                    },
                );
            }
        }
        OsFamily::Rhel => {
            for file in conf_listing {
                let Some((module, on)) = priority_module(file) else {
                    continue;
                };
                // PHP loads the `.ini` file, so a module with one is on whatever else is there.
                if rows.get(module).is_some_and(|r| r.enabled) {
                    continue;
                }
                rows.insert(
                    module.to_owned(),
                    PhpExtension {
                        module: module.to_owned(),
                        package: curated(module),
                        installed: true,
                        enabled: on,
                        file: Some(file.clone()),
                    },
                );
            }
        }
    }
    for (module, key) in CURATED_PHP_EXTENSIONS {
        // A module the version builds in has no package to offer and is always loaded.
        let built_in = xpanel_os::validate::php_module_built_in(version, module);
        if !packaged && !built_in || module == IONCUBE_LOADER && !ioncube_loader_made_for(version) {
            continue;
        }
        rows.entry(module.to_owned())
            .or_insert_with(|| PhpExtension {
                module: module.to_owned(),
                package: (!built_in).then_some(key),
                installed: built_in || packages.contains(&extension_package(family, version, key)),
                enabled: built_in,
                file: None,
            });
    }
    rows.into_values().collect()
}

fn list_dir(path: &str) -> Vec<String> {
    std::fs::read_dir(path)
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The ini files of the modules one PHP version can load. A removed package leaves its ini file, so a
/// module whose program file is gone is no module of this version.
fn debian_modules(version: &str) -> Vec<String> {
    let dir = Path::new("/etc/php").join(version).join("mods-available");
    let files = list_dir(&dir.to_string_lossy());
    let list = format!("/var/lib/dpkg/info/php{version}-common.list");
    let Some(folder) = std::fs::read_to_string(list)
        .ok()
        .and_then(|list| module_folder(&list))
    else {
        return files;
    };
    let there = |f: &String| {
        std::fs::read_to_string(dir.join(f)).map_or(true, |ini| modules_exist(&ini, &folder))
    };
    files.into_iter().filter(there).collect()
}

/// The folder of the packaged modules, from the file list of a version's `common` package.
fn module_folder(list: &str) -> Option<PathBuf> {
    list.lines()
        .map(Path::new)
        .find(|f| f.starts_with("/usr/lib/php") && f.extension().is_some_and(|e| e == "so"))
        .and_then(Path::parent)
        .map(Path::to_owned)
}

/// Whether every module an ini file loads has its program file; one that loads none is built in.
fn modules_exist(ini: &str, folder: &Path) -> bool {
    ini.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(key.trim(), "extension" | "zend_extension"))
        .map(|(_, name)| name.split(';').next().unwrap_or_default().trim())
        .map(|name| name.trim_matches(['"', '\'']).trim_end_matches(".so"))
        .all(|name| folder.join(format!("{name}.so")).exists())
}

fn read_extensions(
    family: OsFamily,
    version: &str,
    ini_file: &str,
    packages: &[String],
) -> Vec<PhpExtension> {
    let mods = match family {
        OsFamily::Debian => debian_modules(version),
        OsFamily::Rhel => Vec::new(),
    };
    extension_rows(
        family,
        version,
        &list_dir(&php_conf_dir(family, ini_file)),
        &mods,
        packages,
    )
}

/// The switch of one installed module: Debian links the FPM SAPI with phpenmod/phpdismod; Remi
/// renames the module's own php.d file.
pub(crate) fn extension_toggle_argv(
    family: OsFamily,
    version: &str,
    conf_dir: &str,
    row: &PhpExtension,
    enable: bool,
) -> Option<Vec<String>> {
    match family {
        OsFamily::Debian => Some(owned(&[
            if enable { PHPENMOD } else { PHPDISMOD },
            "-v",
            version,
            "-s",
            "fpm",
            &row.module,
        ])),
        OsFamily::Rhel => {
            let file = row.file.as_deref()?;
            let on = file.strip_suffix(".disabled").unwrap_or(file);
            let off = format!("{on}.disabled");
            let (from, to) = if enable {
                (off.as_str(), on)
            } else {
                (on, off.as_str())
            };
            Some(owned(&[
                MV,
                "-T",
                "--",
                &format!("{conf_dir}/{from}"),
                &format!("{conf_dir}/{to}"),
            ]))
        }
    }
}

/// Whether this server packs ionCube's Loader itself: the package sources of the Debian family have none.
fn packs_loader(family: OsFamily, version: &str, module: &str) -> bool {
    family == OsFamily::Debian && module == IONCUBE_LOADER && ioncube_loader_made_for(version)
}

/// The package changes and the steps that install the extension packages `names` of the package
/// sources, and with `loader` ionCube's too, whose package this server makes first. The inner error
/// is what the package manager said against it.
async fn extension_install(
    state: &AgentAppState,
    version: &str,
    names: &[String],
    loader: bool,
) -> Result<std::result::Result<(Value, Vec<JobStep>), String>> {
    let family = state.os.family;
    let (mut install, mut upgrade, mut remove) = (Vec::new(), Vec::new(), Vec::new());
    if !names.is_empty() {
        let sim = match simulate(&state.executor, family, true, names).await {
            Ok(sim) => sim,
            Err(why) => return Ok(Err(why)),
        };
        let installed = installed_packages(&state.executor, family).await?;
        install = sim_rows(&sim.install, &installed);
        upgrade = sim_rows(&sim.upgrade, &installed);
        remove = (sim.remove.iter())
            .map(|n| json!({ "name": n, "from": installed.get(n), "to": Value::Null }))
            .collect();
    }
    let (mut said, mut packages) = (names.to_vec(), names.to_vec());
    let mut steps = Vec::new();
    if loader {
        let name = extension_package(family, version, "ioncube-loader");
        install.push(json!({ "name": name, "from": Value::Null, "to": IONCUBE_LOADER_VERSION }));
        said.push(name);
        packages.push(crate::source_builds::ioncube_package(version));
        steps.push(JobStep::new(
            "fetch-loader",
            StoredMessage::new(
                "Fetch the ionCube Loader for PHP {version} from ionCube",
                json!({ "version": version }),
            ),
            crate::source_builds::ioncube_argv(version),
            1800,
        ));
    }
    steps.push(
        JobStep::new(
            "install-extension",
            StoredMessage::new("Install {name}", json!({ "name": said.join(", ") })),
            install_argv(family, &packages),
            1800,
        )
        .with_env(PACKAGE_ENV),
    );
    let rows = json!({ "install": install, "upgrade": upgrade, "remove": remove });
    Ok(Ok((rows, steps)))
}

/// `php-fpm -t` on the system's own configuration of one version. php-fpm refuses a configuration
/// without a pool, and the system's pool folder may be empty: account pools have files of their own
/// (`web_backend::fpm_config_test`). So the test adds a pool, which nothing starts. It is read from
/// descriptor 3, since php-fpm closes its standard input before it reads its configuration.
pub(crate) fn fpm_test_step(id: &str, profile: &XpanelOsProfile, version: &str) -> Result<JobStep> {
    let pools = profile.php_fpm_pool_dir(version)?;
    let main = Path::new(&pools).with_file_name("php-fpm.conf");
    let config = format!(
        "include={}\n[xpanel-config-test]\nuser=nobody\nlisten=/run/xpanel-config-test.sock\n\
         pm=static\npm.max_children=1\n",
        main.display()
    );
    Ok(JobStep::new(
        id,
        StoredMessage::new(
            "Check the PHP {version} configuration with php-fpm -t",
            json!({ "version": version }),
        ),
        owned(&[
            "/bin/sh",
            "-c",
            "exec \"$0\" -t --fpm-config /dev/fd/3 3<&0",
            &profile.php_fpm_binary(version)?,
        ]),
        60,
    )
    .with_stdin(config.into_bytes()))
}

/// Reloads the running pools among `units` after a passing `php-fpm -t`: each ends its pages first.
pub(crate) fn reload_pools_step(version: &str, units: impl IntoIterator<Item = String>) -> JobStep {
    let mut argv = owned(&["/usr/bin/systemctl", "try-reload-or-restart", "--"]);
    argv.extend(units);
    JobStep::new(
        "reload-pools",
        StoredMessage::new(
            "Reload the account pools on PHP {version}",
            json!({ "version": version }),
        ),
        argv,
        300,
    )
}

/// Every account pool on one PHP version.
fn pool_reload_step(version: &str) -> JobStep {
    reload_pools_step(version, [format!("xpanel-php-fpm-*-{version}.service")])
}

/// `GET /host/php-installed`: the versions this host has a PHP-FPM binary for, in the order they
/// are offered for installation.
pub fn fpm_versions(state: &AgentAppState) -> Result<Vec<&'static str>> {
    let profile = profile(state)?;
    Ok(profile
        .installable_php_versions()
        .into_iter()
        .filter(|v| {
            profile
                .php_fpm_binary(v)
                .is_ok_and(|bin| std::path::Path::new(&bin).exists())
        })
        .collect())
}

/// The settings the pages of php.ini show, beside the two upload sizes, which are the server's own.
const SHOWN_PHP_SETTINGS: [&str; 5] = [
    "memory_limit",
    "max_execution_time",
    "max_input_vars",
    "display_errors",
    "date.timezone",
];

/// `GET /host/php-settings?version=`: what a page runs with where nobody set a value. The program
/// that runs the pages is asked: the command line reads another php.ini and has no time limit.
pub async fn php_settings(
    state: &AgentAppState,
    version: &str,
) -> Result<BTreeMap<String, String>> {
    let profile = profile(state)?;
    let program = match crate::web_stack::saved_engine(state)?.as_str() {
        "openlitespeed" => profile.lsphp_binary(version)?,
        _ => profile.php_fpm_binary(version)?,
    };
    let said = state
        .executor
        .run_command(&[program, "-i".to_owned()])
        .await?;
    Ok(settings_in_phpinfo(&said.stdout))
}

/// The shown settings in the text of `phpinfo()`, whose lines read `name => here => php.ini`. The
/// last one counts: `lsphp -i` works like the command line, where nothing has a time limit "here".
fn settings_in_phpinfo(info: &str) -> BTreeMap<String, String> {
    let mut settings = BTreeMap::new();
    for line in info.lines() {
        let mut parts = line.split(" => ");
        let (Some(name), Some(value)) = (parts.next(), parts.nth(1)) else {
            continue;
        };
        if !SHOWN_PHP_SETTINGS.contains(&name) {
            continue;
        }
        let value = match (name, value.trim()) {
            // Without a time zone PHP works in UTC.
            ("date.timezone", "no value") => "UTC",
            (_, "no value") => continue,
            (_, value) => value,
        };
        settings.insert(name.to_owned(), value.to_owned());
    }
    settings
}

/// `GET /host/php/manage`: installed versions, their packages and what can be installed.
pub async fn php_manage_view(state: &AgentAppState) -> Result<Value> {
    let family = state.os.family;
    let Ok(installed) = installed_packages(&state.executor, family).await else {
        return Ok(json!({
            "state": "unavailable", "revision": Value::Null, "family": family_name(family),
            "versions": [], "installable": [], "buildable": [],
            "capabilities": { "install": false, "remove": false, "extensions": false },
            "actions": { "manage": false },
        }));
    };
    let profile = profile(state)?;
    let fpm = installed_php_versions(&installed, family);
    let observed_at = now_iso_millis_utc();
    let today = &observed_at[..10];
    let versions: Vec<Value> = SUPPORTED_PHP_VERSIONS
        .iter()
        .filter_map(|v| {
            let packages = php_own_packages(&installed, family, v);
            (!packages.is_empty()).then(|| {
                let extensions: Vec<Value> = profile
                    .php_ini_file(v)
                    .map(|ini| read_extensions(family, v, &ini, &packages))
                    .unwrap_or_default()
                    .iter()
                    .map(PhpExtension::view)
                    .collect();
                json!({
                    "version": v, "packages": packages, "fpmInstalled": fpm.iter().any(|f| f == v),
                    "fpmBinary": profile.php_fpm_binary(v).unwrap_or_default(),
                    "extensions": extensions,
                    "lifecycle": xpanel_os::validate::php_lifecycle(v, today),
                })
            })
        })
        .collect();
    let all = profile.installable_php_versions();
    let buildable: Vec<Value> = all
        .iter()
        .map(|v| {
            json!({
                "version": v,
                "lifecycle": xpanel_os::validate::php_lifecycle(v, today),
                "fromSource": *v == PHP_FROM_SOURCE,
            })
        })
        .collect();
    let installable: Vec<&str> = all
        .into_iter()
        .filter(|v| !fpm.iter().any(|f| f == v))
        .collect();
    Ok(json!({
        "state": "read", "family": family_name(family), "observedAt": observed_at,
        "revision": sha256_hex(format!("php-manage:{}", json!(versions)).as_bytes()),
        "versions": versions, "installable": installable, "buildable": buildable,
        "capabilities": { "install": true, "remove": true, "extensions": true },
        "actions": { "manage": true },
    }))
}

/// The steps that put PHP 5.4 on this server: what its build needs, the build in a unit of its
/// own, and the one package that comes out of it. Until the last of them nothing of it is
/// installed, and a build that is here already stays in use.
fn php_source_steps(profile: &XpanelOsProfile) -> Vec<JobStep> {
    let of = json!({ "version": PHP_FROM_SOURCE });
    vec![
        JobStep::new(
            "install-build-tools",
            StoredMessage::new("Install what the build of PHP {version} needs", of.clone()),
            install_argv(profile.family, &profile.php_source_build_packages()),
            1800,
        )
        .with_env(PACKAGE_ENV),
        JobStep::new(
            "build",
            StoredMessage::new(
                "Build PHP {version} on this server; its makers ended all fixes for it",
                of.clone(),
            ),
            crate::source_builds::php_build_argv(),
            crate::source_builds::PHP_BUILD_SECS + 60,
        ),
        JobStep::new(
            "install-packages",
            StoredMessage::new("Install the PHP {version} packages", of),
            install_argv(
                profile.family,
                &[crate::source_builds::php_package(profile)],
            ),
            1800,
        )
        .with_env(PACKAGE_ENV),
    ]
}

/// A build whose step ended early goes on in its unit; stopping that removes what it made.
fn php_build_stop() -> JobStep {
    JobStep::new(
        "stop-build",
        StoredMessage::new(
            "Stop the build of PHP {version}",
            json!({ "version": PHP_FROM_SOURCE }),
        ),
        crate::source_builds::php_stop_argv(),
        120,
    )
    // systemctl exits 5 on a unit that has ended.
    .with_ok_codes(&[0, 5])
    .after("build")
}

/// The job that replaces this server's build of PHP 5.4 with the one of the installed release.
pub(crate) fn php_source_update(state: &AgentAppState) -> Result<JobPlan> {
    let profile = profile(state)?;
    let built = crate::source_builds::php_package(&profile);
    let mut steps = php_source_steps(&profile);
    steps.push(fpm_test_step("test-config", &profile, PHP_FROM_SOURCE)?);
    steps.push(pool_reload_step(PHP_FROM_SOURCE));
    Ok(JobPlan {
        kind: "php.update-version".to_owned(),
        summary: StoredMessage::new(
            "Build PHP {version} again with the changes of this release",
            json!({ "version": PHP_FROM_SOURCE }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(profile.family), "version": PHP_FROM_SOURCE }),
        steps,
        on_failure: vec![php_build_stop()],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                crate::source_builds::php_installed(&built);
                Ok(json!({ "build": PHP_FROM_SOURCE_BUILD }))
            })
        })),
    })
}

struct PhpChange {
    view: Value,
    plan: Option<JobPlan>,
}

async fn php_change(state: &AgentAppState, body: &Value) -> Result<PhpChange> {
    let expected = expected_revision(body)?;
    let current = php_manage_view(state).await?;
    let revision = current["revision"].as_str().unwrap_or("");
    if current["state"] != "read" {
        return Err(host_gated("the PHP packages could not be observed"));
    }
    if revision != expected {
        return Err(crate::error::xpanel_err_detail(
            ErrorCode::Conflict,
            "PHP on this host changed since it was reviewed",
            &[("currentRevision", json!(revision))],
        ));
    }
    let version = body
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| SUPPORTED_PHP_VERSIONS.contains(v))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a supported PHP version is required"))?
        .to_owned();
    let operation = body.get("operation").and_then(Value::as_str).unwrap_or("");
    let family = state.os.family;
    let profile = profile(state)?;
    let row = current["versions"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["version"] == version.as_str()))
        .cloned();
    let blocked = |reason: &str| PhpChange {
        view: json!({ "state": "blocked", "reason": reason, "operation": operation, "version": version,
                      "revision": revision, "steps": [], "packages": Value::Null, "reloads": Value::Null }),
        plan: None,
    };
    let own_packages = |row: &Value| -> Vec<String> {
        let names = row["packages"].as_array().into_iter().flatten();
        names.filter_map(Value::as_str).map(str::to_owned).collect()
    };
    let (names, install) = match operation {
        "install-version" => {
            if row.as_ref().is_some_and(|r| r["fpmInstalled"] == true) {
                return Ok(blocked("already-installed"));
            }
            let names = if version == PHP_FROM_SOURCE {
                profile.php_source_build_packages()
            } else {
                profile.php_packages(&version)?
            };
            (names, true)
        }
        "remove-version" => {
            let Some(row) = row else {
                return Ok(blocked("not-installed"));
            };
            let in_use = |store: &crate::state_store::FileDesiredStateStore| {
                store.list_domains(None).map(|domains| {
                    domains
                        .iter()
                        .any(|d| d.php.as_ref().is_some_and(|p| p.version == version))
                })
            };
            let default = state
                .store
                .get_server_settings()?
                .and_then(|s| s.default_php_version)
                .is_some_and(|d| d == version);
            if in_use(&state.store.live())? {
                return Ok(blocked("version-in-use"));
            }
            // The page lists no domain of an account in the Trash, whose pool still runs it.
            if in_use(&state.store)? {
                return Ok(blocked("version-used-in-trash"));
            }
            if default {
                return Ok(blocked("default-version"));
            }
            (own_packages(&row), false)
        }
        "set-extension" | "install-extensions" => {
            let Some(row) = row.filter(|r| r["fpmInstalled"] == true) else {
                return Ok(blocked("fpm-not-installed"));
            };
            let packages = own_packages(&row);
            return if operation == "set-extension" {
                extension_change(state, body, &version, revision, &packages).await
            } else {
                extensions_install(state, body, &version, revision, packages).await
            };
        }
        "set-ini" => {
            return Err(host_gated(
                "php.ini values are saved on the php.ini tab, which writes and tests them; this operation is not a second path to the same files",
            ));
        }
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "operation must be install-version, remove-version, set-extension or install-extensions",
            ));
        }
    };
    let sim = match simulate(&state.executor, family, install, &names).await {
        Ok(sim) => sim,
        Err(why) => return Ok(blocked(&why)),
    };
    if !install {
        let own: BTreeSet<&str> = names.iter().map(String::as_str).collect();
        if sim
            .remove
            .iter()
            .any(|n| !own.contains(n.split(':').next().unwrap_or(n)))
        {
            return Ok(blocked("removes-other-packages"));
        }
    }
    let installed = installed_packages(&state.executor, family).await?;
    let fpm_binary = profile.php_fpm_binary(&version)?;
    let from_source = install && version == PHP_FROM_SOURCE;
    let mut added = sim_rows(&sim.install, &installed);
    let mut steps = vec![if install {
        JobStep::new(
            "install-packages",
            StoredMessage::new(
                "Install the PHP {version} packages",
                json!({ "version": version }),
            ),
            install_argv(family, &names),
            1800,
        )
        .with_env(PACKAGE_ENV)
    } else {
        JobStep::new(
            "remove-packages",
            StoredMessage::new(
                "Remove the PHP {version} packages",
                json!({ "version": version }),
            ),
            remove_argv(family, &names),
            1800,
        )
        .with_env(PACKAGE_ENV)
    }];
    if from_source {
        added.push(json!({
            "name": profile.php_source_package(), "from": Value::Null, "to": PHP_FROM_SOURCE_BUILD,
        }));
        steps = php_source_steps(&profile);
    }
    if install {
        steps.push(fpm_test_step("test-config", &profile, &version)?);
    }
    let view = json!({
        "state": "ready", "reason": Value::Null, "operation": operation, "version": version,
        "revision": revision,
        "steps": steps.iter().map(|s| json!({ "id": s.id })).collect::<Vec<_>>(),
        "packages": {
            "install": added, "upgrade": sim_rows(&sim.upgrade, &installed),
            "remove": sim.remove.iter().map(|n| json!({ "name": n, "from": installed.get(n), "to": Value::Null })).collect::<Vec<_>>(),
        },
        "reloads": Value::Null,
    });
    let binary = fpm_binary.clone();
    let built = crate::source_builds::php_package(&profile);
    let plan = JobPlan {
        kind: format!("php.{operation}"),
        summary: StoredMessage::new(
            "{action, select, install {Install PHP {version}} other {Remove PHP {version}}}",
            json!({ "action": if install { "install" } else { "remove" }, "version": version }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(family), "version": version, "packages": names }),
        steps,
        on_failure: if from_source {
            vec![php_build_stop()]
        } else {
            vec![]
        },
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let present = Path::new(&binary).exists();
                if present == install {
                    if from_source {
                        crate::source_builds::php_installed(&built);
                    }
                    Ok(json!({ "fpmBinary": binary, "present": present }))
                } else if install {
                    Err(format!("{binary} is missing after the install"))
                } else {
                    Err(format!("{binary} is still present after the removal"))
                }
            })
        })),
    };
    Ok(PhpChange {
        view,
        plan: Some(plan),
    })
}

/// `install-extensions`: the packages of the modules in `extensions` that this version lacks, then
/// `php-fpm -t` and a reload of the account pools. A module that is installed and switched off stays
/// off. `missing` of the answer names the modules that no package source of this server offers.
async fn extensions_install(
    state: &AgentAppState,
    body: &Value,
    version: &str,
    revision: &str,
    packages: Vec<String>,
) -> Result<PhpChange> {
    let wanted: Option<BTreeSet<&str>> = body["extensions"]
        .as_array()
        .filter(|list| (1..=200).contains(&list.len()))
        .and_then(|list| {
            let names = list.iter();
            names
                .map(|m| m.as_str().filter(|m| is_module_name(m)))
                .collect()
        });
    let wanted = wanted.ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "extensions must name 1 to 200 PHP extensions",
        )
    })?;
    let family = state.os.family;
    let profile = profile(state)?;
    let ini_file = profile.php_ini_file(version)?;
    let rows = read_extensions(family, version, &ini_file, &packages);
    let lacking: Vec<(String, Vec<String>)> = wanted
        .into_iter()
        .filter(|m| !xpanel_os::validate::php_module_standard(version, m))
        .filter(|m| !rows.iter().any(|r| r.module == *m && r.installed))
        .map(|m| (m.to_owned(), extension_packages(family, version, m)))
        .collect();
    let (packed, lacking): (Vec<_>, Vec<_>) =
        (lacking.into_iter()).partition(|(m, _)| packs_loader(family, version, m));
    let loader = !packed.is_empty();
    let view = |state: &str, reason: Value, missing: &[String]| {
        json!({ "state": state, "reason": reason, "operation": "install-extensions",
                "version": version, "revision": revision, "steps": [], "missing": missing,
                "packages": Value::Null, "reloads": Value::Null })
    };
    let blocked = |reason: &str, missing: &[String]| PhpChange {
        view: view("blocked", json!(reason), missing),
        plan: None,
    };
    let all: Vec<String> = lacking.iter().flat_map(|(_, p)| p.clone()).collect();
    let offered = if all.is_empty() {
        BTreeSet::new()
    } else {
        match offered(family, &all).await {
            Ok(offered) => offered,
            Err(why) => return Ok(blocked(&why, &[])),
        }
    };
    let mut modules: Vec<String> = packed.into_iter().map(|(m, _)| m).collect();
    let (mut names, mut missing) = (BTreeSet::new(), Vec::new());
    for (module, packages) in lacking {
        match packages.into_iter().find(|p| offered.contains(p)) {
            Some(package) => {
                names.insert(package);
                modules.push(module);
            }
            None => missing.push(module),
        }
    }
    if modules.is_empty() {
        return Ok(blocked("nothing-to-do", &missing));
    }
    let names: Vec<String> = names.into_iter().collect();
    let (package_rows, mut steps) = match extension_install(state, version, &names, loader).await? {
        Ok(ready) => ready,
        Err(why) => return Ok(blocked(&why, &missing)),
    };
    let said = steps[steps.len() - 1].title.clone();
    steps.push(fpm_test_step("test-config", &profile, version)?);
    steps.push(pool_reload_step(version));
    // Remi names the new module files only once they are installed, so their undo is left for review.
    let on_failure = if family == OsFamily::Debian {
        let mut undo = owned(&[PHPDISMOD, "-v", version, "-s", "fpm"]);
        undo.extend(modules.iter().cloned());
        let text = StoredMessage::new(
            "Restore {module} for PHP {version}",
            json!({ "module": modules.join(", "), "version": version }),
        );
        vec![
            JobStep::new("undo-extension", text, undo, 60),
            fpm_test_step("retest-config", &profile, version)?,
        ]
    } else {
        Vec::new()
    };
    let reloads = format!("xpanel-php-fpm-*-{version}.service");
    let mut view = view("ready", Value::Null, &missing);
    view["steps"] = steps.iter().map(|s| json!({ "id": s.id })).collect();
    view["reloads"] = json!(reloads);
    view["packages"] = package_rows;
    let v = version.to_owned();
    let plan = JobPlan {
        kind: "php.install-extensions".to_owned(),
        summary: said,
        account_id: None,
        detail: json!({ "family": family_name(family), "version": version, "packages": names, "reloads": reloads }),
        steps,
        on_failure,
        verify: Some(Box::new(move || {
            Box::pin(async move {
                crate::source_builds::ioncube_installed(&v);
                let now = read_extensions(family, &v, &ini_file, &packages);
                let off: Vec<&str> = modules
                    .iter()
                    .map(String::as_str)
                    .filter(|m| !now.iter().any(|r| r.module == *m && r.enabled))
                    .collect();
                if off.is_empty() {
                    Ok(json!({ "extensions": modules, "version": v }))
                } else {
                    Err(format!("{} is still off for PHP {v}", off.join(", ")))
                }
            })
        })),
    };
    Ok(PhpChange {
        view,
        plan: Some(plan),
    })
}

/// `set-extension`: switch one module of one version's FPM SAPI, then `php-fpm -t` and reload
/// the account pools; a failed test or reload puts the previous switch back and tests again.
async fn extension_change(
    state: &AgentAppState,
    body: &Value,
    version: &str,
    revision: &str,
    packages: &[String],
) -> Result<PhpChange> {
    let module = body
        .get("extension")
        .and_then(Value::as_str)
        .filter(|m| is_module_name(m))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a PHP extension name is required"))?
        .to_owned();
    let enable = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "enabled must be true or false"))?;
    let family = state.os.family;
    let profile = profile(state)?;
    let ini_file = profile.php_ini_file(version)?;
    let conf_dir = php_conf_dir(family, &ini_file);
    let blocked = |reason: &str| PhpChange {
        view: json!({ "state": "blocked", "reason": reason, "operation": "set-extension", "version": version,
                      "extension": module, "enabled": enable, "revision": revision, "steps": [],
                      "packages": Value::Null, "reloads": Value::Null }),
        plan: None,
    };
    let rows = read_extensions(family, version, &ini_file, packages);
    let Some(row) = rows.into_iter().find(|r| r.module == module) else {
        return Ok(blocked("unknown-extension"));
    };
    if row.installed && row.enabled == enable {
        return Ok(blocked("nothing-to-do"));
    }
    let test = fpm_test_step("test-config", &profile, version)?;
    let retest = fpm_test_step("retest-config", &profile, version)?;
    let reload = pool_reload_step(version);
    let mut package_rows = Value::Null;
    let (mut steps, undo) = if row.installed {
        let (Some(switch), Some(back)) = (
            extension_toggle_argv(family, version, &conf_dir, &row, enable),
            extension_toggle_argv(family, version, &conf_dir, &row, !enable),
        ) else {
            return Ok(blocked("unknown-extension"));
        };
        (
            vec![JobStep::new(
                "switch-extension",
                if enable {
                    StoredMessage::new(
                        "Enable {module} for PHP {version}",
                        json!({ "module": module, "version": version }),
                    )
                } else {
                    StoredMessage::new(
                        "Disable {module} for PHP {version}",
                        json!({ "module": module, "version": version }),
                    )
                },
                switch,
                60,
            )],
            Some(back),
        )
    } else {
        let Some(key) = row.package.filter(|_| enable) else {
            return Ok(blocked("package-not-installed"));
        };
        let loader = packs_loader(family, version, &module);
        let names: Vec<String> = (!loader)
            .then(|| extension_package(family, version, key))
            .into_iter()
            .collect();
        let (rows, install) = match extension_install(state, version, &names, loader).await? {
            Ok(ready) => ready,
            Err(why) => return Ok(blocked(&why)),
        };
        package_rows = rows;
        // Remi names the new module file only once it is installed, so its undo is left for review.
        let undo = (family == OsFamily::Debian)
            .then(|| owned(&[PHPDISMOD, "-v", version, "-s", "fpm", &module]));
        (install, undo)
    };
    let on_failure = undo
        .map(|argv| {
            vec![
                JobStep::new(
                    "undo-extension",
                    StoredMessage::new(
                        "Restore {module} for PHP {version}",
                        json!({ "module": module, "version": version }),
                    ),
                    argv,
                    60,
                ),
                retest,
            ]
        })
        .unwrap_or_default();
    steps.extend([test, reload]);
    let reloads = format!("xpanel-php-fpm-*-{version}.service");
    let view = json!({
        "state": "ready", "reason": Value::Null, "operation": "set-extension", "version": version,
        "extension": module, "enabled": enable, "revision": revision,
        "steps": steps.iter().map(|s| json!({ "id": s.id })).collect::<Vec<_>>(),
        "packages": package_rows, "reloads": reloads,
    });
    let (v, m, ini, own) = (
        version.to_owned(),
        module.clone(),
        ini_file,
        packages.to_vec(),
    );
    let plan = JobPlan {
        kind: "php.set-extension".to_owned(),
        summary: StoredMessage::new(
            "{state, select, on {Turn on the {module} extension of PHP {version}} other {Turn off the {module} extension of PHP {version}}}",
            json!({ "state": if enable { "on" } else { "off" }, "module": module, "version": version }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(family), "version": version, "extension": module, "enabled": enable, "reloads": reloads }),
        steps,
        on_failure,
        verify: Some(Box::new(move || {
            Box::pin(async move {
                crate::source_builds::ioncube_installed(&v);
                let now = read_extensions(family, &v, &ini, &own)
                    .into_iter()
                    .find(|r| r.module == m)
                    .is_some_and(|r| r.enabled);
                if now == enable {
                    Ok(json!({ "extension": m, "version": v, "enabled": now }))
                } else {
                    Err(format!(
                        "{m} is still {} for PHP {v}",
                        if now { "on" } else { "off" }
                    ))
                }
            })
        })),
    };
    Ok(PhpChange {
        view,
        plan: Some(plan),
    })
}

pub async fn php_preview(state: &AgentAppState, body: &Value) -> Result<Value> {
    Ok(json!({ "preview": php_change(state, body).await?.view }))
}

pub async fn php_apply(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let change = php_change(state, body).await?;
    let Some(plan) = change.plan else {
        return Err(crate::error::xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the reviewed PHP change can no longer be applied",
            &[("reason", change.view["reason"].clone())],
        ));
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": job, "preview": change.view }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_os::{SupportedOs, SupportedOsId};

    fn os(id: SupportedOsId, version: &str) -> XpanelOsProfile {
        let family = if id == SupportedOsId::Ubuntu {
            OsFamily::Debian
        } else {
            OsFamily::Rhel
        };
        profile_for_supported_os(&SupportedOs {
            id,
            family,
            version_id: version.to_owned(),
            major: version.split('.').next().unwrap().parse().unwrap(),
            codename: String::new(),
        })
        .unwrap()
    }

    fn noble() -> XpanelOsProfile {
        os(SupportedOsId::Ubuntu, "24.04")
    }

    #[test]
    fn the_settings_of_a_page_are_read_from_what_php_says_of_itself() {
        let info = "memory_limit => 128M => 128M\nmax_execution_time => 0 => 30\n\
            display_errors => Off => Off\ndate.timezone => no value => no value\n\
            Default timezone => UTC\nauto_append_file => no value => no value\n\
            PATH => /usr/bin => /usr/bin\nmax_input_vars => 1000\n";
        let settings = settings_in_phpinfo(info);
        let expected = [
            ("date.timezone", "UTC"),
            ("display_errors", "Off"),
            ("max_execution_time", "30"),
            ("memory_limit", "128M"),
        ];
        assert_eq!(
            settings,
            BTreeMap::from(expected.map(|(k, v)| (k.to_owned(), v.to_owned())))
        );
    }

    #[test]
    fn podman_brings_newuidmap_for_rootless_account_containers_on_debian() {
        let podman = CATALOG.iter().find(|c| c.id == "podman").unwrap();
        for pkg in ["uidmap", "slirp4netns", "catatonit"] {
            assert!(podman.debian.contains(&pkg), "{pkg}");
        }
        assert_eq!(podman.rhel, Some(&["podman"][..]));
    }

    #[test]
    fn the_version_no_package_source_has_is_built_first_and_then_installed_as_one_package() {
        for (id, version, package) in [
            (SupportedOsId::Ubuntu, "24.04", "php5.4-fpm.deb"),
            (SupportedOsId::Rocky, "9.5", "php54-php-fpm.rpm"),
        ] {
            let os = os(id, version);
            let steps = php_source_steps(&os);
            let ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
            assert_eq!(ids, ["install-build-tools", "build", "install-packages"]);
            let last = steps[2].argv.last().unwrap();
            assert_eq!(last, &format!("/var/lib/xpanel/source-builds/{package}"));
            // The software center neither lists it as a package of its own nor removes it.
            assert!(protected(&os).contains(os.php_source_package()));
            let rows = catalog_rows(&os, &owned(&["5.4", "8.3"]));
            assert!(rows.iter().any(|r| r.id.starts_with("php83-")));
            assert!(!rows.iter().any(|r| r.id.starts_with("php54-")));
        }
        let stop = php_build_stop();
        assert_eq!(stop.after, Some("build"));
    }

    #[test]
    fn a_module_the_php_version_builds_in_is_loaded_and_has_no_package() {
        let row = |version: &str, module: &str| {
            extension_rows(OsFamily::Debian, version, &[], &[], &[])
                .into_iter()
                .find(|r| r.module == module)
                .unwrap()
        };
        let built_in = row("8.5", "opcache");
        assert!(built_in.installed && built_in.enabled && built_in.package.is_none());
        let packaged = row("8.4", "opcache");
        assert!(!packaged.installed && !packaged.enabled);
        assert_eq!(packaged.package, Some("opcache"));
        assert_eq!(row("5.6", "opcache").package, Some("opcache"));
        // The version built here offers no package: it has what its build put in the folder.
        let here = extension_rows(
            OsFamily::Debian,
            "5.4",
            &["10-opcache.ini".to_owned()],
            &["opcache.ini".to_owned(), "mysql.ini".to_owned()],
            &["php5.4-fpm".to_owned()],
        );
        let listed: Vec<(&str, bool)> = here
            .iter()
            .map(|r| (r.module.as_str(), r.enabled))
            .collect();
        assert_eq!(listed, [("mysql", false), ("opcache", true), ("xml", true)]);
        assert!(here.iter().all(|r| r.installed && r.package.is_none()));
        // Remi folds zip into PHP from 8.6.
        assert_eq!(
            extension_package(OsFamily::Rhel, "8.5", "zip"),
            "php85-php-pecl-zip"
        );
        assert_eq!(
            extension_package(OsFamily::Rhel, "8.6", "zip"),
            "php86-php-zip"
        );
        assert_eq!(
            extension_package(OsFamily::Debian, "8.6", "zip"),
            "php8.6-zip"
        );
    }

    #[test]
    fn package_argv_is_fixed_and_ends_options_before_names() {
        let names = vec!["git".to_owned()];
        assert_eq!(
            install_argv(OsFamily::Debian, &names),
            owned(&[
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--no-install-recommends",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "--",
                "git",
            ])
        );
        assert_eq!(
            remove_argv(OsFamily::Rhel, &names),
            owned(&["/usr/bin/dnf", "-y", "-q", "remove", "--", "git"])
        );
        assert_eq!(
            upgrade_argv(OsFamily::Debian, &names)[..6],
            owned(&[
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--only-upgrade",
                "--no-remove"
            ])[..]
        );
    }

    #[test]
    fn only_a_nonempty_distinct_subset_of_one_reviewed_component_can_be_selected() {
        let request = |selection: Value| {
            json!({
                "action": "install", "componentIds": ["zip-tools"], "packageNames": selection
            })
        };
        let subset = read_change(&request(json!(["unzip"])), &noble(), &[]).unwrap();
        assert_eq!(subset.names, ["unzip"]);
        for invalid in [
            json!([]),
            json!(null),
            json!("zip"),
            json!(["git"]),
            json!(["zip", "zip"]),
            json!(["zip", 7]),
            json!(["--purge"]),
        ] {
            assert!(read_change(&request(invalid), &noble(), &[]).is_err());
        }
        let mut body = request(json!(["zip"]));
        body["action"] = json!("remove");
        assert_eq!(read_change(&body, &noble(), &[]).unwrap().names, ["zip"]);
        for ids in [json!(["zip-tools", "git"]), json!(["zip-tools", null])] {
            body["componentIds"] = ids;
            assert!(read_change(&body, &noble(), &[]).is_err());
        }
    }

    #[test]
    fn center_keeps_active_jobs_visible_without_package_inventory() {
        let job = json!({"id": "job", "phase": "transaction", "progress": 37});
        let active = HashMap::from([
            ("zip-tools".to_owned(), job.clone()),
            ("php83-redis".to_owned(), job.clone()),
        ]);
        let rows = center_components(&noble(), None, None, &[], &active);
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row["state"], "unavailable");
            assert_eq!(row["installed"], json!([]));
            assert_eq!(row["needsReview"], false);
            assert_eq!(row["activeJob"], job);
        }
        let modules = center_components(&noble(), Some("module"), None, &[], &active);
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0]["id"], "php83-redis");
        assert!(center_components(&noble(), None, None, &[], &HashMap::new()).is_empty());
    }

    #[test]
    fn center_reports_only_observed_versions_and_requests_package_progress() {
        let row = catalog_rows(&noble(), &[])
            .into_iter()
            .find(|r| r.id == "zip-tools")
            .unwrap();
        let data = row_view(&row, Some(&BTreeMap::from([("zip".into(), "3.0".into())])));
        assert_eq!(data["state"], "partial");
        assert_eq!(
            data["installed"],
            json!([{"name":"zip","versions":["3.0"]}])
        );
        for install in [true, false] {
            let names = names(&["unzip"]);
            let deb = center_argv(OsFamily::Debian, install, &names);
            assert_eq!(deb[1..3], ["-o", "APT::Status-Fd=1"]);
            assert_eq!(deb[deb.len() - 2..], ["--", "unzip"]);
            let rpm = center_argv(OsFamily::Rhel, install, &names);
            assert!(!rpm.iter().any(|a| a == "-q"));
            assert_eq!(rpm[rpm.len() - 2..], ["--", "unzip"]);
        }
    }

    #[test]
    fn a_php_module_reaches_the_sites_with_the_change_that_installs_it() {
        let steps = |ids: &[&str]| -> Vec<String> {
            let ids = names(ids);
            let steps = center_steps(&noble(), true, &ids, &names(&["unzip"])).unwrap();
            steps
                .into_iter()
                .map(|s| s.argv.last().cloned().unwrap())
                .collect()
        };
        assert_eq!(
            steps(&["zip-tools", "php83-redis"]),
            [
                "unzip",
                "/usr/sbin/php-fpm8.3",
                "xpanel-php-fpm-*-8.3.service"
            ]
        );
        assert_eq!(steps(&["zip-tools"]), ["unzip"]);
    }

    #[test]
    fn removing_podman_ends_what_it_left_running() {
        let steps = |install| -> Vec<String> {
            center_steps(&noble(), install, &names(&["podman"]), &names(&["podman"]))
                .unwrap()
                .into_iter()
                .map(|s| s.id)
                .collect()
        };
        assert_eq!(
            steps(false),
            [
                "stop-image-cleanups",
                "remove-packages",
                "forget-failed-units"
            ]
        );
        assert_eq!(steps(true), ["install-packages"]);
    }

    #[test]
    fn a_failed_change_configures_what_it_unpacked() {
        let steps = configure_unpacked(OsFamily::Debian);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].argv[0], "/usr/bin/dpkg");
        assert_eq!(steps[0].argv[3..], ["--configure", "-a"]);
        assert!(configure_unpacked(OsFamily::Rhel).is_empty());
    }

    #[test]
    fn a_removal_takes_only_what_the_component_brought() {
        let brought = newly_unneeded(
            "Remv old-kernel [1]\n",
            "Remv rabbitmq-server [3.12]\n",
            "Remv rabbitmq-server [3.12]\nRemv erlang-base [25]\nRemv old-kernel [1]\n",
        );
        assert_eq!(brought.into_iter().collect::<Vec<_>>(), ["erlang-base"]);
    }

    #[test]
    fn package_names_follow_the_family_grammar() {
        assert!(valid_package_name(OsFamily::Debian, "php8.3-fpm"));
        assert!(!valid_package_name(OsFamily::Debian, "-o"));
        assert!(!valid_package_name(OsFamily::Debian, "ImageMagick"));
        assert!(valid_package_name(OsFamily::Rhel, "ImageMagick"));
        assert!(!valid_package_name(OsFamily::Rhel, "a b"));
    }

    #[test]
    fn a_package_no_source_offers_is_named_unless_the_server_has_it() {
        let names = owned(&["acl", "lsphp83", "openlitespeed"]);
        let installed = BTreeMap::from([("lsphp83".to_owned(), "8.3.1-1".to_owned())]);
        assert_eq!(missing(&names, "acl acl \n", &installed), ["openlitespeed"]);
        assert!(missing(&names, "acl\nlsphp83\nopenlitespeed\n", &BTreeMap::new()).is_empty());
    }

    #[test]
    fn apt_simulation_separates_new_upgraded_and_removed_packages() {
        let out = "Inst git (1:2.43.0-1 Ubuntu:24.04/noble [amd64])\n\
                   Inst libc6 [2.39-0] (2.39-1 Ubuntu [amd64])\n\
                   Remv phpmyadmin [4:5.2.1]\nConf git (1:2.43.0-1)\n";
        let sim = parse_apt_simulation(out);
        assert_eq!(
            sim.install,
            vec![("git".to_owned(), Some("1:2.43.0-1".to_owned()))]
        );
        assert_eq!(sim.upgrade[0].0, "libc6");
        assert_eq!(sim.remove, vec!["phpmyadmin".to_owned()]);
    }

    #[test]
    fn installed_packages_keep_only_installed_status() {
        let map = parse_installed(
            "git\t1:2.43\tinstalled\nold\t1.0\tconfig-files\nnew\t2.0\thalf-configured\n\
             php8.5-fpm\t8.5.1\ttriggers-pending\nphp8.4-fpm\t8.4.1\ttriggers-awaited\n",
        );
        assert_eq!(map.len(), 3);
        assert_eq!(map["git"], "1:2.43");
        assert_eq!(
            installed_php_versions(&map, OsFamily::Debian),
            ["8.4", "8.5"]
        );
    }

    #[test]
    fn shared_packages_alone_make_no_php_version() {
        let of = |names: &[&str], family, version| {
            let installed = names.iter().map(|n| ((*n).to_owned(), "1".to_owned()));
            php_own_packages(&installed.collect(), family, version)
        };
        let shared = ["php8.4-common", "php8.4-intl", "php8.5-fpm"];
        assert!(of(&shared, OsFamily::Debian, "8.4").is_empty());
        assert_eq!(of(&shared, OsFamily::Debian, "8.5"), ["php8.5-fpm"]);
        // Without its FPM the version is there and broken.
        let command_line = ["php8.4-cli", "php8.4-common"];
        assert_eq!(of(&command_line, OsFamily::Debian, "8.4"), command_line);
        let rhel = ["php84-php-common", "php85-php-common", "php85-php-fpm"];
        assert!(of(&rhel, OsFamily::Rhel, "8.4").is_empty());
        assert_eq!(of(&rhel, OsFamily::Rhel, "8.5"), rhel[1..]);
    }

    /// The program stands in for php-fpm: it prints its arguments and the configuration they name.
    #[test]
    fn the_php_test_reads_the_systems_configuration_and_a_pool_of_its_own() {
        use std::io::Write as _;
        let profile = noble();
        let mut step = fpm_test_step("test-config", &profile, "8.5").unwrap();
        assert_eq!(step.argv.pop().unwrap(), "/usr/sbin/php-fpm8.5");
        let dir = crate::test_dir::TestDir::new("xpanel-php-test");
        let program = dir.join("php-fpm");
        std::fs::write(&program, "#!/bin/sh\necho \"$1 $2\"\nexec cat \"$3\"\n").unwrap();
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let mut child = std::process::Command::new(&step.argv[0])
            .args(&step.argv[1..])
            .arg(&program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = step.stdin.unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.starts_with(
                "-t --fpm-config\ninclude=/etc/php/8.5/fpm/php-fpm.conf\n[xpanel-config-test]\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_missing_service_is_added_by_the_installer_and_stays() {
        for os in [
            noble(),
            os(SupportedOsId::Debian, "13"),
            os(SupportedOsId::Rocky, "9.5"),
        ] {
            for (id, _, option) in SERVICES {
                let row = catalog_rows(&os, &[]).into_iter().find(|r| r.id == id);
                let row = row.unwrap();
                let names = row.packages.clone().unwrap();
                // A mail server that only sends has Postfix alone: the rest is still to come.
                let some = BTreeMap::from([(names[0].clone(), "1".to_owned())]);
                let all = names.iter().map(|n| (n.clone(), "1".to_owned())).collect();
                let state = |installed| row_view(&row, Some(installed))["state"].clone();
                let partly = if names.len() == 1 {
                    "installed"
                } else {
                    "absent"
                };
                assert_eq!(state(&some), partly, "{id}");
                assert_eq!(state(&all), "installed", "{id}");
                assert!(names.iter().all(|n| protected(&os).contains(n)), "{id}");
                let steps = center_steps(&os, true, &[id.to_owned()], &names).unwrap();
                let argv: Vec<_> = steps.iter().map(|s| s.argv.clone()).collect();
                assert_eq!(argv, [owned(&["/bin/bash", INSTALLER, option])], "{id}");
            }
        }
        let both = owned(&["memcached", "ftp"]);
        let steps = center_steps(&noble(), true, &both, &owned(&["memcached", "pure-ftpd"]));
        let ids: Vec<String> = steps.unwrap().into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["install-packages", "add-ftp"]);
    }

    #[test]
    fn the_catalog_protects_the_panel_stack_and_has_valid_names() {
        let p = noble();
        let set = protected(&p);
        assert!(set.contains("php8.3-fpm"));
        assert!(set.contains("systemd"));
        for row in catalog_rows(&p, &["8.3".to_owned()]) {
            for n in row.packages.unwrap() {
                assert!(valid_package_name(OsFamily::Debian, &n), "{n}");
            }
        }
        let change = read_change(
            &json!({ "action": "install", "componentIds": ["zip-tools", "php83-redis"] }),
            &p,
            &["8.3".to_owned()],
        )
        .unwrap();
        assert_eq!(change.names, ["php8.3-redis", "unzip", "zip"]);
        assert!(
            read_change(
                &json!({ "action": "install", "componentIds": ["evil"] }),
                &p,
                &[]
            )
            .is_err()
        );
        assert!(
            read_change(
                &json!({ "action": "purge", "componentIds": ["git"] }),
                &p,
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn the_spam_filter_is_offered_where_the_system_packages_it() {
        let rspamd = |p: &XpanelOsProfile| {
            center_components(p, None, Some(&BTreeMap::new()), &[], &HashMap::new())
                .into_iter()
                .find(|r| r["id"] == RSPAMD)
                .unwrap()
        };
        for version in ["22.04", "24.04", "26.04"] {
            let row = rspamd(&os(SupportedOsId::Ubuntu, version));
            assert_eq!(
                (&row["state"], &row["packages"]),
                (&json!("absent"), &json!(["rspamd"]))
            );
        }
        for version in ["8.10", "9.5", "10.0"] {
            let el = os(SupportedOsId::Rocky, version);
            let row = rspamd(&el);
            assert_eq!(
                (&row["state"], &row["packages"]),
                (&json!("unavailable"), &json!([]))
            );
            let ask = json!({ "action": "install", "componentIds": [RSPAMD] });
            assert!(read_change(&ask, &el, &[]).is_err());
        }
    }

    #[test]
    fn modsecurity_takes_its_packages_from_the_system_profile() {
        let modsecurity = |p: &XpanelOsProfile| {
            catalog_rows(p, &[])
                .into_iter()
                .find(|r| r.id == MODSECURITY)
                .unwrap()
                .packages
        };
        assert_eq!(
            modsecurity(&noble()).unwrap(),
            ["libnginx-mod-http-modsecurity"]
        );
        assert_eq!(
            modsecurity(&os(SupportedOsId::Rocky, "9.5")).unwrap(),
            ["nginx-mod-modsecurity"]
        );
        // Jammy builds no libnginx-mod-http-modsecurity: the row is listed but not installable.
        let jammy = os(SupportedOsId::Ubuntu, "22.04");
        assert_eq!(modsecurity(&jammy), None);
        let inventory = BTreeMap::from([("git".to_owned(), "1:2.34".to_owned())]);
        let row = center_components(&jammy, None, Some(&inventory), &[], &HashMap::new())
            .into_iter()
            .find(|r| r["id"] == MODSECURITY)
            .unwrap();
        assert_eq!(row["state"], "unavailable");
        assert_eq!(row["packages"], json!([]));
        let refusal = read_change(
            &json!({ "action": "install", "componentIds": [MODSECURITY] }),
            &jammy,
            &[],
        )
        .err()
        .unwrap();
        assert_eq!(refusal.code, ErrorCode::EngineUnavailable);
        assert_eq!(
            refusal.message,
            "ModSecurity has no reviewed package for this system"
        );
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn debian_extensions_come_from_mods_available_and_the_fpm_conf_d() {
        let rows = extension_rows(
            OsFamily::Debian,
            "8.3",
            &names(&["10-opcache.ini", "20-intl.ini", "README"]),
            &names(&["opcache.ini", "intl.ini", "calendar.ini", "../x.ini"]),
            &names(&["php8.3-fpm", "php8.3-gd"]),
        );
        let row = |m: &str| rows.iter().find(|r| r.module == m).unwrap();
        assert!(row("opcache").installed && row("opcache").enabled);
        assert!(row("calendar").installed && !row("calendar").enabled);
        assert_eq!(row("calendar").package, None);
        // A curated module missing from mods-available is offered by its package.
        assert!(!row("redis").installed && row("redis").package == Some("redis"));
        assert!(row("gd").installed && !row("gd").enabled);
        assert!(rows.iter().all(|r| is_module_name(&r.module)));
        assert_eq!(
            extension_toggle_argv(
                OsFamily::Debian,
                "8.3",
                "/etc/php/8.3/fpm/conf.d",
                row("intl"),
                false
            )
            .unwrap(),
            names(&["/usr/sbin/phpdismod", "-v", "8.3", "-s", "fpm", "intl"])
        );
        assert_eq!(
            php_conf_dir(OsFamily::Debian, "/etc/php/8.3/fpm/php.ini"),
            "/etc/php/8.3/fpm/conf.d"
        );
        assert_eq!(
            extension_package(OsFamily::Debian, "8.3", "intl"),
            "php8.3-intl"
        );
    }

    #[test]
    fn a_module_whose_package_was_removed_is_not_taken_for_installed() {
        let list = "/.\n/usr/lib/php\n/usr/lib/php/20230831\n/usr/lib/php/20230831/calendar.so\n";
        assert_eq!(
            module_folder(list),
            Some(PathBuf::from("/usr/lib/php/20230831"))
        );
        assert_eq!(module_folder("/usr/share/doc/php8.3-common\n"), None);

        let folder = std::env::temp_dir().join(format!("xp-modules-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("soap.so"), "").unwrap();
        let there = |ini: &str| modules_exist(ini, &folder);
        assert!(there("; priority=20\nextension=soap.so\n"));
        assert!(there("extension = \"soap\"\n"));
        assert!(there("extension='soap.so' ; for the shop\n"));
        assert!(there("; built in\nopcache.jit=off\n"));
        assert!(!there("; priority=00\nzend_extension=ioncube_loader.so\n"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_extension_of_another_server_is_looked_for_under_each_name_its_package_may_have() {
        let of = |family, version, module| extension_packages(family, version, module);
        assert_eq!(
            of(OsFamily::Debian, "5.6", "mcrypt"),
            names(&["php5.6-mcrypt"])
        );
        assert_eq!(
            of(OsFamily::Debian, "7.4", "pdo_dblib"),
            names(&["php7.4-sybase"])
        );
        assert_eq!(
            of(OsFamily::Debian, "8.3", "apcu_bc"),
            names(&["php8.3-apcu-bc"])
        );
        let remi = of(OsFamily::Rhel, "8.3", "mcrypt");
        assert!(remi.contains(&"php83-php-pecl-mcrypt".to_owned()));
        assert_eq!(remi[0], "php83-php-mcrypt");
        let redis = of(OsFamily::Rhel, "5.6", "redis");
        assert!(redis.contains(&"php56-php-pecl-redis4".to_owned()));
    }

    #[test]
    fn the_ioncube_loader_is_offered_for_each_version_ioncube_makes_it_for() {
        let offered = |family, version: &str| {
            extension_rows(family, version, &[], &[], &[])
                .into_iter()
                .find(|r| r.module == IONCUBE_LOADER)
                .map(|r| (r.package, r.installed))
        };
        let version = |v: &&str| offered(OsFamily::Debian, v).is_some();
        let made: Vec<&str> = SUPPORTED_PHP_VERSIONS
            .iter()
            .copied()
            .filter(version)
            .collect();
        assert_eq!(
            made,
            [
                "5.6", "7.0", "7.1", "7.2", "7.3", "7.4", "8.1", "8.2", "8.3", "8.4", "8.5"
            ]
        );
        assert_eq!(
            offered(OsFamily::Rhel, "8.4"),
            Some((Some("ioncube-loader"), false))
        );
        // Remi has a package of it; the Debian family's is made on the server.
        let names = |family| extension_packages(family, "8.4", IONCUBE_LOADER);
        assert_eq!(names(OsFamily::Rhel)[0], "php84-php-ioncube-loader");
        assert_eq!(names(OsFamily::Debian), ["php8.4-ioncube-loader"]);
        assert!(packs_loader(OsFamily::Debian, "8.4", IONCUBE_LOADER));
        assert!(!packs_loader(OsFamily::Rhel, "8.4", IONCUBE_LOADER));
        assert!(!packs_loader(OsFamily::Debian, "8.0", IONCUBE_LOADER));
        assert!(!packs_loader(OsFamily::Debian, "8.4", "redis"));
        // Its file sorts before the one of OPcache, and is read back as this module.
        assert_eq!(
            priority_module("00-ioncube_loader.ini"),
            Some((IONCUBE_LOADER, true))
        );
    }

    #[test]
    fn remi_extensions_rename_their_own_php_d_file() {
        let conf = "/etc/opt/remi/php83/php.d";
        let rows = extension_rows(
            OsFamily::Rhel,
            "8.3",
            &names(&[
                "10-opcache.ini",
                "20-xdebug.ini.disabled",
                "40-x.y.ini",
                "20-gd.ini.disabled",
                "20-gd.ini",
            ]),
            &[],
            &names(&["php83-php-pecl-redis5"]),
        );
        let row = |m: &str| rows.iter().find(|r| r.module == m).unwrap();
        assert!(
            row("gd").enabled,
            "the loaded .ini wins over a disabled copy"
        );
        assert!(row("xdebug").installed && !row("xdebug").enabled);
        assert!(row("redis").installed && !row("redis").enabled && row("redis").file.is_none());
        assert_eq!(
            extension_toggle_argv(OsFamily::Rhel, "8.3", conf, row("xdebug"), true).unwrap(),
            names(&[
                "/usr/bin/mv",
                "-T",
                "--",
                "/etc/opt/remi/php83/php.d/20-xdebug.ini.disabled",
                "/etc/opt/remi/php83/php.d/20-xdebug.ini"
            ])
        );
        assert_eq!(
            extension_toggle_argv(OsFamily::Rhel, "8.3", conf, row("opcache"), false).unwrap(),
            names(&[
                "/usr/bin/mv",
                "-T",
                "--",
                "/etc/opt/remi/php83/php.d/10-opcache.ini",
                "/etc/opt/remi/php83/php.d/10-opcache.ini.disabled"
            ])
        );
        // No file is known for a module that is not installed, so there is nothing to rename.
        assert!(extension_toggle_argv(OsFamily::Rhel, "8.3", conf, row("redis"), true).is_none());
        assert_eq!(
            extension_package(OsFamily::Rhel, "8.3", "redis"),
            "php83-php-pecl-redis5"
        );
        assert_eq!(
            pool_reload_step("8.3").argv,
            names(&[
                "/usr/bin/systemctl",
                "try-reload-or-restart",
                "--",
                "xpanel-php-fpm-*-8.3.service"
            ])
        );
    }
}
