//! CyberPanel: what it installs and owns, read on a lab server (section 14.7), and its sites
//! from its own `cyberpanel` database.

use std::collections::BTreeSet;

use super::{db_client, read_text, sql, valid_package};
use crate::error::{LifecycleError, Result};
use crate::inplace::model::{Host, HostingPackage, Panel, PanelFacts, ServerFacts};
use crate::inplace::system::{run, run_ok};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Cyberpanel,
    markers: &["/usr/local/CyberCP/version.txt"],
    version_file: Some("/usr/local/CyberCP/version.txt"),
    monitor_units: &[],
    units: &[
        "lscpd",
        "lshttpd",
        "lsws",
        "openlitespeed",
        "fastapi_ssh_server",
        "gunicorn",
        "firewalld",
    ],
    packages: &["openlitespeed", "lsphp*", "ols-*", "firewalld"],
    package_sources: &[
        "/etc/apt/sources.list.d/lst_debian_repo.list",
        "/etc/yum.repos.d/litespeed.repo",
    ],
    paths: &[
        "/usr/local/CyberCP",
        "/usr/local/CyberPanel",
        "/usr/local/lsws",
        "/usr/local/lscp",
        "/etc/cyberpanel",
        "/usr/bin/cyberpanel",
        "/etc/sudoers.d/cyberpanel-*",
        "/etc/profile.d/cyberpanel.sh",
        // The queries Postfix asked its database with, and their password.
        "/etc/postfix/mysql-*.cf",
        "/etc/systemd/system/lscpd.service",
        "/etc/systemd/system/lshttpd.service",
        "/etc/systemd/system/lsws.service",
        "/etc/systemd/system/openlitespeed.service",
        "/etc/systemd/system/fastapi_ssh_server.service",
        "/root/.acme.sh",
        "/home/cyberpanel",
    ],
    system_users: &["cyberpanel", "lscpd", "lsadm", "vmail", "ftpuser"],
    databases: &["cyberpanel"],
    mail_roots: &["/home/vmail"],
    // A site's backups are in its home (`/home/<domain>/backup`).
    backups: &[],
    // A site's logs are in its home (`/home/<domain>/logs`).
    logs: &[],
    // Its webmail keeps its data in the `cyberpanel` database (`wm_*`), dropped by the cleanup
    // once the mapping shows the contacts carried.
    webmail: &[],
    unmount: None,
    settings: &[
        "/etc/cyberpanel",
        "/usr/local/lsws/conf/httpd_config.conf",
        "/etc/mysql",
        "/etc/postfix/main.cf",
        "/etc/postfix/master.cf",
        "/etc/firewalld",
    ],
    // The last one restarts the web server after a change of an `.htaccess`.
    cron_marks: &["/usr/local/CyberCP/", "acme.sh", "/usr/local/lsws/cgid"],
    measured: Some("CyberPanel 3.0 build 22 on Ubuntu 22.04"),
};

/// The folders of the programs the panel's services start: its web server, the panel's own web
/// server and the panel.
pub const PROGRAMS: &[&str] = &["/usr/local/lsws", "/usr/local/lscp", "/usr/local/CyberCP"];

/// The command line of a watchdog: a loop of the panel's own, in no unit of its own, that starts
/// a server again each minute it finds it down.
const WATCHDOG: &str = "^([^ ]*/)?bash (/etc/cyberpanel/watchdog[.]sh|/usr(/local)?/bin/watchdog) ";

/// The link the panel's installer makes to its watchdog, and where it leads.
pub const WATCHDOG_LINK: [&str; 2] = ["/usr/local/bin/watchdog", "/etc/cyberpanel/watchdog.sh"];

/// The watchdogs that run, each as its script and the server it watches.
pub fn watchdogs(host: &dyn Host) -> Result<BTreeSet<String>> {
    let out = run(host, &["pgrep", "-a", "-f", WATCHDOG])?;
    // `<pid> bash <script> <server> ...`; nothing where none runs.
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().skip(2);
            Some(format!("{} {}", words.next()?, words.next()?))
        })
        .collect())
}

pub fn stop_watchdogs(host: &dyn Host) -> Result<()> {
    if !watchdogs(host)?.is_empty() {
        run_ok(host, &["pkill", "-f", WATCHDOG])?;
    }
    Ok(())
}

/// Starts each of `recorded` ([`watchdogs`]) that does not run, outside the rollback's own unit.
pub fn start_watchdogs(host: &dyn Host, recorded: &str) -> Result<()> {
    let now = watchdogs(host)?;
    for watchdog in recorded.lines().filter(|w| !now.contains(*w)) {
        if let Some((script, server)) = watchdog.split_once(' ') {
            let bash = "/bin/bash";
            run_ok(
                host,
                &["systemd-run", "-q", "--collect", bash, script, server],
            )?;
        }
    }
    Ok(())
}

