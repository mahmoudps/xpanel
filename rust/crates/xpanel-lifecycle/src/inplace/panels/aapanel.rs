//! aaPanel: what it installs and owns, read on a lab server (section 18.8), and its sites from its
//! own SQLite records. It compiles its servers below `/www/server` and starts them from
//! `/etc/init.d`, so no package names them, and systemd does not know all that runs of them.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, types::ValueRef};
use xpanel_os::validate::{SUPPORTED_PHP_VERSIONS, is_domain_name};

use super::{exists, list_dir, notice, read_text, run_quiet, safe_path};
use crate::error::{LifecycleError, Result};
use crate::inplace::model::{Account, Detection, Host, Notice, Panel, PanelFacts, Retired};
use crate::inplace::system::{
    MYSQL_DATA, programs_below, run, run_ok, same_filesystem, unit_state,
};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Aapanel,
    markers: &["/www/server/panel/class/common.py"],
    version_file: Some("/www/server/panel/class/common.py"),
    monitor_units: &[],
    units: &["btpanel", "bt", "site_total"],
    packages: &[],
    package_sources: &[],
    // Its PHP versions, its boot scripts and its links join them where they are ([`retire`]).
    paths: &[
        "/www/server/panel",
        "/www/server/apache",
        "/www/server/mysql",
        "/www/server/pure-ftpd",
        "/www/server/phpmyadmin",
        "/www/server/phpinfo",
        "/www/server/fastcgi_cache",
        "/www/server/site_total",
        "/www/server/cron",
        "/www/server/stop",
        "/www/server/btapache-*",
        "/www/server/lib.pl",
    ],
    // `www` is the login of the sites and `mysql` that of the database server.
    system_users: &[],
    databases: &[],
    mail_roots: &[],
    backups: &["/www/backup"],
    logs: &[
        "/www/wwwlogs/{domain}-access_log",
        "/www/wwwlogs/{domain}-error_log",
        "/www/wwwlogs/{domain}.log",
        "/www/wwwlogs/{domain}.error.log",
    ],
    webmail: &[],
    unmount: None,
    settings: &["/etc/my.cnf", "/etc/ufw"],
    cron_marks: &["/www/server/cron/", "/www/server/panel/"],
    measured: Some("aaPanel 8.0.2 on Ubuntu 24.04"),
};

const SERVERS: &str = "/www/server";
const PHP: &str = "/www/server/php";

/// The folders of its programs, in the order they stop: the panel first, which starts the others
/// again, and the database server last.
const PROGRAMS: [&str; 6] = ["panel", "site_total", "apache", "pure-ftpd", "php", "mysql"];

/// How long the database server may take to write its data and end, and any other program.
pub const DATABASE_STOP: Duration = Duration::from_secs(600);
pub const PROGRAM_STOP: Duration = Duration::from_secs(30);

/// Files of the system's folders that are the panel's when they name its own.
const NAMED: [&str; 8] = [
    "/etc/init.d/bt",
    "/etc/init.d/httpd",
    "/etc/init.d/mysqld",
    "/etc/init.d/pure-ftpd",
    "/etc/systemd/system/httpd.service",
    "/etc/systemd/system/site_total.service",
    "/usr/lib/systemd/system/btpanel.service",
    "/etc/my.cnf",
];

/// Where it links its programs and libraries.
const LINK_FOLDERS: [&str; 6] = [
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/lib",
    "/usr/lib64",
];

/// The service the panel's newer firewall page makes, which keeps rules in chains beside ufw's.
const FIREWALL_SERVICE: &str = "/etc/systemd/system/BT-FirewallServices.service";

/// The tables a panel has from its installation, with the columns [`unsupported`] reads: without
/// one of them it could not tell a server of another shape.
const RECORDS: [(&str, &[&str]); 5] = [
    ("sites", &["project_type"]),
    ("domain", &["pid", "name"]),
    ("binding", &[]),
    ("ftps", &[]),
    ("databases", &["sid", "db_type", "type"]),
];

/// The addresses its own firewall rule accepts before ufw is asked.
const ALLOWED: &str = "aapanel.ipv4.whitelist";

/// Servers of its app store this conversion does not take over.
const OTHER_SERVERS: [(&str, &str); 6] = [
    ("/www/server/nginx/sbin/nginx", "nginx"),
    ("/usr/local/lsws/bin/lswsctrl", "OpenLiteSpeed"),
    ("/www/server/redis", "Redis"),
    ("/usr/local/memcached", "Memcached"),
    ("/www/server/mongodb", "MongoDB"),
    ("/www/server/pgsql", "PostgreSQL"),
];

/// Servers of the system that xPanel puts its own in the place of. aaPanel's records do not know
/// their zones, mailboxes, logins or sites, so the plan could not even name what would end.
const SYSTEM_SERVERS: [(&str, &str); 7] = [
    ("/usr/sbin/nginx", "nginx"),
    ("/usr/sbin/named", "BIND"),
    ("/usr/sbin/pdns_server", "PowerDNS"),
    ("/usr/sbin/dovecot", "Dovecot"),
    ("/usr/sbin/exim4", "Exim"),
    ("/usr/sbin/vsftpd", "vsftpd"),
    ("/usr/sbin/proftpd", "ProFTPD"),
];

/// `g.version = '8.0.2'` of the panel's `common.py`.
pub(super) fn version(host: &dyn Host) -> Option<String> {
    let text = read_text(host, FACTS.version_file?)?;
    text.lines().find_map(|l| {
        let (name, value) = l.split_once('=')?;
        let value = value.trim().trim_matches(['\'', '"']);
        let version = value.starts_with(|c: char| c.is_ascii_digit())
            && value.chars().all(|c| c.is_ascii_digit() || c == '.');
        (name.trim() == "g.version" && version).then(|| value.to_owned())
    })
}

type Row = BTreeMap<String, String>;

/// Every row of a table of the panel's records. The panel makes many tables at their first use, so
/// a missing one has no rows; those it has from its installation are [`RECORDS`].
fn rows(host: &dyn Host, table: &str) -> Result<Vec<Row>> {
    Ok(find_rows(host, table)?.unwrap_or_default())
}

/// [`rows`] of the first of the panel's files that has the table: a newer panel keeps a table in a
/// file of its own.
fn find_rows(host: &dyn Host, table: &str) -> Result<Option<Vec<Row>>> {
    let data = "/www/server/panel/data";
    let mut files: Vec<String> = list_dir(host, &format!("{data}/db"))?
        .into_iter()
        .filter(|(name, is_dir)| !is_dir && name.ends_with(".db"))
        .map(|(name, _)| format!("{data}/db/{name}"))
        .collect();
    files.push(format!("{data}/default.db"));
    for file in files {
        if let Some(rows) = rows_of(&host.path(Path::new(&file)), table).map_err(|e| {
            LifecycleError::prerequisite(
                "INPLACE_AAPANEL_RECORDS",
                format!("aaPanel's records in {file} cannot be read: {e}"),
            )
        })? {
            return Ok(Some(rows));
        }
    }
    Ok(None)
}

