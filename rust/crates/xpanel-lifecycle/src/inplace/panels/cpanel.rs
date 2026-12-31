//! cPanel & WHM: what it installs and owns, read on a lab server (section 14.7), and its account
//! list from `/var/cpanel/users`.

use std::net::IpAddr;

use super::{exists, key_values, list_dir, notice, read_text, valid_user};
use crate::error::Result;
use crate::inplace::model::{
    Host, HostingPackage, Notice, Panel, PanelFacts, Retired, ServerFacts,
};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Cpanel,
    markers: &["/usr/local/cpanel/cpanel"],
    version_file: Some("/usr/local/cpanel/version"),
    // chkservd under tailwatchd starts a stopped server again.
    monitor_units: &["tailwatchd"],
    units: &[
        "cpanel",
        "cpanel-onboot",
        "cpanellogd",
        "cpdavd",
        "cpgreylistd",
        "cphulkd",
        "cpipv6",
        "cpcleartaskqueue",
        "queueprocd",
        "dnsadmin",
        "p0f",
        "cpanel_php_fpm",
        "apache_php_fpm",
        "cpanelquotaonboot",
        "ipaliases",
        "securetmp",
        "smtpmailgidonly",
        "mailman",
        "fastmail",
        "comet-license-sync",
        "cpsrvd",
        "ea-php*-php-fpm",
        "imunify*",
        "aibolit-resident",
        "wp-toolkit-*",
        "sw-engine",
        "ea-podman-user-managers",
        "initialize_*_plugin",
    ],
    packages: &[
        "cpanel-*",
        "ea-*",
        "alt-*",
        "imunify*",
        "ai-bolit",
        "rustbolit",
        "app-version-detector",
        "yum-plugin-universal-hooks",
        "wp-toolkit*",
        "sw-engine*",
        "plesk-lib*",
        "plesk-lmlib",
        "plesk-rdbmspp",
        "libaps",
    ],
    package_sources: &[
        "/etc/yum.repos.d/EA4.repo",
        "/etc/yum.repos.d/cpanel-plugins.repo",
        "/etc/yum.repos.d/imunify*.repo",
        "/etc/yum.repos.d/alt-common-els*.repo",
        "/etc/yum.repos.d/wp-toolkit-cpanel.repo",
    ],
    paths: &[
        "/usr/local/cpanel",
        "/var/cpanel",
        "/etc/cpanel",
        "/usr/local/apache",
        "/opt/cpanel",
        "/scripts",
        "/var/named",
        // The servers of the nginx in front of Apache, cPanel's own or Engintron's: xPanel's nginx
        // reads every `conf.d/*.conf`. Engintron writes its part again each minute.
        "/etc/nginx/conf.d/*",
        "/etc/nginx/utilities",
        "/opt/engintron",
        "/usr/local/sbin/engintron",
        "/etc/exim.conf",
        "/etc/exim.conf.local",
        "/etc/exim.pl",
        "/etc/exim.pl.local",
        "/etc/valiases",
        "/etc/vdomainaliases",
        "/etc/vfilters",
        "/etc/localdomains",
        "/etc/remotedomains",
        "/etc/secondarymx",
        "/etc/userdomains",
        "/etc/trueuserdomains",
        "/etc/trueuserowners",
        "/etc/domainusers",
        "/etc/userdatadomains",
        "/etc/userdatadomains.json",
        "/etc/demousers",
        "/etc/chkserv.d",
        "/etc/wwwacct.conf",
        "/etc/cpupdate.conf",
        "/etc/cpspamd.conf",
        "/etc/cron.d/cpanel*",
        "/etc/cron.d/backup_jobs_helper",
        "/etc/cron.d/comet_*",
        "/etc/cron.d/imunify-*",
        "/etc/cron.d/wp-toolkit-update",
        "/etc/cron.d/mailman",
        "/etc/profile.d/cpanel-user-commands.sh",
        "/etc/profile.d/locallib.sh",
        "/etc/profile.d/locallib.csh",
        "/etc/sudoers.d/48-wp-toolkit",
        "/etc/systemd/system/cpanel*.service",
        "/etc/systemd/system/cpcleartaskqueue.service",
        "/etc/systemd/system/cpdavd.service",
        "/etc/systemd/system/cpgreylistd.service",
        "/etc/systemd/system/cphulkd.service",
        "/etc/systemd/system/cpipv6.service",
        "/etc/systemd/system/apache_php_fpm.service",
        "/etc/systemd/system/dnsadmin.service",
        "/etc/systemd/system/exim.service",
        "/etc/systemd/system/dovecot.service",
        "/etc/systemd/system/fastmail.service",
        "/etc/systemd/system/ipaliases.service",
        "/etc/systemd/system/mailman.service",
        "/etc/systemd/system/p0f.service",
        "/etc/systemd/system/queueprocd.service",
        "/etc/systemd/system/securetmp.service",
        "/etc/systemd/system/smtpmailgidonly.service",
        "/etc/systemd/system/spamd.service",
        "/etc/systemd/system/tailwatchd.service",
        "/etc/systemd/system/comet-license-sync.service",
        "/etc/systemd/system/initialize_*_plugin.*",
        "/etc/logrotate.d/comet_*",
        "/etc/logrotate.d/exim",
        "/etc/logrotate.d/modsecurity_logs",
        "/etc/logrotate.d/nscd_logs",
        "/etc/logrotate.d/imunify*",
        "/etc/logrotate.d/wp-toolkit*",
        "/etc/logrotate.d/sw-engine",
        "/etc/logrotate.d/webapp_health_sweep",
        "/etc/logrotate.d/ea-php*",
        "/opt/imunify360",
        "/var/imunify360",
        "/home/virtfs",
    ],
    system_users: &[
        "cpanel",
        "cpanelcabcache",
        "cpanellogin",
        "cpaneleximfilter",
        "cpaneleximscanner",
        "cpanelroundcube",
        "cpanelconnecttrack",
        "cpanelanalytics",
        "cpses",
        "cpanelphppgadmin",
        "cpanelphpmyadmin",
        "mailman",
        "mailnull",
        "wp-toolkit",
        "_imunify",
    ],
    // Webmail's own database holds the users' contacts and settings: never retired here.
    databases: &["cphulkd", "eximstats", "leechprotect", "modsec", "whmxfer"],
    // Mail is in the homes already (`~/mail/<d>/<l>`).
    mail_roots: &[],
    backups: &["/backup"],
    logs: &[
        "/etc/apache2/logs/domlogs/{domain}",
        "/etc/apache2/logs/domlogs/{domain}-ssl_log",
        "/etc/apache2/logs/domlogs/{domain}-bytes_log",
    ],
    // Roundcube is part of `/usr/local/cpanel`; its data is in the homes (`~/etc/<d>/<l>.rcube.db`).
    webmail: &[],
    unmount: Some("/home/virtfs"),
    settings: &[
        "/var/cpanel/cpanel.config",
        "/var/cpanel/packages",
        "/var/cpanel/features",
        "/var/cpanel/mainip",
        "/var/cpanel/resellers",
        "/var/cpanel/nameserverips.yaml",
        "/etc/wwwacct.conf",
        "/etc/exim.conf.localopts",
        "/etc/my.cnf",
        "/etc/ips",
        "/etc/nameserverips",
    ],
    // Every job cPanel adds to root's schedule runs a program below its own folder; Engintron adds
    // one to `/etc/crontab`.
    cron_marks: &[
        "/usr/local/cpanel/",
        "/scripts/",
        "/var/cpanel/",
        "/etc/nginx/utilities/",
    ],
    measured: Some("cPanel 11.138.0.46 on AlmaLinux 9.9"),
};

