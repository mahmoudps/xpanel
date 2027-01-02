//! aaPanel: what it installs and owns, read on a lab server (section 18.8), and its sites from its
//! own SQLite records. It compiles its servers below `/www/server` and starts them from
//! `/etc/init.d`, so no package names them, and systemd does not know all that runs of them.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, types::ValueRef};
use xpanel_os::validate::SUPPORTED_PHP_VERSIONS;

use super::{exists, list_dir, moved, notice, read_text, run_quiet, safe_path, xpanel_home};
use crate::error::{LifecycleError, Result};
use crate::inplace::model::{Account, Detection, Host, Notice, Panel, PanelFacts, Retired};
use crate::inplace::system::{MYSQL_DATA, programs_below, run_ok, unit_state};

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Aapanel,
    markers: &["/www/server/panel/class/common.py"],
    version_file: Some("/www/server/panel/class/common.py"),
    monitor_units: &[],
    // Its mail plugin signs and checks mail with rspamd.
    units: &["btpanel", "bt", "site_total", "rspamd"],
    packages: &["rspamd"],
    package_sources: &[
        "/etc/apt/sources.list.d/rspamd.list",
        "/etc/yum.repos.d/rspamd.repo",
    ],
    // Its PHP versions, its boot scripts and its links join them where they are ([`retire`]).
    paths: &[
        "/www/server/panel",
        "/www/server/apache",
        "/www/server/nginx",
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
        // The mail plugin's: its keys, its spam filter and what Postfix asks its records with.
        "/www/server/dkim",
        "/etc/rspamd",
        "/etc/postfix/btrule.cf",
        "/etc/postfix/sqlite_virtual_*.cf",
        // The zones of its name server.
        "/var/named/chroot/etc/named.rfc1912.zones*",
        "/var/named/chroot/var/named/*.zone",
        "/var/named/chroot/var/named/*.zone_aadef",
    ],
    // `www` is the login of the sites and `mysql` that of the database server.
    system_users: &["vmail"],
    databases: &[],
    mail_roots: &[MAIL],
    backups: &["/www/backup"],
    logs: &[
        "/www/wwwlogs/{domain}-access_log",
        "/www/wwwlogs/{domain}-error_log",
        "/www/wwwlogs/{domain}.log",
        "/www/wwwlogs/{domain}.error.log",
    ],
    webmail: &[],
    unmount: None,
    settings: &[
        "/etc/my.cnf",
        "/etc/ufw",
        "/etc/postfix/main.cf",
        "/etc/postfix/master.cf",
        "/etc/dovecot/dovecot.conf",
    ],
    cron_marks: &["/www/server/cron/", "/www/server/panel/"],
    measured: Some("aaPanel 8.0.2 on Ubuntu 24.04"),
};

/// Where its mail plugin keeps the mail, each domain in a folder of its name.
const MAIL: &str = "/www/vmail";
/// Where it puts the folder of a new site.
const SITES: &str = "/www/wwwroot";
const MAIL_PLUGIN: &str = "/www/server/panel/plugin/mail_sys";

/// Which name server its DNS manager installed, and the list of the zones that one answers for.
const NAME_SERVER: &str = "/www/server/panel/class_v2/ssl_dnsV2/aadns.pl";
const ZONES: &str = "/var/named/chroot/etc/named.rfc1912.zones";

/// The systems on which a conversion of aaPanel and its way back have passed.
const SYSTEMS: [(&str, &str); 4] = [
    ("ubuntu", "22.04"),
    ("ubuntu", "24.04"),
    ("debian", "12"),
    ("rocky", "9"),
];

const SERVERS: &str = "/www/server";
const PHP: &str = "/www/server/php";

/// The folders of its programs, in the order they stop: the panel first, which starts the others
/// again, and the database server last.
pub const PROGRAMS: &[&str] = &[
    "/www/server/panel",
    "/www/server/site_total",
    "/www/server/apache",
    "/www/server/nginx",
    "/www/server/pure-ftpd",
    "/www/server/php",
    "/www/server/mysql",
];

