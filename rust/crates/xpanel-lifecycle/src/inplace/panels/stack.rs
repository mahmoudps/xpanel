//! The servers every panel brings. xPanel runs nginx (with Apache or OpenLiteSpeed), PHP-FPM,
//! Postfix with OpenDKIM, Dovecot, PowerDNS with its BIND backend, Pure-FTPd and the server's
//! MariaDB. Where a panel already runs one of those from the system's packages, the package stays
//! and only its settings change; Exim, BIND `named`, vsftpd, ProFTPD and qmail are replaced on
//! every server. The database server, its packages and its package source are never retired: it
//! is often newer than the system's own and keeps serving the databases where they lie. One list
//! for every panel and for the engine; read on the lab servers of IN-PLACE-RESTRUCTURE.md.

use super::{Installed, glob_match};
use crate::inplace::model::{Panel, Stack};

/// The units of the servers xPanel replaces on every server (`.service` left out).
pub const REPLACED_UNITS: &[&str] = &[
    "exim",
    "exim4",
    "named",
    "named-chroot",
    "bind9",
    "vsftpd",
    "proftpd",
    "qmail",
];

/// Their packages on Debian and Ubuntu. BIND's tools (`bind9-dnsutils`, `bind9-host`) stay.
pub const REPLACED_PACKAGES_DEBIAN: &[&str] = &[
    "exim4",
    "exim4-*",
    "bind9",
    "vsftpd",
    "proftpd",
    "proftpd-*",
    "qmail",
    "qmail-*",
];

/// Their packages on Enterprise Linux. `bind-utils` and `bind-libs` stay.
pub const REPLACED_PACKAGES_RHEL: &[&str] = &[
    "exim",
    "bind",
    "bind-chroot",
    "vsftpd",
    "proftpd",
    "proftpd-*",
    "qmail",
];

/// Their settings, quarantined with them.
pub const REPLACED_CONFIG: &[&str] = &[
    "/etc/exim4",
    "/etc/bind",
    "/etc/named.conf",
    "/etc/named",
    "/etc/vsftpd.conf",
    "/etc/vsftpd",
    "/etc/proftpd",
    "/etc/proftpd.conf",
];

/// Their queues and logs. A package deletes them with itself, so they are moved aside first.
pub const REPLACED_STATE: &[&str] = &[
    "/var/spool/exim4",
    "/var/spool/exim",
    "/var/log/exim4",
    "/var/log/exim",
];

/// Packages never retired, whatever a panel's lists say: the database server and its client
/// libraries.
pub const KEPT_PACKAGES: &[&str] = &[
    "mariadb*",
    "MariaDB-*",
    "galera*",
    "mysql-common",
    "libmariadb*",
    "mysql-server*",
    "mysql-community-*",
];

/// Units xPanel runs under the same names: never retired, whichever package brought them. A
/// panel's own build of one of these (EA4's Apache, cPanel's Dovecot) goes with its package.
pub const XPANEL_UNITS: &[&str] = &[
    "nginx",
    "httpd",
    "apache2",
    "postfix",
    "dovecot",
    "opendkim",
    "pdns",
    "pure-ftpd",
    "pure-ftpd-mysql",
    "mariadb",
    "mysql",
    "mysqld",
    "php*-fpm",
    "cron",
    "crond",
];

/// What runs OpenLiteSpeed, kept when xPanel is installed with `--engine=openlitespeed`: its
/// units, packages, admin user, folders and package sources.
pub const OPENLITESPEED_UNITS: &[&str] = &["lshttpd", "lsws", "openlitespeed"];
pub const OPENLITESPEED_PACKAGES: &[&str] = &["openlitespeed", "lsphp*", "ols-*"];
pub const OPENLITESPEED_USERS: &[&str] = &["lsadm"];
pub const OPENLITESPEED_PATHS: &[&str] = &[
    "/usr/local/lsws",
    "/etc/systemd/system/lshttpd.service",
    "/etc/systemd/system/lsws.service",
    "/etc/systemd/system/openlitespeed.service",
    "/etc/apt/sources.list.d/lst_debian_repo.list",
    "/etc/yum.repos.d/litespeed.repo",
];

/// Plesk's mail servers stay with their settings replaced.
const PLESK_KEPT: &[&str] = &["*postfix*", "*dovecot*"];

/// Whether a package stays on a server of `panel`.
pub fn kept(panel: Panel, package: &str) -> bool {
    let panel_kept: &[&str] = if panel == Panel::Plesk {
        PLESK_KEPT
    } else {
        &[]
    };
    KEPT_PACKAGES
        .iter()
        .chain(panel_kept)
        .any(|g| glob_match(g, package))
}