fn rows_of(file: &Path, table: &str) -> rusqlite::Result<Option<Vec<Row>>> {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let there: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    if there == 0 {
        return Ok(None);
    }
    let mut statement = db.prepare(&format!("SELECT * FROM \"{table}\""))?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    statement
        .query_map([], |r| {
            (names.iter().enumerate())
                .map(|(i, name)| {
                    let value = match r.get_ref(i)? {
                        ValueRef::Null => String::new(),
                        ValueRef::Integer(n) => n.to_string(),
                        ValueRef::Real(n) => n.to_string(),
                        ValueRef::Text(t) | ValueRef::Blob(t) => {
                            String::from_utf8_lossy(t).into_owned()
                        }
                    };
                    Ok((name.clone(), value))
                })
                .collect()
        })?
        .collect::<rusqlite::Result<_>>()
        .map(Some)
}

fn value<'r>(row: &'r Row, column: &str) -> &'r str {
    row.get(column).map_or("", String::as_str)
}

/// Nothing, or the `0` the panel writes for it.
fn none(value: &str) -> bool {
    matches!(value, "" | "0")
}

/// The sites, without those the panel keeps below a path of another one. An older build of the
/// panel has no `parent_id`, and no such site either.
fn sites(host: &dyn Host) -> Result<Vec<Row>> {
    let mut rows = rows(host, "sites")?;
    rows.retain(|s| none(value(s, "parent_id")));
    Ok(rows)
}

/// The site, named by its domain as the reader names it (`title_of` in `aapanel.py`). Only the
/// server with one site is converted ([`unsupported`]).
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let sites = sites(host)?;
    let [site] = &sites[..] else {
        return Ok(Vec::new());
    };
    let plain = |n: &str| n.trim().trim_end_matches('.').to_lowercase();
    let names: Vec<String> = rows(host, "domain")?
        .iter()
        .filter(|d| value(d, "pid") == value(site, "id"))
        .map(|d| plain(value(d, "name")))
        .filter(|n| is_domain_name(n))
        .collect();
    let mut name = plain(value(site, "name"));
    if !names.contains(&name)
        && let Some(first) = names.first()
    {
        name.clone_from(first);
    }
    if let Some(bare) = name.strip_prefix("www.")
        && bare.contains('.')
        && !names.iter().any(|n| n == bare)
    {
        name = bare.to_owned();
    }
    Ok(is_domain_name(&name).then_some(name).into_iter().collect())
}

/// The addresses the panel blocks without an end. It keeps them in a list beside ufw's rules, and
/// makes that list again itself at each start of the server.
pub fn blocked(host: &dyn Host) -> Result<Vec<String>> {
    let address = |text: &str| {
        let (ip, length) = text.split_once('/').unwrap_or((text, "0"));
        ip.parse::<IpAddr>().is_ok() && length.parse::<u8>().is_ok_and(|n| n <= 128)
    };
    let mut out = Vec::new();
    for row in rows(host, "black_white")? {
        if value(&row, "add_type") != "black" || !none(value(&row, "timeout")) {
            continue;
        }
        let entry = value(&row, "ip").trim().to_owned();
        if !address(&entry) {
            return Err(LifecycleError::prerequisite(
                "INPLACE_AAPANEL_RECORDS",
                "an entry of the addresses aaPanel blocks is no address: delete it in aaPanel",
            ));
        }
        out.push(entry);
    }
    Ok(out)
}

/// [`blocked`], put into ufw before every other rule.
pub fn keep_blocked(host: &dyn Host) -> Result<()> {
    for address in blocked(host)? {
        run_ok(host, &["ufw", "prepend", "deny", "from", &address])?;
    }
    Ok(())
}

/// What of the panel's part in the firewall ends with it.
pub(super) fn firewall_notices(host: &dyn Host, d: &Detection) -> Vec<Notice> {
    let mut out = Vec::new();
    let list = run_quiet(host, &["ipset", "list", ALLOWED]).unwrap_or_default();
    let list = String::from_utf8_lossy(&list.stdout);
    let allowed: Vec<&str> = (list.lines().skip_while(|l| !l.starts_with("Members")))
        .skip(1)
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    if !allowed.is_empty() {
        out.push(notice(
            "panel-allowed-addresses",
            format!(
                "aaPanel lets these addresses past the firewall, and that ends with the next restart of the server: {}; allow one with `ufw allow from ADDRESS` if it needs a port that is not open to everybody",
                allowed.join(", ")
            ),
            None,
        ));
    }
    let port = read_text(host, "/www/server/panel/data/port.pl")
        .and_then(|p| p.trim().parse::<u16>().ok());
    if let Some(port) = port.filter(|_| behind_ufw(d)) {
        out.push(notice(
            "panel-ports-left",
            format!(
                "ufw keeps the ports of aaPanel ({port}) and of its phpMyAdmin (888) open, and nothing answers there after the conversion: `ufw delete allow {port}/tcp` and `ufw delete allow 888/tcp` shut them"
            ),
            None,
        ));
    }
    out
}

fn behind_ufw(d: &Detection) -> bool {
    d.stack.firewall.iter().any(|f| f == "ufw")
}

/// The client's settings that sign root in to the panel's database server: the panel keeps the
/// password in its own records.
pub(super) fn sign_in(host: &dyn Host) -> Result<Option<String>> {
    let config = rows(host, "config")?;
    let Some(password) = config.first().map(|c| value(c, "mysql_root")) else {
        return Ok(None);
    };
    if password.is_empty() || password.contains(char::is_control) {
        return Ok(None);
    }
    let quoted = password.replace('\\', "\\\\").replace('"', "\\\"");
    let settings = read_text(host, "/etc/my.cnf").unwrap_or_default();
    let socket = (settings.lines())
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "socket")
        .map(|(_, v)| PathBuf::from(v.trim()))
        .filter(|s| safe_path(s))
        .unwrap_or_else(|| PathBuf::from("/tmp/mysql.sock"));
    Ok(Some(format!(
        "[client]\nuser=root\npassword=\"{quoted}\"\nsocket={}\n",
        socket.display()
    )))
}

