//! Plesk: what it installs and owns, read on a lab server (section 14.7), and its subscriptions
//! from its own database through `plesk db`.

use super::{exists, list_dir, read_text, run, valid_package};
use crate::error::{LifecycleError, Result};
use crate::inplace::model::{Host, HostingPackage, Panel, PanelFacts, ServerFacts};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Plesk,
    markers: &["/usr/local/psa/version"],
    version_file: Some("/usr/local/psa/version"),
    monitor_units: &[],
    units: &[
        "psa",
        "sw-cp-server",
        "sw-engine",
        "sw-collectd",
        "pc-remote",
        "plesk-*",
        "imunify*",
        "aibolit-resident",
        "fail2ban",
        "xinetd",
    ],
    packages: &[
        "plesk",
        "plesk-*",
        "psa",
        "psa-*",
        "sw-*",
        "pp[0-9]*",
        "imunify*",
        "ai-bolit",
        "alt-*",
        "libplesk*",
        "pum",
        "fail2ban",
        "app-version-detector",
        // Its builds of Apache's and PAM's modules.
        "lib*-plesk",
        "lib*-psa",
        "mod-security-v3",
        "passenger",
        "passenger-*",
    ],
    package_sources: &[
        "/etc/apt/sources.list.d/plesk.list",
        "/etc/apt/sources.list.d/plesk-*.list",
        "/etc/apt/sources.list.d/imunify*",
        "/etc/apt/sources.list.d/alt-common-els.list",
        "/etc/yum.repos.d/plesk*.repo",
        "/etc/yum.repos.d/imunify*.repo",
        "/etc/yum.repos.d/alt-common-els*.repo",
    ],
    paths: &[
        "/usr/local/psa",
        "/opt/psa",
        "/etc/psa",
        // Its `dumps` folder holds the backups: kept, the rest of it goes.
        "/var/lib/psa",
        "/etc/sw",
        "/etc/sw-cp-server",
        "/etc/sw-engine",
        "/var/lib/plesk",
        "/opt/plesk",
        "/usr/lib/plesk-9.0",
        "/var/named",
        "/var/www/vhosts/system",
        "/etc/domainkeys",
        "/var/lib/plesk/mail",
        // Its `mailnames` folder holds the mailboxes: adopted, the rest of it goes.
        "/var/qmail",
        // Its nginx is a build of its own (`sw-nginx`). Apache stays, without its sites and the
        // links that turn its modules on.
        "/etc/nginx",
        "/etc/apache2/plesk.conf.d",
        "/etc/apache2/modsecurity.d",
        "/etc/apache2/conf-enabled/*_psa_httpd.conf",
        "/etc/apache2/mods-enabled/aclr.*",
        "/etc/apache2/mods-enabled/fcgid.*",
        "/etc/apache2/mods-enabled/passenger.*",
        "/etc/apache2/mods-enabled/proxy_lock.*",
        "/etc/apache2/mods-enabled/security2.*",
        "/etc/apache2/mods-enabled/sysenv.*",
        "/etc/apache2/apache2.conf.saved_by_psa*",
        "/etc/postfix/postfix.pem",
        "/etc/postfix/postfix_default.pem",
        "/var/spool/postfix/plesk",
        "/var/spool/postfix/plesk-pop",
        "/etc/fail2ban",
        "/opt/imunify360",
        "/var/imunify360",
        "/etc/cron.d/plesk-*",
        "/etc/cron.d/imunify-*",
        "/etc/logrotate.d/plesk",
        "/etc/logrotate.d/plesk-*",
        "/etc/logrotate.d/sw-*",
        "/etc/logrotate.d/imunify*",
        "/etc/logrotate.d/wp-toolkit-action-logs",
        "/etc/logrotate.d/mod_security",
        "/etc/logrotate.d/passenger",
        "/etc/profile.d/nodenv.sh",
        "/etc/profile.d/phpenv.sh",
    ],
    system_users: &[
        "psaadm",
        "sw-cp-server",
        "psaftp",
        "roundcube_sysuser",
        "plesk-ssh-terminal",
        "_imunify",
        "popuser",
        "mhandlers-user",
    ],
    // Webmail's own database holds the users' contacts and settings: never retired here.
    databases: &["psa", "apsc"],
    mail_roots: &["/var/qmail/mailnames"],
    backups: &["/var/lib/psa/dumps"],
    logs: &["/var/www/vhosts/system/{domain}/logs"],
    webmail: &["/usr/share/psa-roundcube", "/etc/psa-webmail"],
    unmount: None,
    settings: &[
        "/etc/psa/psa.conf",
        "/etc/sw-cp-server/conf.d",
        "/etc/mysql",
        "/etc/postfix/main.cf",
        "/etc/postfix/master.cf",
        "/etc/fail2ban/jail.local",
    ],
    // Plesk's jobs run below /opt/psa on Debian and Ubuntu and below /usr/local/psa elsewhere.
    cron_marks: &["/opt/psa/", "/usr/local/psa/", "imunify"],
    measured: Some("Plesk Obsidian 18.0.83 on Ubuntu 24.04"),
};

