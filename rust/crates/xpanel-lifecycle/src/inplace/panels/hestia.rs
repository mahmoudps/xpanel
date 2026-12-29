//! HestiaCP, read on a lab server (section 14.7), and VestaCP, which keeps the same records
//! below `/usr/local/vesta`: what they install and own, and their accounts from
//! `data/users/<user>/user.conf`.

use super::{exists, key_values, list_dir, notice, read_text, valid_package, valid_user};
use crate::error::Result;
use crate::inplace::model::{
    Host, HostingPackage, Notice, Panel, PanelFacts, Retired, ServerFacts,
};
use crate::inplace::system::SSHD_CONFIG;

// `php.list` is the PHP source xPanel uses too, and `mariadb.list` the database server's: both
// stay.
pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Hestia,
    markers: &[
        "/usr/local/hestia/conf/hestia.conf",
        "/usr/local/vesta/conf/vesta.conf",
    ],
    version_file: Some("/usr/local/hestia/conf/hestia.conf"),
    monitor_units: &[],
    units: &["hestia", "hestia-iptables", "vesta", "fail2ban"],
    packages: &["hestia", "hestia-*", "vesta", "vesta-*", "fail2ban"],
    package_sources: &[
        "/etc/apt/sources.list.d/hestia.list",
        "/etc/apt/sources.list.d/vesta.list",
        "/etc/apt/sources.list.d/apache2.list",
        "/etc/apt/sources.list.d/nginx.list",
        "/etc/yum.repos.d/hestia.repo",
        "/etc/yum.repos.d/vesta.repo",
    ],
    paths: &[
        "/usr/local/hestia",
        "/usr/local/vesta",
        "/etc/hestiacp",
        // Its sites, its IP's own site (with its certificate in /usr/local/hestia) and its
        // settings files: xPanel's nginx reads every `conf.d/*.conf`, and its Apache no
        // `conf.d`.
        "/etc/nginx/conf.d/*",
        "/etc/apache2/conf.d",
        "/etc/apache2/mods-enabled/hestia-*",
        "/etc/apache2/mods-available/hestia-*",
        "/etc/fail2ban",
        "/etc/profile.d/hestia.sh",
        "/etc/profile.d/vesta.sh",
        "/etc/sudoers.d/hestiaweb",
        "/etc/logrotate.d/hestia",
        "/etc/logrotate.d/vesta",
        "/etc/cron.d/hestia-*",
        // The panel user's own schedule: its jobs need the panel and its sudo rule.
        "/var/spool/cron/crontabs/hestiaweb",
        // The accounts' SFTP jails: a bind mount of each home, made again at every start.
        "/srv/jail",
        // Its own copy, no package's: only its web user reads the settings, so the panel's
        // phpMyAdmin, which runs from the same folder, answers with an error until it goes.
        "/usr/share/phpmyadmin",
        "/etc/phpmyadmin",
        "/var/lib/phpmyadmin",
        // Name its mail user, which the cleanup removes: with that user gone, a PHP service that
        // reads one of these pools does not start. xPanel keeps its pools elsewhere.
        "/etc/logrotate.d/roundcube",
        "/etc/php/*/fpm/pool.d/*",
        "/var/lib/hestiamail",
        "/etc/iptables.rules",
        "/var/log/hestia",
        "/var/log/vesta",
    ],
    system_users: &["hestiaweb", "hestiamail"],
    // Its only databases are webmail's, which hold the users' contacts: never retired here.
    databases: &[],
    // Mail is in the homes already (`~/mail/<d>/<l>`).
    mail_roots: &[],
    backups: &["/backup"],
    logs: &[
        "/var/log/apache2/domains/{domain}.log",
        "/var/log/apache2/domains/{domain}.error.log",
        "/var/log/apache2/domains/{domain}.bytes",
        "/var/log/nginx/domains/{domain}.log",
        "/var/log/nginx/domains/{domain}.error.log",
    ],
    webmail: &[
        "/etc/roundcube",
        "/var/lib/roundcube",
        "/var/log/roundcube",
        "/var/lib/snappymail",
        "/var/log/snappymail",
    ],
    unmount: Some("/srv/jail"),
    settings: &[
        "/usr/local/hestia/conf/hestia.conf",
        "/usr/local/hestia/data/packages",
        "/usr/local/hestia/data/firewall",
        "/usr/local/hestia/data/ips",
        "/usr/local/vesta/conf/vesta.conf",
        "/usr/local/vesta/data/packages",
        "/usr/local/vesta/data/firewall",
        "/usr/local/vesta/data/ips",
        "/etc/mysql",
        "/etc/exim4/exim4.conf.template",
        "/etc/exim4/smarthost.conf",
    ],
    // Both run their jobs as /usr/local/<panel>/bin/v-<command>.
    cron_marks: &["/usr/local/hestia/", "/usr/local/vesta/"],
    measured: Some("HestiaCP 1.10.11 on Ubuntu 22.04"),
};