/// The first word of `/usr/local/cpanel/version` (`11.138.0.5`).
/// The host name (`HOST`), nameservers (`NS` to `NS4`) and contact (`CONTACTEMAIL`) of
/// `/etc/wwwacct.conf`, one `KEY value` a line.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let Some(text) = read_text(host, "/etc/wwwacct.conf") else {
        return ServerFacts::default();
    };
    let get = |key: &str| {
        text.lines()
            .find_map(|l| {
                let (k, v) = l.trim().split_once(char::is_whitespace)?;
                (k == key).then(|| v.trim().to_owned())
            })
            .filter(|v| !v.is_empty())
    };
    ServerFacts {
        hostname: get("HOST"),
        nameservers: Some(
            ["NS", "NS2", "NS3", "NS4"]
                .iter()
                .filter_map(|k| get(k))
                .collect(),
        ),
        admin_email: get("CONTACTEMAIL"),
        ..ServerFacts::default()
    }
}

pub(super) fn version(host: &dyn Host) -> Option<String> {
    first_word(&read_text(host, "/usr/local/cpanel/version")?)
}

pub(super) fn first_word(text: &str) -> Option<String> {
    text.split_whitespace().next().map(str::to_owned)
}

/// Every account cPanel records, one file each in `/var/cpanel/users`; `system` is cPanel's own.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    Ok(list_dir(host, "/var/cpanel/users")?
        .into_iter()
        .filter(|(name, is_dir)| !is_dir && name != "system" && valid_user(name))
        .map(|(name, _)| name)
        .collect())
}

