//! HestiaCP, read on a lab server (section 14.7), and VestaCP, which keeps the same records
//! below `/usr/local/vesta`: what they install and own, and their accounts from
//! `data/users/<user>/user.conf`.

use super::{exists, key_values, list_dir, read_text, valid_package, valid_user};
use crate::error::Result;
use crate::inplace::model::{Host, HostingPackage, Panel, PanelFacts};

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
        // Its Dovecot settings, every file of them its own (its certificate, its passwd files
        // in /etc/exim4): the installer lays the package's own back.
        "/etc/dovecot",
        "/etc/fail2ban",
        "/etc/profile.d/hestia.sh",
        "/etc/profile.d/vesta.sh",
        "/etc/sudoers.d/hestiaweb",
        "/etc/logrotate.d/hestia",
        "/etc/logrotate.d/vesta",
        "/etc/cron.d/hestia-*",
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
    webmail: &["/etc/roundcube"],
    unmount: None,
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

/// Every user with a `user.conf` below `data/users`.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let users = format!("{}/data/users", base(host));
    Ok(list_dir(host, &users)?
        .into_iter()
        .filter(|(name, is_dir)| {
            *is_dir && valid_user(name) && exists(host, &format!("{users}/{name}/user.conf"))
        })
        .map(|(name, _)| name)
        .collect())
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