/// OpenSSH's settings without the block that holds the accounts in HestiaCP's SFTP jails, or None
/// where there is none. It forces SFTP on them, so a terminal xPanel gives later would not open.
/// The block runs to the next `Match`: what an administrator wrote below it applied to these
/// accounts alone and goes too, for outside the block it would apply to everyone.
pub fn without_sftp_jail(settings: &str) -> Option<String> {
    let lines: Vec<&str> = settings.lines().collect();
    let is_match = |l: &str| {
        l.split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("match"))
    };
    let mark = lines.windows(2).position(|w| {
        matches!(w[0].trim(), "# Hestia SFTP Chroot" | "# Vesta SFTP Chroot") && is_match(w[1])
    })?;
    let end = lines[mark + 2..]
        .iter()
        .position(|l| is_match(l))
        .map_or(lines.len(), |n| mark + 2 + n);
    let note = |l: &str| l.trim().is_empty() || l.trim_start().starts_with('#');
    let kept = lines
        .iter()
        .enumerate()
        .filter(|(i, l)| !(mark..end).contains(i) || (*i > mark && note(l)));
    Some(kept.map(|(_, l)| format!("{l}\n")).collect())
}

/// What the accounts used at HestiaCP and xPanel does not give them by itself.
pub fn ending_notices(host: &dyn Host, retired: &Retired, out: &mut Vec<Notice>) {
    let ssh = read_text(host, SSHD_CONFIG).unwrap_or_default();
    if without_sftp_jail(&ssh).is_some() {
        out.push(notice(
            "sftp-ends",
            "the accounts' SFTP access ends with the old panel: xPanel gives them FTP over TLS, Web Disk and the file manager",
            Some(SSHD_CONFIG),
        ));
    }
    if retired.paths.iter().any(|p| p.ends_with("phpmyadmin")) {
        out.push(notice(
            "phpmyadmin-ends",
            "the old panel's phpMyAdmin goes with it: install phpMyAdmin from xWHM to open databases in the browser",
            Some("/usr/share/phpmyadmin"),
        ));
    }
}

/// The folder of the panel that is here: HestiaCP's, else VestaCP's.
fn base(host: &dyn Host) -> &'static str {
    if exists(host, "/usr/local/hestia/conf/hestia.conf") {
        "/usr/local/hestia"
    } else {
        "/usr/local/vesta"
    }
}

/// `VERSION` of `hestia.conf` (or `vesta.conf`).
pub(super) fn version(host: &dyn Host) -> Option<String> {
    let base = base(host);
    let name = base.rsplit('/').next().unwrap_or("hestia");
    let text = read_text(host, &format!("{base}/conf/{name}.conf"))?;
    key_values(&text)
        .into_iter()
        .find(|(k, _)| k == "VERSION")
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// The nameservers (`NS`) and email (`CONTACT`) of the panel's administrator, the
/// `ROOT_USER` of its conf (`admin` before HestiaCP named it). The host name is the server's own.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let base = base(host);
    let name = base.rsplit('/').next().unwrap_or("hestia");
    let conf = read_text(host, &format!("{base}/conf/{name}.conf"))
        .map(|t| key_values(&t))
        .unwrap_or_default();
    let admin = conf
        .iter()
        .find(|(k, _)| k == "ROOT_USER")
        .map_or("admin", |(_, v)| v.as_str());
    let user = Some(admin)
        .filter(|a| valid_user(a))
        .and_then(|a| read_text(host, &format!("{base}/data/users/{a}/user.conf")))
        .map(|t| key_values(&t))
        .unwrap_or_default();
    let get = |key: &str| {
        user.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    ServerFacts {
        nameservers: get("NS").map(|ns| {
            ns.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect()
        }),
        admin_email: get("CONTACT"),
        ..ServerFacts::default()
    }
}

/// Every user with a `user.conf` below `data/users`.
///
/// The second list holds those without a domain in any of the panel's three lists: xPanel makes no
/// account without one. A list that is there and cannot be read counts as one with a domain.
pub(super) fn accounts(host: &dyn Host) -> Result<(Vec<String>, Vec<String>)> {
    let users = format!("{}/data/users", base(host));
    Ok(list_dir(host, &users)?
        .into_iter()
        .filter(|(name, is_dir)| {
            *is_dir && valid_user(name) && exists(host, &format!("{users}/{name}/user.conf"))
        })
        .map(|(name, _)| name)
        .partition(|name| {
            ["web.conf", "mail.conf", "dns.conf"].iter().any(|list| {
                let list = format!("{users}/{name}/{list}");
                read_text(host, &list).map_or(exists(host, &list), |t| !t.trim().is_empty())
            })
        }))
}

/// Each package of `data/packages/<name>.pkg`.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let dir = format!("{}/data/packages", base(host));
    let mut out = Vec::new();
    for (file, is_dir) in list_dir(host, &dir)? {
        let Some(name) = file
            .strip_suffix(".pkg")
            .filter(|n| !is_dir && valid_package(n))
        else {
            continue;
        };
        if let Some(text) = read_text(host, &format!("{dir}/{file}")) {
            out.push(HostingPackage {
                name: name.to_owned(),
                limits: key_values(&text),
            });
        }
    }
    Ok(out)
}