/// Settings of the servers kept in the snapshot.
pub const CONFIG: &[&str] = &[
    "/etc/apache2",
    "/etc/httpd",
    "/etc/nginx",
    "/etc/php",
    "/etc/php.d",
    "/etc/php-fpm.d",
    "/etc/php.ini",
    "/etc/mysql",
    "/etc/my.cnf",
    "/etc/my.cnf.d",
    "/etc/exim4",
    "/etc/postfix",
    "/etc/dovecot",
    "/etc/bind",
    "/etc/named.conf",
    "/etc/powerdns",
    "/etc/pdns",
    "/etc/vsftpd.conf",
    "/etc/pure-ftpd",
    "/etc/proftpd",
    "/etc/opendkim",
    "/etc/opendkim.conf",
    "/etc/roundcube",
    "/etc/phpmyadmin",
];

/// What serves or changes an account: stopped before the cutover moves anything.
pub const FREEZE_SERVICES: &[&str] = &[
    "apache2",
    "httpd",
    "nginx",
    "lshttpd",
    "lsws",
    "openlitespeed",
    "exim4",
    "exim",
    "postfix",
    "dovecot",
    "vsftpd",
    "pure-ftpd",
    "pure-ftpd-mysql",
    "proftpd",
    "cron",
    "crond",
];

/// Server settings every snapshot keeps, beside the panel's own. Certbot's certificates are
/// here, not among any server's settings: they stay where they are.
pub const COMMON_SETTINGS: &[&str] = &[
    "/etc/letsencrypt",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/resolv.conf",
    "/etc/timezone",
    "/etc/sysctl.conf",
    "/etc/sysctl.d",
    "/etc/security/limits.conf",
    "/etc/security/limits.d",
    "/etc/iptables.rules",
    "/etc/iptables",
    "/etc/nftables.conf",
    "/etc/sysconfig/nftables.conf",
    "/etc/ufw",
    "/etc/firewalld",
    "/etc/fail2ban/jail.local",
    "/etc/fail2ban/jail.d",
];

/// The identity files and schedules every snapshot keeps.
pub const IDENTITY: &[&str] = &[
    "/etc/passwd",
    "/etc/group",
    "/etc/shadow",
    "/etc/gshadow",
    "/var/spool/cron",
];

/// Schemas that belong to a panel or to the database server, never to an account.
pub const SYSTEM_SCHEMAS: &[&str] = &[
    "mysql",
    "information_schema",
    "performance_schema",
    "sys",
    "psa",
    "apsc",
    "cyberpanel",
    "roundcube",
    "roundcubemail",
    "phpmyadmin",
    "horde",
    "leechprotect",
    "cphulkd",
    "eximstats",
    "modsec",
    "whmxfer",
    "da_roundcube",
];

/// Panel databases that also hold customers' rows (webmail contacts, identities, settings): the
/// cleanup drops one only once the mapping report shows its rows carried.
pub const WEBMAIL_DATABASES: &[&str] = &[
    "roundcube",
    "roundcubemail",
    "da_roundcube",
    "cpanelroundcube",
];

/// CyberPanel's own database, which also holds its webmail's contacts (`wm_contacts`).
pub const CYBERPANEL_DATABASE: &str = "cyberpanel";