/// Files of the system's folders that are the panel's when they name its own.
const NAMED: [&str; 14] = [
    "/etc/init.d/bt",
    "/etc/init.d/httpd",
    "/etc/init.d/nginx",
    "/etc/init.d/mysqld",
    "/etc/init.d/pure-ftpd",
    "/etc/systemd/system/httpd.service",
    "/etc/systemd/system/nginx.service",
    "/etc/systemd/system/site_total.service",
    "/usr/lib/systemd/system/btpanel.service",
    "/usr/lib/systemd/system/httpd.service",
    "/usr/lib/systemd/system/mysqld.service",
    "/usr/lib/systemd/system/nginx.service",
    "/usr/lib/systemd/system/pure-ftpd.service",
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

/// Its web servers whose sites the conversion takes over.
const WEB_SERVERS: [&str; 2] = [
    "/www/server/apache/bin/httpd",
    "/www/server/nginx/sbin/nginx",
];

/// Servers of its app store this conversion does not take over.
const OTHER_SERVERS: [(&str, &str); 5] = [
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

pub(super) type Row = BTreeMap<String, String>;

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

/// Every row of `table` in an SQLite file, opened to be read alone; None without that table.
pub(super) fn rows_of(file: &Path, table: &str) -> rusqlite::Result<Option<Vec<Row>>> {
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

pub(super) fn value<'r>(row: &'r Row, column: &str) -> &'r str {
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

/// [`blocked`], put into ufw before every other rule, or into firewalld, which asks what it
/// refuses before what it lets in.
pub fn keep_blocked(host: &dyn Host, d: &Detection) -> Result<()> {
    let blocked = blocked(host)?;
    if behind(d, "ufw") {
        for address in &blocked {
            run_ok(host, &["ufw", "prepend", "deny", "from", address])?;
        }
        return Ok(());
    }
    for address in &blocked {
        let family = if address.contains(':') {
            "ipv6"
        } else {
            "ipv4"
        };
        let rule = format!("rule family=\"{family}\" source address=\"{address}\" drop");
        run_ok(
            host,
            &[
                "firewall-cmd",
                "-q",
                "--permanent",
                "--add-rich-rule",
                &rule,
            ],
        )?;
    }
    run_ok(host, &["firewall-cmd", "-q", "--reload"]).map(|_| ())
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
    let allow = match behind(d, "firewalld") {
        true => "firewall-cmd --permanent --zone=trusted --add-source=ADDRESS",
        false => "ufw allow from ADDRESS",
    };
    if !allowed.is_empty() {
        out.push(notice(
            "panel-allowed-addresses",
            format!(
                "aaPanel lets these addresses past the firewall, and that ends with the next restart of the server: {}; allow one with `{allow}` if it needs a port that is not open to everybody",
                allowed.join(", ")
            ),
            None,
        ));
    }
    let panel = read_text(host, "/www/server/panel/data/port.pl").unwrap_or_default();
    let (tool, commands): (_, Vec<String>) = if behind(d, "ufw") {
        // `ufw delete` takes a rule only as it was added: with its protocol or without one.
        let added = run_quiet(host, &["ufw", "show", "added"]).unwrap_or_default();
        let added = String::from_utf8_lossy(&added.stdout);
        let rules =
            (added.lines()).filter_map(|l| l.strip_prefix("ufw allow ")?.split_whitespace().next());
        let commands = (rules.filter(|rule| its_port(rule, &panel)))
            .map(|rule| format!("`ufw delete allow {rule}`"));
        ("ufw", commands.collect())
    } else {
        let open = ["firewall-cmd", "--permanent", "--list-ports"];
        let open = run_quiet(host, &open).unwrap_or_default();
        let open = String::from_utf8_lossy(&open.stdout);
        let ports = (open.split_whitespace()).filter(|port| its_port(port, &panel));
        let commands = ports.map(|port| format!("`firewall-cmd --permanent --remove-port={port}`"));
        ("firewalld", commands.collect())
    };
    if !commands.is_empty() {
        out.push(notice(
            "panel-ports-left",
            format!(
                "{tool} keeps ports of aaPanel and of its phpMyAdmin open, and nothing answers there after the conversion; these commands shut them: {}",
                commands.join(", ")
            ),
            None,
        ));
    }
    out
}

/// Whether a rule (`888/tcp`) opens the port of the panel or of its phpMyAdmin.
fn its_port(rule: &str, panel: &str) -> bool {
    let port = rule.split('/').next().unwrap_or_default();
    port == panel.trim() || port == "888"
}

fn behind(d: &Detection, firewall: &str) -> bool {
    d.stack.firewall.iter().any(|f| f == firewall)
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
    // A client of MariaDB 11.4 or newer asks for TLS, on a socket too, and aaPanel's build has none.
    Ok(Some(format!(
        "[client]\nuser=root\npassword=\"{quoted}\"\nloose-ssl-verify-server-cert=0\nsocket={}\n",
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
    // Enterprise Linux names its minor release too, which changes with each update.
    let version = match d.os.id.as_str() {
        "ubuntu" => d.os.version_id.as_str(),
        _ => d.os.version_id.split('.').next().unwrap_or_default(),
    };
    if !SYSTEMS.contains(&(&d.os.id, version)) {
        let known = SYSTEMS.map(|(id, version)| format!("{id} {version}"));
        say(format!(
            "an aaPanel server is converted on these systems only: {}",
            known.join(", ")
        ));
    }
    match d.panel_version.as_deref() {
        Some(version) if known_version(version) => {}
        Some(version) => say(format!(
            "aaPanel {version} is on this server, and the conversion knows the records of aaPanel 7.65 and 8 only: update an older panel first"
        )),
        None => say("the version of aaPanel cannot be read from its file class/common.py, and the conversion knows the records of aaPanel 7.65 and 8 only".to_owned()),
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
    let names_kept = read_text(host, NAME_SERVER).is_some_and(|t| t.trim() == "pdns");
    for (path, name) in SYSTEM_SERVERS {
        let its_own = match name {
            "Dovecot" => exists(host, MAIL_PLUGIN),
            "PowerDNS" => names_kept,
            _ => false,
        };
        if exists(host, path) && !its_own {
            say(format!(
                "{name} is installed on this server beside aaPanel, and the conversion would put xPanel's own server in its place without what it serves: remove it first if nothing needs it"
            ));
        }
    }
    if names_kept {
        let listed = read_text(host, ZONES).unwrap_or_default();
        let nobodys: Vec<&str> = (listed.lines())
            .filter_map(|l| l.trim_start().strip_prefix("zone")?.split('"').nth(1))
            .filter(|z| !accounts.iter().any(|a| a.zones.iter().any(|own| own == z)))
            .collect();
        if !nobodys.is_empty() {
            say(format!(
                "aaPanel's name server answers for these domains, which no site here has, and after the conversion nobody would: delete their zones in aaPanel, or give each a site there first: {}",
                nobodys.join(", ")
            ));
        }
    }
    if !WEB_SERVERS.iter().any(|w| exists(host, w)) {
        say("neither aaPanel's nginx nor its Apache is here, and the conversion takes over the sites of these two only".to_owned());
    }
    if d.stack.firewall.iter().any(|f| f == "nftables") {
        say("nftables.service loads the firewall rules of /etc/nftables.conf, a file xPanel writes itself: move those rules to ufw and turn that service off first".to_owned());
    }
    if exists(host, "/sys/fs/selinux/enforce") {
        say("SELinux is on on this server, which the installation of aaPanel turns off, and the conversion is not tried with it: move the sites to a new server instead".to_owned());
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
    if !blocked(host)?.is_empty() && !behind(d, "ufw") && !behind(d, "firewalld") {
        say("aaPanel blocks addresses here, and the conversion keeps them blocked in ufw or firewalld, which is off: turn the firewall on in aaPanel first".to_owned());
    }
    let sites = sites(host)?;
    if sites.is_empty() {
        say("aaPanel has no site here, so there is nothing to take over".to_owned());
    }
    let projects: Vec<&str> = (sites.iter())
        .filter(|s| !matches!(value(s, "project_type"), "" | "PHP"))
        .map(|s| value(s, "name"))
        .collect();
    if !projects.is_empty() {
        say(format!(
            "these sites are projects of another language than PHP, which the conversion does not take over yet: {}",
            projects.join(", ")
        ));
    }
    for a in accounts {
        for root in a.domains.iter().filter_map(|x| x.doc_root.as_ref()) {
            // A mail domain without a site gets an empty one beside its mail.
            let inside = root.starts_with(&a.home) || root.starts_with(xpanel_home(a));
            if moved(a, root) == xpanel_home(a) || !inside {
                say(format!(
                    "the web server serves {}, which is not a folder inside the site's own ({}): what lies beside the served files would be open to visitors",
                    root.display(),
                    a.home.display()
                ));
                break;
            }
        }
        // Each folder is renamed into the home of its account.
        if std::fs::symlink_metadata(host.path(&a.home)).is_ok_and(|m| m.is_symlink()) {
            say(format!(
                "the folder of {} ({}) is a link: give the site the folder it leads to in aaPanel first",
                a.user,
                a.home.display()
            ));
        }
        let around = (accounts.iter()).find(|b| {
            b.user != a.user && a.home.starts_with(&b.home) && (a.home != b.home || a.user > b.user)
        });
        if let Some(b) = around {
            say(format!(
                "the folder of {} ({}) is that of {} ({}) or lies inside it, and each site's folder moves into an account of its own here: give the site a folder outside the other's in aaPanel first",
                site_name(a),
                a.home.display(),
                site_name(b),
                b.home.display()
            ));
        }
        let php: BTreeSet<&str> = (a.domains.iter())
            .filter_map(|x| x.php.as_deref())
            .filter(|v| !SUPPORTED_PHP_VERSIONS.contains(v))
            .collect();
        for version in php {
            say(format!(
                "{} runs on PHP {version}, which xPanel does not have: change the site to a newer version in aaPanel and try it there first",
                site_name(a)
            ));
        }
    }
    for n in notices
        .iter()
        .filter(|n| n.code == "php-encoded-unrunnable")
    {
        say(n.message.clone());
    }
    let databases = rows(host, "databases")?;
    let elsewhere: Vec<&str> = (databases.iter())
        .filter(|r| {
            !none(value(r, "sid"))
                || !none(value(r, "db_type"))
                || !matches!(value(r, "type").to_ascii_lowercase().as_str(), "" | "mysql")
        })
        .map(|r| value(r, "name"))
        .collect();
    if !elsewhere.is_empty() {
        say(format!(
            "these databases are not of aaPanel's own MariaDB, which the conversion does not take over yet: {}",
            elsewhere.join(", ")
        ));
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

/// Whether the conversion was tried with the records of this version: 7.65 and those of 8.
fn known_version(version: &str) -> bool {
    let mut parts = version.split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next()) {
        (Some(Ok(7)), Some(Ok(minor))) => minor >= 65,
        (Some(Ok(major)), _) => major == 8,
        _ => false,
    }
}

/// The name the panel's operator knows a site by.
fn site_name(a: &Account) -> &str {
    let main = a.domains.iter().find(|d| d.kind == "primary");
    main.map_or(&a.user, |d| &d.name)
}

/// The database server's data are renamed into the place of the system's MariaDB or mounted there,
/// never copied.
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
    if !std::fs::symlink_metadata(host.path(&built.data)).is_ok_and(|m| m.is_dir()) {
        say(format!(
            "the data folder of the database server ({}) is a link: name the folder it leads to as datadir in /etc/my.cnf and restart the server first",
            built.data.display()
        ));
    }
    if built.own_disk {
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
            named.push(format!("/usr/lib/systemd/system/php-fpm-{name}.service"));
        }
    }
    for (name, _) in list_dir(host, "/etc/ld.so.conf.d")? {
        named.push(format!("/etc/ld.so.conf.d/{name}"));
    }
    // Where a server has no tool for boot scripts, the panel makes units that call them, and a
    // package may lay its own file there (MariaDB's `mysqld.service`).
    let marks = ["/www/server/", "/etc/init.d/bt", "/etc/init.d/mysqld"];
    let own = |text: String| marks.iter().any(|m| text.contains(m));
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
pub(super) fn resolved(link: &Path, target: &Path) -> PathBuf {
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
            || (FACTS.backups.iter().chain(FACTS.mail_roots)).any(|b| Path::new(b) == p)
            || Some(p) == data
            || a.iter()
                .any(|a| within(&a.home) || a.logs.iter().any(|l| l == p))
    };
    let mut left = Vec::new();
    for folder in ["/www", SITES, SERVERS, PHP] {
        for (name, _) in list_dir(host, folder).unwrap_or_default() {
            let path = Path::new(folder).join(name);
            let holds = |f: &str| Path::new(f).starts_with(&path);
            if !known(&path) && !holds(SITES) && !holds(PHP) {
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
        ("nginx", "nginx"),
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
    use std::time::Duration;

    use super::*;
    use crate::inplace::model::{BuiltDatabase, Domain, OsFacts, Output, Stack};
    use crate::inplace::panels::fixture::{Fixture, account};
    use crate::inplace::system::end_programs;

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
                own_disk: false,
                socket: "/tmp/db.sock".into(),
                settings: BTreeMap::new(),
                limited: BTreeMap::new(),
                left: Vec::new(),
            }),
        }
    }

    fn site() -> Account {
        let mut a = account("bobexample");
        a.shared_login = Some("www".into());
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
    fn the_version_and_the_sign_in_come_from_the_panels_records() {
        let fx = server();
        assert_eq!(version(&fx).as_deref(), Some("8.0.2"));
        assert_eq!(
            sign_in(&fx).expect("sign-in").as_deref(),
            Some(
                "[client]\nuser=root\npassword=\"a\\\"b\\\\c\"\nloose-ssl-verify-server-cert=0\nsocket=/tmp/db.sock\n"
            )
        );
        fx.file("/www/server/panel/data/db/site.db", "no records at all");
        assert!(
            sites(&fx).is_err(),
            "records that cannot be read are no empty server"
        );
    }

    #[test]
    fn a_mariadb_of_the_same_series_must_be_known_and_offered() {
        let d = detection();
        let built = d.built_database.as_ref().expect("a built server");
        for (candidate, code) in [
            ("1:10.11.14-0ubuntu0.24.04.1", None),
            ("1:11.8.2-1", Some("database-series-differs")),
            ("(none)", Some("package-lists-missing")),
        ] {
            let mut fx = server();
            fx.answer(
                &["env", "LC_ALL=C", "apt-cache"],
                &format!("mariadb-server:\n  Candidate: {candidate}\n"),
            )
            // MariaDB's own repository has none for this system.
            .answer_with(&["curl"], |_, _| Output {
                status: 22,
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
            .file("/etc/os-release", "ID=ubuntu\nVERSION_CODENAME=noble\n");
            let (mut notices, mut refusals) = (Vec::new(), Vec::new());
            super::super::built_database_plan(
                &fx,
                &d.os,
                built,
                &mut Vec::new(),
                &mut notices,
                &mut refusals,
            )
            .expect("plan");
            let codes: Vec<&str> = refusals.iter().map(|n| n.code.as_str()).collect();
            assert_eq!(codes, Vec::from_iter(code), "{candidate}");
        }
    }

    #[test]
    fn the_libraries_of_mysql_leave_only_where_mariadbs_own_repository_comes() {
        let mut d = detection();
        (d.os.id, d.os.version_id) = ("rocky".into(), "9.9".into());
        let built = d.built_database.as_ref().expect("a built server");
        for (offered, leaves) in [("10.5.29", &["mysql-libs"][..]), ("10.11.14", &[])] {
            let mut fx = server();
            let needs = "\tmysql-common(x86-64) = 8.0.46-1.el9 is needed by (installed) mysql-libs-8.0.46-1.el9.x86_64\n";
            fx.answer(&["dnf", "-q"], &format!("{offered}\n"))
                .answer(&["rpm", "-qf"], "Rocky Enterprise Software Foundation\n")
                .answer(&["curl"], "")
                .answer_with(&["rpm", "-e", "--test"], move |names, _| Output {
                    status: 1,
                    stdout: Vec::new(),
                    stderr: if names.len() == 4 {
                        needs.into()
                    } else {
                        Vec::new()
                    },
                })
                .answer(&["rpm", "-q", "--qf"], "mysql-libs\n");
            let (mut leaving, mut notices, mut refusals) = (Vec::new(), Vec::new(), Vec::new());
            super::super::built_database_plan(
                &fx,
                &d.os,
                built,
                &mut leaving,
                &mut notices,
                &mut refusals,
            )
            .expect("plan");
            assert!(refusals.is_empty(), "{refusals:?}");
            assert_eq!(leaving, leaves, "{offered}");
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
        d.os.version_id = "20.04".into();
        one(&d, &all, &[site()], "ubuntu 24.04, debian 12");
        for (id, version, known) in [
            ("rocky", "9.9", true),
            ("almalinux", "8.10", false),
            ("rocky", "10.1", false),
            ("ubuntu", "24.10", false),
        ] {
            let mut d = detection();
            (d.os.id, d.os.version_id) = (id.into(), version.into());
            let said = reasons(&fx, &d, &all, &[site()]);
            assert_eq!(said.is_empty(), known, "{id} {version}: {said:?}");
        }
        for (version, known) in [
            ("7.65.0", true),
            ("8.0.9", true),
            ("7.0.30", false),
            ("7", false),
            ("9.0.0", false),
        ] {
            let mut d = detection();
            d.panel_version = Some(version.into());
            let said = reasons(&fx, &d, &all, &[site()]);
            assert_eq!(said.is_empty(), known, "{version}: {said:?}");
        }
        let mut d = detection();
        if let Some(built) = d.built_database.as_mut() {
            built.own_disk = true;
        }
        one(&d, &all, &[site()], "never copied");
        let mut d = detection();
        d.built_database = None;
        one(&d, &all, &[site()], "did not answer");
        // The whole folder of a site is what the web server serves, in most of them.
        let whole = |place: Option<PathBuf>| {
            let mut a = site();
            a.domains[0].doc_root = Some(a.home.clone());
            a.home_place = place;
            [a]
        };
        one(&detection(), &all, &whole(None), "open to visitors");
        let served = whole(Some("public_html".into()));
        assert_eq!(
            reasons(&fx, &detection(), &all, &served),
            Vec::<String>::new()
        );
        let beside = |user: &str, home: &str| {
            let mut a = site();
            a.user = user.into();
            a.domains[0].name = format!("{user}.example");
            a.home = home.into();
            a.domains[0].doc_root = Some(a.home.join("public_html"));
            [site(), a]
        };
        let own = beside("ann", "/www/wwwroot/bob.example.old");
        assert_eq!(reasons(&fx, &detection(), &all, &own), Vec::<String>::new());
        let inner = beside("ann", "/www/wwwroot/bob.example/shop");
        one(&detection(), &all, &inner, "the folder of ann.example");
        let same = beside("ann", "/www/wwwroot/bob.example");
        one(&detection(), &all, &same, "the folder of bob.example");
        fx.dir("/srv");
        std::os::unix::fs::symlink(
            "/www/wwwroot/bob.example",
            fx.path(Path::new("/srv/ann.example")),
        )
        .expect("link");
        let linked = beside("ann", "/srv/ann.example");
        one(&detection(), &all, &linked, "is a link");
        let mut a = site();
        a.domains[0].php = Some("5.3".into());
        one(&detection(), &all, &[a], "PHP 5.3");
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
            ("UPDATE databases SET sid = 2", "own MariaDB"),
            (
                "UPDATE sites SET project_type = 'Node'",
                "yet: www.bob.example",
            ),
            ("DELETE FROM sites", "no site here"),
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
        fx.dir("/usr/sbin/dovecot");
        let said = reasons(&fx, &detection(), &all, &[site()]);
        assert!(said[0].contains("Redis") && said[1].contains("Dovecot"));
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
        .answer(&["dnf", "-q"], "10.11.14\n")
        .answer(&["rpm", "-qf"], "AlmaLinux\n")
        .answer_with(&["xpanel-agent", "inplace-read"], move |args, _| {
            if args.last().is_some_and(|a| a == "--list") {
                return told("bob.example\nann.example\n".to_owned());
            }
            let of = |flag: &str| Some(&args[args.iter().position(|a| a == flag)? + 1]);
            let name = of("--account").expect("--account");
            let own = name.replace('.', "");
            let user = of("--user").unwrap_or(&own);
            // The web server serves the whole folder of the second site.
            let (served, place) = match name.starts_with("ann") {
                true => ("public_html", r#", "place": "public_html""#),
                false => ("web", ""),
            };
            let read = format!(
                r#"{{"plan": {{"sourceUsername": "www", "account": {{"username": "{user}"}},
                "domains": [{{"name": "{name}", "kind": "primary", "docRoot": "{served}",
                              "phpVersion": "5.6"}}],
                "ftpAccounts": [{{"login": "{user}_ftp", "ftpDir": "{served}/up"}}]}},
                "unmapped": [], "adopt": {{"home": "/www/wwwroot/{name}",
                                           "homeTarget": "/home/{user}"{place}}}}}"#
            );
            std::fs::write(of("--out").expect("--out"), read).expect("answer");
            told(String::new())
        });
        fx
    }

    fn whole_plan(fx: &Fixture) -> crate::inplace::model::Plan {
        let installer = [
            "--with-mariadb",
            "--with-ftp",
            "--management-hostname=panel.example.com",
        ]
        .map(str::to_owned);
        let d = super::super::detect(fx).expect("detect");
        assert_eq!(d.panel, Panel::Aapanel);
        super::super::plan(fx, &d, &installer, &[]).expect("plan")
    }

    fn refusals(fx: &Fixture) -> Vec<Notice> {
        whole_plan(fx).refusals
    }

    #[test]
    fn a_server_with_the_records_of_an_aapanel_in_use_is_taken() {
        let fx = answering();
        records(
            &fx,
            "INSERT INTO sites (name, path) VALUES ('ann.example', '/www/wwwroot/ann.example');
             INSERT INTO binding (pid, domain, path) VALUES (1, 'shop.bob.example', 'shop');
             INSERT INTO ftps (pid, name) VALUES (1, 'bob'), (2, 'ann');
             INSERT INTO databases (pid, name) VALUES (2, 'ann');",
        );
        assert_eq!(refusals(&fx), []);
    }

    /// The mail plugin runs Dovecot, and the DNS manager PowerDNS, with records the reader knows.
    #[test]
    fn the_servers_of_its_mail_plugin_and_its_dns_manager_are_taken_over() {
        let fx = answering();
        fx.file("/usr/sbin/dovecot", "")
            .file("/usr/sbin/pdns_server", "")
            .dir(MAIL_PLUGIN);
        fx.file(NAME_SERVER, "pdns").file(ZONES, "");
        let plan = whole_plan(&fx);
        assert_eq!(plan.refusals, []);
        fx.dir("/www/vmail/bob.example/info");
        assert_eq!(whole_plan(&fx).mail_roots, [Path::new(MAIL)]);

        fx.file(
            ZONES,
            "zone \"lost.example\" IN {\n        type master;\n};\n",
        );
        let [refused] = &refusals(&fx)[..] else {
            panic!("one refusal")
        };
        assert!(refused.message.ends_with(": lost.example"), "{refused:?}");

        // One that the panel did not install answers for zones it does not know.
        fx.file(ZONES, "").file(NAME_SERVER, "bind");
        assert!(
            refusals(&fx)[0]
                .message
                .starts_with("PowerDNS is installed")
        );
    }

    /// The sites share one login on the old panel; here each account has its own, with a name that
    /// nothing on the server has.
    #[test]
    fn each_site_becomes_an_account_with_a_login_and_a_name_of_its_own() {
        let fx = answering();
        fx.dir("/home/annexample");
        let plan = whole_plan(&fx);
        let [bob, ann] = &plan.inventory.accounts[..] else {
            panic!("two accounts: {:?}", plan.inventory.accounts);
        };
        assert_eq!(
            [&bob.user, &ann.user],
            ["bobexample", "annexample2"],
            "a folder has the second name already"
        );
        let renamed = plan.notices.iter().find(|n| n.code == "account-renamed");
        assert!(renamed.is_some_and(|n| n.message.contains("annexample2")));
        for a in [bob, ann] {
            assert_eq!(a.shared_login.as_deref(), Some("www"));
            assert_eq!(a.xpanel_user, None);
        }
        let root = |a: &Account| a.domains[0].doc_root.clone().expect("a folder");
        let ftp = |a: &Account| a.ftp_users[0].home.clone();
        assert_eq!(root(bob), Path::new("/www/wwwroot/bob.example/web"));
        assert_eq!(ftp(bob), Path::new("/www/wwwroot/bob.example/web/up"));
        assert_eq!(moved(bob, &root(bob)), Path::new("/home/bobexample/web"));
        // The folder itself is served, so it becomes the one of the home that is.
        assert_eq!(root(ann), Path::new("/www/wwwroot/ann.example"));
        assert_eq!(ftp(ann), Path::new("/www/wwwroot/ann.example/up"));
        assert_eq!(
            moved(ann, &ftp(ann)),
            Path::new("/home/annexample2/public_html/up")
        );
        assert!(
            plan.retired.system_users.is_empty(),
            "the shared login stays: {:?}",
            plan.retired.system_users
        );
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
            "ID=ubuntu\nVERSION_ID=\"20.04\"\n",
            "ID=ubuntu\nVERSION_ID=\"24.10\"\n",
            "ID=ubuntu\nVERSION_ID=\"26.04\"\n",
            "ID=debian\nVERSION_ID=\"13\"\n",
            "ID=\"almalinux\"\nVERSION_ID=\"9.4\"\n",
            "ID=\"rocky\"\nVERSION_ID=\"8.10\"\n",
            "ID=\"centos\"\nVERSION_ID=\"9\"\n",
            "",
        ] {
            let fx = answering();
            fx.file("/etc/os-release", system);
            refused(&fx, "on these systems only");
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
            ("/usr/local/lsws/bin/lswsctrl", "runs OpenLiteSpeed"),
            ("/www/server/redis/redis.conf", "runs Redis"),
            ("/usr/local/memcached/bin/memcached", "runs Memcached"),
            ("/www/server/mongodb/bin/mongod", "runs MongoDB"),
            ("/www/server/pgsql/bin/postgres", "runs PostgreSQL"),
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
            ("DELETE FROM sites", "no site here"),
            ("UPDATE sites SET project_type = 'Node'", "another language"),
            ("UPDATE databases SET sid = 2", "not of aaPanel's own"),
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
                "firewalld, which is off",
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
        fx.file("/sys/fs/selinux/enforce", "0");
        refused(&fx, "SELinux is on");
        let fx = answering();
        std::fs::remove_file(fx.path(Path::new("/www/server/apache/bin/httpd"))).expect("remove");
        refused(&fx, "neither aaPanel's nginx nor its Apache");
        fx.file("/www/server/nginx/sbin/nginx", "");
        assert_eq!(refusals(&fx), []);
    }

    #[test]
    fn an_address_the_panel_blocks_stays_blocked_and_one_it_lets_in_is_named() {
        let mut fx = server();
        fx.file("/www/server/panel/data/port.pl", "8888\n");
        fx.answer(&["ufw", "prepend"], "")
            .answer(
                &["ipset", "list"],
                "Name: aapanel.ipv4.whitelist\nNumber of entries: 1\nMembers:\n192.0.2.7 timeout 0\n",
            )
            .answer(
                &["ufw", "show", "added"],
                "Added user rules (see 'ufw status' for running firewall):\nufw allow 22/tcp\nufw allow 888/tcp\nufw allow 8888 comment 'panel'\nufw allow out 8888\nufw allow from 192.0.2.7 to any port 888\n",
            );
        records(
            &fx,
            "INSERT INTO black_white (ip, add_type, timeout) VALUES ('192.0.2.9', 'black', 0), ('198.51.100.7/24', 'black', 0),
               ('192.0.2.10', 'black', 3600), ('192.0.2.11', 'white', 0);",
        );
        let mut d = detection();
        let said = reasons(&fx, &d, &["--with-mariadb"], &[site()]);
        assert!(said.len() == 1 && said[0].contains("firewalld, which is off"));
        d.stack.firewall = vec!["ufw".into()];
        assert_eq!(
            reasons(&fx, &d, &["--with-mariadb"], &[site()]),
            Vec::<String>::new()
        );
        let said = firewall_notices(&fx, &d);
        assert!(said[0].message.contains("192.0.2.7;"));
        let commands = "them: `ufw delete allow 888/tcp`, `ufw delete allow 8888`";
        assert!(said[1].message.ends_with(commands), "{}", said[1].message);

        keep_blocked(&fx, &d).expect("kept");
        let asked: Vec<String> = (fx.calls().iter())
            .filter(|c| c[..2] == ["ufw", "prepend"])
            .map(|c| c[1..].join(" "))
            .collect();
        assert_eq!(
            asked,
            [
                "prepend deny from 192.0.2.9",
                "prepend deny from 198.51.100.7/24"
            ]
        );

        fx.answer(&["firewall-cmd", "-q"], "").answer(
            &["firewall-cmd", "--permanent", "--list-ports"],
            "22/tcp 888/tcp 8888/tcp 39000-40000/tcp\n",
        );
        d.stack.firewall = vec!["firewalld".into()];
        assert_eq!(
            reasons(&fx, &d, &["--with-mariadb"], &[site()]),
            Vec::<String>::new()
        );
        let said = firewall_notices(&fx, &d);
        assert!(said[0].message.contains("--add-source=ADDRESS`"));
        let commands = "them: `firewall-cmd --permanent --remove-port=888/tcp`, `firewall-cmd --permanent --remove-port=8888/tcp`";
        assert!(said[1].message.ends_with(commands), "{}", said[1].message);
        keep_blocked(&fx, &d).expect("kept");
        let asked: Vec<String> = (fx.calls().iter())
            .filter(|c| c[..2] == ["firewall-cmd", "-q"])
            .map(|c| c[2..].join(" "))
            .collect();
        assert_eq!(
            asked,
            [
                "--permanent --add-rich-rule rule family=\"ipv4\" source address=\"192.0.2.9\" drop",
                "--permanent --add-rich-rule rule family=\"ipv4\" source address=\"198.51.100.7/24\" drop",
                "--reload"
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
        let units = "/usr/lib/systemd/system";
        fx.file(
            &format!("{units}/mysqld.service"),
            "ExecStart=/etc/init.d/mysqld start\n",
        )
        .file(
            &format!("{units}/php-fpm-56.service"),
            "ExecStart=/www/server/php/56/sbin/php-fpm\n",
        )
        .file(
            &format!("{units}/nginx.service"),
            "ExecStart=/usr/sbin/nginx\n",
        );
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
                "/usr/lib/systemd/system/mysqld.service",
                "/etc/my.cnf",
                "/usr/lib/systemd/system/php-fpm-56.service",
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
        let limit = Duration::from_secs(5);
        end_programs(&fx, q, PROGRAMS, limit, limit).expect("end");
        let asked: Vec<String> = fx.calls().into_iter().map(|c| c[2].clone()).collect();
        assert_eq!(
            asked,
            ["13", "12", "11"],
            "the panel first, the database last"
        );

        let mut fx = Fixture::new();
        runs(&fx, 11, "/www/server/mysql/bin/mariadbd");
        fx.answer(&["kill", "-TERM"], "");
        let e =
            end_programs(&fx, q, PROGRAMS, Duration::ZERO, Duration::ZERO).expect_err("it runs on");
        assert!(e.to_string().contains("process 11"), "{e}");
    }
}