/// What of this server the conversion does not know how to take over: each is a refusal, given
/// before anything changes.
pub(super) fn unsupported(
    host: &dyn Host,
    d: &Detection,
    installer: &[String],
    accounts: &[Account],
    notices: &[Notice],
) -> Result<Vec<Notice>> {
    let mut out = Vec::new();
    let mut say = |why: String| out.push(notice("panel-shape-unsupported", why, None));
    if (d.os.id.as_str(), d.os.version_id.as_str()) != ("ubuntu", "24.04") {
        say("an aaPanel server is converted on Ubuntu 24.04 only".to_owned());
    }
    match d.panel_version.as_deref() {
        Some(version) if version.split('.').next() == Some("8") => {}
        Some(version) => say(format!(
            "aaPanel {version} is on this server, and the conversion knows the records of aaPanel 8 only"
        )),
        None => say("the version of aaPanel cannot be read from its file class/common.py, and the conversion knows the records of aaPanel 8 only".to_owned()),
    }
    for (table, columns) in RECORDS {
        let missing = match find_rows(host, table)? {
            None => Some(table.to_owned()),
            Some(rows) => rows.first().and_then(|row| {
                let gone = columns.iter().find(|c| !row.contains_key(**c))?;
                Some(format!("{table}.{gone}"))
            }),
        };
        if let Some(missing) = missing {
            say(format!(
                "aaPanel's records here do not have {missing}, and without it the conversion cannot tell what this server holds"
            ));
        }
    }
    for (path, name) in OTHER_SERVERS {
        if exists(host, path) {
            say(format!(
                "aaPanel runs {name} here, which the conversion does not take over yet"
            ));
        }
    }
    for (path, name) in SYSTEM_SERVERS {
        if exists(host, path) {
            say(format!(
                "{name} is installed on this server beside aaPanel, and the conversion would put xPanel's own server in its place without what it serves: remove it first if nothing needs it"
            ));
        }
    }
    if exists(host, "/www/server/panel/plugin/mail_sys") {
        say("aaPanel's mail plugin is on this server, and the conversion does not take over its mail yet: move it to a new server instead".to_owned());
    }
    if !exists(host, "/www/server/apache/bin/httpd") {
        say("aaPanel's Apache is not here, and it is the only web server of it the conversion takes over".to_owned());
    }
    if d.stack.firewall.iter().any(|f| f == "nftables") {
        say("nftables.service loads the firewall rules of /etc/nftables.conf, a file xPanel writes itself: move those rules to ufw and turn that service off first".to_owned());
    }
    if exists(host, FIREWALL_SERVICE) {
        say("aaPanel's own firewall service (BT-FirewallServices) is on this server, and the conversion does not take over the rules it keeps beside ufw: move the site to a new server instead".to_owned());
    }
    const FORWARDS: &str = "aaPanel's firewall has port forwards, which the conversion does not take over yet: delete them in aaPanel first";
    for (table, why) in [
        (
            "firewall_country",
            "aaPanel's firewall has country rules, which the conversion does not take over yet: delete them in aaPanel first",
        ),
        (
            "firewall_domain",
            "aaPanel's firewall has rules for domain names, whose addresses only aaPanel keeps up to date: delete them in aaPanel first",
        ),
        ("firewall_trans", FORWARDS),
        ("firewall_forward", FORWARDS),
    ] {
        if !rows(host, table)?.is_empty() {
            say(why.to_owned());
        }
    }
    if !blocked(host)?.is_empty() && !behind_ufw(d) {
        say("aaPanel blocks addresses here, and the conversion keeps them blocked in ufw, which is off: turn the firewall on in aaPanel first".to_owned());
    }
    let sites = sites(host)?;
    if sites.len() != 1 {
        say(format!(
            "aaPanel has {} sites here, and the conversion takes over a server with one",
            sites.len()
        ));
    }
    if sites
        .iter()
        .any(|s| !matches!(value(s, "project_type"), "" | "PHP"))
    {
        say(
            "the site is a project of another language than PHP, which the conversion does not take over yet"
                .to_owned(),
        );
    }
    if rows(host, "sites")?.len() != sites.len() || !rows(host, "binding")?.is_empty() {
        say("folders of the site have a site or a name of their own, which the conversion does not take over yet".to_owned());
    }
    for a in accounts {
        for root in a.domains.iter().filter_map(|x| x.doc_root.as_ref()) {
            if root == &a.home || !root.starts_with(&a.home) {
                say(format!(
                    "the web server serves {}, which is not a folder inside the site's own ({}): what lies beside the served files would be open to visitors",
                    root.display(),
                    a.home.display()
                ));
                break;
            }
        }
        let php: BTreeSet<&str> = (a.domains.iter())
            .filter_map(|x| x.php.as_deref())
            .filter(|v| !SUPPORTED_PHP_VERSIONS.contains(v))
            .collect();
        for version in php {
            say(format!(
                "the site runs on PHP {version}, which xPanel does not have: change the site to a newer version in aaPanel and try it there first"
            ));
        }
    }
    for n in notices
        .iter()
        .filter(|n| n.code == "php-encoded-unrunnable")
    {
        say(n.message.clone());
    }
    if !rows(host, "ftps")?.is_empty() {
        say(
            "aaPanel has FTP logins here, which the conversion does not take over yet: delete them in aaPanel and make them again in xPanel"
                .to_owned(),
        );
    }
    let databases = rows(host, "databases")?;
    let elsewhere = |r: &Row| {
        !none(value(r, "sid"))
            || !none(value(r, "db_type"))
            || !matches!(value(r, "type").to_ascii_lowercase().as_str(), "" | "mysql")
    };
    if databases.len() > 1 || databases.iter().any(elsewhere) {
        say(
            "aaPanel has more than one database here, or one that is not of its own MariaDB, which the conversion does not take over yet"
                .to_owned(),
        );
    }
    database_shape(host, d, &mut say)?;
    if !installer.iter().any(|o| o == "--with-mariadb") {
        say(
            "the system's MariaDB takes the place of aaPanel's own: give the run the installer's option --with-mariadb"
                .to_owned(),
        );
    }
    Ok(out)
}

