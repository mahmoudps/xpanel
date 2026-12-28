//! DirectAdmin, from its documented layout: no licensed server was there to read it on, so
//! `measured` is None and the plan says so. Its CustomBuild compiles the web, mail, FTP and
//! database servers from source below `/usr/local`, so the package manager holds none of them;
//! their program folders are among `paths`, except the database server's (`/usr/local/mysql`),
//! which keeps serving.

use super::{exists, key_values, list_dir, read_text, valid_package, valid_user};
use crate::error::Result;
use crate::inplace::model::{Host, HostingPackage, Panel, PanelFacts, ServerFacts};

const USERS: &str = "/usr/local/directadmin/data/users";

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Directadmin,
    markers: &[
        "/usr/local/directadmin/directadmin",
        "/usr/local/directadmin/conf/directadmin.conf",
    ],
    // DirectAdmin names its version only when its program is run, which a read never does.
    version_file: None,
    monitor_units: &[],
    units: &["directadmin", "da-popb4smtp"],
    packages: &[],
    package_sources: &[],
    paths: &[
        "/usr/local/directadmin",
        "/usr/local/apache",
        "/usr/local/php[0-9]*",
        "/usr/local/lsws",
        "/etc/virtual",
        "/etc/exim.conf",
        "/etc/exim.pl",
        "/etc/exim.variables.conf",
        "/etc/exim.strings.conf",
        "/etc/system_filter.exim",
        "/var/spool/virtual",
        "/var/www/html/phpMyAdmin",
        "/etc/cron.d/directadmin_cron",
        "/etc/systemd/system/directadmin.service",
        "/etc/systemd/system/da-popb4smtp.service",
        "/etc/logrotate.d/directadmin",
        "/var/log/directadmin",
    ],
    system_users: &["diradmin"],
    databases: &[],
    // Mail is in the homes (`~/imap/<d>/<l>/Maildir`, the login's own `~/Maildir`).
    mail_roots: &[],
    backups: &["/home/admin/admin_backups"],
    logs: &[
        "/var/log/httpd/domains/{domain}.log",
        "/var/log/httpd/domains/{domain}.error.log",
        "/var/log/httpd/domains/{domain}.bytes",
    ],
    webmail: &["/var/www/html/roundcube"],
    unmount: None,
    settings: &[
        "/usr/local/directadmin/conf/directadmin.conf",
        "/usr/local/directadmin/custombuild/options.conf",
        "/usr/local/directadmin/data/admin",
        "/etc/virtual/domainowners",
        "/etc/exim.conf",
        "/etc/my.cnf",
        "/etc/proftpd.conf",
        "/etc/pure-ftpd.conf",
    ],
    cron_marks: &["/usr/local/directadmin/"],
    measured: None,
};

/// None: the version is named only by running DirectAdmin's program.
/// The host name (`servername`) and nameservers (`ns1`, `ns2`) of `directadmin.conf`, and the
/// `email` of the first administrator `admin.list` names.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let conf = read_text(host, "/usr/local/directadmin/conf/directadmin.conf")
        .map(|t| key_values(&t))
        .unwrap_or_default();
    let get = |kv: &[(String, String)], key: &str| {
        kv.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let admin = read_text(host, "/usr/local/directadmin/data/admin/admin.list").and_then(|t| {
        t.lines()
            .map(str::trim)
            .find(|a| valid_user(a))
            .map(str::to_owned)
    });
    let user = admin
        .and_then(|a| {
            read_text(
                host,
                &format!("/usr/local/directadmin/data/users/{a}/user.conf"),
            )
        })
        .map(|t| key_values(&t))
        .unwrap_or_default();
    ServerFacts {
        hostname: get(&conf, "servername"),
        nameservers: Some(
            ["ns1", "ns2"]
                .iter()
                .filter_map(|k| get(&conf, k))
                .collect(),
        ),
        admin_email: get(&user, "email"),
        ..ServerFacts::default()
    }
}

pub(super) fn version(_host: &dyn Host) -> Option<String> {
    None
}

/// Every user with a `user.conf` below `data/users`: admins and resellers own sites too.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    Ok(list_dir(host, USERS)?
        .into_iter()
        .filter(|(name, is_dir)| {
            *is_dir && valid_user(name) && exists(host, &format!("{USERS}/{name}/user.conf"))
        })
        .map(|(name, _)| name)
        .collect())
}

/// Each package an admin or reseller keeps in `data/users/<owner>/packages/<name>.pkg`, named
/// `<owner>/<name>`.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let mut out = Vec::new();
    for (owner, is_dir) in list_dir(host, USERS)? {
        if !is_dir || !valid_user(&owner) {
            continue;
        }
        let dir = format!("{USERS}/{owner}/packages");
        for (file, is_dir) in list_dir(host, &dir)? {
            let Some(name) = file
                .strip_suffix(".pkg")
                .filter(|n| !is_dir && valid_package(n))
            else {
                continue;
            };
            if let Some(text) = read_text(host, &format!("{dir}/{file}")) {
                out.push(HostingPackage {
                    name: format!("{owner}/{name}"),
                    limits: key_values(&text),
                });
            }
        }
    }
    Ok(out)
}
