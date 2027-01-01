//! DirectAdmin, read on a lab server, in the vendor's own package and in its documents (section
//! 18.9). Its CustomBuild compiles the web, mail, FTP and database servers from source straight into
//! the system's folders, beside what packages brought there, so [`built`] asks the package manager
//! before it names one.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use super::{
    UNIT_DIRS, existing, exists, glob_match, key_values, list_dir, notice, read_text, run_quiet,
    stack, valid_package, valid_user,
};
use crate::error::{LifecycleError, Result};
use crate::inplace::addresses::in_network_settings;
use crate::inplace::model::{
    BuiltDatabase, Detection, Host, HostingPackage, Notice, Output, Panel, PanelFacts, Retired,
    ServerFacts,
};
use crate::inplace::system::{MYSQL_DATA, Packager, loaded_units};

const HOME: &str = "/usr/local/directadmin";

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Directadmin,
    markers: &[
        "/usr/local/directadmin/directadmin",
        "/usr/local/directadmin/conf/directadmin.conf",
    ],
    // DirectAdmin names its version only when its program is run.
    version_file: None,
    monitor_units: &[],
    units: &[
        "directadmin",
        "da-popb4smtp",
        "startips",
        // Its resolver for the server itself, on port 53: stopping it gives `/etc/resolv.conf` back.
        "unbound-default-resolver",
        "unbound",
    ],
    // The stand-in for a mail server, which its own Exim is no package of. No source offers it.
    packages: &["da-exim"],
    package_sources: &[],
    paths: &[
        "/usr/local/directadmin",
        "/usr/local/php[0-9]*",
        "/usr/local/lsws",
        "/opt/custombuild",
        "/etc/virtual",
        "/var/spool/virtual",
        "/var/www/html/phpMyAdmin*",
        "/var/www/html/redirect.php",
        "/etc/cron.d/directadmin_cron",
        "/etc/cron.daily/custombuild",
        "/etc/cron.weekly/custombuild",
        "/etc/cron.monthly/custombuild",
        "/var/spool/cron/diradmin",
        "/var/spool/cron/crontabs/diradmin",
        "/etc/systemd/system/directadmin*",
        "/etc/systemd/system/da-popb4smtp.service",
        "/etc/systemd/system/startips.service",
        "/etc/systemd/system/networkd-dispatcher.service.d/startips-follow-networkd.conf",
        "/etc/NetworkManager/dispatcher.d/startips-networkmanager",
        "/etc/networkd-dispatcher/routable.d/startips-networkd",
        "/etc/network/if-up.d/startips-networking",
        "/etc/logrotate.d/directadmin",
        "/var/log/directadmin",
        "/var/log/proftpd",
        "/var/log/user_logs",
        "/var/www/passwd-server-status",
        "/var/www/tmp",
        "/var/log/httpd/domains",
        "/var/log/nginx/domains",
    ],
    system_users: &["diradmin", "majordomo", "webapps", "nginx_unit"],
    databases: &[],
    // Mail is in the homes (`~/imap/<d>/<l>/Maildir`, the login's own `~/Maildir`).
    mail_roots: &[],
    backups: &["/home/admin/admin_backups"],
    logs: &[
        "/var/log/httpd/domains/{domain}.log",
        "/var/log/httpd/domains/{domain}.error.log",
        "/var/log/httpd/domains/{domain}.bytes",
        "/var/log/nginx/domains/{domain}.log",
        "/var/log/nginx/domains/{domain}.error.log",
        "/var/log/nginx/domains/{domain}.bytes",
    ],
    webmail: &[
        "/var/www/html/roundcube",
        "/var/www/html/roundcubemail-*",
        "/var/www/webapps/roundcubemail-*",
        "/var/log/roundcube",
    ],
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
    measured: Some("DirectAdmin 1.718 on AlmaLinux 9.9"),
};

/// The folders of the server's own programs and of the system's, whose links (`/usr/bin/php`) name
/// those of the first.
const PROGRAM_FOLDERS: [&str; 4] = ["/usr/local/bin", "/usr/local/sbin", "/usr/bin", "/usr/sbin"];