/// The database server's data are renamed into the place of the system's MariaDB, never copied.
fn database_shape(host: &dyn Host, d: &Detection, say: &mut impl FnMut(String)) -> Result<()> {
    let Some(built) = &d.built_database else {
        say(
            "aaPanel's own MariaDB did not answer: start it, and see that aaPanel has the password of its root user"
                .to_owned(),
        );
        return Ok(());
    };
    let own = Path::new(SERVERS);
    if !built.version.contains("MariaDB") || !built.base.starts_with(own) {
        say(format!(
            "the database server {} below {} is not aaPanel's MariaDB",
            built.version,
            built.base.display()
        ));
    }
    let folder = std::fs::symlink_metadata(host.path(&built.data)).is_ok_and(|m| m.is_dir());
    if !folder || !same_filesystem(host, &built.data, Path::new(MYSQL_DATA))? {
        say(format!(
            "the data folder of the database server ({}) has no place on its own filesystem in /var/lib: it is renamed there, never copied",
            built.data.display()
        ));
    }
    if exists(host, MYSQL_DATA) && !list_dir(host, MYSQL_DATA)?.is_empty() {
        say(format!(
            "{MYSQL_DATA} holds the data of another database server: move that folder away first"
        ));
    }
    Ok(())
}

/// Whether `name` is the short form of a PHP version, as the panel names its folder (`56`). Copies
/// of one lie beside it under longer names.
fn php_folder(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

/// Adds to `retired` what lies among the system's own files or beside files that stay: the PHP
/// versions with their units, each boot script, unit and settings file that names the panel's
/// folder, and each link to one of all these.
pub(super) fn retire(host: &dyn Host, retired: &mut Retired) -> Result<()> {
    let mut named: Vec<String> = NAMED.iter().map(|p| (*p).to_owned()).collect();
    for (name, is_dir) in list_dir(host, PHP)? {
        if is_dir && php_folder(&name) {
            retired.paths.push(Path::new(PHP).join(&name));
            retired.units.push(format!("php-fpm-{name}.service"));
            named.push(format!("/etc/init.d/php-fpm-{name}"));
        }
    }
    for (name, _) in list_dir(host, "/etc/ld.so.conf.d")? {
        named.push(format!("/etc/ld.so.conf.d/{name}"));
    }
    let own = |text: String| text.contains("/www/server/") || text.contains("/etc/init.d/bt");
    for file in named {
        if read_text(host, &file).is_some_and(own) {
            retired.paths.push(PathBuf::from(file));
        }
    }
    let links = links_into(host, &link_folders(host)?, &retired.paths)?;
    retired.paths.extend(links);
    Ok(())
}

/// [`LINK_FOLDERS`] and the folders of the run levels.
fn link_folders(host: &dyn Host) -> Result<Vec<String>> {
    let mut folders: Vec<String> = LINK_FOLDERS.iter().map(|f| (*f).to_owned()).collect();
    folders.extend(
        (list_dir(host, "/etc")?.into_iter()).filter_map(|(name, is_dir)| {
            let run_level = name.strip_prefix("rc")?.strip_suffix(".d")?;
            (is_dir && run_level.len() == 1).then(|| format!("/etc/{name}"))
        }),
    );
    Ok(folders)
}

/// The links in `folders` that lead to or below one of `paths`.
fn links_into(host: &dyn Host, folders: &[String], paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut links = Vec::new();
    for folder in folders {
        // `/usr/lib64` can be a link to `/usr/lib`.
        if std::fs::symlink_metadata(host.path(Path::new(folder))).is_ok_and(|m| m.is_symlink()) {
            continue;
        }
        for (name, _) in list_dir(host, folder)? {
            let link = Path::new(folder).join(name);
            let Ok(target) = std::fs::read_link(host.path(&link)) else {
                continue;
            };
            if (paths.iter()).any(|p| resolved(&link, &target).starts_with(p)) {
                links.push(link);
            }
        }
    }
    Ok(links)
}

/// The links a finished run left without their target: its programs' headers, and the run-level
/// links that stopping a server renamed from `S01` to `K01` after the plan was made.
pub fn dead_links(host: &dyn Host, retired: &Retired) -> Result<Vec<PathBuf>> {
    let mut folders = link_folders(host)?;
    folders.push("/usr/include".to_owned());
    let mut links = links_into(host, &folders, &retired.paths)?;
    links.retain(|link| std::fs::metadata(host.path(link)).is_err());
    Ok(links)
}

/// The names in the system's program folders the panel had linked to its own: missing now, where no
/// package of the run laid them.
pub fn replaced_files<'r>(host: &dyn Host, retired: &'r Retired) -> Vec<&'r Path> {
    (retired.paths.iter())
        .map(PathBuf::as_path)
        .filter(|p| {
            LINK_FOLDERS
                .iter()
                .any(|f| p.parent() == Some(Path::new(f)))
        })
        .filter(|p| std::fs::symlink_metadata(host.path(p)).is_err())
        .collect()
}

/// Where a link leads, its `..` taken by name.
fn resolved(link: &Path, target: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in link.parent().unwrap_or(Path::new("/")).join(target).iter() {
        if part == ".." {
            out.pop();
        } else if part != "." {
            out.push(part);
        }
    }
    out
}

/// What the panel or its operator left in `/www` that the conversion neither takes over nor moves.
pub(super) fn left(
    host: &dyn Host,
    d: &Detection,
    a: &[Account],
    retired: &Retired,
) -> Vec<Notice> {
    let data = d.built_database.as_ref().map(|b| b.data.as_path());
    let known = |p: &Path| {
        let within = |k: &Path| k.starts_with(p) || p.starts_with(k);
        retired.paths.iter().any(|r| r == p)
            || FACTS.backups.iter().any(|b| Path::new(b) == p)
            || Some(p) == data
            || a.iter()
                .any(|a| within(&a.home) || a.logs.iter().any(|l| l == p))
    };
    let mut left = Vec::new();
    for folder in ["/www", "/www/wwwroot", SERVERS, PHP] {
        for (name, _) in list_dir(host, folder).unwrap_or_default() {
            let path = Path::new(folder).join(name);
            let holds = |f: &str| Path::new(f).starts_with(&path);
            if !known(&path) && !holds("/www/wwwroot") && !holds(PHP) {
                left.push(path.display().to_string());
            }
        }
    }
    if left.is_empty() {
        return Vec::new();
    }
    vec![notice(
        "panel-files-left",
        format!(
            "these stay where they are, also after the clean-up, and xPanel does not use them: {}",
            left.join(", ")
        ),
        Some("/www"),
    )]
}

/// The program folder of [`PROGRAMS`] at `/www/server` and where the run quarantined it: a
/// program that runs on is known by the name its file has now.
fn places(quarantine: &Path, folder: &str) -> [PathBuf; 2] {
    let own = Path::new(SERVERS).join(folder);
    let moved = quarantine.join(own.strip_prefix("/").unwrap_or(&own));
    [own, moved]
}