/// The stack as its installed packages and running units name it; `php` adds the versions read
/// elsewhere (the command line's, Plesk's folders).
pub(super) fn read(installed: &[Installed], active: &[String], php: &[String]) -> Stack {
    let has = |patterns: &[&str]| {
        installed
            .iter()
            .any(|p| patterns.iter().any(|g| glob_match(g, &p.name)))
    };
    let runs = |names: &[&str]| active.iter().any(|u| names.contains(&u.as_str()));
    let mut stack = Stack::default();
    let add = |list: &mut Vec<String>, name: &str, found: bool| {
        if found && !list.iter().any(|n| n == name) {
            list.push(name.to_owned());
        }
    };
    add(
        &mut stack.web,
        "apache",
        has(&["apache2", "httpd", "ea-apache24"]) || runs(&["apache2", "httpd"]),
    );
    add(
        &mut stack.web,
        "nginx",
        has(&["nginx", "ea-nginx"]) || runs(&["nginx"]),
    );
    add(
        &mut stack.web,
        "openlitespeed",
        has(&["openlitespeed"]) || runs(&["lshttpd", "openlitespeed"]),
    );
    add(
        &mut stack.web,
        "litespeed",
        has(&["lsws"]) || runs(&["lsws"]),
    );
    add(
        &mut stack.mail,
        "exim",
        has(&["exim", "exim4", "exim4-daemon-*", "cpanel-exim"]) || runs(&["exim", "exim4"]),
    );
    add(
        &mut stack.mail,
        "postfix",
        has(&["postfix"]) || runs(&["postfix"]),
    );
    add(
        &mut stack.mail,
        "dovecot",
        has(&["dovecot", "dovecot-core", "cpanel-dovecot*"]) || runs(&["dovecot"]),
    );
    add(
        &mut stack.mail,
        "courier",
        has(&["courier-imap", "courier-imap-*"]) || runs(&["courier-imap"]),
    );
    add(
        &mut stack.dns,
        "bind",
        has(&["bind", "bind9", "bind-chroot"]) || runs(&["named", "bind9"]),
    );
    add(
        &mut stack.dns,
        "powerdns",
        has(&["pdns", "pdns-server"]) || runs(&["pdns"]),
    );
    add(
        &mut stack.firewall,
        "firewalld",
        has(&["firewalld"]) || runs(&["firewalld"]),
    );
    add(&mut stack.firewall, "csf", runs(&["csf", "lfd"]));
    add(&mut stack.firewall, "ufw", has(&["ufw"]) && runs(&["ufw"]));
    add(&mut stack.firewall, "nftables", runs(&["nftables"]));
    add(
        &mut stack.firewall,
        "iptables",
        runs(&["iptables", "netfilter-persistent", "hestia-iptables"]),
    );
    for p in installed {
        if let Some(engine) = database_engine(&p.name) {
            let entry = format!("{engine} {}", upstream_version(&p.version));
            if !stack.databases.contains(&entry) {
                stack.databases.push(entry);
            }
        }
        if let Some(v) = php_of(&p.name)
            && !stack.php.contains(&v)
        {
            stack.php.push(v);
        }
    }
    for v in php {
        if !stack.php.contains(v) {
            stack.php.push(v.clone());
        }
    }
    stack.php.sort();
    stack
}

/// The database server among the installed packages: its engine, package and version.
pub(super) fn database_server(installed: &[Installed]) -> Option<(&'static str, &Installed)> {
    installed.iter().find_map(|p| {
        database_engine(&p.name)
            .filter(|e| *e != "postgresql")
            .map(|e| (e, p))
    })
}

/// The database engine a server package installs.
fn database_engine(package: &str) -> Option<&'static str> {
    match package {
        "mariadb-server" | "MariaDB-server" | "mariadb-server-core" => Some("mariadb"),
        "mysql-server" | "mysql-community-server" | "mysql-server-core" | "cpanel-mysql-server" => {
            Some("mysql")
        }
        p if p.starts_with("mariadb-server-1") => Some("mariadb"),
        p if p.starts_with("mysql-server-8") || p.starts_with("mysql-server-5") => Some("mysql"),
        p if p.starts_with("postgresql-server") || p.starts_with("postgresql-1") => {
            Some("postgresql")
        }
        _ => None,
    }
}

/// `1:10.11.8+maria~ubu2204` or `10.11.8-1.el9` as `10.11.8`.
pub(super) fn upstream_version(raw: &str) -> String {
    let v = raw.split_once(':').map_or(raw, |(_, v)| v);
    v.split(['+', '-', '~']).next().unwrap_or(v).to_owned()
}

/// The PHP version a package names (`php8.3-fpm`, `ea-php83`, `lsphp81`, `php83-php-fpm`).
fn php_of(package: &str) -> Option<String> {
    let rest = package
        .strip_prefix("ea-php")
        .or_else(|| package.strip_prefix("lsphp"))
        .or_else(|| package.strip_prefix("alt-php"))
        .or_else(|| package.strip_prefix("php"))?;
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let tail = &rest[digits.len()..];
    // Only the package that runs PHP names a version: `php8.3-fpm`, `ea-php83` and `lsphp83`.
    if !(tail.is_empty() || tail.starts_with("-fpm") || tail == "-php-fpm" || tail == "-cli") {
        return None;
    }
    match digits.as_bytes() {
        [m, b'.', n] | [m, n]
            if m.is_ascii_digit() && n.is_ascii_digit() && (b'5'..=b'9').contains(m) =>
        {
            Some(format!("{}.{}", *m as char, *n as char))
        }
        _ => None,
    }
}