/// The programs CustomBuild compiles into them.
const PROGRAMS: &[&str] = &[
    // Apache.
    "ab",
    "apachectl",
    "apr-*config",
    "apu-*config",
    "apxs",
    "checkgid",
    "dbmmanage",
    "envvars*",
    "fcgistarter",
    "htcacheclean",
    "htdbm",
    "htdigest",
    "htpasswd",
    "httpd",
    "httxt2dbm",
    "logresolve",
    "rotatelogs",
    "suexec",
    "nginx",
    "unitd*",
    // Exim, and the names other programs hand mail over by.
    "exicyclog",
    "exigrep",
    "exim*",
    "exinext",
    "exipick",
    "exiqgrep",
    "exiqsumm",
    "exiwhat",
    "mailq",
    "newaliases",
    "rmail",
    "rsmtp",
    "runq",
    "sendmail",
    // Dovecot with Pigeonhole.
    "doveadm",
    "doveconf",
    "dovecot*",
    "dsync",
    "sieve-*",
    "sievec",
    "proftpd",
    "pure-*",
    "pureftpd_*",
    // What reads the mail.
    "clam*",
    "freshclam",
    "rspamadm*",
    "rspamc*",
    "rspamd*",
    "sa-*",
    "sigtool",
    "spamassassin",
    "spamc",
    "spamd",
    "jailshell",
    "redis-*",
    "wcmgr",
    "webalizer",
    "webazolver",
    // The panel's client for its certificates.
    "lego",
];

/// What belongs to those servers in other folders of the system.
const TREES: &[&str] = &[
    "/etc/httpd",
    "/usr/lib/apache",
    "/usr/include/apache",
    "/var/www/build",
    "/var/www/error",
    "/var/www/icons",
    "/var/www/manual",
    "/etc/nginx",
    "/usr/html",
    "/etc/openlitespeed",
    "/usr/lib/unit",
    "/var/lib/unit",
    "/etc/exim",
    "/etc/exim.*",
    "/etc/exim_dh.pem",
    "/etc/system_filter.exim",
    "/usr/lib/sendmail",
    "/etc/dovecot.conf",
    "/etc/pam.d/dovecot",
    "/usr/include/dovecot",
    // `lib`, `lib64` and `libexec`.
    "/usr/lib*/dovecot",
    "/usr/share/dovecot",
    "/var/lib/dovecot",
    "/etc/proftpd.*",
    "/etc/pure-ftpd.*",
    "/etc/pureftpd*",
    "/etc/rspamd",
    "/usr/local/awstats",
    "/etc/logrotate.d/apache",
    "/etc/logrotate.d/dovecot",
    "/etc/logrotate.d/exim",
    "/etc/logrotate.d/nginx",
    "/etc/logrotate.d/openlitespeed",
    "/etc/logrotate.d/proftpd",
    "/etc/logrotate.d/pure-ftpd",
    "/etc/logrotate.d/redis",
    "/etc/logrotate.d/unit",
    "/etc/logrotate.d/webapps",
];

/// The units CustomBuild writes; one that ends in `@` is started once for each account.
const UNITS: &[&str] = &[
    "clamd",
    "dovecot",
    "exim",
    "freshclam",
    "httpd",
    "litespeed",
    "nginx",
    "openlitespeed",
    "php-fpm*",
    "php-isolated-fpm*@",
    "proftpd",
    "pure-certd",
    "pure-ftpd",
    "pure-uploadscript",
    "redis-rspamd",
    "redis@",
    "redis_lve@",
    "rspamd",
    "spamassassin",
    "unbound-default-resolver",
    "unit",
];

/// CustomBuild writes client socket overrides beside the distribution's own settings.
const DATABASE_SETTINGS: [&str; 3] = [
    "/etc/my.cnf.d",
    "/etc/mysql/conf.d",
    "/etc/mysql/mariadb.conf.d",
];

/// How many names a notice lists.
const NAMED: usize = 20;

