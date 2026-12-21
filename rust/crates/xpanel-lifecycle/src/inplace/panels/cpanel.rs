//! cPanel & WHM: what it installs and owns, read on a lab server (section 14.7), and its account
//! list from `/var/cpanel/users`.

use super::{key_values, list_dir, read_text, valid_user};
use crate::error::Result;
use crate::inplace::model::{Host, HostingPackage, Panel, PanelFacts};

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
        "wp-toolkit*",
        "sw-engine*",
        "plesk-lib*",
        "plesk-lmlib",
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
    // Every job cPanel adds to root's schedule runs a program below its own folder.
    cron_marks: &["/usr/local/cpanel/", "/scripts/", "/var/cpanel/"],
    measured: Some("cPanel 11.138.0.46 on AlmaLinux 9.9"),
};

/// The first word of `/usr/local/cpanel/version` (`11.138.0.5`).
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