/// The PHP versions Plesk installs, each in `/opt/plesk/php/<version>/` with its `bin/php`
/// (packages `plesk-php83`, units `plesk-php83-fpm`).
pub(super) fn php_versions(host: &dyn Host) -> Vec<String> {
    let version = |v: &str| {
        v.split_once('.').is_some_and(|(major, minor)| {
            [major, minor]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        })
    };
    list_dir(host, "/opt/plesk/php")
        .unwrap_or_default()
        .into_iter()
        .filter(|(v, folder)| *folder && version(v))
        .filter(|(v, _)| exists(host, &format!("/opt/plesk/php/{v}/bin/php")))
        .map(|(v, _)| v)
        .collect()
}

/// The first word of `/usr/local/psa/version` (`18.0.83`).
pub(super) fn version(host: &dyn Host) -> Option<String> {
    super::cpanel::first_word(&read_text(host, "/usr/local/psa/version")?)
}

/// The folders `psa.conf` names in other places than the ones [`FACTS`] retires and keeps.
pub(super) fn moved_folders(host: &dyn Host) -> Vec<String> {
    let conf = read_text(host, "/etc/psa/psa.conf").unwrap_or_default();
    [
        ("HTTPD_VHOSTS_D", "/var/www/vhosts"),
        ("PLESK_MAILNAMES_D", "/var/qmail/mailnames"),
        ("DUMP_D", "/var/lib/psa/dumps"),
    ]
    .into_iter()
    .filter_map(|(key, usual)| {
        let folder = conf.lines().find_map(|l| {
            let mut words = l.split_whitespace();
            (words.next() == Some(key)).then(|| words.next()).flatten()
        })?;
        (folder.trim_end_matches('/') != usual).then(|| folder.to_owned())
    })
    .collect()
}

/// Rows of a statement Plesk's own database answers.
fn plesk_db(host: &dyn Host, statement: &str) -> Result<Vec<Vec<String>>> {
    let o = run(
        host,
        &["/usr/sbin/plesk", "db", "-N", "-B", "-r", "-e", statement],
    )?;
    if !o.ok() {
        return Err(LifecycleError::prerequisite(
            "INPLACE_PLESK_DB",
            "Plesk's database did not answer: its accounts cannot be listed",
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect())
}

/// The host name Plesk serves under, its administrator's email and the nameservers of its DNS
/// template. A template that names `ns1.<domain>.`, as Plesk sets it, gives every domain its own
/// and the server none.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let column = |statement: &str| -> Vec<String> {
        plesk_db(host, statement)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let first = |statement: &str| column(statement).into_iter().next();
    ServerFacts {
        hostname: first("SELECT val FROM misc WHERE param = 'FullHostName'"),
        nameservers: Some(
            column("SELECT val FROM dns_recs_t WHERE type = 'NS' ORDER BY id")
                .iter()
                .filter(|n| !n.contains('<'))
                .map(|n| n.trim_end_matches('.').to_owned())
                .collect(),
        ),
        admin_email: first("SELECT email FROM clients WHERE type = 'admin' ORDER BY id LIMIT 1"),
        ..ServerFacts::default()
    }
}

/// Every subscription, named by its domain as the reader and the transfer name it.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let rows = plesk_db(
        host,
        "SELECT d.name FROM Subscriptions s JOIN domains d ON d.id = s.object_id WHERE s.object_type = 'domain' ORDER BY d.name",
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.into_iter().next())
        .map(|d| d.to_ascii_lowercase())
        .filter(|d| xpanel_os::validate::is_domain_name(d))
        .collect())
}

/// Each service plan with the limits and permissions it stores.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let rows = plesk_db(
        host,
        "SELECT t.name, d.element, d.value FROM Templates t JOIN TmplData d ON d.tmpl_id = t.id WHERE t.type = 'domain' ORDER BY t.name, d.element",
    )?;
    let mut out: Vec<HostingPackage> = Vec::new();
    for r in rows {
        let [name, element, value] = r.as_slice() else {
            continue;
        };
        if !valid_package(name) {
            continue;
        }
        match out.last_mut().filter(|p| p.name == *name) {
            Some(p) => p.limits.push((element.clone(), value.clone())),
            None => out.push(HostingPackage {
                name: name.clone(),
                limits: vec![(element.clone(), value.clone())],
            }),
        }
    }
    Ok(out)
}