/// Adds to `retired` what CustomBuild compiled into the system's folders, so that xPanel's packages
/// find their places free and a return finds the old programs whole. A file a package brought is
/// never named. What is left there of no package, and a service that needs what goes, is said.
pub(super) fn built(
    host: &dyn Host,
    packager: Packager,
    database: Option<&BuiltDatabase>,
    retired: &mut Retired,
    notices: &mut Vec<Notice>,
) -> Result<()> {
    if let Some(built) = database {
        retired.paths.extend(existing(
            host,
            ["/usr/local/mysql", "/usr/local/mariadb-[0-9]*"].iter(),
        ));
        if !goes(retired, &built.base) {
            retired.paths.push(built.base.clone());
        }
    }
    let trees = existing(host, TREES.iter());
    let units = UNIT_DIRS[0];
    let settings = if database.is_some() {
        &DATABASE_SETTINGS[..]
    } else {
        &[]
    };
    let folders: Vec<PathBuf> = PROGRAM_FOLDERS
        .into_iter()
        .chain([units, "/usr/local"])
        .map(PathBuf::from)
        .chain(trees.iter().cloned())
        .chain(settings.iter().map(PathBuf::from))
        .collect();
    let owned = packager.owned_below(host, &folders)?;
    for folder in settings {
        let dir = Path::new(folder);
        if linked_folder(host, dir) {
            continue;
        }
        for (name, _) in list_dir(host, folder)? {
            let path = dir.join(&name);
            if !glob_match("directadmin-*.cnf", &name) || owned.contains(&path) {
                continue;
            }
            let metadata = host
                .path(&path)
                .symlink_metadata()
                .map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))?;
            if metadata.is_file() {
                retired.paths.push(path);
            }
        }
    }
    for tree in &trees {
        loose(host, tree, &owned, &mut retired.paths)?;
    }

    let mut unknown = Vec::new();
    for folder in PROGRAM_FOLDERS {
        for (name, is_dir) in list_dir(host, folder)? {
            let path = Path::new(folder).join(&name);
            if is_dir || owned.contains(&path) {
                continue;
            }
            let target = std::fs::read_link(host.path(&path)).ok();
            let target = target.map(|t| plain_path(&Path::new(folder).join(t)));
            // The system's own choice among packages.
            if target
                .as_ref()
                .is_some_and(|t| t.starts_with("/etc/alternatives"))
            {
                continue;
            }
            if PROGRAMS.iter().any(|g| glob_match(g, &name))
                || target.is_some_and(|t| goes(retired, &t))
            {
                retired.paths.push(path);
            } else {
                unknown.push(path);
            }
        }
    }
    for (name, is_dir) in list_dir(host, "/usr/local")? {
        let path = Path::new("/usr/local").join(name);
        if is_dir && !owned.contains(&path) && !goes(retired, &path) {
            unknown.push(path);
        }
    }
    if !unknown.is_empty() {
        notices.push(notice(
            "programs-without-package",
            format!(
                "{} programs and folders in the system's folders belong to no package and to none of the old panel's servers, so they stay where they are: {}",
                unknown.len(),
                names(&unknown)
            ),
            None,
        ));
    }

    let mut others = Vec::new();
    for (name, is_dir) in list_dir(host, units)? {
        let path = Path::new(units).join(&name);
        // `systemctl enable` makes the links, and `disable` takes them away.
        if owned.contains(&path) || host.path(&path).is_symlink() {
            continue;
        }
        // A folder `<unit>.d` holds changes to it, which would count for xPanel's unit too.
        let unit = name.strip_suffix(".d").filter(|_| is_dir).unwrap_or(&name);
        let Some((stem, kind @ ("service" | "socket"))) = unit.rsplit_once('.') else {
            continue;
        };
        // The unit of a database server that is a package stays the administrator's.
        let of_database = database.is_some() && ["mariadb", "mysqld"].contains(&stem);
        if !of_database && !UNITS.iter().any(|g| glob_match(g, stem)) {
            if !is_dir && !goes(retired, &path) {
                others.push(path);
            }
            continue;
        }
        retired.paths.push(path);
        if stem.ends_with('@') {
            let instances = loaded_units(host, &format!("{stem}*.{kind}"))?;
            retired.units.extend(instances);
        } else if !stack::XPANEL_UNITS.iter().any(|g| glob_match(g, stem))
            && !is_dir
            && !retired.units.contains(&name)
        {
            retired.units.push(name);
        }
    }
    for kind in ["service", "socket"] {
        let pattern = format!("directadmin-userd@*.{kind}");
        if goes(
            retired,
            Path::new(&format!("{units}/directadmin-userd@.{kind}")),
        ) {
            retired.units.extend(loaded_units(host, &pattern)?);
        }
    }

    for path in others {
        let text = read_text(host, &path.to_string_lossy()).unwrap_or_default();
        let needs = text
            .lines()
            .filter_map(|l| l.strip_prefix("Exec")?.split_once('='))
            .flat_map(|(_, command)| command.split_whitespace())
            .map(|w| w.trim_start_matches(['-', '@', '+', '!', ':']))
            .find(|w| w.starts_with('/') && goes(retired, Path::new(w)));
        if let Some(program) = needs {
            let unit = path.file_name().unwrap_or_default().to_string_lossy();
            notices.push(notice(
                "service-loses-program",
                format!("the service {unit} is not the old panel's, but it runs {program}, which goes with it: give it another program"),
                Some(&unit),
            ));
        }
    }
    let own_redis: BTreeSet<&str> = retired
        .units
        .iter()
        .filter_map(|u| {
            let instance = u.strip_prefix("redis@").or(u.strip_prefix("redis_lve@"))?;
            instance.strip_suffix(".service")
        })
        .collect();
    if !own_redis.is_empty() {
        notices.push(notice(
            "account-redis-ends",
            format!(
                "the Redis servers of {} accounts end with the old panel: switch Redis on in xPanel for each (Redis & Memcached) and give its sites the new socket",
                own_redis.len()
            ),
            None,
        ));
    }
    Ok(())
}