/// Ends what still runs of the panel's programs, the ones systemd does not know among them, and
/// waits until each is gone: none is killed, and the database server gets the time to write.
pub fn end(
    host: &dyn Host,
    quarantine: &Path,
    program: Duration,
    database: Duration,
) -> Result<()> {
    for folder in PROGRAMS {
        let limit = if folder == "mysql" { database } else { program };
        let started = Instant::now();
        let mut asked = BTreeSet::new();
        loop {
            let left = programs_below(host, &places(quarantine, folder))?;
            if left.is_empty() {
                break;
            }
            for pid in left.iter().filter(|p| !asked.contains(*p)) {
                // One that ended meanwhile is no error.
                run(host, &["kill", "-TERM", &pid.to_string()])?;
            }
            asked.extend(left.iter().copied());
            if started.elapsed() >= limit {
                return Err(LifecycleError::attention(
                    "INPLACE_PROGRAM_RUNS",
                    format!(
                        "{} programs of {SERVERS}/{folder} still run {} seconds after they were asked to end (process {}); end them and run again",
                        left.len(),
                        limit.as_secs(),
                        left[0]
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}

/// The units whose programs run, also where systemd does not know it: the panel starts and stops
/// its servers through their scripts.
pub fn running_units(host: &dyn Host) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let runs = |folder: &str| -> Result<bool> {
        Ok(!programs_below(host, &[Path::new(SERVERS).join(folder)])?.is_empty())
    };
    if runs("panel")? {
        let native = unit_state(host, "btpanel.service")?.loaded();
        out.push(if native { "btpanel" } else { "bt" }.to_owned());
    }
    for (folder, unit) in [
        ("site_total", "site_total"),
        ("apache", "httpd"),
        ("pure-ftpd", "pure-ftpd"),
        ("mysql", "mysqld"),
    ] {
        if runs(folder)? {
            out.push(unit.to_owned());
        }
    }
    for (name, _) in list_dir(host, PHP)? {
        if php_folder(&name) && runs(&format!("php/{name}/sbin"))? {
            out.push(format!("php-fpm-{name}"));
        }
    }
    Ok(out.into_iter().map(|u| u + ".service").collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::model::{BuiltDatabase, Domain, OsFacts, Output, Stack};
    use crate::inplace::panels::fixture::{Fixture, account};

    /// A server of the one shape the conversion takes over.
    /// The tables, their columns and the number of their rows are those of an aaPanel 8.0.2 in use,
    /// which has no `firewall_forward` and no `sites.parent_id`.
    fn server() -> Fixture {
        let fx = Fixture::new();
        fx.file(
            "/www/server/panel/class/common.py",
            "        g.version = '8.0.2'\n        g.pyversion = sys.version_info[0]\n        session['version'] = g.version\n",
        )
        .file("/www/server/apache/bin/httpd", "")
        .file("/www/server/mysql/bin/mysqld", "")
        .file("/www/server/php/56/bin/php", "")
        .file("/www/server/php/56.pre-build-20261022/bin/php", "")
        .file("/www/server/data/ibdata1", "")
        .file("/www/server/nodejs/v20/bin/node", "")
        .file("/www/wwwroot/bob.example/public_html/index.php", "")
        .file("/www/wwwroot/default/index.html", "")
        .file("/www/swap", "")
        .file(
            "/etc/my.cnf",
            "[client]\nsocket = /tmp/db.sock\n[mysqld]\ndatadir = /www/server/data\n",
        )
        .file("/etc/init.d/mysqld", "basedir=/www/server/mysql\n")
        .file("/etc/init.d/cron", "# the system's\n")
        .file("/etc/ld.so.conf.d/mysql.conf", "/www/server/mysql/lib\n")
        .file("/etc/ld.so.conf.d/libc.conf", "/usr/local/lib\n")
        .dir("/var/lib")
        .dir("/etc/rc2.d")
        .dir("/usr/bin")
        .dir("/www/server/panel/data/db");
        let link = |target: &str, at: &str| {
            std::os::unix::fs::symlink(target, fx.path(Path::new(at))).expect("link");
        };
        link("/www/server/mysql/bin/mysql", "/usr/bin/mysql");
        link("../../usr/bin/env", "/usr/bin/python3");
        link("../init.d/mysqld", "/etc/rc2.d/S01mysqld");
        link("../init.d/cron", "/etc/rc2.d/S01cron");
        records(
            &fx,
            "CREATE TABLE sites (id INTEGER PRIMARY KEY, name TEXT, path TEXT, status TEXT, \"index\" TEXT,
               ps TEXT, addtime TEXT, type_id integer DEFAULT 0, edate integer DEFAULT '0000-00-00',
               service_type TEXT DEFAULT '', project_type STRING DEFAULT 'PHP',
               project_config STRING DEFAULT '{}');
             INSERT INTO sites (name, path) VALUES ('www.bob.example', '/www/wwwroot/bob.example');
             CREATE TABLE domain (id INTEGER PRIMARY KEY, pid INTEGER, name TEXT, port INTEGER, addtime TEXT);
             INSERT INTO domain (pid, name, port) VALUES (1, 'www.bob.example', 80), (1, 'old.bob.example', 80);
             CREATE TABLE binding (id INTEGER PRIMARY KEY, pid INTEGER, domain TEXT, path TEXT, port INTEGER, addtime TEXT);
             CREATE TABLE ftps (id INTEGER PRIMARY KEY, pid INTEGER, name TEXT, password TEXT, path TEXT,
               status TEXT, ps TEXT, addtime TEXT);
             CREATE TABLE databases (id INTEGER PRIMARY KEY, pid INTEGER, name TEXT, username TEXT, password TEXT,
               accept TEXT, ps TEXT, addtime TEXT, db_type integer DEFAULT '0',
               conn_config STRING DEFAULT '{}', sid integer DEFAULT 0, type TEXT DEFAULT MySQL);
             INSERT INTO databases (pid, name) VALUES (1, 'bob');
             CREATE TABLE firewall (id INTEGER PRIMARY KEY, port TEXT, ps TEXT, addtime TEXT);
             INSERT INTO firewall (port) VALUES ('22'), ('80'), ('443'), ('8888');
             CREATE TABLE firewall_new (id INTEGER PRIMARY KEY, protocol TEXT, ports TEXT, types TEXT);
             INSERT INTO firewall_new (ports, types) VALUES
               ('22', 'accept'), ('80', 'accept'), ('443', 'accept'), ('8888', 'accept');
             CREATE TABLE firewall_ip (id INTEGER PRIMARY KEY, types TEXT, address TEXT);
             CREATE TABLE firewall_trans (id INTEGER PRIMARY KEY, start_port TEXT, ended_ip TEXT, ended_port TEXT);
             CREATE TABLE firewall_country (id INTEGER PRIMARY KEY, types TEXT, country TEXT, ports TEXT);
             CREATE TABLE firewall_domain (id INTEGER PRIMARY KEY, types TEXT, domain TEXT, address TEXT);
             CREATE TABLE black_white (id INTEGER PRIMARY KEY, ip VARCHAR(45), ps VARCHAR(40),
               add_type VARCHAR(20), add_time TEXT, timeout INTEGER, black_reason INTEGER);
             CREATE TABLE config (mysql_root TEXT);
             INSERT INTO config VALUES ('a\"b\\c');",
        );
        fx
    }

    fn records(fx: &Fixture, statements: &str) {
        Connection::open(fx.path(Path::new("/www/server/panel/data/default.db")))
            .and_then(|db| db.execute_batch(statements))
            .expect("records");
    }

    fn detection() -> Detection {
        Detection {
            panel: Panel::Aapanel,
            panel_version: Some("8.0.2".into()),
            also_present: Vec::new(),
            os: OsFacts {
                id: "ubuntu".into(),
                version_id: "24.04".into(),
                supported: true,
                container: None,
            },
            stack: Stack::default(),
            free_bytes: Vec::new(),
            ports: Vec::new(),
            database: None,
            built_database: Some(BuiltDatabase {
                version: "10.11.10-MariaDB-log".into(),
                base: "/www/server/mysql".into(),
                data: "/www/server/data".into(),
                socket: "/tmp/db.sock".into(),
                settings: BTreeMap::new(),
                limited: BTreeMap::new(),
                left: Vec::new(),
            }),
        }
    }

    fn site() -> Account {
        let mut a = account("www");
        a.home = "/www/wwwroot/bob.example".into();
        a.domains = vec![Domain {
            name: "bob.example".into(),
            kind: "primary".into(),
            parent: None,
            doc_root: Some("/www/wwwroot/bob.example/public_html".into()),
            wildcard: false,
            wildcard_doc_root: None,
            suspended: false,
            without_site: false,
            php: Some("5.6".into()),
            dkim_selector: None,
        }];
        a
    }

    fn reasons(fx: &Fixture, d: &Detection, installer: &[&str], a: &[Account]) -> Vec<String> {
        let installer: Vec<String> = installer.iter().map(|o| (*o).to_owned()).collect();
        unsupported(fx, d, &installer, a, &[])
            .expect("shape")
            .into_iter()
            .map(|n| n.message)
            .collect()
    }

    #[test]
    fn the_site_and_the_sign_in_come_from_the_panels_records() {
        let fx = server();
        assert_eq!(version(&fx).as_deref(), Some("8.0.2"));
        assert_eq!(accounts(&fx).expect("sites"), ["bob.example"]);
        assert_eq!(
            sign_in(&fx).expect("sign-in").as_deref(),
            Some("[client]\nuser=root\npassword=\"a\\\"b\\\\c\"\nsocket=/tmp/db.sock\n")
        );
        fx.file("/www/server/panel/data/db/site.db", "no records at all");
        assert!(
            accounts(&fx).is_err(),
            "records that cannot be read are no empty server"
        );
    }

    #[test]
    fn the_systems_mariadb_must_be_known_and_of_the_same_series() {
        let built = detection().built_database.expect("a built server");
        for (candidate, code) in [
            ("1:10.11.14-0ubuntu0.24.04.1", None),
            ("1:11.8.2-1", Some("database-series-differs")),
            ("(none)", Some("package-lists-missing")),
        ] {
            let mut fx = server();
            fx.answer(
                &["env", "LC_ALL=C", "apt-cache"],
                &format!("mariadb-server:\n  Candidate: {candidate}\n"),
            );
            let (mut notices, mut refusals) = (Vec::new(), Vec::new());
            super::super::built_database_plan(&fx, &built, &mut notices, &mut refusals)
                .expect("plan");
            let codes: Vec<&str> = refusals.iter().map(|n| n.code.as_str()).collect();
            assert_eq!(codes, Vec::from_iter(code), "{candidate}");
        }
    }

    #[test]
    fn only_the_known_shape_is_taken_over() {
        let (fx, all) = (server(), ["--with-mariadb"]);
        assert_eq!(
            reasons(&fx, &detection(), &all, &[site()]),
            Vec::<String>::new()
        );
        let one = |d: &Detection, installer: &[&str], a: &[Account], names: &str| {
            let said = reasons(&fx, d, installer, a);
            assert!(
                said.len() == 1 && said[0].contains(names),
                "{names}: {said:?}"
            );
        };
        one(&detection(), &[], &[site()], "--with-mariadb");
        let mut d = detection();
        d.os.version_id = "22.04".into();
        one(&d, &all, &[site()], "Ubuntu 24.04");
        let mut d = detection();
        d.built_database = None;
        one(&d, &all, &[site()], "did not answer");
        let mut a = site();
        a.domains[0].doc_root = Some(a.home.clone());
        one(&detection(), &all, &[a], "open to visitors");
        let mut a = site();
        a.domains[0].php = Some("5.4".into());
        one(&detection(), &all, &[a], "PHP 5.4");
        let encoded = notice("php-encoded-unrunnable", "encoded files".to_owned(), None);
        let said = unsupported(
            &fx,
            &detection(),
            &["--with-mariadb".to_owned()],
            &[site()],
            &[encoded],
        )
        .expect("shape");
        assert_eq!(said[0].message, "encoded files");

        fx.file("/var/lib/mysql/ibdata1", "");
        one(&detection(), &all, &[site()], "another database server");
        std::fs::remove_dir_all(fx.path(Path::new("/var/lib/mysql"))).expect("remove");
        for (statement, names) in [
            ("INSERT INTO ftps (name) VALUES ('bob')", "FTP logins"),
            (
                "INSERT INTO binding (domain) VALUES ('a.bob.example')",
                "a name of their own",
            ),
            ("UPDATE databases SET sid = 2", "not of its own MariaDB"),
            ("UPDATE sites SET project_type = 'Node'", "another language"),
            ("INSERT INTO sites (name) VALUES ('x.example')", "2 sites"),
        ] {
            let fx = server();
            records(&fx, statement);
            let said = reasons(&fx, &detection(), &all, &[site()]);
            assert!(
                said.len() == 1 && said[0].contains(names),
                "{names}: {said:?}"
            );
        }
        let mut d = detection();
        d.stack.firewall = vec!["nftables".into()];
        one(&d, &all, &[site()], "/etc/nftables.conf");
        let fx = server();
        records(
            &fx,
            "INSERT INTO firewall_trans (start_port) VALUES ('81');",
        );
        let said = reasons(&fx, &detection(), &all, &[site()]);
        assert!(said.len() == 1 && said[0].contains("port forwards"));
        let fx = server();
        fx.dir("/www/server/redis");
        fx.dir("/www/server/panel/plugin/mail_sys");
        let said = reasons(&fx, &detection(), &all, &[site()]);
        assert!(said[0].contains("Redis") && said[1].contains("mail plugin"));
    }

    /// [`server`] with the answers of its programs: the whole plan, from the detection on, takes it.
    fn answering() -> Fixture {
        let mut fx = server();
        fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n")
            .file(
                "/etc/passwd",
                "root:x:0:0:root:/root:/bin/bash\nwww:x:1001:1001::/home/www:/sbin/nologin\n",
            )
            .file(
                "/root/.ssh/authorized_keys",
                "ssh-ed25519 placeholder operator\n",
            )
            .file("/usr/sbin/sendmail", "");
        let told = |text: String| Output {
            status: 0,
            stdout: text.into_bytes(),
            stderr: Vec::new(),
        };
        fx.answer_with(&["mysql"], move |args, _| {
            let asked = args.last().map_or("", String::as_str);
            told(match asked {
                a if a.starts_with("SELECT @@version, @@basedir") => {
                    "10.11.10-MariaDB-log\t/www/server/mysql/\t/www/server/data/\t/tmp/db.sock\n"
                        .into()
                }
                a if a.starts_with("SELECT VERSION()") => {
                    "10.11.10-MariaDB-log\t/www/server/data/\n".into()
                }
                _ => String::new(),
            })
        })
        .answer(
            &["env", "LC_ALL=C", "apt-cache"],
            "mariadb-server:\n  Candidate: 1:10.11.14-0ubuntu0.24.04.1\n",
        )
        .answer_with(&["xpanel-agent", "inplace-read"], move |args, _| {
            let out = args.iter().position(|a| a == "--out").expect("--out") + 1;
            let read = r#"{"plan": {"sourceUsername": "www", "account": {"username": "bobexamp"},
                "domains": [{"name": "bob.example", "kind": "primary", "docRoot": "public_html",
                             "phpVersion": "5.6"}]},
                "unmapped": [], "adopt": {"home": "/www/wwwroot/bob.example"}}"#;
            std::fs::write(&args[out], read).expect("answer");
            told(String::new())
        });
        fx
    }

    fn refusals(fx: &Fixture) -> Vec<Notice> {
        let installer =
            ["--with-mariadb", "--management-hostname=panel.example.com"].map(str::to_owned);
        let d = super::super::detect(fx).expect("detect");
        assert_eq!(d.panel, Panel::Aapanel);
        super::super::plan(fx, &d, &installer)
            .expect("plan")
            .refusals
    }

    #[test]
    fn a_server_with_the_records_of_an_aapanel_in_use_is_taken() {
        assert_eq!(refusals(&answering()), []);
    }

    /// The conversion of aaPanel is open, so these refusals are all that keeps another shape out.
    #[test]
    fn the_whole_plan_refuses_every_server_of_another_shape() {
        let refused = |fx: &Fixture, words: &str| {
            let said = refusals(fx);
            let named =
                |n: &Notice| n.code == "panel-shape-unsupported" && n.message.contains(words);
            assert!(said.iter().any(named), "{words}: {said:?}");
        };

        for system in [
            "ID=ubuntu\nVERSION_ID=\"22.04\"\n",
            "ID=ubuntu\nVERSION_ID=\"24.10\"\n",
            "ID=ubuntu\nVERSION_ID=\"26.04\"\n",
            "ID=debian\nVERSION_ID=\"12\"\n",
            "ID=debian\nVERSION_ID=\"13\"\n",
            "ID=\"almalinux\"\nVERSION_ID=\"9.4\"\n",
            "ID=\"rocky\"\nVERSION_ID=\"8.10\"\n",
            "ID=\"centos\"\nVERSION_ID=\"9\"\n",
            "",
        ] {
            let fx = answering();
            fx.file("/etc/os-release", system);
            refused(&fx, "Ubuntu 24.04 only");
        }
        for (version, words) in [
            ("        g.version = '7.0.9'\n", "aaPanel 7.0.9"),
            ("", "cannot be read"),
        ] {
            let fx = answering();
            fx.file("/www/server/panel/class/common.py", version);
            refused(&fx, words);
        }
        for (path, words) in [
            ("/www/server/nginx/sbin/nginx", "runs nginx"),
            ("/usr/local/lsws/bin/lswsctrl", "runs OpenLiteSpeed"),
            ("/www/server/redis/redis.conf", "runs Redis"),
            ("/usr/local/memcached/bin/memcached", "runs Memcached"),
            ("/www/server/mongodb/bin/mongod", "runs MongoDB"),
            ("/www/server/pgsql/bin/postgres", "runs PostgreSQL"),
            ("/www/server/panel/plugin/mail_sys/info.json", "mail plugin"),
            (FIREWALL_SERVICE, "own firewall service"),
            ("/usr/sbin/nginx", "nginx is installed"),
            ("/usr/sbin/named", "BIND is installed"),
            ("/usr/sbin/pdns_server", "PowerDNS is installed"),
            ("/usr/sbin/dovecot", "Dovecot is installed"),
            ("/usr/sbin/exim4", "Exim is installed"),
            ("/usr/sbin/vsftpd", "vsftpd is installed"),
            ("/usr/sbin/proftpd", "ProFTPD is installed"),
        ] {
            let fx = answering();
            fx.file(path, "");
            refused(&fx, words);
        }
        for (statement, words) in [
            ("INSERT INTO ftps (name) VALUES ('bob')", "FTP logins"),
            ("DELETE FROM sites", "0 sites"),
            ("INSERT INTO sites (name) VALUES ('x.example')", "2 sites"),
            ("UPDATE sites SET project_type = 'Node'", "another language"),
            (
                "ALTER TABLE sites ADD parent_id STRING DEFAULT 0;
                 INSERT INTO sites (name, parent_id) VALUES ('x', 1)",
                "a name of their own",
            ),
            (
                "INSERT INTO binding (domain) VALUES ('a.bob.example')",
                "a name of their own",
            ),
            (
                "INSERT INTO databases (name) VALUES ('two')",
                "more than one database",
            ),
            ("UPDATE databases SET sid = 2", "not of its own MariaDB"),
            (
                "INSERT INTO firewall_country (country) VALUES ('X')",
                "country rules",
            ),
            (
                "INSERT INTO firewall_domain (domain) VALUES ('a.example')",
                "rules for domain names",
            ),
            (
                "INSERT INTO firewall_trans (start_port) VALUES ('81')",
                "port forwards",
            ),
            (
                "CREATE TABLE firewall_forward (id INTEGER PRIMARY KEY, S_Port TEXT);
                 INSERT INTO firewall_forward (S_Port) VALUES ('81')",
                "port forwards",
            ),
            (
                "INSERT INTO black_white (ip, add_type, timeout) VALUES ('192.0.2.9', 'black', 0)",
                "ufw, which is off",
            ),
            ("DROP TABLE ftps", "do not have ftps,"),
            (
                "ALTER TABLE databases DROP COLUMN sid",
                "do not have databases.sid,",
            ),
        ] {
            let fx = answering();
            records(&fx, statement);
            refused(&fx, words);
        }
        let fx = answering();
        std::fs::remove_file(fx.path(Path::new("/www/server/apache/bin/httpd"))).expect("remove");
        refused(&fx, "aaPanel's Apache is not here");
    }

    #[test]
    fn an_address_the_panel_blocks_stays_blocked_and_one_it_lets_in_is_named() {
        let mut fx = server();
        fx.file("/www/server/panel/data/port.pl", "8888\n");
        fx.answer(&["ufw", "prepend"], "").answer(
            &["ipset", "list"],
            "Name: aapanel.ipv4.whitelist\nNumber of entries: 1\nMembers:\n192.0.2.7 timeout 0\n",
        );
        records(
            &fx,
            "INSERT INTO black_white (ip, add_type, timeout) VALUES ('192.0.2.9', 'black', 0), ('198.51.100.7/24', 'black', 0),
               ('192.0.2.10', 'black', 3600), ('192.0.2.11', 'white', 0);",
        );
        let mut d = detection();
        let said = reasons(&fx, &d, &["--with-mariadb"], &[site()]);
        assert!(said.len() == 1 && said[0].contains("ufw, which is off"));
        d.stack.firewall = vec!["ufw".into()];
        assert_eq!(
            reasons(&fx, &d, &["--with-mariadb"], &[site()]),
            Vec::<String>::new()
        );
        let said = firewall_notices(&fx, &d);
        assert!(said[0].message.contains("192.0.2.7;"));
        assert!(said[1].message.contains("(8888)"));

        keep_blocked(&fx).expect("kept");
        let asked: Vec<String> = (fx.calls().iter())
            .filter(|c| c[0] == "ufw")
            .map(|c| c[1..].join(" "))
            .collect();
        assert_eq!(
            asked,
            [
                "prepend deny from 192.0.2.9",
                "prepend deny from 198.51.100.7/24"
            ]
        );
        records(
            &fx,
            "INSERT INTO black_white (ip, add_type, timeout) VALUES ('x; reboot', 'black', 0)",
        );
        assert!(blocked(&fx).is_err());
    }

    #[test]
    fn what_names_the_panel_goes_with_it_and_the_rest_is_named() {
        let fx = server();
        let mut r = Retired {
            paths: FACTS.paths.iter().map(PathBuf::from).collect(),
            ..Retired::default()
        };
        let before = r.paths.len();
        retire(&fx, &mut r).expect("retire");
        assert_eq!(
            r.paths[before..],
            [
                "/www/server/php/56",
                "/etc/init.d/mysqld",
                "/etc/my.cnf",
                "/etc/ld.so.conf.d/mysql.conf",
                "/usr/bin/mysql",
                "/etc/rc2.d/S01mysqld"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(r.units, ["php-fpm-56.service"]);
        assert!(
            replaced_files(&fx, &r).is_empty(),
            "the link is still there"
        );
        std::fs::remove_file(fx.path(Path::new("/usr/bin/mysql"))).expect("remove");
        assert_eq!(replaced_files(&fx, &r), [Path::new("/usr/bin/mysql")]);

        // The stop of the server renamed its run-level link, and its script lies aside.
        let at = |p: &str| fx.path(Path::new(p));
        std::fs::create_dir_all(at("/usr/include")).expect("folder");
        std::os::unix::fs::symlink("/www/server/mysql/include/mysql", at("/usr/include/mysql"))
            .expect("link");
        std::fs::rename(at("/etc/rc2.d/S01mysqld"), at("/etc/rc2.d/K01mysqld")).expect("rename");
        let dead = |fx: &Fixture| dead_links(fx, &r).expect("read");
        assert_eq!(dead(&fx), [Path::new("/usr/include/mysql")]);
        std::fs::remove_file(at("/etc/init.d/mysqld")).expect("remove");
        assert_eq!(
            dead(&fx),
            ["/etc/rc2.d/K01mysqld", "/usr/include/mysql"].map(Path::new)
        );
        let said = left(&fx, &detection(), &[site()], &r);
        assert_eq!(
            said[0].message.rsplit_once(": ").expect("list").1,
            "/www/swap, /www/wwwroot/default, /www/server/nodejs, /www/server/php/56.pre-build-20261022"
        );
    }

    /// A process of the fixture's `/proc` that runs `program`.
    fn runs(fx: &Fixture, pid: u32, program: &str) {
        fx.dir(&format!("/proc/{pid}"));
        let exe = fx.path(Path::new(&format!("/proc/{pid}/exe")));
        std::os::unix::fs::symlink(program, exe).expect("exe");
    }

    #[test]
    fn programs_end_in_order_where_they_lie_now_and_none_is_killed() {
        let q = Path::new("/var/lib/xpanel-inplace/quarantine/r1");
        let mut fx = Fixture::new();
        runs(&fx, 11, "/www/server/mysql/bin/mariadbd");
        runs(
            &fx,
            12,
            "/var/lib/xpanel-inplace/quarantine/r1/www/server/apache/bin/httpd",
        );
        runs(&fx, 13, "/www/server/panel/pyenv/bin/python3.12");
        runs(&fx, 14, "/usr/sbin/sshd");
        let proc = fx.path(Path::new("/proc"));
        fx.answer_with(&["kill", "-TERM"], move |call, _| {
            std::fs::remove_dir_all(proc.join(&call[2])).expect("the process ends");
            Output {
                status: 0,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        });
        end(&fx, q, Duration::from_secs(5), Duration::from_secs(5)).expect("end");
        let asked: Vec<String> = fx.calls().into_iter().map(|c| c[2].clone()).collect();
        assert_eq!(
            asked,
            ["13", "12", "11"],
            "the panel first, the database last"
        );

        let mut fx = Fixture::new();
        runs(&fx, 11, "/www/server/mysql/bin/mariadbd");
        fx.answer(&["kill", "-TERM"], "");
        let e = end(&fx, q, Duration::ZERO, Duration::ZERO).expect_err("it runs on");
        assert!(e.to_string().contains("process 11"), "{e}");
    }
}