/// The version `php -v` names first (`PHP 8.3.6 (cli) ...` as `8.3`).
pub(super) fn php_cli_version(text: &str) -> Option<String> {
    let v = text.lines().next()?.strip_prefix("PHP ")?;
    let mut parts = v.split(['.', ' ']);
    let (major, minor) = (parts.next()?, parts.next()?);
    (major.len() == 1
        && major.chars().all(|c| c.is_ascii_digit())
        && minor.chars().all(|c| c.is_ascii_digit())
        && !minor.is_empty())
    .then(|| format!("{major}.{minor}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, version: &str) -> Installed {
        Installed {
            name: name.to_owned(),
            version: version.to_owned(),
            bytes: 0,
        }
    }

    #[test]
    fn the_stack_is_named_from_packages_and_running_units() {
        let installed = [
            pkg("nginx", "1.24.0-2ubuntu7"),
            pkg("php8.3-fpm", "8.3.6-0ubuntu0.24.04.1"),
            pkg("php8.1-fpm", "8.1.2"),
            pkg("php-common", "2:93"),
            pkg("php8.3-mysql", "8.3.6"),
            pkg("mariadb-server", "1:10.11.8+maria~ubu2404"),
            pkg("exim4-daemon-heavy", "4.97"),
            pkg("dovecot-core", "1:2.3.21"),
            pkg("bind9", "1:9.18"),
            pkg("ufw", "0.36"),
        ];
        let active = ["nginx".to_owned(), "ufw".to_owned(), "lfd".to_owned()];
        let stack = read(&installed, &active, &["8.2".to_owned(), "8.3".to_owned()]);
        assert_eq!(stack.web, ["nginx"]);
        assert_eq!(stack.php, ["8.1", "8.2", "8.3"]);
        assert_eq!(stack.mail, ["exim", "dovecot"]);
        assert_eq!(stack.databases, ["mariadb 10.11.8"]);
        assert_eq!(stack.dns, ["bind"]);
        assert_eq!(stack.firewall, ["csf", "ufw"]);
    }

    #[test]
    fn php_versions_come_from_each_panel_naming_and_from_the_cli() {
        for (package, version) in [
            ("ea-php83", Some("8.3")),
            ("ea-php74-php-fpm", Some("7.4")),
            ("lsphp81", Some("8.1")),
            ("php7.4-fpm", Some("7.4")),
            ("php83-php-fpm", Some("8.3")),
            ("php-fpm", None),
            ("phpmyadmin", None),
            ("php8.3-mysql", None),
        ] {
            assert_eq!(php_of(package).as_deref(), version, "{package}");
        }
        assert_eq!(
            php_cli_version("PHP 8.2.28 (cli) (built: Mar 13 2025)\nCopyright").as_deref(),
            Some("8.2")
        );
        assert_eq!(php_cli_version("bash: php: not found"), None);
        assert_eq!(upstream_version("1:10.6.21-0ubuntu0.22.04.2"), "10.6.21");
        assert_eq!(upstream_version("10.11.10-1.el9"), "10.11.10");
    }

    #[test]
    fn the_database_server_and_plesk_mail_servers_are_never_retired() {
        for package in [
            "mariadb-server",
            "MariaDB-server",
            "MariaDB-client",
            "galera-4",
            "mysql-common",
        ] {
            assert!(kept(Panel::Cpanel, package), "{package}");
        }
        assert!(kept(Panel::Plesk, "plesk-dovecot-imapd") && kept(Panel::Plesk, "postfix"));
        assert!(!kept(Panel::Cpanel, "cpanel-dovecot") && !kept(Panel::Hestia, "exim4"));
        assert!(
            REPLACED_UNITS
                .iter()
                .all(|u| !XPANEL_UNITS.iter().any(|g| glob_match(g, u)))
        );
        let installed = [
            pkg("nginx", "1.24"),
            pkg("MariaDB-server", "10.11.20-1.el9"),
            pkg("postgresql-16", "16.4"),
        ];
        let (engine, p) = database_server(&installed).expect("a server");
        assert_eq!((engine, p.name.as_str()), ("mariadb", "MariaDB-server"));
        assert!(
            REPLACED_PACKAGES_DEBIAN
                .iter()
                .all(|g| !glob_match(g, "bind9-dnsutils")),
            "dig stays"
        );
        assert!(
            REPLACED_PACKAGES_RHEL
                .iter()
                .all(|g| !glob_match(g, "bind-utils")),
            "dig stays"
        );
    }
}