/// The client's settings that sign the panel's own administrator in to the database server it
/// compiled; None for a server that is a package, which is kept with its own.
pub(super) fn sign_in(host: &dyn Host) -> Option<String> {
    ["mariadbd", "mysqld"]
        .iter()
        .any(|p| exists(host, &format!("/usr/local/mysql/bin/{p}")))
        .then(|| read_text(host, &format!("{HOME}/conf/my.cnf")))
        .flatten()
}

/// What of the database server cannot be taken over, given before anything changes.
pub(super) fn unsupported(host: &dyn Host, d: &Detection, installer: &[String]) -> Vec<Notice> {
    let mut out = Vec::new();
    let mut say = |why: String| out.push(notice("panel-shape-unsupported", why, None));
    match (&d.database, &d.built_database) {
        (Some(_), _) => {}
        (None, None) => say(
            "DirectAdmin's database server did not answer on this server: start it, or bring the databases here if they are on another one"
                .to_owned(),
        ),
        (None, Some(built)) => {
            if let Some(dir) = DATABASE_SETTINGS.iter().find(|dir| linked_folder(host, Path::new(dir))) {
                say(format!(
                    "the path to {dir} contains a symbolic link: the conversion cannot safely replace the database settings there"
                ));
            }
            let folder = host.path(Path::new(MYSQL_DATA));
            if built.data != Path::new(MYSQL_DATA) || folder.is_symlink() {
                say(format!(
                    "the database server's data are not in {MYSQL_DATA} itself ({}): the package that takes them over reads them there",
                    built.data.display()
                ));
            }
            if !installer.iter().any(|o| o == "--with-mariadb") {
                say(
                    "a MariaDB package takes the place of the one DirectAdmin compiled: give the run the installer's option --with-mariadb"
                        .to_owned(),
                );
            }
        }
    }
    out
}

fn linked_folder(host: &dyn Host, dir: &Path) -> bool {
    dir.ancestors().any(|parent| host.path(parent).is_symlink())
}

/// Whether `path` goes with the old panel.
fn goes(retired: &Retired, path: &Path) -> bool {
    retired.paths.iter().any(|p| path.starts_with(p))
}

fn names(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(NAMED)
        .map(|p| p.display().to_string())
        .collect();
    let rest = if paths.len() > NAMED { ", ..." } else { "" };
    format!("{}{rest}", shown.join(", "))
}