/// Whether a line of `/etc/rc.local` is one of the two the panel's installer adds.
fn watchdog_line(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().take(3).collect();
    matches!(words[..], ["nohup", "watchdog", "lsws" | "mariadb"])
}

/// Whether a line starts something of the panel: a watchdog, or the acme.sh its installer adds to
/// root's shells, which name an error at every start once its folder is gone.
pub fn start_line(line: &str) -> bool {
    watchdog_line(line) || line.contains("\"/root/.acme.sh/acme.sh.")
}

/// Whether the panel's installer made this `/etc/rc.local` and no one added to it.
pub fn made_boot_file(text: &str) -> bool {
    const PID_MAX: &str = "echo 1000000 > /proc/sys/kernel/pid_max";
    let mut lines = text.lines().map(str::trim);
    lines.clone().any(|l| l == PID_MAX)
        && lines.all(|l| {
            let own = [
                "",
                "#!/bin/bash",
                PID_MAX,
                "echo 1 > /sys/kernel/mm/ksm/run",
            ];
            own.contains(&l) || watchdog_line(l)
        })
}

/// `version.txt` holds `{"version": "3.0", "build": 22}`: named `3.0 build 22`.
pub(super) fn version(host: &dyn Host) -> Option<String> {
    let v: serde_json::Value =
        serde_json::from_str(&read_text(host, "/usr/local/CyberCP/version.txt")?).ok()?;
    let version = v["version"].as_str()?;
    Some(match &v["build"] {
        serde_json::Value::Number(b) => format!("{version} build {b}"),
        serde_json::Value::String(b) if !b.is_empty() => format!("{version} build {b}"),
        _ => version.to_owned(),
    })
}

fn cyberpanel_db(host: &dyn Host, statement: &str) -> Result<Vec<Vec<String>>> {
    let mut client = db_client(host, Panel::Cyberpanel);
    client.push("--database=cyberpanel".to_owned());
    sql(host, &client, statement).ok_or_else(|| {
        LifecycleError::prerequisite(
            "INPLACE_CYBERPANEL_DB",
            "CyberPanel's database did not answer root, so its sites cannot be listed: the database server must run, and /root/.my.cnf must hold its administrator's user and password (CyberPanel keeps the password in /etc/cyberpanel/mysqlPassword)",
        )
    })
}

/// The default nameservers its DNS page saves, one a line, and the email of its administrator. The
/// host name is the server's own.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let names = read_text(host, "/home/cyberpanel/defaultNameservers").unwrap_or_default();
    ServerFacts {
        nameservers: Some(
            names
                .lines()
                .map(|n| n.trim().trim_end_matches('.').to_owned())
                .filter(|n| !n.is_empty())
                .collect(),
        ),
        admin_email: cyberpanel_db(
            host,
            "SELECT email FROM loginSystem_administrator WHERE type = 1 ORDER BY id LIMIT 1",
        )
        .ok()
        .and_then(|rows| rows.into_iter().next()?.into_iter().next())
        .filter(|e| !e.is_empty()),
        ..ServerFacts::default()
    }
}

/// Every website, named by its domain as the reader and the transfer name it.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    Ok(cyberpanel_db(
        host,
        "SELECT domain FROM websiteFunctions_websites ORDER BY domain",
    )?
    .into_iter()
    .filter_map(|r| r.into_iter().next())
    .map(|d| d.to_ascii_lowercase())
    .filter(|d| xpanel_os::validate::is_domain_name(d))
    .collect())
}

const PACKAGE_FIELDS: [&str; 6] = [
    "diskSpace",
    "bandwidth",
    "emailAccounts",
    "dataBases",
    "ftpAccounts",
    "allowedDomains",
];

/// Each package with its limits.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let rows = cyberpanel_db(
        host,
        "SELECT `packageName`, `diskSpace`, `bandwidth`, `emailAccounts`, `dataBases`, `ftpAccounts`, `allowedDomains` FROM `packages_package` ORDER BY `packageName`",
    )?;
    Ok(rows
        .into_iter()
        .filter(|r| r.len() == 1 + PACKAGE_FIELDS.len() && valid_package(&r[0]))
        .map(|r| HostingPackage {
            name: r[0].clone(),
            limits: PACKAGE_FIELDS
                .iter()
                .zip(&r[1..])
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        })
        .collect())
}