/// Names the settings of the nginx in front of Apache that leave: the administrator may have written
/// rules of his own there.
pub(super) fn front_notice(host: &dyn Host, retired: &Retired) -> Option<Notice> {
    const RULES: &str = "/etc/nginx/custom_rules";
    let mut files: Vec<String> = (retired.paths.iter())
        .filter(|p| p.starts_with("/etc/nginx/conf.d"))
        .map(|p| p.display().to_string())
        .collect();
    if files.is_empty() {
        return None;
    }
    let whose = if exists(host, "/opt/engintron") {
        "Engintron's nginx"
    } else {
        "the nginx"
    };
    files.extend(exists(host, RULES).then(|| RULES.to_owned()));
    Some(notice(
        "front-server-leaves",
        format!(
            "{whose} in front of Apache leaves with cPanel, and xPanel's own takes its place. Rules written by hand in its settings do not come along: look through {} before you start",
            files.join(", ")
        ),
        None,
    ))
}

/// The addresses `ipaliases` adds at each start: `address:netmask:broadcast` lines of `/etc/ips`.
pub(super) fn addresses(host: &dyn Host) -> Vec<IpAddr> {
    read_text(host, "/etc/ips")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split(':').next()?.trim().parse().ok())
        .collect()
}

/// Each package of `/var/cpanel/packages` with the limits it holds.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let mut out = Vec::new();
    for (name, is_dir) in list_dir(host, "/var/cpanel/packages")? {
        if is_dir || !super::valid_package(&name) {
            continue;
        }
        if let Some(text) = read_text(host, &format!("/var/cpanel/packages/{name}")) {
            out.push(HostingPackage {
                name,
                limits: key_values(&text),
            });
        }
    }
    Ok(out)
}

/// What cPanel, DirectAdmin and aaPanel keep the system's package tool from installing, over their
/// versions.
const EXCLUDED: &[&str] = &[
    "*ftp*",
    "MariaDB*",
    "MariaDB-server*",
    "MySQL*",
    "apache*",
    "bind*",
    "bind-chroot",
    "bind-chroot*",
    "courier*",
    "da_*",
    "dovecot*",
    "exim*",
    "filesystem",
    "httpd",
    "httpd*",
    // As aaPanel writes it.
    "mairadb",
    "mariadb*",
    "mariadb-server*",
    "mod_*",
    "mod_ssl*",
    "mydns*",
    "mysql",
    "mysql*",
    "mysql-community-server*",
    "mysql-server*",
    "nginx",
    "nginx*",
    "nsd*",
    "p0f",
    "php",
    "php*",
    "proftpd*",
    "pure-ftpd*",
    "python-psutil",
    "python2-psutil",
    "sendmail*",
    "spamassassin*",
    "squirrelmail*",
    "vsftpd",
];

/// A file of `/etc/pam.d` without cPHulk's module, which cPanel makes every login need, or None
/// where it does not name it. The module goes with cPanel's packages, and a login without it would
/// be refused.
pub fn without_login_guard(settings: &str) -> Option<String> {
    let guard = |line: &str| line.split_whitespace().any(|w| w.ends_with("pam_hulk.so"));
    settings.lines().any(guard).then(|| {
        let kept = settings.lines().filter(|line| !guard(line));
        kept.flat_map(|line| [line, "\n"]).collect()
    })
}

/// A shell's settings without the blocks cPanel adds (`User Commands`, `local::lib`), or None where
/// they hold no whole one. They take `PATH` from cPanel's own perl, and without it `PATH` is empty.
pub fn without_shell_blocks(settings: &str) -> Option<String> {
    let mark = |line: &str, end: &str| {
        let line = line.trim();
        line.starts_with("#cPanel Added ") && line.ends_with(end)
    };
    let (mut own, mut found) = (false, false);
    let mut out = String::with_capacity(settings.len());
    for line in settings.split_inclusive('\n') {
        own |= mark(line, " -- BEGIN");
        if !own {
            out.push_str(line);
        } else if mark(line, " -- END") {
            (own, found) = (false, true);
        }
    }
    // One without its end may hold lines of the administrator's.
    (found && !own).then_some(out)
}

/// dnf's settings without the packages the panel excludes, or None where it excludes none. What an
/// administrator added to the same line stays.
pub fn without_exclusions(settings: &str) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(settings.len());
    for line in settings.lines() {
        if let Some((key, list)) = line.split_once('=')
            && matches!(key.trim(), "exclude" | "excludepkgs")
        {
            let all: Vec<&str> = list
                .split([' ', '\t', ','])
                .filter(|w| !w.is_empty())
                .collect();
            let own: Vec<&str> = (all.iter().copied())
                .filter(|w| !EXCLUDED.contains(w))
                .collect();
            if own.len() < all.len() {
                found = true;
                if !own.is_empty() {
                    out.push_str(&format!("{}={}\n", key.trim(), own.join(" ")));
                }
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    found.then_some(out)
}