/// `path` itself when no package has anything there, else what of it no package brought.
fn loose(
    host: &dyn Host,
    path: &Path,
    owned: &BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<()> {
    if !owned.contains(path) {
        out.push(path.to_path_buf());
    } else if host.path(path).is_dir() && !host.path(path).is_symlink() {
        for (name, _) in list_dir(host, &path.to_string_lossy())? {
            loose(host, &path.join(name), owned, out)?;
        }
    }
    Ok(())
}

/// `path` without `.` and `..`, read from its text alone.
fn plain_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

/// A folder `directadmin.conf` names, `./` being DirectAdmin's own.
fn folder(host: &dyn Host, key: &str, usual: &str) -> String {
    let conf = read_text(host, &format!("{HOME}/conf/directadmin.conf")).unwrap_or_default();
    let named = key_values(&conf)
        .into_iter()
        .find(|(k, v)| k == key && !v.is_empty())
        .map_or_else(|| usual.to_owned(), |(_, v)| v);
    let named = named.trim_end_matches('/');
    match named.strip_prefix("./") {
        Some(own) => format!("{HOME}/{own}"),
        None => named.to_owned(),
    }
}

pub(super) fn users(host: &dyn Host) -> String {
    folder(host, "usersdir", "./data/users")
}

/// The addresses `startips` adds at each start: those of `ip.list` but those DirectAdmin is told not
/// to add and the server's own, unless the system's network settings do not know that one (a server
/// whose public address only the panel gives it): its sites would be gone at the next start.
pub(super) fn addresses(host: &dyn Host) -> Result<Vec<IpAddr>> {
    let admin = folder(host, "admindir", "./data/admin");
    let list = read_text(host, &format!("{admin}/ip.list")).unwrap_or_default();
    let mut out = Vec::new();
    for ip in list.lines().filter_map(|l| l.trim().parse::<IpAddr>().ok()) {
        let record = read_text(host, &format!("{admin}/ips/{ip}")).unwrap_or_default();
        let record = key_values(&record);
        let says = |key: &str, value: &str| record.iter().any(|(k, v)| k == key && v == value);
        if says("add_to_device", "no")
            || (says("status", "server") && in_network_settings(host, ip)?)
        {
            continue;
        }
        out.push(ip);
    }
    Ok(out)
}

/// The PHP versions CustomBuild compiled, each in a folder of its own (`/usr/local/php85`).
pub(super) fn php_versions(host: &dyn Host) -> Vec<String> {
    existing(host, ["/usr/local/php[0-9][0-9]/bin/php"].iter())
        .iter()
        .filter_map(|p| p.iter().nth(3)?.to_str()?.strip_prefix("php"))
        .map(|v| format!("{}.{}", &v[..1], &v[1..]))
        .collect()
}

/// The host name (`servername`) and nameservers (`ns1`, `ns2`) of `directadmin.conf`, and the
/// `email` of the first administrator `admin.list` names.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let conf = read_text(host, &format!("{HOME}/conf/directadmin.conf"))
        .map(|t| key_values(&t))
        .unwrap_or_default();
    let get = |kv: &[(String, String)], key: &str| {
        kv.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let admins = format!("{}/admin.list", folder(host, "admindir", "./data/admin"));
    let admin = read_text(host, &admins).and_then(|t| {
        t.lines()
            .map(str::trim)
            .find(|a| valid_user(a))
            .map(str::to_owned)
    });
    let user = admin
        .and_then(|a| read_text(host, &format!("{}/{a}/user.conf", users(host))))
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

/// `1.718` of `DirectAdmin 1.718 <commit>`, which its program prints.
pub(super) fn version(host: &dyn Host) -> Option<String> {
    let program = format!("{HOME}/directadmin");
    let out = run_quiet(host, &[&program, "version"]).filter(Output::ok)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text.split_whitespace().nth(1)?;
    (version.starts_with(|c: char| c.is_ascii_digit())).then(|| version.to_owned())
}

/// Every user with a `user.conf`: admins and resellers own sites too.
///
/// The second list holds those without a domain, as the server's administrator is after
/// DirectAdmin's own installation: xPanel makes no account without one.
pub(super) fn accounts(host: &dyn Host) -> Result<(Vec<String>, Vec<String>)> {
    let users = users(host);
    Ok(list_dir(host, &users)?
        .into_iter()
        .filter(|(name, is_dir)| {
            *is_dir && valid_user(name) && exists(host, &format!("{users}/{name}/user.conf"))
        })
        .map(|(name, _)| name)
        .partition(|name| {
            let text = |file: &str| read_text(host, &format!("{users}/{name}/{file}"));
            text("domains.list").is_some_and(|t| !t.trim().is_empty())
                || text("user.conf").is_some_and(|t| {
                    key_values(&t)
                        .iter()
                        .any(|(k, v)| k == "domain" && !v.is_empty())
                })
        }))
}

/// Each package an admin or reseller keeps in `<owner>/packages/<name>.pkg` beside its record, named
/// `<owner>/<name>`.
pub(super) fn packages(host: &dyn Host) -> Result<Vec<HostingPackage>> {
    let mut out = Vec::new();
    let users = users(host);
    for (owner, is_dir) in list_dir(host, &users)? {
        if !is_dir || !valid_user(&owner) {
            continue;
        }
        let dir = format!("{users}/{owner}/packages");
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
