//! Plesk subscription backups (`pleskbackup`, exported as one tar). Each level of the backed-up
//! tree has an XML description (`<migration-dump>`), and each item's files are a content
//! archive (`.tzst` since Plesk 18.0.40, `.tgz` before) the XML names by a `<cid>`: the folder
//! of the XML, the cid's `path` and its `<content-file>`. One subscription is one account here.
//!
//! Plesk publishes no schema of these documents; this reader takes only the elements below and
//! lists what it leaves in the review. A password of type `sym` is encrypted with the source
//! server's own key and can never be read here. A `plain` one is hashed as it is read: the hash
//! is all that leaves this reader.
//!
//! One `backup_domainmail` archive holds every mailbox of a domain; a mailbox's cid names its
//! folder there as `offset`. A password-protected directory (`<pdir>`) is kept by Plesk in its
//! own web server configuration, with the users in `backup_pd`; here it becomes Directory
//! Privacy: the block in the folder's `.htaccess` and the users below `~/.htpasswds`.
//!
//! A stream from a live server holds a backup made without content (`pleskbackup -c`) and, in
//! place of the content archives, the folders themselves: `home/` is the subscription's folder,
//! `mail/<domain>/` a domain's mail folder with `<mailbox>/Maildir`, and
//! `databases/<database>.sql.gz` a dump. Beside them lie what the description leaves out: `vhost`
//! (the subscription's folder as Plesk names it and where it really is), `plan`, `addresses`,
//! `quotas` (of the FTP accounts), `left` (what of the folder was not sent), `grants.sql` and
//! `grants-auth.json` (what MariaDB grants every user of the databases, and their passwords) and
//! `directives/<site>/` with the files of [`DIRECTIVES`] and [`PASSENGER`].

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use roxmltree::{Document, Node};
use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, HTACCESS_MAX, Login, Responder, Source, Walk, account_json, add_domain,
    add_responder, add_wildcard, add_wildcard_name, db_hosts, db_user, forwarders_json, give_hash,
    home_rel, join, kept_hash, mailbox_suspended, name_account, note_features, note_limits,
    parent_of, password_notices, php_of, remote_notice, set_redirect, under, unpacked,
    zone_from_records,
};
use super::mailing_lists::{self, List};
use super::web_config;
use super::{
    Held, Kind, Limit, PhpPool, Planned, ReadResult, ReadState, Services, build_databases,
    build_mailboxes, clip, granted_db_users, invalid, is_address, listed, off_notice, pool_notice,
};

/// Where Plesk keeps the sites unless its settings name another folder.
const VHOSTS: &str = "/var/www/vhosts";

/// The settings that hold an administrator's own directives, and the file of the site's `conf`
/// folder the web server reads each from. The file is what runs: it may have been written by hand.
const DIRECTIVES: [(&str, &str); 3] = [
    ("additionalSettings", "vhost.conf"),
    ("additionalSslSettings", "vhost_ssl.conf"),
    ("additionalNginxSettings", "vhost_nginx.conf"),
];

/// The lines on Phusion Passenger in the files that Plesk writes for its web servers: its Node.js,
/// Python and Ruby applications run through it.
const PASSENGER: [&str; 2] = ["passenger-nginx.conf", "passenger-httpd.conf"];

#[derive(Debug, Clone)]
enum Content {
    Home,
    Dump(String),
    /// A domain's mail: the mailbox of each folder of the archive; `""` is the archive itself.
    Mailbox(String, BTreeMap<String, String>),
    /// The users of a site's protected directories.
    Protected(String),
    /// A domain's DKIM private key, in a file named after its selector.
    Dkim(String, String),
    /// The web server settings Plesk keeps outside the site's folder; the site they belong to.
    WebConfig(String),
    /// The old server's own logs and statistics.
    Records,
}

/// A mailbox's autoresponder as the description holds it.
struct Reply {
    on: bool,
    subject: String,
    text: String,
    html: bool,
    /// How many times a day one sender is answered.
    per_day: Option<i64>,
    /// The day it stops answering, as Plesk wrote it.
    end: Option<String>,
}

#[derive(Default)]
struct MailUser {
    name: String,
    /// False for an address that only forwards.
    mailbox: bool,
    quota: Option<i64>,
    hash: Option<String>,
    aliases: Vec<String>,
    redirects: Vec<String>,
    replies: Vec<Reply>,
}

/// A password-protected directory of a site, below its document root; `""` is the whole site.
struct Pdir {
    dir: String,
    title: String,
    users: Vec<String>,
}

/// One DNS record as Plesk keeps it.
struct Record {
    kind: String,
    name: String,
    value: String,
    /// The priority of an MX record, "priority weight port" of an SRV one and "flags tag" of a
    /// CAA one.
    opt: Option<String>,
    ttl: u32,
}

/// Who answers for a zone at the source.
#[derive(Default, PartialEq)]
enum Served {
    #[default]
    Here,
    /// Plesk only copied the zone of another server.
    Copied,
    SwitchedOff,
}

/// The DNS zone Plesk keeps for a name.
#[derive(Default)]
struct Zone {
    records: Vec<Record>,
    served: Served,
}

/// A user of a database as the backup describes it.
struct DbUser {
    name: String,
    /// Its password, hashed.
    hash: Option<String>,
    /// What it is granted there; None when the backup names nothing (Plesk before roles gave a
    /// user all of it).
    privileges: Option<Vec<String>>,
    /// Where it signs in from (`allowed-host`); this server alone when the backup names none.
    hosts: Vec<String>,
    /// The database server it is a user of.
    server: Option<String>,
}

struct Database {
    name: String,
    kind: String,
    users: Vec<DbUser>,
    /// The database server it lies on, unless that is the source itself.
    server: Option<String>,
}

/// A mailing list as the description has it: neither its posting rules nor its other settings.
struct MailingList {
    name: String,
    members: Vec<String>,
    owners: Vec<String>,
    off: bool,
}

#[derive(Default)]
struct Site {
    name: String,
    www_root: Option<String>,
    php: Option<String>,
    /// The site's own PHP settings.
    php_ini: BTreeMap<String, String>,
    /// The settings of its PHP-FPM pool, for the review.
    pool: Vec<String>,
    php_pool: PhpPool,
    /// "Apache & nginx Settings" by Plesk's names; None for a value that is not readable.
    web: BTreeMap<String, Option<String>>,
    zone: Zone,
    certs: Vec<(String, Option<String>, Option<String>)>,
    mail: Vec<MailUser>,
    /// Its mail service is switched off: another server takes the mail, if any does.
    mail_off: bool,
    /// The spam filter settings of its mailboxes, for the review.
    spam: Vec<String>,
    lists: Vec<MailingList>,
    /// The users Plesk gives a folder of the site and an FTP login.
    web_users: Vec<String>,
    /// Its own limits on outgoing mail.
    outgoing: Vec<(String, String)>,
    catch_all: Option<String>,
    protected: Vec<Pdir>,
    /// False where the site shows the web server's own error pages.
    error_docs: bool,
    /// Switched off at the source.
    suspended: bool,
    /// "Permanent SEO-safe 301 redirect from HTTP to HTTPS".
    force_https: bool,
    /// Where a forwarding site sends its visitors, and with which status.
    forward: Option<(String, String)>,
    /// A site that shows another address inside a frame.
    framed: bool,
    /// "No web hosting": the name has mail or a zone and no website.
    hostless: bool,
}

/// An additional domain name of the subscription.
struct Alias {
    name: String,
    zone: Zone,
    /// Plesk gives its mail to the same addresses of the main domain.
    mail: bool,
    /// Plesk redirected its visitors to the main domain, with the path they asked for.
    redirects: bool,
}

/// An additional FTP account: a system user of its own, confined to a folder.
struct FtpUser {
    name: String,
    home: Option<String>,
    hash: Option<String>,
}

/// A scheduled task of the subscription's system user.
struct Task {
    active: bool,
    /// `exec` runs a command; `http` fetches an address and `php` runs a script.
    kind: String,
    schedule: String,
    command: String,
    /// The address Plesk mailed the task's output to.
    mailed: Option<String>,
}

#[derive(Default)]
struct Subscription {
    site: Site,
    sysuser: Option<String>,
    /// The system user's password, hashed.
    password: Option<String>,
    ip: Option<String>,
    aliases: Vec<Alias>,
    sites: Vec<Site>,
    databases: Vec<Database>,
    /// The users of every database of the subscription on their server.
    every_database: Vec<DbUser>,
    ftp: Vec<FtpUser>,
    tasks: Vec<Task>,
    /// The subscription's limits and permissions as the backup names them.
    limits: BTreeMap<String, String>,
    permissions: BTreeMap<String, String>,
    shell: Option<String>,
    /// The reseller the subscription's customer belongs to.
    reseller: Option<String>,
    /// The customer the subscription belongs to.
    customer: Option<String>,
}

#[derive(Default)]
struct Plesk {
    sub: Subscription,
    contact: Option<String>,
    /// The folder the source keeps its sites in.
    vhosts: Option<String>,
    /// The service plan by its name, which only a stream has.
    plan: RefCell<Option<String>>,
    /// The public addresses of the server, which a stream names beside those of its network.
    addresses: RefCell<Vec<String>>,
    /// The quota in bytes of each FTP account that has one.
    quotas: RefCell<Vec<(String, u64)>>,
    /// What of the subscription's folder a stream does not hold.
    left: RefCell<Vec<String>>,
    /// The tasks a suspended account's crontab holds back with it, which only a stream has.
    paused_tasks: RefCell<BTreeSet<String>>,
    /// The text of each `<site>/<file>` of [`DIRECTIVES`] and [`PASSENGER`] a stream holds; None is
    /// not readable.
    directives: RefCell<BTreeMap<String, Option<String>>>,
    /// Mailman's own file of each list, by the list's address, which only a stream has.
    mailman: RefCell<BTreeMap<String, List>>,
    /// The line for the character set Apache gave the pages of every site.
    charset: RefCell<Option<String>>,
    others: BTreeSet<String>,
    content: BTreeMap<String, Content>,
    /// The password file of each (site, directory), as the walk meets `backup_pd`.
    passwords: RefCell<BTreeMap<(String, String), String>>,
    /// The customer's own error pages, by status, for each site that shows them.
    pages: RefCell<Vec<(u16, String)>>,
}

fn kids<'a>(n: Node<'a, 'a>, name: &str) -> impl Iterator<Item = Node<'a, 'a>> {
    let name = name.to_owned();
    n.children().filter(move |c| c.has_tag_name(name.as_str()))
}

fn kid<'a>(n: Node<'a, 'a>, path: &[&str]) -> Option<Node<'a, 'a>> {
    let mut cur = n;
    for p in path {
        cur = kids(cur, p).next()?;
    }
    Some(cur)
}

fn attr(n: Node<'_, '_>, name: &str) -> Option<String> {
    n.attribute(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn body_text(n: Node<'_, '_>) -> Option<String> {
    n.text()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// A PEM block as Plesk indents it, with each line's leading spaces removed.
fn pem(n: Option<Node<'_, '_>>) -> Option<String> {
    let t = body_text(n?)?;
    Some(
        t.lines()
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
}

/// A password the target reads: a `crypt` hash of a scheme kept here; `plain` and `sym` are not.
fn stored_hash(n: Option<Node<'_, '_>>) -> Option<String> {
    let n = n?;
    let kind = attr(n, "type").unwrap_or_default();
    matches!(kind.as_str(), "crypt" | "encrypted")
        .then(|| body_text(n))
        .flatten()
}

/// A login's password ready for the scheme check: a `crypt` hash as it is, and a `plain`
/// password as the hash this server makes of it. A `sym` one cannot be read: None.
fn login_hash(n: Option<Node<'_, '_>>) -> Option<String> {
    let n = n?;
    match n.attribute("type") {
        Some("plain") => n
            .text()
            .filter(|t| !t.is_empty())
            .map(xpanel_os::service_password::hash),
        _ => stored_hash(Some(n)),
    }
}

fn base64_bytes(raw: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let packed: String = raw.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(packed)
        .ok()
}

/// Text Plesk wrote as base64, when it is UTF-8.
fn base64_text(raw: &str) -> Option<String> {
    String::from_utf8(base64_bytes(raw)?).ok()
}

/// The `<value>` of a setting, which Plesk may have packed.
fn setting_value(v: Node<'_, '_>) -> Option<String> {
    let raw = v.text().unwrap_or_default();
    if v.attribute("encoding") != Some("base64") {
        return Some(raw.trim().to_owned());
    }
    let mut bytes = base64_bytes(raw)?;
    if v.attribute("compression") == Some("gzencode") {
        let mut text = Vec::new();
        flate2::read::MultiGzDecoder::new(bytes.as_slice())
            .take(HTACCESS_MAX + 1)
            .read_to_end(&mut text)
            .ok()
            .filter(|n| *n as u64 <= HTACCESS_MAX)?;
        bytes = text;
    }
    String::from_utf8(bytes).ok().map(|t| t.trim().to_owned())
}

/// The `<setting>` pairs of `n`, or the pairs of another element of the same form.
fn settings<'a>(
    n: Option<Node<'a, 'a>>,
    each: &'a str,
) -> impl Iterator<Item = (String, Option<String>)> {
    n.into_iter()
        .flat_map(move |n| kids(n, each))
        .filter_map(|s| {
            let name = kid(s, &["name"]).and_then(body_text)?;
            Some((name, kid(s, &["value"]).and_then(setting_value)))
        })
}

/// Whether the `<status>` of `n` names somebody who switched it off.
fn switched_off(n: Option<Node<'_, '_>>) -> bool {
    n.and_then(|n| kid(n, &["status"])).is_some_and(|st| {
        st.children()
            .any(|c| c.is_element() && !c.has_tag_name("enabled"))
    })
}

/// The limits on outgoing mail `n` has of its own; `default` is the server's.
fn outgoing(n: Option<Node<'_, '_>>, of: &str) -> Vec<(String, String)> {
    let own = n.and_then(|n| kid(n, &["outgoing-messages"]));
    settings(own, "parameter")
        .filter_map(|(name, value)| Some((format!("{name} ({of})"), value?)))
        .filter(|(_, value)| !value.is_empty() && value != "default")
        .collect()
}

/// `8.4` of a PHP version as Plesk names it.
fn php_version(raw: &str) -> Option<String> {
    let mut parts = raw.split('.').map(|n| n.parse::<u8>().ok());
    Some(format!("{}.{}", parts.next()??, parts.next()??))
}

/// The site's own PHP settings, and those of its PHP-FPM pool as the review names them.
fn read_php(ph: Node<'_, '_>) -> (BTreeMap<String, String>, Vec<String>) {
    let (mut ini, mut pool) = (BTreeMap::new(), Vec::new());
    let own = kid(ph, &["php-settings"]);
    for (name, value) in settings(own, "setting") {
        let value = value.unwrap_or_default();
        match name.as_str() {
            _ if value.is_empty() => {}
            // Switches of Plesk's own PHP handler, and the folders it gives every site.
            "enableFastcgi" | "safe_mode" => {}
            "open_basedir" if value == "{WEBSPACEROOT}{/}{:}{TMP}{/}" => {}
            n if n == "pm" || n.starts_with("pm.") => pool.push(format!("{n} = {value}")),
            _ => {
                ini.insert(name, value);
            }
        }
    }
    // The lines an administrator added; those below `[php-fpm-pool-settings]` are the pool's.
    let added = own
        .and_then(|o| kid(o, &["notice-text"]))
        .and_then(body_text)
        .unwrap_or_default();
    let mut of_pool = false;
    for line in added.lines().map(str::trim) {
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        if line.starts_with('[') {
            of_pool = line.eq_ignore_ascii_case("[php-fpm-pool-settings]");
            continue;
        }
        let (name, value) = line.split_once('=').unwrap_or((line, ""));
        let (name, value) = (name.trim(), value.trim().trim_matches('"'));
        let inner = name.strip_suffix(']').and_then(|n| n.split_once('['));
        match inner {
            Some(("php_value" | "php_admin_value" | "php_flag" | "php_admin_flag", key)) => {
                ini.insert(key.to_owned(), value.to_owned());
            }
            // The value of an `env[...]` may be a secret.
            Some(_) => pool.push(name.to_owned()),
            None if of_pool => pool.push(format!("{name} = {value}")),
            None => {
                ini.insert(name.to_owned(), value.to_owned());
            }
        }
    }
    ini.retain(|_, value| !value.is_empty());
    (ini, pool)
}

fn read_reply(a: Node<'_, '_>) -> Reply {
    let limit = |name: &str| {
        kids(a, "autoresponder-limit")
            .find(|l| l.attribute("name") == Some(name))
            .and_then(body_text)
    };
    Reply {
        on: a.attribute("status") == Some("on"),
        subject: a
            .attribute("subject")
            .and_then(base64_text)
            .unwrap_or_default(),
        text: kid(a, &["text"])
            .and_then(body_text)
            .and_then(|t| base64_text(&t))
            .unwrap_or_default(),
        html: a.attribute("content-type") == Some("text/html"),
        per_day: limit("ans-freq").and_then(|n| n.parse().ok()),
        end: limit("end-date"),
    }
}

fn read_task(t: Node<'_, '_>) -> Task {
    let field = |name: &str| t.attribute(name).unwrap_or_default().trim().to_owned();
    let minute = field("minute");
    // A keyword (`@daily`) is written in the minute field, with the other fields empty.
    let schedule = if minute.starts_with('@') {
        minute
    } else {
        ["minute", "hour", "day-of-month", "month", "day-of-week"]
            .map(field)
            .join(" ")
    };
    let command = [field("command"), field("arguments")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Task {
        active: t.attribute("is-active") != Some("false"),
        kind: field("type"),
        schedule,
        command,
        mailed: attr(t, "email")
            .filter(|_| !matches!(t.attribute("notify"), None | Some("ignore"))),
    }
}

/// The cids of `kind` below `n` that are its own, not those of a site nested in it.
fn own_cids<'a>(n: Node<'a, 'a>, kind: &'a str) -> impl Iterator<Item = Node<'a, 'a>> {
    n.descendants().filter(move |c| {
        c.has_tag_name("cid")
            && c.attribute("type") == Some(kind)
            && c.ancestors()
                .take_while(|a| *a != n)
                .all(|a| !a.has_tag_name("sites"))
    })
}

/// A database user's password as MariaDB keeps it. Plesk writes it plain unless the backup was
/// made with a password; the hash is all that leaves this reader.
fn database_hash(n: Option<Node<'_, '_>>) -> Option<String> {
    let n = n?;
    match n.attribute("type") {
        Some("plain") => xpanel_os::db::mysql_native_password_hash(&body_text(n)?).ok(),
        _ => stored_hash(Some(n)),
    }
}

/// The privileges `<privileges>` of a database user marks granted.
fn granted(u: Node<'_, '_>) -> Option<Vec<String>> {
    let list = kid(u, &["privileges"])?;
    Some(
        kids(list, "privilege")
            .filter(|p| p.attribute("granted") == Some("true"))
            .filter_map(|p| attr(p, "name"))
            .collect(),
    )
}

/// The archive paths a cid names: the folder of the XML, the cid's `path`, its content files.
fn cid_paths(dir: &str, c: Node<'_, '_>) -> Vec<String> {
    let folder = attr(c, "path").unwrap_or_default();
    let mut out = Vec::new();
    for f in kids(c, "content-file").filter_map(body_text) {
        out.push(join(dir, &join(folder.trim_matches('/'), &f)));
        out.push(join(dir, &f));
    }
    out
}

/// The archive paths a `<content>` element's cids name, for `kind`.
fn cids(dir: &str, n: Node<'_, '_>, kind: &str) -> Vec<String> {
    own_cids(n, kind).flat_map(|c| cid_paths(dir, c)).collect()
}

fn read_zone(zone: Option<Node<'_, '_>>) -> Zone {
    let Some(z) = zone else {
        return Zone::default();
    };
    let seconds = |raw: Option<String>| {
        let ttl = raw?.parse::<u32>().ok().filter(|t| *t > 0)?;
        Some(ttl.min(xpanel_os::dns::MAX_TTL))
    };
    // Plesk writes seconds here, whatever unit it names beside them.
    let usual = kids(z, "dns-zone-param")
        .find(|p| p.attribute("name") == Some("ttl"))
        .and_then(|p| seconds(attr(p, "value")))
        .unwrap_or(3600);
    let mut records: Vec<Record> = kids(z, "dnsrec")
        .filter_map(|r| {
            Some(Record {
                kind: attr(r, "type")?.to_ascii_uppercase(),
                name: attr(r, "src")?.to_ascii_lowercase(),
                value: attr(r, "dst")?,
                opt: attr(r, "opt"),
                ttl: seconds(attr(r, "ttl")).unwrap_or(usual),
            })
        })
        .collect();
    // The records of one name and type share a TTL here: the shortest of them.
    let mut shortest: BTreeMap<(String, String), u32> = BTreeMap::new();
    for r in &records {
        let ttl = shortest
            .entry((r.name.clone(), r.kind.clone()))
            .or_insert(r.ttl);
        *ttl = r.ttl.min(*ttl);
    }
    for r in &mut records {
        r.ttl = shortest[&(r.name.clone(), r.kind.clone())];
    }
    Zone {
        records,
        served: if z.attribute("type") == Some("slave") {
            Served::Copied
        } else if switched_off(Some(z)) {
            Served::SwitchedOff
        } else {
            Served::Here
        },
    }
}

/// A database server as `host:port`, unless it is the source's own.
fn database_server(n: Node<'_, '_>) -> Option<String> {
    let server = kid(n, &["db-server"])?;
    let host = kid(server, &["host"]).and_then(body_text)?;
    let port = kid(server, &["port"]).and_then(body_text);
    let port = port.filter(|p| p != "0").unwrap_or_else(|| "3306".into());
    (host != "localhost" || port != "3306").then(|| format!("{host}:{port}"))
}

fn read_db_user(u: Node<'_, '_>) -> Option<DbUser> {
    let hosts = kid(u, &["acl"])
        .into_iter()
        .flat_map(|acl| kids(acl, "allowed-host"));
    Some(DbUser {
        name: attr(u, "name")?,
        hash: database_hash(kid(u, &["password"])),
        privileges: granted(u),
        hosts: hosts.filter_map(body_text).collect(),
        server: database_server(u),
    })
}

fn read_site(n: Node<'_, '_>, dir: &str, content: &mut BTreeMap<String, Content>) -> Site {
    let name = attr(n, "name").unwrap_or_default().to_ascii_lowercase();
    let mut site = Site {
        name: name.clone(),
        www_root: kid(n, &["phosting"]).and_then(|p| attr(p, "www-root")),
        // A handler an administrator added may have any id: Plesk names its version beside it.
        php: kid(n, &["phosting", "limits-and-permissions", "scripting"]).and_then(|s| {
            attr(s, "php_version")
                .and_then(|v| php_version(&v))
                .or_else(|| php_of(&attr(s, "php_handler_id")?))
        }),
        suspended: switched_off(kid(n, &["properties"])),
        force_https: kid(n, &["phosting"]).is_some_and(|p| {
            p.attribute("https") == Some("true") && p.attribute("sslRedirect") == Some("true")
        }),
        forward: kid(n, &["shosting"]).and_then(|h| {
            let code = kid(h, &["httpcode"]).and_then(body_text);
            Some((
                kid(h, &["url"]).and_then(body_text)?,
                code.unwrap_or_default(),
            ))
        }),
        framed: kid(n, &["fhosting"]).is_some(),
        hostless: ["phosting", "shosting", "fhosting"]
            .iter()
            .all(|h| kid(n, &[h]).is_none()),
        ..Site::default()
    };
    site.zone = read_zone(kid(n, &["properties", "dns-zone"]));
    if let Some(ml) = kid(n, &["maillists"]) {
        let off = switched_off(kid(ml, &["properties"]));
        let texts = |l, tag| kids(l, tag).filter_map(body_text).collect();
        site.lists = kids(ml, "maillist")
            .map(|l| MailingList {
                name: attr(l, "name").unwrap_or_default().to_ascii_lowercase(),
                members: texts(l, "recipient"),
                owners: texts(l, "owner"),
                off: off || switched_off(Some(l)),
            })
            .collect();
    }
    let web_users = kid(n, &["phosting", "webusers"]).into_iter();
    site.web_users = web_users
        .flat_map(|w| kids(w, "webuser"))
        .filter_map(|u| attr(u, "name"))
        .collect();
    for (kind, held) in [
        ("conf", Content::WebConfig(name.clone())),
        ("apache-files", Content::WebConfig(name.clone())),
        ("logs", Content::Records),
        ("statistics", Content::Records),
    ] {
        for path in cids(dir, n, kind) {
            content.entry(path).or_insert_with(|| held.clone());
        }
    }
    if let Some(ph) = kid(n, &["phosting"]) {
        site.error_docs = ph.attribute("errdocs") != Some("false");
        (site.php_ini, site.pool) = read_php(ph);
        let kept = &mut site.php_pool;
        site.pool.retain(|line| {
            let (name, value) = line.split_once(" = ").unwrap_or((line, ""));
            !kept.set(name, value)
        });
        site.web = settings(kid(ph, &["web-settings"]), "setting").collect();
        for path in cids(dir, ph, "pd") {
            // A site's own archive keeps its place when a nested site names the same file.
            content
                .entry(path)
                .or_insert_with(|| Content::Protected(name.clone()));
        }
        site.protected = kid(ph, &["preferences"])
            .into_iter()
            .flat_map(|p| kids(p, "pdir"))
            // Plesk's own statistics folder.
            .filter(|d| d.attribute("name") != Some("plesk-stat"))
            .map(|d| Pdir {
                dir: attr(d, "name")
                    .unwrap_or_default()
                    .trim_matches('/')
                    .to_owned(),
                title: attr(d, "title").unwrap_or_default(),
                users: kids(d, "pduser").filter_map(|u| attr(u, "name")).collect(),
            })
            .collect();
    }
    for c in kid(n, &["certificates"])
        .into_iter()
        .flat_map(|c| kids(c, "certificate"))
    {
        if let Some(cert) = pem(kid(c, &["certificate-data"])) {
            site.certs.push((
                cert,
                pem(kid(c, &["private-key"])),
                pem(kid(c, &["ca-certificate"])),
            ));
        }
    }
    if let Some(ms) = kid(n, &["mailsystem"]) {
        // `reject` is what a domain without one does here.
        site.catch_all = kid(ms, &["preferences", "catch-all"])
            .and_then(body_text)
            .filter(|c| c != "reject");
        site.mail_off = switched_off(kid(ms, &["properties"]));
        site.outgoing = outgoing(kid(ms, &["preferences"]), &name);
        // The domain's mail archive is listed here too; each mailbox names its folder in it.
        for path in cids(dir, ms, "domainmail") {
            content
                .entry(path)
                .or_insert_with(|| Content::Mailbox(name.clone(), BTreeMap::new()));
        }
        if let Some(keys) = kid(ms, &["preferences", "domain-keys"])
            && keys.attribute("state") == Some("true")
            && let Some(selector) = attr(keys, "active-selector")
        {
            for path in cids(dir, keys, "key") {
                content
                    .entry(path)
                    .or_insert_with(|| Content::Dkim(name.clone(), selector.clone()));
            }
        }
        for u in kid(ms, &["mailusers"])
            .into_iter()
            .flat_map(|m| kids(m, "mailuser"))
        {
            let local = attr(u, "name").unwrap_or_default().to_ascii_lowercase();
            let prefs = kid(u, &["preferences"]);
            let texts = |tag: &str| -> Vec<String> {
                prefs
                    .into_iter()
                    .flat_map(|p| kids(p, tag))
                    .filter_map(body_text)
                    .map(|t| t.to_ascii_lowercase())
                    .collect()
            };
            for c in prefs.into_iter().flat_map(|p| own_cids(p, "mailbox")) {
                let folder = attr(c, "offset").unwrap_or_default();
                for path in cid_paths(dir, c) {
                    let held = content
                        .entry(path)
                        .or_insert_with(|| Content::Mailbox(name.clone(), BTreeMap::new()));
                    if let Content::Mailbox(_, boxes) = held {
                        boxes.insert(folder.trim_matches('/').to_owned(), local.clone());
                    }
                }
            }
            let address = format!("{local}@{name}");
            site.outgoing.extend(outgoing(prefs, &address));
            if let Some(filter) = prefs.and_then(|p| kid(p, &["spamassassin"])) {
                let mut own = Vec::new();
                if filter.attribute("status") == Some("on") {
                    let of = |name: &str| filter.attribute(name).unwrap_or("-");
                    own.push(format!(
                        "status=on hits={} action={}",
                        of("hits"),
                        of("action")
                    ));
                }
                let lists = filter.children().filter(|c| c.is_element());
                own.extend(
                    lists
                        .filter_map(|c| Some(format!("{} {}", c.tag_name().name(), body_text(c)?))),
                );
                if !own.is_empty() {
                    site.spam.push(format!("{address}: {}", own.join(", ")));
                }
            }
            let on = |n: Option<Node<'_, '_>>, name: &str, off: &str| {
                n.is_none_or(|n| n.attribute(name) != Some(off))
            };
            let mut redirects = texts("redirect");
            if on(Some(u), "forwarding-enabled", "false") {
                redirects.extend(texts("forwarding"));
            }
            site.mail.push(MailUser {
                name: local.clone(),
                mailbox: on(kid(u, &["preferences", "mailbox"]), "enabled", "false"),
                quota: attr(u, "mailbox-quota").and_then(|q| q.parse().ok()),
                hash: login_hash(kid(u, &["properties", "password"])),
                aliases: texts("alias"),
                redirects,
                replies: prefs
                    .into_iter()
                    .flat_map(|p| p.descendants())
                    .filter(|a| a.has_tag_name("autoresponder"))
                    .map(read_reply)
                    .collect(),
            });
        }
    }
    site
}

fn read_docs(docs: &BTreeMap<String, String>) -> Result<Plesk> {
    let mut p = Plesk::default();
    let mut subscriptions = BTreeSet::new();
    for (path, text) in docs {
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        let doc = Document::parse(text).map_err(|e| {
            invalid(format!(
                "{} is not readable: {}",
                clip(path, 120),
                clip(&e.to_string(), 200)
            ))
        })?;
        if !doc.root_element().has_tag_name("migration-dump") {
            continue;
        }
        let root = doc.root_element();
        if p.vhosts.is_none() {
            p.vhosts = root
                .descendants()
                .find(|n| n.has_tag_name("directories"))
                .and_then(|n| attr(n, "vhosts"))
                .filter(|folder| is_folder(folder));
        }
        if p.contact.is_none() {
            p.contact = root
                .descendants()
                .filter(|n| n.has_tag_name("pinfo") && n.attribute("name") == Some("email"))
                .find_map(body_text);
        }
        for d in root
            .descendants()
            .filter(|n| n.has_tag_name("domain") && n.attribute("name").is_some())
        {
            let name = attr(d, "name").unwrap_or_default().to_ascii_lowercase();
            let Some(ph) = kid(d, &["phosting"]) else {
                p.others.insert(name);
                continue;
            };
            if !subscriptions.insert(name.clone()) {
                continue;
            }
            let mut site = read_site(d, dir, &mut p.content);
            site.www_root = attr(ph, "www-root");
            let sysuser = kid(ph, &["preferences", "sysuser"]);
            let mut sub = Subscription {
                sysuser: sysuser.and_then(|u| attr(u, "name")),
                password: login_hash(sysuser.and_then(|u| kid(u, &["password"]))),
                ip: kid(d, &["properties", "ip", "ip-address"]).and_then(body_text),
                aliases: kid(d, &["preferences"])
                    .into_iter()
                    .flat_map(|pr| kids(pr, "domain-alias"))
                    .filter_map(|a| {
                        Some(Alias {
                            name: attr(a, "name")?.to_ascii_lowercase(),
                            zone: read_zone(kid(a, &["dns-zone"])),
                            mail: a.attribute("mail") != Some("false"),
                            redirects: a.attribute("seo-redirect") == Some("true"),
                        })
                    })
                    .collect(),
                ftp: kid(ph, &["ftpusers"])
                    .into_iter()
                    .flat_map(|f| kids(f, "ftpuser"))
                    .filter_map(|f| {
                        let user = kid(f, &["sysuser"]);
                        let name = attr(f, "name")?;
                        let quota = user.and_then(|u| attr(u, "quota")?.parse().ok());
                        if let Some(bytes) = quota.filter(|q| *q > 0) {
                            p.quotas.borrow_mut().push((name.clone(), bytes));
                        }
                        Some(FtpUser {
                            name,
                            home: user.and_then(|u| attr(u, "home")),
                            hash: login_hash(user.and_then(|u| kid(u, &["password"]))),
                        })
                    })
                    .collect(),
                limits: kid(d, &["limits-and-permissions"])
                    .into_iter()
                    .flat_map(|l| kids(l, "limit"))
                    .filter_map(|l| Some((attr(l, "name")?, body_text(l).unwrap_or_default())))
                    .collect(),
                permissions: kid(d, &["limits-and-permissions"])
                    .into_iter()
                    .flat_map(|l| kids(l, "permission"))
                    .filter_map(|l| Some((attr(l, "name")?, attr(l, "value").unwrap_or_default())))
                    .collect(),
                shell: sysuser.and_then(|u| attr(u, "shell")),
                reseller: {
                    let seg: Vec<&str> = dir.split('/').collect();
                    seg.iter()
                        .position(|s| *s == "resellers")
                        .and_then(|i| seg.get(i + 1))
                        .map(|r| (*r).to_owned())
                        .or_else(|| attr(d, "vendor-login").filter(|v| v != "admin"))
                },
                tasks: sysuser
                    .and_then(|u| kid(u, &["scheduled-tasks"]))
                    .into_iter()
                    .flat_map(|t| kids(t, "scheduled-task"))
                    .map(read_task)
                    .collect(),
                ..Subscription::default()
            };
            sub.customer = attr(d, "owner-name")
                .filter(|owner| owner != "admin" && Some(owner) != sub.reseller.as_ref());
            for path in cids(dir, ph, "user-data") {
                p.content.insert(path, Content::Home);
            }
            for s in kid(ph, &["sites"])
                .into_iter()
                .flat_map(|s| kids(s, "site"))
            {
                sub.sites.push(read_site(s, dir, &mut p.content));
            }
            for db in kid(d, &["databases"])
                .into_iter()
                .flat_map(|x| kids(x, "database"))
            {
                let Some(name) = attr(db, "name") else {
                    continue;
                };
                for path in cids(dir, db, "sqldump") {
                    p.content.insert(path, Content::Dump(name.clone()));
                }
                sub.databases.push(Database {
                    name,
                    kind: attr(db, "type").unwrap_or_default(),
                    users: kids(db, "dbuser").filter_map(read_db_user).collect(),
                    server: database_server(db),
                });
            }
            sub.every_database = kid(d, &["databases", "dbusers"])
                .into_iter()
                .flat_map(|x| kids(x, "dbuser"))
                .filter(|u| {
                    kid(*u, &["db-server"])
                        .is_none_or(|v| v.attribute("type") != Some("postgresql"))
                })
                .filter_map(read_db_user)
                .collect();
            // The subscription's own limits stand among the properties of its service plan.
            let own = kid(d, &["preferences", "subscription", "properties"]);
            for (name, value) in settings(own, "property") {
                if name.starts_with("outgoing_messages_")
                    && name.ends_with("_limit")
                    && let Some(value) = value.filter(|v| !v.is_empty() && v != "default")
                {
                    site.outgoing.push((name, value));
                }
            }
            sub.site = site;
            p.sub = sub;
        }
    }
    match subscriptions.len() {
        0 => Err(invalid(
            "the Plesk backup holds no subscription with hosting",
        )),
        1 => Ok(p),
        n => Err(invalid(format!(
            "the Plesk backup holds {n} subscriptions; back up and import each subscription on its own"
        ))),
    }
}

/// Plesk's error pages, `error_docs/<page>.html`, and the status each one answers.
const PLESK_PAGES: [(&str, u16); 14] = [
    ("bad_request", 400),
    ("unauthorized", 401),
    ("forbidden", 403),
    ("not_found", 404),
    ("method_not_allowed", 405),
    ("not_acceptable", 406),
    ("proxy_authentication_required", 407),
    ("precondition_failed", 412),
    ("request_uri_too_long", 414),
    ("unsupported_media_type", 415),
    ("internal_server_error", 500),
    ("not_implemented", 501),
    ("bad_gateway", 502),
    ("maintenance", 503),
];

/// The stylesheet every page of Plesk's own `error_docs` links.
const PLESK_STYLESHEET: &[u8] = b"styles.css";

/// A mailbox content archive is a maildir, at its top or below `Maildir/`.
fn maildir_inner(path: &str) -> Option<&str> {
    if path == "Maildir" {
        return Some("");
    }
    if let Some(rest) = path.strip_prefix("Maildir/") {
        return Some(rest);
    }
    let top = path.split('/').next().unwrap_or("");
    (matches!(top, "cur" | "new" | "tmp") || top.starts_with('.')).then_some(path)
}

/// Whether the source's records name a folder below `/` with it.
fn is_folder(path: &str) -> bool {
    path.starts_with('/') && home_rel(path, "/").is_some_and(|rel| !rel.is_empty())
}

/// The document root of a site, relative to the subscription's folder `home`.
fn doc_root(home: &str, www_root: Option<&String>, fallback: &str) -> String {
    match www_root {
        Some(r) if r.starts_with('/') => home_rel(r, home).unwrap_or_else(|| r.clone()),
        Some(r) => r.trim_matches('/').to_owned(),
        None => fallback.to_owned(),
    }
}

impl Plesk {
    /// The subscription's folder at the source, as Plesk names it.
    fn home(&self) -> String {
        let vhosts = self.vhosts.as_deref().unwrap_or(VHOSTS);
        format!("{}/{}", vhosts.trim_end_matches('/'), self.sub.site.name)
    }

    /// Each site with its document root, relative to the home.
    fn sites(&self) -> Vec<(&Site, String)> {
        let home = self.home();
        let main = (&self.sub.site, "httpdocs");
        std::iter::once(main)
            .chain(self.sub.sites.iter().map(|x| (x, x.name.as_str())))
            .map(|(site, fallback)| (site, doc_root(&home, site.www_root.as_ref(), fallback)))
            .collect()
    }

    /// The document root of each site that shows the pages of `error_docs`.
    fn shows_pages(&self) -> Vec<String> {
        let sites = self.sites().into_iter();
        let shown: BTreeSet<String> = sites
            .filter(|(site, _)| site.error_docs)
            .map(|(_, root)| root)
            .collect();
        shown.into_iter().collect()
    }

    /// Each protected folder, relative to the home, with its site and directory.
    fn protected(&self) -> Vec<(String, &Site, &Pdir)> {
        self.sites()
            .into_iter()
            .flat_map(|(site, root)| {
                site.protected
                    .iter()
                    .map(move |d| (join(&root, &d.dir), site, d))
            })
            .collect()
    }

    /// Each site an administrator gave web server settings, with its document root and what the
    /// settings do.
    fn web_rules(&self) -> Vec<(String, String, web_config::Site)> {
        let home = self.home();
        let files = self.directives.borrow();
        self.sites()
            .into_iter()
            .map(|(site, root)| {
                let mut web = site.web.clone();
                for (name, file) in DIRECTIVES {
                    if let Some(text) = files.get(&format!("{}/{file}", site.name)) {
                        web.insert(name.to_owned(), text.clone());
                    }
                }
                let mut names = vec![site.name.clone()];
                if site.name == self.sub.site.name {
                    names.extend(self.sub.aliases.iter().map(|a| a.name.clone()));
                }
                let www: Vec<String> = names.iter().map(|n| format!("www.{n}")).collect();
                names.extend(www);
                let mut rules = web_rules(&web, &join(&home, &root), &names);
                for file in PASSENGER {
                    let text = files.get(&format!("{}/{file}", site.name));
                    let Some(Some(text)) = text else { continue };
                    let source = web_config::Source {
                        include: &|_| None,
                        own: &|_| false,
                    };
                    let block = match file.contains("nginx") {
                        true => web_config::nginx(text, &source),
                        false => web_config::apache(text, &source),
                    };
                    if let Some(runs) = web_config::Passenger::of(&block, "/") {
                        rules.runs(runs);
                    }
                }
                // The line of the site itself comes after it and counts.
                rules.lines.splice(0..0, self.charset.borrow().clone());
                (site.name.clone(), root, rules)
            })
            .filter(|(name, _, rules)| {
                rules.force_https
                    || wildcard_names(name, rules).next().is_some()
                    || !rules.rest.is_empty()
                    || !rules.proxies.is_empty()
                    || !rules.passenger.is_empty()
                    || !rules.guarded.is_empty()
                    || !rules.htaccess().is_empty()
            })
            .collect()
    }
}

/// The domains whose wildcard the directives of `site` add to its names. A site that is itself a
/// wildcard is planned with its own folder.
fn wildcard_names<'a>(site: &'a str, rules: &'a web_config::Site) -> impl Iterator<Item = &'a str> {
    let added = rules.names.iter().filter(|_| !site.starts_with("*."));
    added.filter_map(|n| n.strip_prefix("*."))
}

/// `type .ext .ext type .ext`, Plesk's list of media types or handlers, a type at a time.
fn by_type(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match out.last_mut() {
            Some(line) if word.starts_with('.') => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_owned()),
        }
    }
    out
}

/// What "Apache & nginx Settings" of a site do: the switches as Plesk's own templates word them,
/// and the directives an administrator added. `root` is the site's folder at the source and
/// `names` what it answers to. How nginx passes on or serves the same files is this server's own
/// choice and is left out.
fn web_rules(
    set: &BTreeMap<String, Option<String>>,
    root: &str,
    names: &[String],
) -> web_config::Site {
    let source = web_config::Source {
        include: &|_| None,
        own: &|_| false,
    };
    let said = |name: &str| {
        let value = set.get(name)?.as_deref()?.trim();
        (!value.is_empty()).then_some(value)
    };
    let mut site = web_config::Site::default();
    let unread = set.iter().filter(|(_, value)| value.is_none());
    site.rest
        .extend(unread.map(|(name, _)| format!("{name} = ?")));

    // The addresses let in are exceptions to the refused ones, of which `*` is everybody.
    let mut access = String::new();
    for rule in ["allow", "deny"] {
        for who in said(rule).unwrap_or_default().split_whitespace() {
            let address = |c: char| c.is_ascii_hexdigit() || matches!(c, '.' | ':' | '/');
            if who == "*" {
                access.push_str(&format!("{rule} all;\n"));
            } else if who.chars().all(address) {
                access.push_str(&format!("{rule} {who};\n"));
            } else {
                site.rest.push(format!("{rule} {who}"));
            }
        }
    }
    let names = names.join(" ");
    let nginx = |text: &str| {
        let whole = format!("server {{\nserver_name {names};\nroot \"{root}\";\n{text}\n}}");
        web_config::nginx_sites(&whole, &source)
    };
    for part in nginx(&access) {
        site.add(part);
    }
    let (index, odd): (Vec<&str>, Vec<&str>) = said("directoryIndex")
        .unwrap_or_default()
        .split_whitespace()
        .partition(|name| !name.contains(['$', '"', '/']));
    site.index = index.into_iter().map(str::to_owned).collect();
    if !odd.is_empty() {
        site.rest.push(format!("DirectoryIndex {}", odd.join(" ")));
    }
    for line in by_type(said("mimeTypes").unwrap_or_default()) {
        let plain = |c: char| c.is_ascii_alphanumeric() || " ./+_-".contains(c);
        if line.chars().all(plain) && !crate::htaccess_policy::is_executable_type(&line) {
            site.lines.push(format!("AddType {line}"));
        } else {
            site.rest.push(format!("AddType {line}"));
        }
    }
    for line in by_type(said("handlers").unwrap_or_default()) {
        site.rest.push(format!("AddHandler {line}"));
    }
    let headers = said("headers").unwrap_or_default().lines().map(str::trim);
    for line in headers.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let (name, value) = (name.trim(), value.trim());
        let token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        if !name.is_empty()
            && name.chars().all(token)
            && !value.contains(['"', '%', '\\'])
            && !value.contains(char::is_control)
        {
            // nginx adds these at the source, to a redirect too.
            site.lines
                .push(format!("Header always add {name} \"{value}\""));
        } else {
            site.rest.push(format!("Header add {line}"));
        }
    }
    if let Some(seconds) = said("expires") {
        if seconds.bytes().all(|b| b.is_ascii_digit()) {
            let rule = format!(
                "<IfModule mod_expires.c>\nExpiresActive On\nExpiresDefault \"access plus {seconds} seconds\"\n</IfModule>"
            );
            // A static file is one that no PHP answers for.
            site.lines.push(match said("expiresStaticOnly") {
                Some("true") => {
                    format!(
                        "<FilesMatch \"\\.(?!ph(?:p[0-9]*|tml|ar)$)[^.]+$\">\n{rule}\n</FilesMatch>"
                    )
                }
                _ => rule,
            });
        } else {
            site.rest.push(format!("expires {seconds}"));
        }
    }
    let differs = |name: &str, usual: &str| said(name).filter(|value| *value != usual);
    if let Some(size) = differs("nginxClientMaxBodySize", "134217728") {
        site.rest.push(format!("client_max_body_size {size}"));
    }
    if differs("restrictFollowSymLinks", "true").is_some() {
        site.rest.push("Options +FollowSymLinks".to_owned());
    }
    // Without Apache behind nginx no `.htaccess` of the site was read; here each one is.
    for (name, usual) in [("nginxProxyMode", "true"), ("nginxCacheEnabled", "false")] {
        if let Some(value) = differs(name, usual) {
            site.rest.push(format!("{name} = {value}"));
        }
    }
    for (name, directive) in [
        ("ruleEngine", "SecRuleEngine"),
        ("filterById", "SecRuleRemoveById"),
        ("filterByTag", "SecRuleRemoveByTag"),
        ("filterByRegexp", "SecRuleRemoveByMsg"),
    ] {
        if let Some(value) = said(name) {
            let value: Vec<&str> = value.split_whitespace().collect();
            site.rest.push(format!("{directive} {}", value.join(" ")));
        }
    }

    // Each part stands in the site's own section, where its folder and its scheme are known.
    let mut own = Vec::new();
    let both: &[&str] = &["80", "443"];
    for (name, ports) in [
        ("additionalSettings", both),
        ("additionalSslSettings", &["443"]),
    ] {
        let Some(text) = said(name) else { continue };
        own.extend(web_config::passed_over(&web_config::apache(text, &source)));
        for port in ports {
            let whole = format!(
                "<VirtualHost *:{port}>\nServerAlias {names}\nDocumentRoot \"{root}\"\n{text}\n</VirtualHost>"
            );
            for part in web_config::apache_sites(&whole, &source) {
                site.add(part);
            }
        }
    }
    if let Some(text) = said("additionalNginxSettings") {
        own.extend(web_config::passed_over(&web_config::nginx(text, &source)));
        for part in nginx(text) {
            site.add(part);
        }
    }
    for line in own {
        if !site.rest.contains(&line) {
            site.rest.push(line);
        }
    }
    site
}

/// The mailbox folder an entry of a domain's mail archive is in, and its path inside it.
fn mailbox_of<'a>(boxes: &'a BTreeMap<String, String>, path: &str) -> Option<(&'a str, String)> {
    boxes.iter().find_map(|(folder, local)| {
        let inner = if folder.is_empty() {
            maildir_inner(path)?
        } else if path == folder {
            ""
        } else {
            path.strip_prefix(folder.as_str())?.strip_prefix('/')?
        };
        Some((local.as_str(), inner.to_owned()))
    })
}

/// What the walk needs of the descriptions, worked out once.
struct Places<'a> {
    /// The maildir folder of each address by domain, as a domain's mail folder holds them.
    boxes: BTreeMap<&'a str, BTreeMap<String, String>>,
}

impl<'a> Places<'a> {
    fn of(p: &'a Plesk) -> Self {
        let boxes = std::iter::once(&p.sub.site)
            .chain(&p.sub.sites)
            .map(|site| {
                // A mailbox that is switched off keeps its mail.
                let boxes = site.mail.iter();
                let folders = boxes.map(|m| (format!("{}/Maildir", m.name), m.name.clone()));
                (site.name.as_str(), folders.collect())
            })
            .collect();
        Self { boxes }
    }
}

/// Where a path of a domain's mail folder goes in the new home; None beside the maildirs, where
/// Plesk keeps its own delivery files.
fn mail_place(domain: &str, boxes: &BTreeMap<String, String>, path: &str) -> Option<String> {
    let (local, inner) = mailbox_of(boxes, path)?;
    Some(join(&format!("mail/{domain}/{local}"), &inner))
}

/// The mailbox of a Sieve script. The scripts lie in `sieve/` beside the mailbox's `Maildir`,
/// and `.dovecot.sieve` beside it names the one that runs.
fn sieve_owner(domain: &str, boxes: &BTreeMap<String, String>, path: &str) -> Option<String> {
    let (folder, script) = path.rsplit_once('/').unwrap_or(("", path));
    let folder = match (folder, script) {
        (mailbox, ".dovecot.sieve") => mailbox,
        ("sieve", _) => "",
        (scripts, _) => scripts.strip_suffix("/sieve")?,
    };
    boxes
        .iter()
        .find(|(maildir, _)| match maildir.strip_suffix("Maildir") {
            Some(mailbox) => folder == mailbox.trim_end_matches('/'),
            None => maildir.is_empty() && folder.is_empty(),
        })
        .map(|(_, local)| format!("{local}@{domain}"))
}

/// Puts one entry of the subscription's folder at `rel` in the new home. The old server's web
/// logs stay behind.
fn home_entry(
    p: &Plesk,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    link: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    if rel == "logs" || rel.starts_with("logs/") {
        return Ok(());
    }
    if e.kind == Kind::File
        && rel
            .strip_prefix("error_docs/")
            .is_some_and(|page| !page.contains('/') && page.ends_with(".html"))
    {
        return error_page(p, w, rel, e, body, link);
    }
    w.home(rel, e, body, link)
}

/// A page of `error_docs` that does not link Plesk's stylesheet is the customer's own. It moves to
/// the document root of each site that shows it, where its address stays `/error_docs/<page>`, and
/// is shown for its status when Error Pages here sets one for that status. Plesk's own pages stay
/// in `error_docs`, which the review offers to remove, and so do pages no site shows.
fn error_page(
    p: &Plesk,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    link: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let mut head = Vec::new();
    (&mut *body)
        .take(HTACCESS_MAX)
        .read_to_end(&mut head)
        .map_err(super::unreadable)?;
    let plesk_own = head
        .windows(PLESK_STYLESHEET.len())
        .any(|b| b == PLESK_STYLESHEET);
    let roots = p.shows_pages();
    let Some((last, others)) = roots.split_last().filter(|_| !plesk_own) else {
        return w.home(rel, e, &mut Cursor::new(head).chain(body), link);
    };
    let path = format!("/{rel}");
    let page = rel
        .strip_prefix("error_docs/")
        .and_then(|n| n.strip_suffix(".html"));
    let code = PLESK_PAGES
        .iter()
        .find(|(name, _)| Some(*name) == page)
        .map(|(_, code)| *code);
    match code {
        Some(code) if crate::web_directives::ERROR_PAGE_CODES.contains(&code) => {
            p.pages.borrow_mut().push((code, path));
        }
        Some(code) => w.s.warn(
            "error-page-not-set",
            format!(
                "the site's own page for error {code} is kept at {path}; Error Pages here cannot show a page for that error, so this server shows its own"
            ),
            Some(&e.path),
        ),
        None => {}
    }
    // A page is held for its copies up to this size; the last site gets it whole.
    for root in others.iter().filter(|_| e.size <= HTACCESS_MAX) {
        w.home(&join(root, rel), e, &mut head.as_slice(), link)?;
    }
    let mut body = Cursor::new(head).chain(body);
    w.home(&join(last, rel), e, &mut body, link)
}

fn on_content(
    p: &Plesk,
    w: &mut Walk<'_>,
    c: &Content,
    e: &Entry,
    body: &mut dyn Read,
) -> Result<()> {
    match c {
        Content::Home => w.nested(body, &mut |w, e, body| {
            home_entry(p, w, &e.path, e, body, &|t: &str| Some(t.to_owned()))
        }),
        Content::Mailbox(domain, boxes) => w.nested(body, &mut |w, e, body| {
            let place = |t: &str| mail_place(domain, boxes, t);
            match place(&e.path) {
                Some(rel) => w.home(&rel, e, body, &place),
                None => match sieve_owner(domain, boxes, &e.path) {
                    Some(owner) => w.sieve(owner, e, body),
                    None => Ok(()),
                },
            }
        }),
        Content::Protected(site) => w.nested(body, &mut |w, e, body| {
            // `d..httpdocs@<directory>`, with `@` for each `/` of the directory, and
            // `d..httpdocs` for the whole site.
            let dir = e
                .path
                .strip_prefix("d..httpdocs")
                .or_else(|| e.path.strip_prefix("d..httpsdocs"))
                .and_then(|dir| {
                    if dir.is_empty() {
                        Some(dir)
                    } else {
                        dir.strip_prefix('@')
                    }
                });
            if let (Kind::File, Some(dir)) = (e.kind, dir)
                && let Some(text) = w.text(body, HTACCESS_MAX, &e.path)?
            {
                p.passwords
                    .borrow_mut()
                    .insert((site.clone(), dir.replace('@', "/")), text);
            }
            Ok(())
        }),
        Content::Dkim(domain, selector) => w.nested(body, &mut |w, e, body| {
            if e.kind == Kind::File
                && e.path.trim_start_matches("./") == selector
                && let Some(pem) = w.pem(body, &e.path)?
                && pem.contains("PRIVATE KEY-----")
            {
                w.s.dkim.insert(domain.clone(), (selector.clone(), pem));
            }
            Ok(())
        }),
        Content::WebConfig(site) => {
            let mut held = false;
            w.nested(body, &mut |_, e, _| {
                held |= e.kind == Kind::File;
                Ok(())
            })?;
            if held {
                w.s.warn(
                    "web-config-not-imported",
                    format!(
                        "{site} has web server settings Plesk kept outside its folder; they are not imported, so set what the site needs in its .htaccess or its settings here"
                    ),
                    Some(&e.path),
                );
            }
            Ok(())
        }
        Content::Records => Ok(()),
        Content::Dump(db) => {
            // The dump is either one compressed SQL file or an archive holding it.
            let mut r = unpacked(body)?;
            let mut head = Vec::with_capacity(512);
            (&mut r)
                .take(512)
                .read_to_end(&mut head)
                .map_err(super::unreadable)?;
            let is_tar = head.get(257..262) == Some(b"ustar".as_slice());
            let mut rest = Cursor::new(head).chain(r);
            if !is_tar {
                return w.dump(db, &e.path, &mut rest, true);
            }
            let mut done = false;
            w.tar(rest, &mut |w, inner, body| {
                if inner.kind != Kind::File || done {
                    return Ok(());
                }
                done = true;
                w.dump(db, &inner.path, body, false)
            })
        }
    }
}

fn on_entry(
    p: &Plesk,
    places: &Places<'_>,
    w: &mut Walk<'_>,
    e: &Entry,
    body: &mut dyn Read,
) -> Result<()> {
    // A stream sends the content as it lies on the source: the subscription's folder, each
    // domain's mail folder, and a dump named after its database.
    if let Some(rel) = under(&e.path, "home") {
        let link = |t: &str| under(t, "home").map(str::to_owned);
        return home_entry(p, w, rel, e, body, &link);
    }
    if under(&e.path, "mail").is_some() {
        let place = |t: &str| {
            let (domain, inner) = under(t, "mail")?.split_once('/')?;
            mail_place(domain, places.boxes.get(domain)?, inner)
        };
        return match place(&e.path) {
            Some(rel) => w.home(&rel, e, body, &place),
            None => {
                let owner = under(&e.path, "mail")
                    .and_then(|r| r.split_once('/'))
                    .and_then(|(domain, r)| sieve_owner(domain, places.boxes.get(domain)?, r));
                match owner {
                    Some(owner) => w.sieve(owner, e, body),
                    None => Ok(()),
                }
            }
        };
    }
    if e.kind != Kind::File || e.path.ends_with(".xml") {
        return Ok(());
    }
    let streamed_dump = under(&e.path, "databases")
        .and_then(|name| name.strip_suffix(".sql.gz"))
        .filter(|db| !db.contains('/'));
    if let Some(db) = streamed_dump {
        return on_content(p, w, &Content::Dump(db.to_owned()), e, body);
    }
    if let Some(c) = p.content.get(&e.path) {
        return on_content(p, w, c, e, body);
    }
    if e.path == "plan" {
        let name = w.text(body, 1024, &e.path)?;
        *p.plan.borrow_mut() = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        return Ok(());
    }
    if e.path == "addresses" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        *p.addresses.borrow_mut() = text.lines().map(str::to_owned).collect();
        return Ok(());
    }
    if e.path == "grants.sql" {
        w.s.grants = w.text(body, super::GRANTS_CAP, &e.path)?;
        return Ok(());
    }
    if e.path == "grants-auth.json" {
        w.s.db_auth = w.text(body, super::GRANTS_CAP, &e.path)?;
        return Ok(());
    }
    if e.path == "vhost" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        for home in text.lines().filter(|home| is_folder(home)) {
            if !w.s.old_homes.iter().any(|known| known == home) {
                w.s.old_homes.push(home.to_owned());
            }
        }
        return Ok(());
    }
    if e.path == "quotas" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        *p.quotas.borrow_mut() = text
            .lines()
            .filter_map(|line| {
                let (login, bytes) = line.split_once('\t')?;
                Some((login.to_owned(), bytes.trim().parse().ok()?))
            })
            .collect();
        return Ok(());
    }
    if e.path == "left" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        *p.left.borrow_mut() = text.lines().map(|l| clip(l, 200)).collect();
        return Ok(());
    }
    if e.path == "crontab" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        *p.paused_tasks.borrow_mut() = paused_tasks(&text);
        return Ok(());
    }
    if e.path == "charset" {
        let text = w.text(body, HTACCESS_MAX, &e.path)?.unwrap_or_default();
        *p.charset.borrow_mut() = web_config::charset_line(text.trim());
        return Ok(());
    }
    if let Some(file) = under(&e.path, "directives") {
        let text = w.text(body, HTACCESS_MAX, &e.path)?;
        p.directives.borrow_mut().insert(file.to_owned(), text);
        return Ok(());
    }
    if let Some((domain, name)) = under(&e.path, "lists").and_then(|l| l.split_once('/')) {
        let file = super::read_capped(&mut &mut *body, super::META_CAP)?.unwrap_or_default();
        w.s.holds(file.len())?;
        if let Some(list) = List::of_mailman(&file) {
            let address = format!("{name}@{domain}").to_ascii_lowercase();
            p.mailman.borrow_mut().insert(address, list);
        }
        return Ok(());
    }
    // The backup's own lists of what it holds.
    if e.path.starts_with(".discovered/")
        || matches!(
            e.path.as_str(),
            "dump-header" | "dump-index" | "archive-index"
        )
    {
        return Ok(());
    }
    let name = e.path.rsplit('/').next().unwrap_or(&e.path);
    let kind = name
        .strip_prefix("backup_")
        .and_then(|n| n.split('_').next())
        .unwrap_or(name);
    w.s.warn_once(
        &format!("content:{kind}"),
        "unsupported-item",
        format!("{} is not imported", clip(name, 80)),
        Some(&e.path),
    );
    Ok(())
}

pub(super) fn read(
    src: Source<'_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    w.leftover = leftover;
    let p = read_docs(docs)?;
    let source = p
        .sub
        .sysuser
        .clone()
        .ok_or_else(|| invalid("the archive has no account name"))?;
    name_account(&mut w.s, "plesk", &source, target, &p.home())?;
    let places = Places::of(&p);
    // The error pages and the passwords come in any order with the files they concern.
    for root in p.shows_pages() {
        w.hold_htaccess(&root);
    }
    for (folder, ..) in p.protected() {
        w.hold_htaccess(&folder);
    }
    for (_, folder) in p.sites() {
        w.hold_htaccess(&folder);
    }
    w.walk(src, &mut |w, e, body| on_entry(&p, &places, w, e, body))?;
    protect(&p, &mut w)?;
    let pages = p.pages.take();
    for root in p.shows_pages() {
        w.error_pages(&root, "error_docs", pages.clone());
    }
    let rules = p.web_rules();
    let served = p.sites().into_iter();
    let served: Vec<_> = served
        .map(|(site, root)| (site.name.clone(), root))
        .collect();
    for (name, folder, rules) in &rules {
        // A password file the directives name lies in the home or on the old server only.
        web_config::carry(&mut w, name, folder, rules, &served, &|_| None)?;
    }
    w.release_htaccess()?;
    finish(p, w, &rules, now_iso)
}

/// Protects each folder the source protected, for the users its password file holds.
fn protect(p: &Plesk, w: &mut Walk<'_>) -> Result<()> {
    let passwords = p.passwords.borrow();
    for (folder, site, d) in p.protected() {
        let file = passwords.get(&(site.name.clone(), d.dir.clone()));
        w.protect(&site.name, &folder, &d.title, &d.users, |user| {
            let mut lines = file?.lines().filter_map(|line| line.split_once(':'));
            lines
                .find(|(name, _)| *name == user)
                .map(|(_, hash)| hash.to_owned())
        })?;
    }
    Ok(())
}

/// Builds the plan. `rules` are the sites with directives of their own and what those do.
fn finish(
    p: Plesk,
    mut w: Walk<'_>,
    rules: &[(String, String, web_config::Site)],
    now_iso: &str,
) -> Result<ReadResult> {
    let home = p.home();
    let with_messages = w.with_messages();
    let s = &mut w.s;
    let sub = p.sub;
    let primary = sub.site.name.clone();
    let root_of = |r: Option<&String>, fallback: &str| doc_root(&home, r, fallback);
    let mut domains = Vec::new();
    let php = |site: &Site| site.php.clone();
    add_domain(
        s,
        &mut domains,
        &primary,
        "primary",
        None,
        &root_of(sub.site.www_root.as_ref(), "httpdocs"),
        php(&sub.site),
    );
    let primary_root = domains
        .first()
        .map(|d| d.doc_root.clone())
        .unwrap_or_default();
    // A suspended subscription holds its sites by itself.
    let account_off = sub.site.suspended;
    let mut sites: Vec<&Site> = sub.sites.iter().collect();
    sites.sort_by_key(|x| (x.name.matches('.').count(), x.name.clone()));
    let mut wildcards = Vec::new();
    for site in &sites {
        let root = root_of(site.www_root.as_ref(), &site.name);
        if let Some(base) = site.name.strip_prefix("*.") {
            wildcards.push((base, root, php(site)));
            continue;
        }
        let (kind, parent) = match parent_of(&domains, &site.name) {
            Some(parent) => ("subdomain", Some(parent)),
            None => ("addon", None),
        };
        add_domain(
            s,
            &mut domains,
            &site.name,
            kind,
            parent.as_deref(),
            &root,
            php(site),
        );
        if site.suspended
            && !account_off
            && let Some(planned) = domains.iter_mut().find(|d| d.name == site.name)
        {
            planned.suspended = true;
        }
        if let Some((to, code)) = &site.forward {
            // Plesk writes `RedirectPermanent / "<url>"`: Apache adds the request's path to the
            // address as written, so only an address without a path of its own keeps it whole.
            let bare = to
                .trim()
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.trim_end_matches('/').contains('/'));
            set_redirect(s, &mut domains, &site.name, to, code, bare);
        }
        if site.framed {
            s.warn(
                "redirect-not-imported",
                format!(
                    "{} showed another address inside a frame at the source; it gets an empty site here",
                    clip(&site.name, 100)
                ),
                None,
            );
        }
    }
    for (base, root, php) in wildcards {
        add_wildcard(s, &mut domains, base, Some(&root), php);
    }
    for site in std::iter::once(&sub.site).chain(&sub.sites) {
        if let Some(planned) = domains.iter_mut().find(|d| d.name == site.name) {
            let mut sent = rules.iter().filter(|(.., rules)| rules.force_https);
            planned.force_https = site.force_https || sent.any(|(name, ..)| *name == site.name);
            planned.without_site = site.hostless;
            if site.hostless {
                s.warn(
                    "domain-without-site",
                    format!(
                        "{} has no website at the source; it gets an empty site here",
                        clip(&site.name, 100)
                    ),
                    None,
                );
            }
        }
    }
    for alias in &sub.aliases {
        add_domain(
            s,
            &mut domains,
            &alias.name,
            "alias",
            Some(&primary),
            &primary_root,
            None,
        );
        if alias.redirects {
            // Plesk's search-engine redirect: a 301 to the main domain with the path asked for,
            // over HTTPS when the main domain has a certificate.
            let scheme = if sub.site.certs.is_empty() {
                "http"
            } else {
                "https"
            };
            set_redirect(
                s,
                &mut domains,
                &alias.name,
                &format!("{scheme}://{primary}"),
                "301",
                true,
            );
        }
    }
    for (name, _, rules) in rules {
        for base in wildcard_names(name, rules) {
            add_wildcard_name(s, &mut domains, base, name);
        }
    }
    if domains.is_empty() {
        return Err(invalid("the archive has no valid main domain"));
    }
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    for other in p.others.iter().filter(|o| !own.contains(*o)) {
        s.warn(
            "subscription-skipped",
            format!(
                "{} is another subscription; import it from its own backup",
                clip(other, 100)
            ),
            None,
        );
    }
    s.suspended = account_off;
    // Plesk keeps the system user's password, not the customer's sign-in to Plesk.
    s.account_shadow = sub
        .password
        .as_deref()
        .and_then(|h| kept_hash(s, Login::Account, h));
    if s.account_shadow.is_some() {
        s.warn(
            "account-password-kept",
            format!(
                "the account signs in here with the password of the Plesk system user {}",
                clip(&s.source_user, 64)
            ),
            None,
        );
    } else if sub.password.is_none() {
        s.warn(
            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        );
    }
    note_limits(
        s,
        &sub.limits,
        &[
            ("disk_space", Some("diskMb")),
            ("max_traffic", Some("bandwidthMbMonth")),
            ("max_box", Some("mailboxes")),
            ("max_db", Some("databases")),
            ("max_dom_aliases", Some("aliasDomains")),
            ("max_maillists", Some("mailingLists")),
            ("max_site", Some("addonDomains")),
            ("max_subdom", Some("subdomains")),
            ("max_subftp_users", Some("ftpAccounts")),
            ("mbox_quota", Some("defaultMailboxQuotaMb")),
            ("max_wu", None),
            ("max_mn", None),
            ("expiration", None),
        ],
    );
    let all: Vec<&Site> = std::iter::once(&sub.site).chain(sub.sites.iter()).collect();
    for (name, value) in all.iter().flat_map(|site| &site.outgoing) {
        s.source_limits.push(Limit {
            source_name: clip(name, 200),
            source_value: clip(value, 100),
            xpanel_name: None,
        });
    }
    let keys: Vec<(&str, Option<&str>)> = sub
        .permissions
        .keys()
        // The login shell carries this one.
        .filter(|name| *name != "manage_sh_access")
        .flat_map(|name| {
            let here: &[&str] = match name.as_str() {
                "manage_dns" => &["zone-editor", "dns-zone-manager"],
                "manage_crontab" => &["cron-jobs"],
                "manage_maillists" => &["mailing-lists"],
                "manage_spamfilter" => &["spam-filters"],
                "manage_webstat" => &["web-stats-awstats", "web-stats-webalizer"],
                "manage_subdomains" => &["create-domain"],
                "manage_ftp_users" => &["ftp-accounts"],
                "manage_php_settings" => &["multiphp-ini-editor"],
                "allow_local_backups" => &["backup"],
                _ => &[],
            };
            let none = here.is_empty().then_some((name.as_str(), None));
            here.iter()
                .map(move |h| (name.as_str(), Some(*h)))
                .chain(none)
        })
        .collect();
    note_features(s, &sub.permissions, &keys, |v| v == "true");
    if let Some(shell) = &sub.shell {
        s.shell = Some(clip(shell, 200));
    }
    s.source_owner = sub.reseller.clone();
    // Plesk writes -1 for no limit, and sizes in bytes.
    let limit = |key: &str, unit: u64| {
        let n: i64 = sub.limits.get(key)?.trim().parse().ok()?;
        Some(u64::try_from(n).map_or(json!("unlimited"), |n| json!(n.div_ceil(unit))))
    };
    let caps = [
        ("max_box", "mailboxes"),
        ("max_db", "databases"),
        ("max_dom_aliases", "aliasDomains"),
        ("max_maillists", "mailingLists"),
        ("max_site", "addonDomains"),
        ("max_subdom", "subdomains"),
        ("max_subftp_users", "ftpAccounts"),
    ]
    .into_iter()
    .filter_map(|(key, cap)| Some((cap.to_owned(), limit(key, 1)?)))
    .collect();
    let mut account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: p.contact.clone(),
            plan: p.plan.borrow().clone(),
            ips: sub
                .ip
                .iter()
                .chain(p.addresses.borrow().iter())
                .cloned()
                .collect(),
            disk_quota_mb: limit("disk_space", super::MB),
            bandwidth_mb: limit("max_traffic", super::MB),
            caps,
        },
    );
    if let Some(quota) = limit("mbox_quota", super::MB) {
        account["defaultMailboxQuotaMb"] = quota;
    }
    if let Some(customer) = &sub.customer {
        account["customer"] = json!(clip(customer, 64));
    }

    for db in &sub.databases {
        if db.kind != "mysql" {
            s.postgresql.insert(db.name.clone());
        } else if !s.sql.contains_key(&db.name) {
            let name = clip(&db.name, 80);
            let why = match &db.server {
                Some(server) => format!(
                    "{name} lies on the database server {}, which the old server only used, and is not imported; move it by hand, or let the site keep using that server",
                    clip(server, 100)
                ),
                None => format!("the dump of {name} is not in the archive"),
            };
            s.warn("database-skipped", why, None);
        }
    }
    let (databases, db_map) = build_databases(s);
    // What the database server grants wins over Plesk's record of it, which knows no user made
    // beside the panel.
    let mut remote = super::formats::RemoteHosts::new();
    let mut db_users = if s.grants.is_some() {
        granted_db_users(s, &db_map, &mut remote)
    } else {
        Vec::new()
    };
    let mut grouped: BTreeMap<String, (Vec<String>, Option<String>, super::formats::DbGrants)> =
        BTreeMap::new();
    for db in &sub.databases {
        let Some(mapped) = db_map.get(&db.name) else {
            continue;
        };
        let every = sub.every_database.iter().filter(|u| u.server == db.server);
        for DbUser {
            name: user,
            hash,
            privileges,
            hosts,
            ..
        } in db.users.iter().chain(every)
        {
            if let Some(known) = db_users
                .iter_mut()
                .find(|u| u["sourceName"] == user.as_str())
            {
                // An older server keeps the password where a stream does not look for it.
                if known["authString"].is_null() {
                    give_hash(known, hash.as_deref());
                }
                continue;
            }
            let entry = grouped.entry(user.clone()).or_default();
            entry.0.extend(hosts.iter().cloned());
            entry.1 = entry.1.take().or_else(|| hash.clone());
            let Some(privileges) = privileges else {
                entry.2.push((mapped.clone(), vec!["ALL".to_owned()]));
                continue;
            };
            let mut kept = Vec::new();
            for p in privileges {
                match xpanel_os::db::normalize_privileges(Some(std::slice::from_ref(p))) {
                    Ok(list) => kept.extend(list.into_iter().map(str::to_owned)),
                    Err(_) => s.warn(
                        "grant-dropped",
                        format!(
                            "privilege {} for {} is not allowed",
                            clip(p, 60),
                            clip(user, 80)
                        ),
                        None,
                    ),
                }
            }
            if !kept.is_empty() {
                entry.2.push((mapped.clone(), kept));
            }
        }
    }
    for (user, (hosts, hash, grants)) in grouped {
        let hosts = if hosts.is_empty() {
            vec!["localhost".to_owned()]
        } else {
            db_hosts(s, &user, &hosts, &mut remote)
        };
        if hosts.is_empty() {
            continue;
        }
        db_users.extend(db_user(s, &user, &hosts, grants, hash.as_deref()));
    }
    let remote = remote_notice(s, &remote, &db_users);

    for site in &all {
        s.php_pools.insert(site.name.clone(), site.php_pool);
        if !site.pool.is_empty() {
            s.warn(
                "php-settings-not-carried",
                pool_notice(&site.name, &site.pool),
                None,
            );
        }
        s.spam.left.extend(site.spam.iter().map(|l| clip(l, 200)));
    }
    let mut zones = Vec::new();
    let mut mail = Vec::new();
    let kept: Vec<(&String, &Zone)> = all
        .iter()
        .map(|site| (&site.name, &site.zone))
        .chain(sub.aliases.iter().map(|a| (&a.name, &a.zone)))
        .filter(|(name, _)| own.contains(*name))
        .collect();
    for (zone, held) in &kept {
        let said = clip(zone, 100);
        let why = match held.served {
            Served::Here => None,
            Served::Copied => Some(format!(
                "the DNS zone of {said} was a copy of the one another server keeps, and that server goes on answering for it; its records are not imported"
            )),
            // The records of a subdomain without a zone lie in the zone above it.
            Served::SwitchedOff
                if kept.iter().any(|(name, other)| {
                    other.served == Served::Here && zone.ends_with(&format!(".{name}"))
                }) =>
            {
                continue;
            }
            Served::SwitchedOff => Some(format!(
                "the DNS zone of {said} was switched off at the source, so another server answers for it; its records are not imported"
            )),
        };
        if let Some(why) = why {
            s.warn("zone-skipped", why, None);
            continue;
        }
        let mut records = Vec::new();
        for r in &held.records {
            let dst = &r.value;
            let opt: Vec<&str> = r.opt.as_deref().unwrap_or("").split_whitespace().collect();
            let (priority, content) = match (r.kind.as_str(), opt.as_slice()) {
                ("MX", [p]) => (p.parse().ok(), dst.clone()),
                ("SRV", [p, weight, port]) => (p.parse().ok(), format!("{weight} {port} {dst}")),
                ("CAA", [flags, tag]) => (None, format!("{flags} {tag} \"{dst}\"")),
                _ => (None, dst.clone()),
            };
            records.push(xpanel_os::types::RecordInput {
                zone: (*zone).clone(),
                name: r.name.clone(),
                record_type: r.kind.clone(),
                ttl: r.ttl,
                content,
                priority,
            });
        }
        if !records.is_empty() {
            zones.push(zone_from_records(s, zone, records));
        }
    }
    for site in &all {
        if !own.contains(&site.name) {
            continue;
        }
        for (i, (cert, key, ca)) in site.certs.iter().enumerate() {
            let path = format!("certificates/{}/{i}", site.name);
            let pem = match ca {
                Some(ca) => format!("{}\n{ca}", cert.trim_end()),
                None => cert.clone(),
            };
            s.certs.insert(path.clone(), pem);
            if let Some(k) = key {
                s.keys.insert(format!("{path}.key"), k.clone());
            }
        }
        for l in &site.lists {
            let address = format!("{}@{}", l.name, site.name);
            let mailman = p.mailman.borrow_mut().remove(&address);
            let list = mailman.unwrap_or_else(|| List::without_rules(&l.members, &l.owners));
            mailing_lists::add(s, &address, List { off: l.off, ..list });
        }
        let mut forwards: Vec<(String, Vec<String>)> = Vec::new();
        for u in &site.mail {
            let address = format!("{}@{}", u.name, site.name);
            // Plesk writes a switched-off one with no text for a mailbox that never had any.
            for r in u
                .replies
                .iter()
                .filter(|r| r.on || !r.text.trim().is_empty())
            {
                reply(s, &own, &address, r);
            }
            let messages = with_messages.contains(&format!("mail/{}/{}", site.name, u.name));
            if !u.mailbox && !messages {
                s.maildirs.remove(&address);
            }
            // One that forwards goes on as a forwarder, and its old mail is named.
            let off = !u.mailbox && messages && u.redirects.is_empty();
            if off {
                mailbox_suspended(s, &address);
            }
            if u.mailbox || off {
                s.mail_passwd
                    .entry(site.name.clone())
                    .or_default()
                    .push(u.name.clone());
                let quota = u.quota.filter(|q| *q > 0).map_or(0, |q| q as u64);
                s.mail_quota
                    .entry(site.name.clone())
                    .or_default()
                    .insert(u.name.clone(), quota);
                if let Some(h) = u
                    .hash
                    .as_deref()
                    .filter(|_| !off)
                    .and_then(|h| kept_hash(s, Login::Mailbox, h))
                {
                    s.mail_shadow
                        .entry(site.name.clone())
                        .or_default()
                        .insert(u.name.clone(), h);
                }
            }
            if !u.redirects.is_empty() {
                forwards.push((u.name.clone(), u.redirects.clone()));
            }
            // An alias of an address that only forwards goes where that address goes.
            let to = if u.mailbox || off {
                vec![format!("{}@{}", u.name, site.name)]
            } else {
                u.redirects.clone()
            };
            for a in u.aliases.iter().filter(|_| !to.is_empty()) {
                forwards.push((a.clone(), to.clone()));
            }
        }
        let default = match site.catch_all.as_deref().map(str::to_ascii_lowercase) {
            Some(c) if is_address(&c) => json!({ "kind": "forward", "to": [c] }),
            Some(c) => {
                s.warn("default-address-skipped", format!("default address for {} ({}) is not imported; unknown recipients are rejected", site.name, clip(&c, 100)), None);
                json!({ "kind": "reject" })
            }
            None => json!({ "kind": "reject" }),
        };
        if !site.mail.is_empty() || site.catch_all.is_some() {
            mail.push(forwarders_json(s, &site.name, forwards, default));
        }
    }
    // The description leaves a list out where Plesk no longer has its Mailman component.
    for (address, list) in p.mailman.take() {
        if (address.rsplit_once('@')).is_some_and(|(_, domain)| own.contains(domain)) {
            mailing_lists::add(s, &address, list);
        }
    }
    // A suspended site has its mail switched off with it, and gets it back with the site.
    let mail_off = sub.site.mail_off && !account_off;
    let mut elsewhere: Vec<&String> = all
        .iter()
        .filter(|site| site.mail_off && !site.suspended && !account_off)
        .map(|site| &site.name)
        .collect();
    for alias in &sub.aliases {
        if !alias.mail || mail_off {
            elsewhere.push(&alias.name);
        } else if own.contains(&alias.name) {
            let mut row = forwarders_json(s, &alias.name, Vec::new(), json!({ "kind": "reject" }));
            row["forwardDomain"] = json!(primary);
            mail.push(row);
        }
    }
    let mail_routes: Vec<Value> = elsewhere
        .into_iter()
        .filter(|name| own.contains(*name))
        .map(|name| json!({ "domain": name, "mode": "remote" }))
        .collect();
    let mut mailboxes = build_mailboxes(s, &own);
    super::filters::add(s, &own);
    let mut ftp_accounts = Vec::new();
    for f in &sub.ftp {
        let rel = f
            .home
            .as_deref()
            .and_then(|h| s.old_homes.iter().find_map(|home| home_rel(h, home)));
        // An FTP account here is an address: it takes the domain whose folder holds its own.
        let domain = domains
            .iter()
            .filter(|d| d.kind != "alias")
            .filter(|d| {
                rel.as_deref()
                    .is_some_and(|r| r == d.doc_root || r.starts_with(&format!("{}/", d.doc_root)))
            })
            .max_by_key(|d| d.doc_root.len())
            .map_or(primary.as_str(), |d| d.name.as_str());
        let login = format!("{}@{domain}", f.name.to_ascii_lowercase());
        let hash = f.hash.as_deref().and_then(|h| kept_hash(s, Login::Ftp, h));
        super::add_ftp(
            s,
            &own,
            &mut mailboxes,
            &mut ftp_accounts,
            super::FtpLogin {
                login: &login,
                source: &f.name,
            },
            rel,
            hash,
        );
    }
    // Plesk's FTP service lets in the system user the subscription belongs to.
    if sub.sysuser.is_some() {
        let password = sub.password.as_deref().unwrap_or_default();
        let (to, home) = (&mut ftp_accounts, Some(String::new()));
        super::add_own_ftp(s, &own, &mut mailboxes, to, &primary, home, password);
    }
    let quotas: Vec<String> = p
        .quotas
        .borrow()
        .iter()
        .map(|(login, bytes)| format!("{} ({} MB)", clip(login, 64), bytes.div_ceil(super::MB)))
        .collect();
    if !quotas.is_empty() {
        s.warn(
            "limit-not-carried",
            format!(
                "an FTP account has no quota of its own here, only the account has one; at the source these had: {}",
                clip(&quotas.join(", "), 400)
            ),
            None,
        );
    }
    let left = p.left.borrow();
    if !left.is_empty() {
        s.warn(
            "files-not-in-backup",
            format!(
                "these belong to another user of the old server or are links out of the site, and were not copied: {}; copy what the site needs of them",
                clip(&left.join(", "), 600)
            ),
            None,
        );
    }
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);
    tasks(s, &sub.tasks, &p.paused_tasks.borrow());
    let web_users: Vec<String> = (all.iter())
        .flat_map(|site| {
            site.web_users
                .iter()
                .map(|u| format!("{u} ({})", site.name))
        })
        .collect();
    if !web_users.is_empty() {
        s.warn(
            "ftp-accounts-not-imported",
            format!(
                "Plesk's web users are not imported; add an FTP account here for each: {}",
                listed(&web_users, ", ", 400)
            ),
            None,
        );
    }
    w.dns_leftovers(
        &zones,
        &[
            ("webmail", &["A", "AAAA", "CNAME"], super::formats::WEBMAIL),
            (
                "lists",
                &["A", "AAAA", "CNAME"],
                "Plesk's mailing list pages; mailing lists here have no site of their own",
            ),
        ],
    );
    // A domain whose key came along keeps signing under the selector its zone publishes.
    let rekeyed: Vec<&Value> = zones
        .iter()
        .filter(|z| z["zone"].as_str().is_none_or(|d| !w.s.dkim.contains_key(d)))
        .collect();
    w.dns_leftovers(
        rekeyed,
        &[("default._domainkey", &["TXT"], super::formats::OLD_DKIM)],
    );
    w.own_php(&domains, |name| {
        let site = all.iter().find(|site| site.name == name);
        site.map(|site| &site.php_ini)
    });
    let planned = Planned {
        account,
        domains,
        databases,
        db_users,
        remote,
        zones,
        mailboxes,
        ftp_accounts,
        mail,
        services: Services {
            web: Held::Read,
            php: Held::Read,
            databases: Held::Read,
            mail: Held::Read,
            dns: Held::Read,
            ftp: Held::Read,
            cron: Held::Read,
            certificates: Held::Read,
            limits: Held::Read,
        },
    };
    let mut read = w.finish(planned, now_iso)?;
    if !mail_routes.is_empty() {
        read.plan["mailRoutes"] = json!(mail_routes);
    }
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let site = all.iter().find(|site| d["name"] == site.name.as_str());
        let ini = site.map(|site| &site.php_ini);
        super::own_php_ini(d, ini.into_iter().flatten());
    }
    Ok(read)
}

/// One autoresponder of `address`. Plesk answers a sender a number of times a day; here a
/// sender is answered again after a number of hours.
fn reply(s: &mut ReadState, own: &BTreeSet<String>, address: &str, r: &Reply) {
    // Plesk's default subject repeats the subject of the message it answers.
    let own_subject = r.subject.replace("<request_subject>", "");
    let subject = match own_subject.trim().trim_end_matches(':').trim() {
        "" | "Re" => "Automatic reply",
        _ => own_subject.trim(),
    };
    if r.subject.contains("<request_subject>") {
        s.warn(
            "autoresponder-subject-changed",
            format!(
                "the autoresponder of {} answered with the subject of each message; here its subject is \"{subject}\"",
                clip(address, 100)
            ),
            None,
        );
    }
    let end = r.end.as_deref().and_then(|day| match day_end(day) {
        Some(end) => Some(end),
        None => {
            s.warn(
                "autoresponder-end-not-kept",
                format!(
                    "the autoresponder of {} stops on {} at the source; that day is not kept, so switch it off then",
                    clip(address, 100),
                    clip(day, 40)
                ),
                None,
            );
            None
        }
    });
    add_responder(
        s,
        own,
        Responder {
            address,
            enabled: r.on,
            subject,
            body: &r.text,
            html: r.html,
            start: None,
            end,
            interval_hours: r.per_day.filter(|n| *n > 0).map(|n| (24 / n).max(1)),
        },
    );
}

/// The end of a `YYYY-MM-DD` day in seconds of the Unix epoch, UTC.
fn day_end(day: &str) -> Option<i64> {
    let mut parts = day.trim().splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = time::Month::try_from(parts.next()?.parse::<u8>().ok()?).ok()?;
    let date = time::Date::from_calendar_date(year, month, parts.next()?.parse().ok()?).ok()?;
    Some(date.midnight().assume_utc().unix_timestamp() + 86_400)
}

/// The tasks of a crontab that only the suspension of the account stops: Plesk puts its own mark
/// before each line, also before one that was switched off already and begins with `#`.
fn paused_tasks(crontab: &str) -> BTreeSet<String> {
    crontab
        .lines()
        .filter_map(|line| line.strip_prefix("##!PSA!##"))
        .filter(|line| !line.starts_with('#'))
        .map(one_spaced)
        .collect()
}

fn one_spaced(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The subscription's scheduled tasks as the cron lines the plan is built from. Each arrives
/// paused, like every imported cron job. `paused` were on until the account was suspended.
fn tasks(s: &mut ReadState, tasks: &[Task], paused: &BTreeSet<String>) {
    let new_home = s.new_home();
    let mut lines = Vec::new();
    let (mut off, mut mailed) = (Vec::new(), BTreeSet::new());
    for t in tasks {
        if t.kind != "exec" {
            s.warn(
                "scheduled-task-not-imported",
                format!(
                    "the Plesk scheduled task \"{}\" of type {} is not imported; recreate it",
                    clip(&t.command, 80),
                    clip(&t.kind, 20)
                ),
                None,
            );
            continue;
        }
        // The review names a command as its cron job holds it.
        let command = super::formats::rehome(&t.command, &s.old_homes, &new_home)
            .unwrap_or_else(|| t.command.clone());
        let line = format!("{} {command}", t.schedule);
        if !t.active && !paused.contains(&one_spaced(&format!("{} {}", t.schedule, t.command))) {
            off.push(clip(&command, 60));
            s.cron_held
                .insert(line.trim().to_owned(), "cron-off-at-source");
        }
        mailed.extend(t.mailed.as_deref().map(|m| clip(m, 100)));
        lines.push(line);
    }
    if !lines.is_empty() {
        s.cron = Some(lines.join("\n"));
    }
    if !off.is_empty() {
        s.warn("cron-off-at-source", off_notice(&off), None);
    }
    if !mailed.is_empty() {
        let to: Vec<String> = mailed.into_iter().collect();
        s.warn(
            "cron-notify-not-imported",
            format!(
                "Plesk mailed the output of some scheduled tasks to {}; here the account has one address for cron mail, so set it in Cron Jobs",
                clip(&to.join(", "), 300)
            ),
            None,
        );
    }
}

/// Plesk's own items in the home; [`error_page`] moved the site's own pages out of `error_docs`.
fn leftover(rel: &str, _: &Entry) -> Option<(String, &'static str)> {
    (rel == "error_docs" || rel.starts_with("error_docs/")).then(|| {
        (
            "error_docs".to_owned(),
            "these are Plesk's own error pages, and pages no site is set to show; this server shows its own",
        )
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::formats::tests::{
        Item, codes, gz, plan_of, reads_in_any_order, staged, staged_sync, tar_of, zst,
    };
    use serde_json::json;

    fn dump_xml(subscriptions: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<migration-dump agent-name="Plesk.PHP" dump-version="18.0.60" content-included="true" encryption-type="panel-key">
  <client name="cust1">
    <preferences><pinfo name="email">Owner@Site.Example</pinfo></preferences>
    <domains>{subscriptions}</domains>
  </client>
</migration-dump>"#
        )
    }

    fn subscription(name: &str) -> String {
        let hash = format!("$6$salt${}", "e".repeat(86));
        format!(
            r#"<domain name="{name}" www="true">
  <preferences><domain-alias name="alias-{name}" web="true" mail="true" dns="true"/></preferences>
  <properties>
    <ip><ip-type>shared</ip-type><ip-address>192.0.2.30</ip-address></ip>
    <dns-zone>
      <dnsrec type="A" src="{name}." dst="192.0.2.30"/>
      <dnsrec type="MX" src="{name}." dst="mail.{name}." opt="10"/>
      <dnsrec type="A" src="other.test." dst="192.0.2.31"/>
      <dnsrec type="CNAME" src="webmail.{name}." dst="{name}."/>
      <dnsrec type="TXT" src="default._domainkey.{name}." dst="v=DKIM1; p=MIIB"/>
    </dns-zone>
  </properties>
  <mailsystem>
    <properties><status><enabled/></status></properties>
    <mailusers>
      <mailuser name="info" mailbox-quota="104857600">
        <properties><password type="crypt">{hash}</password></properties>
        <preferences>
          <mailbox enabled="true" type="mdir"><content><cid type="mailbox" path="mailnames/info"><content-file>backup_mailbox_2612190000.tzst</content-file></cid></content></mailbox>
          <alias>sales</alias><redirect>boss@other.example</redirect>
        </preferences>
      </mailuser>
      <mailuser name="old" mailbox-quota="-1"><properties><password type="sym">$AES-128-CBC$x$y</password></properties></mailuser>
    </mailusers>
  </mailsystem>
  <databases>
    <database name="shop_db" type="mysql" version="10.11">
      <db-server type="mysql"><host>localhost</host><port>3306</port></db-server>
      <content><cid type="sqldump" path="databases/shop_db_1"><content-file>backup_sqldump_2612190000.tzst</content-file></cid></content>
      <dbuser name="shop_user"><password type="plain">secret</password></dbuser>
    </database>
  </databases>
  <maillists>
    <properties><status><enabled/></status></properties>
    <maillist name="News"><status><enabled/></status><owner>boss@{name}</owner><password type="sym">$AES-128-CBC$x$y</password><recipient fullname="Laila">Laila@Elsewhere.Example</recipient><recipient>omar@one.example</recipient></maillist>
    <maillist name="old"><status><disabled-by name="admin"/></status><owner>boss@{name}</owner></maillist>
  </maillists>
  <phosting www-root="httpdocs">
    <webusers><webuser name="ali"/></webusers>
    <preferences><sysuser name="siteuser"><password type="sym">$AES-128-CBC$x$y</password></sysuser></preferences>
    <limits-and-permissions><scripting php_handler_id="plesk-php82-fpm"/></limits-and-permissions>
    <content><cid type="user-data" path=""><content-file>backup_user-data_2612190000.tzst</content-file></cid></content>
    <ftpusers><ftpuser name="deploy"/></ftpusers>
    <sites><site name="blog.{name}" parent-domain-name="{name}"><phosting www-root="blog.{name}"/></site></sites>
  </phosting>
</domain>"#
        )
    }

    #[test]
    fn reads_a_plesk_subscription_into_a_plan() {
        let user_data = zst(&tar_of(&[
            Item::File("httpdocs/index.php", b"<?php echo 1;"),
            Item::File("blog.site.example/index.html", b"blog"),
            Item::File("logs/access_log", b"old"),
            Item::File("error_docs/not_found.html", br#"<link href="styles.css">"#),
        ]));
        let mailbox = zst(&tar_of(&[Item::File("Maildir/cur/1", b"Subject: hi\n")]));
        let sqldump = zst(&tar_of(&[Item::File(
            "shop_db.sql",
            b"CREATE TABLE t (id int);\n",
        )]));
        let xml = dump_xml(&subscription("site.example"));
        let d = "clients/cust1/domains/site.example";
        let archive = tar_of(&[
            Item::File("backup_info_2612190000.xml", xml.as_bytes()),
            Item::File(&format!("{d}/backup_user-data_2612190000.tzst"), &user_data),
            Item::File(
                &format!("{d}/mailnames/info/backup_mailbox_2612190000.tzst"),
                &mailbox,
            ),
            Item::File(
                &format!("{d}/databases/shop_db_1/backup_sqldump_2612190000.tzst"),
                &sqldump,
            ),
            Item::File(&format!("{d}/backup_logs_2612190000.tzst"), b"x"),
        ]);
        // The XML of the top level names files relative to its own folder.
        let xml_at = xml
            .replace(
                "path=\"mailnames/info\"",
                &format!("path=\"{d}/mailnames/info\""),
            )
            .replace(
                "path=\"databases/shop_db_1\"",
                &format!("path=\"{d}/databases/shop_db_1\""),
            )
            .replace(
                "<cid type=\"user-data\" path=\"\">",
                &format!("<cid type=\"user-data\" path=\"{d}\">"),
            );
        let archive2 = tar_of(&[
            Item::File("backup_info_2612190000.xml", xml_at.as_bytes()),
            Item::File(&format!("{d}/backup_user-data_2612190000.tzst"), &user_data),
            Item::File(
                &format!("{d}/mailnames/info/backup_mailbox_2612190000.tzst"),
                &mailbox,
            ),
            Item::File(
                &format!("{d}/databases/shop_db_1/backup_sqldump_2612190000.tzst"),
                &sqldump,
            ),
            Item::File(&format!("{d}/backup_logs_2612190000.tzst"), b"x"),
        ]);
        assert!(plan_of(&archive).is_ok());
        let read = plan_of(&archive2).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["format"], "plesk");
        let cleanup: Vec<(String, String)> = plan["cleanup"]
            .as_array()
            .unwrap()
            .iter()
            .inspect(|c| assert_eq!(c["selected"], true))
            .map(|c| {
                (
                    c["kind"].as_str().unwrap().to_owned(),
                    c["target"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            cleanup,
            [
                ("file".to_owned(), "error_docs".to_owned()),
                (
                    "dns-record".to_owned(),
                    "webmail.site.example CNAME".to_owned()
                ),
                (
                    "dns-record".to_owned(),
                    "default._domainkey.site.example TXT".to_owned()
                )
            ]
        );
        assert_eq!(plan["sourceUsername"], "siteuser");
        assert_eq!(plan["account"]["contactEmail"], "owner@site.example");
        assert_eq!(plan["account"]["sourceIps"], json!(["192.0.2.30"]));
        let doms = plan["domains"].as_array().unwrap();
        assert_eq!(
            (doms[0]["docRoot"].as_str(), doms[0]["phpVersion"].as_str()),
            (Some("httpdocs"), Some("8.2"))
        );
        assert!(doms.iter().any(|x| x["name"] == "blog.site.example"
            && x["kind"] == "subdomain"
            && x["docRoot"] == "blog.site.example"));
        assert!(
            doms.iter()
                .any(|x| x["name"] == "alias-site.example" && x["kind"] == "alias")
        );
        assert_eq!(plan["databases"][0]["sourceName"], "shop_db");
        // A plain database password is kept, as the hash MariaDB reads.
        assert_eq!(plan["dbUsers"][0]["passwordResetRequired"], false);
        assert_eq!(plan["dbUsers"][0]["authString"].as_str().unwrap().len(), 41);
        let m = plan["mailboxes"].as_array().unwrap();
        let info = m
            .iter()
            .find(|x| x["address"] == "info@site.example")
            .unwrap();
        assert_eq!(
            (
                info["hasMaildir"].as_bool(),
                info["passwordResetRequired"].as_bool(),
                info["quotaMb"].as_u64()
            ),
            (Some(true), Some(false), Some(100))
        );
        let old = m
            .iter()
            .find(|x| x["address"] == "old@site.example")
            .unwrap();
        assert_eq!(old["passwordResetRequired"], true);
        assert!(
            plan["warnings"]
                .to_string()
                .contains("set a new one for each: old@site.example")
        );
        assert_eq!(plan["dnsZones"][0]["records"].as_array().unwrap().len(), 4);
        assert!(
            plan["mail"][0]["forwarders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["local"] == "sales")
        );
        assert_eq!(plan["home"]["files"], 4);
        let c = codes(plan);
        for code in [
            "dns-record-skipped",
            "ftp-account-skipped",
            "unsupported-item",
            "ftp-accounts-not-imported",
            "password-not-kept",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
        assert!(
            plan["warnings"]
                .to_string()
                .contains("add an FTP account here for each: ali (site.example)")
        );
        // The description knows a list's members and owners; the file a stream adds, its rules.
        let lists = plan["mailingLists"].as_array().unwrap();
        assert_eq!(lists[0]["address"], "news@site.example");
        assert_eq!(
            lists[0]["members"],
            json!(["laila@elsewhere.example", "omar@one.example"])
        );
        assert_eq!(lists[0]["moderation"], "members");
        assert_eq!(
            lists[0]["policy"]["moderators"],
            json!(["boss@site.example"])
        );
        assert_eq!(lists[1]["address"], "old@site.example");
        assert_eq!(lists[1]["moderation"], "moderated");
        let own = include_bytes!("../../tests/fixtures/mailman/python2.pck");
        let streamed = tar_of(&[
            Item::File("backup_info_2612190000.xml", xml.as_bytes()),
            Item::File("lists/site.example/News", own),
            Item::File("lists/site.example/Unnamed", own),
            Item::File("lists/elsewhere.example/news", own),
        ]);
        let plan = plan_of(&streamed).unwrap().plan;
        let lists = plan["mailingLists"].as_array().unwrap();
        assert_eq!(lists.len(), 3);
        assert_eq!(lists[2]["address"], "unnamed@site.example");
        assert_eq!(lists[0]["policy"]["nonMemberAction"], "discard");
        assert!(!codes(&plan).contains(&"unsupported-item".to_owned()));
    }

    /// The layout Plesk 18.0.83 writes: one mail archive per domain, a signature after the tar.
    #[test]
    fn a_current_plesk_backup_keeps_its_mail_forwarding_zones_and_protected_directories() {
        let apr1 = format!("$apr1$abcdefgh${}", "h".repeat(22));
        let xml = dump_xml(
            r#"<domain name="shop.example" www="true">
  <preferences>
    <domain-alias name="shop-alias.example" mail="true" web="true" dns="true">
      <dns-zone type="master"><dnsrec type="A" src="probe.shop-alias.example." dst="203.0.113.10" opt=""/></dns-zone>
    </domain-alias>
  </preferences>
  <properties>
    <dns-zone>
      <dnsrec type="A" src="shop.example." dst="192.0.2.30" opt=""/>
      <dnsrec type="SRV" src="_imaps._tcp.shop.example." dst="shop.example." opt="0 5 993"/>
      <dnsrec type="CAA" src="shop.example." dst="letsencrypt.org" opt="0 issue"/>
    </dns-zone>
  </properties>
  <mailsystem>
    <mailusers>
      <mailuser name="info" forwarding-enabled="false" mailbox-quota="262144000">
        <properties><password type="plain">source-secret</password></properties>
        <preferences>
          <mailbox enabled="true" type="mdir"><content><cid type="mailbox" path="" referrer="true" offset="info/Maildir"><content-file size="1">backup_domainmail_2612210815.tzst</content-file></cid></content></mailbox>
          <autoresponders><autoresponder status="on" subject="eA=="/></autoresponders>
        </preferences>
      </mailuser>
      <mailuser name="sales" forwarding-enabled="true" mailbox-quota="-1">
        <preferences>
          <mailbox enabled="false" type="mdir"><content><cid type="mailbox" path="" referrer="true" offset="sales/Maildir"><content-file size="1">backup_domainmail_2612210815.tzst</content-file></cid></content></mailbox>
          <alias>orders</alias><forwarding>info@shop.example</forwarding>
        </preferences>
      </mailuser>
    </mailusers>
  </mailsystem>
  <phosting www-root="httpdocs">
    <preferences>
      <sysuser name="shopuser"/>
      <pdir name="plesk-stat" title="Domain statistics" nonssl="true"><pduser name="shopftp"/></pdir>
      <pdir name="private" title="Lab &quot;private&quot;" nonssl="true"><pduser name="member"/></pdir>
      <pdir name="team/open" title="" nonssl="true"><pduser name="member"/><pduser name="guest"/></pdir>
      <pdir name="my files" title="x" nonssl="true"><pduser name="member"/></pdir>
    </preferences>
    <content>
      <cid type="user-data" path=""><content-file>backup_user-data_2612210815.tzst</content-file></cid>
      <cid type="pd" path=""><content-file>backup_pd_2612210815.tzst</content-file></cid>
    </content>
    <sites><site name="blog.shop.example"><phosting www-root="blog.shop.example">
      <preferences><pdir name="plesk-stat" title="Domain statistics"><pduser name="shopftp"/></pdir>
        <pdir name="" title="Everybody"><pduser name="member"/></pdir></preferences>
      <content><cid type="pd" path="sites/blog.shop.example"><content-file>backup_pd_2612210815.tzst</content-file></cid></content>
    </phosting></site></sites>
  </phosting>
</domain>"#,
        );
        let user_data = zst(&tar_of(&[
            Item::File("httpdocs/index.php", b"<?php echo 1;"),
            Item::File("httpdocs/private/.htaccess", b"Options -Indexes\n"),
            Item::File("httpdocs/private/page.html", b"members only"),
            Item::File("httpdocs/team/open/x.html", b"x"),
        ]));
        let mail = zst(&tar_of(&[
            Item::File("info/.qmail", b"| true"),
            Item::Dir("info/@attachments"),
            Item::File("info/Maildir/cur/1", b"Subject: one\n"),
            Item::File("info/Maildir/.Sent/cur/2", b"Subject: two\n"),
            // Plesk's Dovecot keeps folder names in UTF-8.
            Item::File("info/Maildir/.أرشيف/cur/4", b"Subject: four\n"),
            Item::File(
                "info/Maildir/subscriptions",
                "V\t2\n\nأرشيف\nSent\n".as_bytes(),
            ),
            Item::File("sales/Maildir/new/3", b"Subject: three\n"),
        ]));
        let pd = zst(&tar_of(&[
            Item::File(
                "d..httpdocs@private",
                format!("member:{apr1}\nstranger:{apr1}\n").as_bytes(),
            ),
            Item::File(
                "d..httpdocs@team@open",
                format!("member:{apr1}\nguest:plain\n").as_bytes(),
            ),
            Item::File(
                "d..httpdocs@plesk-stat",
                format!("shopftp:{apr1}\n").as_bytes(),
            ),
            Item::File("d..httpdocs", format!("member:{apr1}\n").as_bytes()),
        ]));
        let mut archive = tar_of(&[
            Item::File("backup_user-data_2612210815.tzst", &user_data),
            Item::File("backup_pd_2612210815.tzst", &pd),
            Item::File("sites/blog.shop.example/backup_pd_2612210815.tzst", &pd),
            Item::File("backup_domainmail_2612210815.tzst", &mail),
            Item::File("backup_info_2612210815.xml", xml.as_bytes()),
        ]);
        archive.extend(b"<backup-sign><block name=\"x\" size=\"1\">QUJD</block></backup-sign>\n");
        let (read, home) = staged(&archive);
        let plan = &read.plan;

        let text = |path: &str| String::from_utf8(home[path].clone()).unwrap();
        assert_eq!(text("mail/shop.example/info/cur/1"), "Subject: one\n");
        assert_eq!(text("mail/shop.example/info/.Sent/cur/2"), "Subject: two\n");
        assert_eq!(
            text("mail/shop.example/info/.&BiMGMQY0BkoGQQ-/cur/4"),
            "Subject: four\n"
        );
        assert_eq!(
            text("mail/shop.example/info/subscriptions"),
            "V\t2\n\n&BiMGMQY0BkoGQQ-\nSent\n"
        );
        assert!(
            !home
                .keys()
                .any(|k| k.contains("qmail") || k.contains("@attachments"))
        );
        let boxes: Vec<&str> = plan["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["address"].as_str().unwrap())
            .collect();
        assert_eq!(boxes, ["info@shop.example"]);
        assert_eq!(plan["mailboxes"][0]["hasMaildir"], true);
        let forwarders = plan["mail"][0]["forwarders"].as_array().unwrap();
        for local in ["sales", "orders"] {
            let f = forwarders.iter().find(|f| f["local"] == local).unwrap();
            assert_eq!(f["to"], json!(["info@shop.example"]), "{local}");
        }

        let zone = |name: &str| {
            plan["dnsZones"]
                .as_array()
                .unwrap()
                .iter()
                .find(|z| z["zone"] == name)
                .unwrap_or_else(|| panic!("zone {name}"))["records"]
                .clone()
        };
        let records = zone("shop.example");
        let caa = records.as_array().unwrap().iter();
        let caa: Vec<_> = caa.filter(|r| r["type"] == "CAA").collect();
        assert_eq!(caa.len(), 1, "{records}");
        assert_eq!(caa[0]["content"], "0 issue \"letsencrypt.org\"");
        let srv = records
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["type"] == "SRV")
            .unwrap();
        assert_eq!(
            (&srv["priority"], &srv["content"]),
            (&json!(0), &json!("5 993 shop.example."))
        );
        assert_eq!(zone("shop-alias.example")[0]["content"], "203.0.113.10");

        // The folder that had an `.htaccess` keeps its lines below the block; the other gets one.
        let block = text("httpdocs/private/.htaccess");
        assert!(block.contains("AuthName \"Lab private\""), "{block}");
        assert!(
            block.contains("AuthUserFile \"/home/shopuser/.htpasswds/httpdocs/private/passwd\"")
        );
        assert!(block.contains("Require valid-user") && block.ends_with("Options -Indexes\n"));
        assert_eq!(
            text(".htpasswds/httpdocs/private/passwd"),
            format!("member:{apr1}\n")
        );
        assert!(text("httpdocs/team/open/.htaccess").contains("AuthName \"Protected\""));
        assert_eq!(
            text(".htpasswds/httpdocs/team/open/passwd"),
            format!("member:{apr1}\n")
        );
        assert!(!home.keys().any(|k| k.contains("plesk-stat")));
        // A directory without a name is the whole site.
        let whole = text("blog.shop.example/.htaccess");
        assert!(
            whole.contains("AuthName \"Everybody\"")
                && whole.contains(
                    "AuthUserFile \"/home/shopuser/.htpasswds/blog.shop.example/passwd\""
                )
                && whole.contains("Require valid-user"),
            "{whole}"
        );
        assert_eq!(
            text(".htpasswds/blog.shop.example/passwd"),
            format!("member:{apr1}\n")
        );
        let warned = |code: &str, part: &str| {
            plan["warnings"].as_array().unwrap().iter().any(|w| {
                w["code"] == code && w["message"].as_str().is_some_and(|m| m.contains(part))
            })
        };
        assert!(warned(
            "protected-directory-users",
            "httpdocs/team/open of shop.example is protected here; 1 of its 2 users"
        ));
        assert!(warned("protected-directory-open", "httpdocs/my files"));
        // Switched on without a message: nothing this server could send.
        assert!(warned(
            "autoresponder-not-imported",
            "info@shop.example is not imported: it has no subject or no message"
        ));
        assert_eq!(plan["autoresponders"], json!([]));
        assert!(!warned("unsupported-item", "backup_pd"));
    }

    #[test]
    fn a_plesk_backup_with_several_subscriptions_is_refused() {
        let xml = dump_xml(&format!(
            "{}{}",
            subscription("a.example"),
            subscription("b.example")
        ));
        let archive = tar_of(&[Item::File("backup_info_2612190000.xml", xml.as_bytes())]);
        assert!(
            plan_of(&archive)
                .unwrap_err()
                .message
                .contains("2 subscriptions")
        );
    }

    /// One subscription as `pleskbackup` describes it, with or without its content archives.
    pub(crate) fn described(content: bool) -> String {
        let cid = |kind: &str, attributes: &str, file: &str| {
            let cid = format!(
                r#"<content><cid type="{kind}" {attributes}><content-file>{file}</content-file></cid></content>"#
            );
            if content { cid } else { String::new() }
        };
        let mailbox = cid(
            "mailbox",
            r#"path="" offset="info/Maildir""#,
            "backup_domainmail_1.tzst",
        );
        let dump = cid(
            "sqldump",
            r#"path="databases/shop_db_1""#,
            "backup_sqldump_1.tzst",
        );
        let data = if content {
            r#"<cid type="user-data" path=""><content-file>backup_user-data_1.tzst</content-file></cid>"#
        } else {
            ""
        };
        dump_xml(&format!(
            r#"<domain name="shop.example" www="true">
  <mailsystem><mailusers>
    <mailuser name="info" mailbox-quota="-1"><preferences><mailbox enabled="true" type="mdir">{mailbox}</mailbox></preferences></mailuser>
  </mailusers></mailsystem>
  <databases><database name="shop_db" type="mysql">{dump}<dbuser name="shop_user"><password type="plain">secret</password></dbuser></database></databases>
  <phosting www-root="httpdocs">
    <preferences>
      <sysuser name="shopuser"/>
      <pdir name="private" title="Members"><pduser name="member"/></pdir>
      <pdir name="open" title="Team"><pduser name="member"/></pdir>
    </preferences>
    <content>{data}<cid type="pd" path=""><content-file>backup_pd_1.tzst</content-file></cid></content>
    <sites><site name="blog.shop.example"><phosting www-root="blog.shop.example"/></site></sites>
  </phosting>
</domain>"#
        ))
    }

    pub(crate) fn passwords() -> Vec<u8> {
        let apr1 = format!("$apr1$abcdefgh${}", "h".repeat(22));
        let users = format!("member:{apr1}\n");
        zst(&tar_of(&[
            Item::File("d..httpdocs@private", users.as_bytes()),
            Item::File("d..httpdocs@open", users.as_bytes()),
        ]))
    }

    #[test]
    fn a_stream_puts_the_folders_where_the_content_archives_of_a_backup_put_them() {
        let sql = b"CREATE TABLE t (id int);\n";
        let pd = passwords();
        let user_data = zst(&tar_of(&[
            Item::File("httpdocs/index.php", b"<?php echo 1;"),
            Item::Hardlink("httpdocs/same.php", "httpdocs/index.php"),
            Item::File("httpdocs/feed.xml", b"<rss/>"),
            Item::File("httpdocs/private/.htaccess", b"Options -Indexes\n"),
            Item::File("blog.shop.example/index.html", b"blog"),
            Item::File("logs/access_log", b"x"),
        ]));
        const SIEVE: &[u8] = b"# rule:[Large]\r\nif size :over 1M\r\n{\r\n\tdiscard;\r\n}\r\n";
        let mail = zst(&tar_of(&[
            Item::File("info/.qmail", b"| true"),
            Item::File("info/sieve/roundcube.sieve", SIEVE),
            Item::Symlink("info/.dovecot.sieve", "sieve/roundcube.sieve"),
            Item::File("info/Maildir/cur/1", b"Subject: one\n"),
        ]));
        let (with_content, bare) = (described(true), described(false));
        let (packed_sql, streamed_sql) = (zst(sql), gz(sql));
        let backup = tar_of(&[
            Item::File("backup_user-data_1.tzst", &user_data),
            Item::File("backup_pd_1.tzst", &pd),
            Item::File("backup_domainmail_1.tzst", &mail),
            Item::File("databases/shop_db_1/backup_sqldump_1.tzst", &packed_sql),
            Item::File("backup_info_1.xml", with_content.as_bytes()),
        ]);
        // A backup made without content, then the folders as tar reads them from the disk.
        let stream = gz(&tar_of(&[
            Item::Dir("./"),
            Item::Dir("./databases"),
            Item::File("./databases/shop_db.sql.gz", &streamed_sql),
            Item::File("./backup_pd_1.tzst", &pd),
            Item::File("./backup_info_1.xml", bare.as_bytes()),
            Item::File("./dump-header", b"x"),
            Item::Dir("home/httpdocs"),
            Item::File("home/httpdocs/index.php", b"<?php echo 1;"),
            Item::Hardlink("home/httpdocs/same.php", "home/httpdocs/index.php"),
            Item::File("home/httpdocs/feed.xml", b"<rss/>"),
            Item::Dir("home/httpdocs/private"),
            Item::File("home/httpdocs/private/.htaccess", b"Options -Indexes\n"),
            Item::Dir("home/blog.shop.example"),
            Item::File("home/blog.shop.example/index.html", b"blog"),
            Item::Dir("mail/shop.example"),
            Item::Dir("mail/shop.example/info"),
            Item::File("mail/shop.example/info/.qmail", b"| true"),
            Item::File("mail/shop.example/info/sieve/roundcube.sieve", SIEVE),
            Item::Symlink(
                "mail/shop.example/info/.dovecot.sieve",
                "sieve/roundcube.sieve",
            ),
            Item::Dir("mail/shop.example/info/Maildir"),
            Item::Dir("mail/shop.example/info/Maildir/cur"),
            Item::File("mail/shop.example/info/Maildir/cur/1", b"Subject: one\n"),
            Item::Dir("mail/blog.shop.example"),
        ]));
        let (from_backup, packed) = staged(&backup);
        let (from_stream, streamed) = staged(&stream);
        assert_eq!(from_stream.plan["format"], "plesk");
        for part in ["account", "domains", "dbUsers", "mailboxes", "mail"] {
            assert_eq!(from_stream.plan[part], from_backup.plan[part], "{part}");
        }
        // The dump lies at another place in a stream; it is the same database and the same SQL.
        let (streamed_db, packed_db) = (
            &from_stream.plan["databases"],
            &from_backup.plan["databases"],
        );
        assert_eq!(streamed_db.as_array().map(Vec::len), Some(1));
        assert_eq!(streamed_db[0]["name"], packed_db[0]["name"]);
        assert_eq!(
            streamed_db[0]["sql"]["sha256"],
            packed_db[0]["sql"]["sha256"]
        );
        for (path, bytes) in &packed {
            assert_eq!(streamed.get(path), Some(bytes), "{path}");
        }
        // The mailbox's own filters move, from a backup and from a stream.
        for read in [&from_stream, &from_backup] {
            let filter = &read.plan["mailFilters"][0];
            assert_eq!(filter["mailbox"], "info@shop.example");
            assert_eq!(filter["rule"]["name"], "Large");
            assert_eq!(filter["rule"]["enabled"], true);
        }
        assert_eq!(streamed["httpdocs/feed.xml"], b"<rss/>");
        assert_eq!(streamed["mail/shop.example/info/cur/1"], b"Subject: one\n");
        let block = String::from_utf8(streamed["httpdocs/private/.htaccess"].clone()).unwrap();
        assert!(block.contains("AuthName \"Members\"") && block.ends_with("Options -Indexes\n"));
        assert!(streamed.contains_key("httpdocs/open/.htaccess"));
        assert!(
            !streamed
                .keys()
                .any(|k| k.contains("qmail") || k.starts_with("logs"))
        );
    }

    #[test]
    fn a_subscription_names_its_service_plan_and_its_limits() {
        let limits = r#"<limits-and-permissions><limit name="disk_space">1073741824</limit><limit name="max_traffic">-1</limit><limit name="max_box">5</limit><limit name="max_db">-1</limit><limit name="mbox_quota">104857600</limit></limits-and-permissions><phosting www-root="httpdocs">"#;
        let xml = described(false).replacen(r#"<phosting www-root="httpdocs">"#, limits, 1);
        let read = |plan: &[u8]| {
            let stream = gz(&tar_of(&[
                Item::File("./plan", plan),
                Item::File("./backup_pd_1.tzst", &passwords()),
                Item::File("./backup_info_1.xml", xml.as_bytes()),
            ]));
            plan_of(&stream).unwrap().plan["account"].clone()
        };
        let acc = read(b"Default Domain\n");
        assert_eq!(acc["sourcePlan"], "Default Domain");
        assert_eq!(acc["diskQuotaMb"], 1024);
        assert_eq!(acc["bandwidthMbMonth"], "unlimited");
        assert_eq!(
            acc["caps"],
            json!({ "mailboxes": 5, "databases": "unlimited" })
        );
        assert_eq!(acc["defaultMailboxQuotaMb"], 100);
        // A subscription without a plan has an empty name file.
        assert_eq!(read(b"")["sourcePlan"], serde_json::Value::Null);
    }

    #[test]
    fn a_database_user_keeps_the_privileges_and_names_the_hosts_plesk_grants_it() {
        let read_only = r#"<dbuser name="shop_ro" role="readOnly"><password type="plain">other</password>
<acl><allowed-host>%</allowed-host><allowed-host>203.0.113.7</allowed-host><allowed-host>db.example</allowed-host></acl><privileges>
  <privilege name="File" granted="true"/><privilege name="Select" granted="true"/>
  <privilege name="Insert" granted="false"/><privilege name="Show View" granted="true"/>
</privileges></dbuser>"#;
        let xml = described(true).replace(
            "</dbuser></database>",
            &format!("</dbuser>{read_only}</database>"),
        );
        // Plesk's own dump holds the routines and leaves the events out.
        let sql = b"-- MariaDB dump 10.19  Distrib 10.11.14-MariaDB\n--\n-- Dumping routines for database 'shop_db'\n--\n";
        let user_data = zst(&tar_of(&[Item::File(
            "httpdocs/index.php",
            b"<?php echo 1;",
        )]));
        let mail = zst(&tar_of(&[Item::File(
            "info/Maildir/cur/1",
            b"Subject: one\n",
        )]));
        let backup = tar_of(&[
            Item::File("backup_user-data_1.tzst", &user_data),
            Item::File("backup_pd_1.tzst", &passwords()),
            Item::File("backup_domainmail_1.tzst", &mail),
            Item::File("databases/shop_db_1/backup_sqldump_1.tzst", &zst(sql)),
            Item::File("backup_info_1.xml", xml.as_bytes()),
        ]);
        let plan = plan_of(&backup).unwrap().plan;
        let db = &plan["databases"][0]["name"];
        let grants = |name: &str| {
            let users = plan["dbUsers"].as_array().unwrap();
            users.iter().find(|u| u["sourceName"] == name).unwrap()["grants"].clone()
        };
        assert_eq!(
            grants("shop_ro"),
            json!([{ "database": db, "privileges": ["SELECT", "SHOW VIEW"] }])
        );
        // A user the backup names no privileges for has them all, as before Plesk had roles.
        assert_eq!(
            grants("shop_user")[0]["privileges"]
                .as_array()
                .map(Vec::len),
            Some(xpanel_os::db::MARIADB_PRIVILEGES.len())
        );
        let said = |code: &str| {
            let w = plan["warnings"].as_array().unwrap();
            w.iter()
                .filter(|w| w["code"] == code)
                .map(|w| w["message"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let dropped = said("grant-dropped");
        assert_eq!(dropped.len(), 2, "{dropped:?}");
        assert_eq!(dropped[0], "privilege File for shop_ro is not allowed");
        assert!(dropped[1].starts_with("host db.example for shop_ro is not allowed: "));
        // Each host the source granted one user from is named with it: on the account's list it
        // would let the other user in too.
        let host_of = |name: &str| {
            let users = plan["dbUsers"].as_array().unwrap();
            users.iter().find(|u| u["sourceName"] == name).unwrap()["hosts"].clone()
        };
        assert_eq!(host_of("shop_ro"), json!(["localhost", "203.0.113.7"]));
        assert_eq!(host_of("shop_user"), json!(["localhost"]));
        assert_eq!(plan["remoteDbHosts"], json!([]));
        assert_eq!(
            said("remote-mysql-hosts"),
            [
                "remote MySQL access is not imported: % (shop_ro); 203.0.113.7 (shop_ro); this server refuses any host (%), and an address under Remote database access lets in every database user of the account, so add one only when all of them may sign in from it"
            ]
        );
        assert_eq!(
            said("database-objects-not-dumped"),
            [
                "shop_db: the source dumped it without its events; if it had any, create them again here"
            ]
        );
    }

    #[test]
    fn an_access_line_of_the_account_lets_nobody_into_a_protected_folder_without_the_password() {
        let pd = passwords();
        let bare = described(false);
        let dump = gz(b"CREATE TABLE t (id int);\n");
        let later = b"<If \"true\">\nRequire all granted\n</If>\n";
        let archive = gz(&tar_of(&[
            Item::File("./databases/shop_db.sql.gz", &dump),
            Item::File("./backup_pd_1.tzst", &pd),
            Item::File("./backup_info_1.xml", bare.as_bytes()),
            Item::File(
                "home/httpdocs/private/.htaccess",
                b"Require all granted\nDeny from 192.0.2.9\n",
            ),
            Item::File(
                "home/httpdocs/open/a/.htaccess",
                b"Allow from all\nSatisfy Any\n",
            ),
            Item::File("home/httpdocs/open/b/.htaccess", later),
            Item::File("home/httpdocs/other/.htaccess", later),
        ]));
        let (read, home) = staged(&archive);
        let text = |path: &str| String::from_utf8(home[path].clone()).unwrap();
        let private = text("httpdocs/private/.htaccess");
        assert!(
            private.contains("<If \"true\">\nAuthType Basic\n")
                && private.contains("\nRequire valid-user\nAuthMerging And\n</If>\n"),
            "{private}"
        );
        // The account's own refusals count on.
        assert!(!private.contains("Satisfy") && private.ends_with("\nDeny from 192.0.2.9\n"));
        assert!(text("httpdocs/open/.htaccess").contains("\nSatisfy All\n"));
        assert_eq!(text("httpdocs/open/b/.htaccess").as_bytes(), later);
        let warnings = read.plan["warnings"].as_array().unwrap().iter();
        let open: Vec<&str> = warnings
            .filter(|w| w["code"] == "protected-directory-open")
            .filter_map(|w| w["message"].as_str())
            .collect();
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(
            open[0].starts_with("httpdocs/open/b of shop.example asks for a password"),
            "{open:?}"
        );
        assert_eq!(
            read.plan["passwordFolders"],
            json!(["httpdocs/open", "httpdocs/private"])
        );
    }

    #[test]
    fn a_sync_leaves_the_file_of_a_protected_folder_the_source_did_not_change() {
        let pd = passwords();
        let bare = described(false);
        let dump = gz(b"CREATE TABLE t (id int);\n");
        // Only one folder's `.htaccess` changed on the source since the import.
        let delta = gz(&tar_of(&[
            Item::File("./databases/shop_db.sql.gz", &dump),
            Item::File("./backup_pd_1.tzst", &pd),
            Item::File("./backup_info_1.xml", bare.as_bytes()),
            Item::Dir("home/httpdocs"),
            Item::Dir("home/httpdocs/private"),
            Item::File("home/httpdocs/private/.htaccess", b"Options +Indexes\n"),
        ]));
        let (_, home) = staged_sync(&delta);
        let changed = String::from_utf8(home["httpdocs/private/.htaccess"].clone()).unwrap();
        assert!(
            changed.contains("AuthName \"Members\"") && changed.ends_with("Options +Indexes\n")
        );
        assert!(!home.contains_key("httpdocs/open/.htaccess"));
        assert!(home.contains_key(".htpasswds/httpdocs/open/passwd"));
        // The same archive as a first import protects both folders.
        assert!(staged(&delta).1.contains_key("httpdocs/open/.htaccess"));
    }

    #[test]
    fn only_the_sites_set_to_show_the_error_pages_get_them() {
        let pd = passwords();
        let root = r#"<phosting www-root="httpdocs""#;
        let blog = r#"<phosting www-root="blog.shop.example""#;
        let shown = |main: bool, blog_too: bool| {
            let described = described(false)
                .replace(root, &format!(r#"{root} errdocs="{main}""#))
                .replace(blog, &format!(r#"{blog} errdocs="{blog_too}""#));
            let items = [
                Item::File("./backup_pd_1.tzst", &pd),
                Item::File("./backup_info_1.xml", described.as_bytes()),
                Item::Dir("home/httpdocs"),
                Item::Dir("home/blog.shop.example"),
                Item::Dir("home/error_docs"),
                Item::File("home/error_docs/not_found.html", b"Nothing here"),
            ];
            let (_, home) = staged(&gz(&tar_of(&items)));
            let lines = |file: &str| {
                let text = home.get(file).cloned().unwrap_or_default();
                String::from_utf8(text)
                    .unwrap()
                    .contains("ErrorDocument 404 ")
            };
            ["httpdocs", "blog.shop.example", ""].map(|folder| {
                let page = super::super::formats::join(folder, "error_docs/not_found.html");
                let has = home.get(&page).is_some_and(|page| page == b"Nothing here");
                let set = lines(&super::super::formats::join(folder, ".htaccess"));
                assert_eq!(has && !folder.is_empty(), set, "{folder}");
                has
            })
        };
        assert_eq!(shown(true, true), [true, true, false]);
        assert_eq!(shown(false, true), [false, true, false]);
        assert_eq!(shown(true, false), [true, false, false]);
        // Pages no site shows stay where they were.
        assert_eq!(shown(false, false), [false, false, true]);
    }

    #[test]
    fn the_site_s_own_error_pages_reach_its_document_root_and_its_htaccess() {
        use crate::htaccess_blocks::Htaccess;
        use crate::web_directives::{Model, read};
        use std::collections::BTreeMap;
        let stock = br#"<html><head><link rel="stylesheet" href="styles.css"></head></html>"#;
        let own = b"<html><body>Nothing here</body></html>";
        // The site's `.htaccess` passes before the pages, after them, or not at all.
        let stream = |htaccess: Option<(bool, &[u8])>, not_found: &[u8]| {
            let (pd, bare) = (passwords(), described(false));
            let file =
                htaccess.map(|(first, text)| (first, Item::File("home/httpdocs/.htaccess", text)));
            let mut items = vec![
                Item::File("./backup_pd_1.tzst", &pd),
                Item::File("./backup_info_1.xml", bare.as_bytes()),
                Item::Dir("home/httpdocs"),
            ];
            items.extend(file.filter(|(first, _)| *first).map(|(_, f)| f));
            items.extend([
                Item::Dir("home/error_docs"),
                Item::File("home/error_docs/styles.css", b"body {}"),
                Item::File("home/error_docs/forbidden.html", stock),
                Item::File("home/error_docs/not_found.html", not_found),
                Item::File("home/error_docs/maintenance.html", b"Back soon"),
                Item::File("home/error_docs/method_not_allowed.html", b"Not allowed"),
            ]);
            items.extend(file.filter(|(first, _)| !*first).map(|(_, f)| f));
            staged(&gz(&tar_of(&items)))
        };
        let text = |home: &BTreeMap<String, Vec<u8>>| {
            String::from_utf8(home["httpdocs/.htaccess"].clone()).unwrap()
        };
        let block = |lines: &[&str]| {
            let lines: Vec<String> = lines
                .iter()
                .map(|l| format!("ErrorDocument {l}\n"))
                .collect();
            format!(
                "# BEGIN xPanel error-pages\n{}# END xPanel error-pages\n",
                lines.concat()
            )
        };
        let (e404, e503) = (
            "404 /error_docs/not_found.html",
            "503 /error_docs/maintenance.html",
        );
        let rules = b"Options -Indexes\nErrorDocument 503 /busy.html\n";
        let (read_before, before) = stream(Some((true, rules)), own);
        // The site's own line for 503 stays, and 503 is not answered twice.
        assert_eq!(
            text(&before),
            format!(
                "{}Options -Indexes\nErrorDocument 503 /busy.html\n",
                block(&[e404])
            )
        );
        let (_, after) = stream(Some((false, b"Options -Indexes\n")), own);
        assert_eq!(
            text(&after),
            format!("{}Options -Indexes\n", block(&[e404, e503]))
        );
        let (_, none) = stream(None, own);
        let made = text(&none);
        assert_eq!(made, block(&[e404, e503]));
        // Error Pages reads the block as its own.
        assert_eq!(
            read(&Htaccess::parse(&made), "error-pages", "shop.example"),
            (
                Model::ErrorPages(vec![
                    (404, "/error_docs/not_found.html".to_owned()),
                    (503, "/error_docs/maintenance.html".to_owned()),
                ]),
                true,
                None
            )
        );
        // The content tells the pages apart, not the name: Plesk's `not_found.html` stays.
        let (_, kept) = stream(None, stock);
        assert_eq!(text(&kept), block(&[e503]));
        assert_eq!(kept["error_docs/not_found.html"], stock);
        assert!(!kept.contains_key("httpdocs/error_docs/not_found.html"));
        for home in [&before, &after, &none] {
            assert_eq!(home["httpdocs/error_docs/not_found.html"], own);
            assert!(!home.contains_key("error_docs/not_found.html"));
        }
        for home in [&before, &after, &none, &kept] {
            assert_eq!(home["httpdocs/error_docs/maintenance.html"], b"Back soon");
            assert_eq!(
                home["httpdocs/error_docs/method_not_allowed.html"],
                b"Not allowed"
            );
            assert_eq!(home["error_docs/forbidden.html"], stock);
            assert!(home.contains_key("error_docs/styles.css"));
            assert!(!home.keys().any(|k| k.starts_with("httpdocs/error_docs/")
                && (k.ends_with("forbidden.html") || k.ends_with("styles.css"))));
        }

        let plan = &read_before.plan;
        let files: Vec<(&str, &str)> = plan["cleanup"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["kind"] == "file")
            .map(|c| (c["target"].as_str().unwrap(), c["reason"].as_str().unwrap()))
            .collect();
        assert_eq!(
            files,
            [(
                "error_docs",
                "these are Plesk's own error pages, and pages no site is set to show; this server shows its own"
            )]
        );
        let not_set: Vec<&str> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "error-page-not-set")
            .map(|w| w["message"].as_str().unwrap())
            .collect();
        assert_eq!(
            not_set,
            [
                "the site's own page for error 405 is kept at /error_docs/method_not_allowed.html; Error Pages here cannot show a page for that error, so this server shows its own"
            ]
        );
    }

    /// What Plesk 18 writes that the first lab round lost: the plain passwords of the system
    /// user, a mailbox and an FTP account, scheduled tasks, an autoresponder, a site switched
    /// off, a wildcard site, a forwarding site, a redirecting alias and the DKIM key.
    #[test]
    fn a_plesk_subscription_keeps_its_logins_tasks_replies_redirects_and_key() {
        use base64::Engine;
        let b64 = |t: &str| base64::engine::general_purpose::STANDARD.encode(t);
        let xml = dump_xml(&format!(
            r#"<domain name="wp1.example" www="true">
  <preferences><domain-alias name="wp1-alias.example" web="true" mail="true" dns="true" seo-redirect="true"/></preferences>
  <properties>
    <status><enabled/></status>
    <dns-zone>
      <dnsrec type="A" src="wp1.example." dst="192.0.2.30"/>
      <dnsrec type="A" src="*.wp1.example." dst="192.0.2.30"/>
      <dnsrec type="TXT" src="default._domainkey.wp1.example." dst="v=DKIM1; p=MIIB"/>
    </dns-zone>
  </properties>
  <mailsystem>
    <properties><status><enabled/></status></properties>
    <preferences>
      <domain-keys state="true" active-selector="default"><content><cid type="key" path=""><content-file>backup_privatekey_2612210815.tzst</content-file></cid></content></domain-keys>
    </preferences>
    <content><cid type="domainmail" path=""><content-file>backup_domainmail_2612210815.tzst</content-file></cid></content>
    <mailusers>
      <mailuser name="info" mailbox-quota="-1">
        <properties><password type="plain">mail-secret-1</password></properties>
        <preferences>
          <mailbox enabled="true" type="mdir"/>
          <autoresponders>
            <autoresponder status="on" subject="{subject}" content-type="text/plain">
              <text charset="UTF-8">{text}</text>
              <autoresponder-limit name="end-date">2027-01-05</autoresponder-limit>
              <autoresponder-limit name="ans-freq">2</autoresponder-limit>
            </autoresponder>
          </autoresponders>
        </preferences>
      </mailuser>
      <mailuser name="desk" mailbox-quota="-1">
        <properties><password type="plain">mail-secret-2</password></properties>
        <preferences>
          <mailbox enabled="true" type="mdir"/>
          <autoresponders><autoresponder status="off" subject="" content-type="text/plain"><text charset="UTF-8"></text><autoresponder-limit name="end-date"/><autoresponder-limit name="ans-freq">1</autoresponder-limit></autoresponder></autoresponders>
        </preferences>
      </mailuser>
    </mailusers>
  </mailsystem>
  <phosting www-root="httpdocs">
    <preferences>
      <sysuser name="wpuser">
        <password type="plain">system-secret</password>
        <scheduled-tasks>
          <scheduled-task is-active="true" type="exec" command="/opt/plesk/php/8.3/bin/php" arguments="/var/www/vhosts/wp1.example/httpdocs/cron.php" notify="always" email="ops@other.example" minute="*/5" hour="*" day-of-month="*" month="*" day-of-week="*"/>
          <scheduled-task is-active="false" type="exec" command="/var/www/vhosts/wp1.example/bin/run.sh" arguments="" notify="ignore" email="" minute="@daily    " hour="" day-of-month="" month="" day-of-week=""/>
          <scheduled-task is-active="true" type="http" command="https://wp1.example/ping" arguments="" notify="ignore" minute="0" hour="1" day-of-month="*" month="*" day-of-week="*"/>
        </scheduled-tasks>
      </sysuser>
    </preferences>
    <content>
      <cid type="user-data" path=""><content-file>backup_user-data_2612210815.tzst</content-file></cid>
      <cid type="conf" path=""><content-file>backup_conf_2612210815.tzst</content-file></cid>
      <cid type="logs" path=""><content-file>backup_logs_2612210815.tzst</content-file></cid>
      <cid type="statistics" path=""><content-file>backup_statistics_2612210815.tzst</content-file></cid>
    </content>
    <ftpusers>
      <ftpuser name="Deploy"><sysuser name="Deploy" home="/var/www/vhosts/wp1.example/blog.wp1.example/up"><password type="plain">ftp-secret</password></sysuser></ftpuser>
    </ftpusers>
    <sites>
      <site name="blog.wp1.example"><phosting www-root="blog.wp1.example" https="true" sslRedirect="true"><content><cid type="conf" path="sites/blog.wp1.example"><content-file>backup_conf_2612210815.tzst</content-file></cid></content></phosting></site>
      <site name="susp.wp1.example"><properties><status><disabled-by name="admin"/></status></properties><phosting www-root="susp.wp1.example" https="false" sslRedirect="true"/></site>
      <site name="*.wp1.example"><phosting www-root="wildcard.wp1.example"/></site>
      <site name="go.wp1.example"><shosting><url>https://wp1.example/landing</url><httpcode>302</httpcode></shosting></site>
      <site name="frame.wp1.example"><fhosting><url>https://wp1.example/</url></fhosting></site>
      <site name="post.wp1.example"/>
    </sites>
  </phosting>
</domain>"#,
            subject = b64("Re: <request_subject>"),
            text = b64("Away until Monday."),
        ));
        let empty = zst(&tar_of(&[]));
        let key = zst(&tar_of(&[Item::File(
            "default",
            b"-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----\n",
        )]));
        let conf = zst(&tar_of(&[
            Item::Dir("conf"),
            Item::File("conf/vhost.conf", b"php_admin_value memory_limit 1G\n"),
        ]));
        let user_data = zst(&tar_of(&[
            Item::File("httpdocs/index.php", b"<?php echo 1;"),
            Item::File("blog.wp1.example/up/x.txt", b"x"),
        ]));
        let archive = tar_of(&[
            Item::File("backup_info_2612210815.xml", xml.as_bytes()),
            Item::File("backup_user-data_2612210815.tzst", &user_data),
            Item::File("backup_conf_2612210815.tzst", &empty),
            Item::File("sites/blog.wp1.example/backup_conf_2612210815.tzst", &conf),
            Item::File("backup_logs_2612210815.tzst", &empty),
            Item::File("backup_statistics_2612210815.tzst", &empty),
            Item::File("backup_domainmail_2612210815.tzst", &empty),
            Item::File("backup_privatekey_2612210815.tzst", &key),
            Item::File(".discovered/backup_info_2612210815/object_index", b"x"),
            Item::File("dump-header", b"x"),
            Item::File("dump-index", b"x"),
            Item::File("archive-index", b"x"),
        ]);
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;

        // Only hashes leave the reader.
        let whole = plan.to_string();
        for secret in [
            "mail-secret-1",
            "mail-secret-2",
            "system-secret",
            "ftp-secret",
        ] {
            assert!(!whole.contains(secret), "{secret}");
        }
        let kept = |login: &serde_json::Value| {
            login["passwordResetRequired"] == false
                && login["authString"]
                    .as_str()
                    .is_some_and(|h| h.starts_with("{SHA512-CRYPT}$6$"))
        };
        assert_eq!(plan["account"]["username"], "wpuser");
        assert!(kept(&plan["account"]), "{}", plan["account"]);
        let boxes = plan["mailboxes"].as_array().unwrap();
        assert_eq!(boxes.len(), 2);
        assert!(boxes.iter().all(kept), "{boxes:?}");
        let ftp = plan["ftpAccounts"].as_array().unwrap();
        let of = |f: &serde_json::Value| ["login", "ftpLogin", "ftpDir"].map(|k| f[k].clone());
        assert_eq!(
            ftp.iter().map(of).collect::<Vec<_>>(),
            [
                ["deploy@blog.wp1.example", "Deploy", "blog.wp1.example/up"],
                ["wpuser@wp1.example", "wpuser", ""],
            ]
        );
        assert!(ftp.iter().all(kept), "{ftp:?}");

        let domain = |name: &str| {
            plan["domains"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["name"] == name)
                .unwrap_or_else(|| panic!("{name}"))
        };
        assert!(
            !plan["domains"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["name"].as_str().unwrap().contains('*'))
        );
        assert_eq!(domain("wp1.example")["wildcard"], true);
        assert_eq!(
            domain("wp1.example")["wildcardDocRoot"],
            "wildcard.wp1.example"
        );
        assert_eq!(domain("wp1.example")["suspended"], false);
        // The redirect to HTTPS works at the source only where HTTPS is on.
        assert_eq!(domain("blog.wp1.example")["forceHttps"], true);
        assert_eq!(domain("susp.wp1.example")["forceHttps"], false);
        assert_eq!(domain("wp1.example")["forceHttps"], false);
        assert_eq!(domain("susp.wp1.example")["suspended"], true);
        assert_eq!(
            domain("go.wp1.example")["redirect"],
            json!({ "to": "https://wp1.example/landing", "code": 302, "keepPath": false })
        );
        assert!(domain("frame.wp1.example")["redirect"].is_null());
        assert_eq!(domain("frame.wp1.example")["withoutSite"], false);
        assert_eq!(domain("post.wp1.example")["withoutSite"], true);
        // Plesk's search-engine redirect: to the main domain, with the path asked for.
        let alias = domain("wp1-alias.example");
        let scheme = if plan["certificates"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
        {
            "https"
        } else {
            "http"
        };
        assert_eq!(
            (&alias["kind"], &alias["redirect"]),
            (
                &json!("alias"),
                &json!({ "to": format!("{scheme}://wp1.example"), "code": 301, "keepPath": true })
            )
        );
        assert_eq!(plan["account"]["suspended"], false);

        assert_eq!(
            plan["autoresponders"],
            json!([{
                "address": "info@wp1.example", "enabled": true, "subject": "Automatic reply",
                "body": "Away until Monday.", "htmlBody": "", "startDate": null,
                "endDate": "2027-01-06T00:00:00.000Z", "replyIntervalHours": 12,
            }])
        );
        let php = xpanel_os::profiles::detect_os()
            .and_then(|os| os.php_binary("8.3"))
            .unwrap();
        assert_eq!(
            plan["cronJobs"],
            json!([
                { "schedule": "*/5 * * * *", "command": format!("{php} /home/wpuser/httpdocs/cron.php") },
                { "schedule": "@daily", "command": "/home/wpuser/bin/run.sh", "held": "cron-off-at-source" },
            ])
        );
        // The key came along: the domain signs under its selector and its record stays.
        assert_eq!(read.dkim["wp1.example"].0, "default");
        assert!(!plan["cleanup"].as_array().unwrap().iter().any(|c| {
            c["target"]
                .as_str()
                .is_some_and(|t| t.contains("_domainkey"))
        }));

        let notes: Vec<(&str, String)> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["code"].as_str().unwrap(), super::super::whole(w)))
            .collect();
        let said =
            |code: &str, part: &str| notes.iter().any(|(c, m)| *c == code && m.contains(part));
        for (code, part) in [
            ("account-password-kept", "Plesk system user wpuser"),
            (
                "redirect-path-not-kept",
                "go.wp1.example sends every request to https://wp1.example/landing",
            ),
            (
                "redirect-not-imported",
                "frame.wp1.example showed another address inside a frame",
            ),
            ("site-suspended", "susp.wp1.example"),
            ("domain-without-site", "post.wp1.example has no website"),
            ("autoresponder-subject-changed", "info@wp1.example"),
            ("cron-off-at-source", "/home/wpuser/bin/run.sh"),
            ("cron-notify-not-imported", "ops@other.example"),
            (
                "scheduled-task-not-imported",
                "\"https://wp1.example/ping\" of type http",
            ),
            ("web-config-not-imported", "blog.wp1.example"),
            ("cron-paused", ""),
        ] {
            assert!(said(code, part), "{code}: {part} in {notes:#?}");
        }
        for code in [
            "unsupported-item",
            "password-not-kept",
            "autoresponder-not-imported",
        ] {
            assert!(!said(code, ""), "{code} in {notes:#?}");
        }
        assert_eq!(
            notes
                .iter()
                .filter(|(c, _)| *c == "web-config-not-imported")
                .count(),
            1
        );
        let tag = |code: &str| {
            read.unmapped
                .iter()
                .find(|u| u["code"] == code)
                .map(|u| u["tag"].as_str().unwrap().to_owned())
        };
        assert_eq!(tag("account-password-kept").as_deref(), Some("changed"));
        assert_eq!(tag("site-suspended").as_deref(), Some("paused"));
        assert_eq!(tag("cron-off-at-source").as_deref(), Some("paused"));
    }

    #[test]
    fn a_suspended_plesk_subscription_arrives_suspended_as_a_whole() {
        let xml = dump_xml(
            r#"<domain name="off.example">
  <properties><status><disabled-by name="admin"/></status></properties>
  <phosting www-root="httpdocs">
    <preferences><sysuser name="offuser"><password type="crypt">$1$abcdefgh$0123456789012345678901</password></sysuser></preferences>
    <sites><site name="blog.off.example"><properties><status><disabled-by name="parent"/></status></properties><phosting www-root="blog.off.example"/></site></sites>
  </phosting>
</domain>"#,
        );
        let archive = tar_of(&[Item::File("backup_info_2612210815.xml", xml.as_bytes())]);
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["account"]["suspended"], true);
        assert!(
            plan["domains"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["suspended"] == false)
        );
        // An MD5-crypt hash is named, not kept.
        assert_eq!(plan["account"]["passwordResetRequired"], true);
        let c = codes(plan);
        assert!(c.contains(&"account-suspended".to_owned()), "{c:?}");
        assert!(!c.contains(&"site-suspended".to_owned()), "{c:?}");
        assert!(plan["warnings"].as_array().unwrap().iter().any(|w| {
            w["message"]
                == "the account password hash (MD5-crypt) is not one this server checks; a reset is required"
        }));
    }

    fn base64(text: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    /// The description of one subscription and a stream's own files, read as its stream.
    fn streamed_with(
        xml: &str,
        files: &[Item<'_>],
    ) -> (
        super::ReadResult,
        std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        let mut items = vec![Item::File("./backup_info_1.xml", xml.as_bytes())];
        items.extend_from_slice(files);
        staged(&gz(&tar_of(&items)))
    }

    fn said(plan: &serde_json::Value, code: &str) -> Vec<String> {
        let warnings = plan["warnings"].as_array().unwrap();
        let of = warnings.iter().filter(|w| w["code"] == code);
        of.map(super::super::whole).collect()
    }

    /// The two lines are those of a Plesk 18.0.83 whose customer was suspended.
    #[test]
    fn a_task_the_suspension_stopped_is_not_one_its_owner_switched_off() {
        let xml = dump_xml(
            r#"<domain name="off.example"><properties><status><disabled-by name="client"/></status></properties>
  <phosting www-root="httpdocs"><preferences><sysuser name="offuser"><scheduled-tasks>
    <scheduled-task is-active="false" type="exec" command="/usr/bin/touch /var/www/vhosts/off.example/on" arguments="" minute="30" hour="5" day-of-month="*" month="*" day-of-week="*"/>
    <scheduled-task is-active="false" type="exec" command="/usr/bin/touch /var/www/vhosts/off.example/off" arguments="" minute="35" hour="5" day-of-month="*" month="*" day-of-week="*"/>
  </scheduled-tasks></sysuser></preferences></phosting></domain>"#,
        );
        let crontab = b"##!PSA!##SHELL=\"/opt/psa/bin/chrootsh\"\n\
##!PSA!##30\t5\t*\t*\t*\t/usr/bin/touch /var/www/vhosts/off.example/on\n\
##!PSA!###\t35\t5\t*\t*\t*\t/usr/bin/touch /var/www/vhosts/off.example/off\n";
        let held = |files: &[Item<'_>]| {
            let (read, _) = streamed_with(&xml, files);
            let jobs = read.plan["cronJobs"].as_array().unwrap().clone();
            jobs.iter()
                .map(|j| j["held"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let off = Some("cron-off-at-source".to_owned());
        assert_eq!(
            held(&[Item::File("./crontab", crontab)]),
            [None, off.clone()]
        );
        // A backup file brings no crontab: every task stays off, as the description says.
        assert_eq!(held(&[]), [off.clone(), off]);
    }

    #[test]
    fn a_subscription_is_read_from_the_folder_the_source_keeps_it_in() {
        let xml = dump_xml(
            r#"<domain name="shop.example"><phosting www-root="/srv/sites/shop.example/web">
  <preferences><sysuser name="shopuser"><scheduled-tasks>
    <scheduled-task is-active="true" type="exec" command="/srv/sites/shop.example/bin/run.sh" arguments="/disk2/shop.example/web" minute="@daily"/>
  </scheduled-tasks></sysuser></preferences>
  <ftpusers><ftpuser name="up"><sysuser name="up" home="/disk2/shop.example/web/up"/></ftpuser></ftpusers>
</phosting></domain>"#,
        )
        .replacen(
            "<client",
            r#"<dump-info><cp-description><directories vhosts="/srv/sites" product_root="/opt/psa"/></cp-description></dump-info><client"#,
            1,
        );
        let (read, home) = streamed_with(
            &xml,
            &[
                Item::File(
                    "./vhost",
                    b"/srv/sites/shop.example\n/disk2/shop.example\n/\n../x\n",
                ),
                Item::File("./addresses", b"203.0.113.9\n"),
                Item::File("home/web/index.php", b"<?php echo 1;"),
                Item::File("home/web/up/a.txt", b"a"),
                Item::Symlink("home/web/current", "/disk2/shop.example/web/up"),
            ],
        );
        let plan = &read.plan;
        assert_eq!(plan["domains"][0]["docRoot"], "web");
        assert_eq!(plan["ftpAccounts"][0]["ftpDir"], "web/up");
        assert_eq!(
            plan["cronJobs"][0]["command"],
            "/home/shopuser/bin/run.sh /home/shopuser/web"
        );
        assert_eq!(plan["account"]["sourceIps"], json!(["203.0.113.9"]));
        assert!(home.contains_key("web/current"), "{:?}", home.keys());
        assert_eq!(said(plan, "symlink-escape"), [""; 0]);
    }

    #[test]
    fn the_php_of_a_site_comes_with_its_settings_and_its_workers_are_named() {
        let site = |scripting: &str, settings: &str| {
            format!(
                r#"<limits-and-permissions><scripting php="true" {scripting}/></limits-and-permissions><php-settings>{settings}</php-settings>"#
            )
        };
        let set = |name: &str, value: &str| {
            format!("<setting><name>{name}</name><value>{value}</value></setting>")
        };
        let own = [
            set("memory_limit", "256M"),
            set("open_basedir", "none"),
            set("disable_functions", "exec"),
            set("safe_mode", "off"),
            set("enableFastcgi", "on"),
            set("display_errors", ""),
            set("pm", "ondemand"),
            set("pm.max_children", "15"),
            "<notice-text>; added by hand\nmax_input_vars = 5000\n[php-fpm-pool-settings]\nrequest_terminate_timeout = 300\nenv[KEY] = secret\nphp_admin_value[post_max_size] = 64M</notice-text>".to_owned(),
        ]
        .concat();
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example"><phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences>{}
<sites><site name="old.example"><phosting www-root="old.example">{}</phosting></site></sites></phosting></domain>"#,
            site(r#"php_handler_id="module" php_version="8.3""#, &own),
            site(
                r#"php_handler_id="plesk-php82-fpm""#,
                &set("open_basedir", "{WEBSPACEROOT}{/}{:}{TMP}{/}")
            ),
        ));
        let (read, _) = streamed_with(&xml, &[]);
        let domains = &read.plan["domains"];
        // The handler's id names no version; Plesk does.
        assert_eq!(domains[0]["phpVersion"], "8.3");
        assert_eq!(domains[1]["phpVersion"], "8.2");
        assert_eq!(
            domains[0]["phpIni"],
            json!({
                "memory_limit": "256M", "open_basedir": "none", "disable_functions": "exec",
                "max_input_vars": "5000", "post_max_size": "64M",
            })
        );
        assert!(domains[1]["phpIni"].is_null(), "{}", domains[1]);
        assert_eq!(domains[0]["phpWorkers"], 15);
        assert!(domains[1]["phpWorkers"].is_null(), "{}", domains[1]);
        assert_eq!(
            said(&read.plan, "php-settings-not-carried"),
            [
                "the PHP-FPM pool of shop.example had settings of its own, which are not imported; set here those the site needs:\npm = ondemand\nenv[KEY]"
            ]
        );
    }

    #[test]
    fn the_web_server_settings_of_a_site_reach_its_htaccess_or_the_review() {
        use ::base64::Engine;
        let set = |name: &str, value: &str| {
            format!(
                r#"<setting><name>{name}</name><value encoding="base64">{}</value></setting>"#,
                base64(value)
            )
        };
        let packed = |name: &str, value: &str| {
            let text = ::base64::engine::general_purpose::STANDARD.encode(gz(value.as_bytes()));
            format!(
                r#"<setting><name>{name}</name><value encoding="base64" compression="gzencode">{text}</value></setting>"#
            )
        };
        // What Plesk writes for a site nobody changed.
        let usual = [
            set("deny", ""),
            set("expiresStaticOnly", "true"),
            set("restrictFollowSymLinks", "true"),
            set("nginxProxyMode", "true"),
            set("nginxServeStatic", "false"),
            set("nginxClientMaxBodySize", "134217728"),
            set("nginxCacheEnabled", "false"),
            packed("additionalSettings", ""),
        ]
        .concat();
        let own = [
            set("allow", "198.51.100.7"),
            set("deny", "192.0.2.66/32 *"),
            set("directoryIndex", "shop.php index.php /cgi-bin/index.pl"),
            set("mimeTypes", "text/x-lab .lab .lb image/avif .avif"),
            set("handlers", "cgi-script .lcgi"),
            set("headers", "X-Shop: open\nX-Odd: 100%"),
            set("expires", "3600"),
            set("expiresStaticOnly", "true"),
            set("nginxClientMaxBodySize", "536870912"),
            set("filterById", "920350\n941100"),
            packed(
                "additionalSettings",
                "SetEnv APP_KEY secret\n<Directory /var/www/vhosts/shop.example/httpdocs>\nHeader set X-Own 1\n</Directory>\n",
            ),
            packed(
                "additionalNginxSettings",
                "location /app/ { proxy_pass http://127.0.0.1:3000; }\nproxy_read_timeout 300;\nif ($scheme = http) { return 301 https://$host$request_uri; }",
            ),
        ]
        .concat();
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example"><phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences>
<web-settings vhost-name="shop.example">{own}</web-settings>
<sites><site name="blog.example"><phosting www-root="blog.example"><web-settings vhost-name="blog.example">{usual}</web-settings></phosting></site>
<site name="own.example"><phosting www-root="own.example"><web-settings vhost-name="own.example">{}</web-settings></phosting></site></sites>
</phosting></domain>"#,
            packed("additionalSettings", "Header set X-Recorded 1")
        ));
        let (read, home) = streamed_with(
            &xml,
            &[
                Item::File("home/httpdocs/.htaccess", b"Options -Indexes\n"),
                Item::File("home/blog.example/index.html", b"blog"),
                Item::File(
                    "./directives/own.example/vhost.conf",
                    b"ServerAlias *.shop.example\nHeader set X-File 1\n",
                ),
                Item::File("./charset", b"UTF-8\n"),
            ],
        );
        // The file the web server reads wins over the setting Plesk recorded.
        assert_eq!(
            String::from_utf8_lossy(&home["own.example/.htaccess"]),
            "# From the configuration of the old web server\nAddDefaultCharset UTF-8\n<IfModule mod_headers.c>\nHeader set X-File 1\n</IfModule>\n"
        );
        // A site without a setting of its own has the character set of the server too.
        assert_eq!(
            String::from_utf8_lossy(&home["blog.example/.htaccess"]),
            "# From the configuration of the old web server\nAddDefaultCharset UTF-8\n"
        );
        let text = String::from_utf8(home["httpdocs/.htaccess"].clone()).unwrap();
        for line in [
            "RewriteCond %{REMOTE_ADDR} !^198\\.51\\.100\\.7$\nRewriteRule ^ - [F]\n",
            "DirectoryIndex shop.php index.php\n",
            "AddType text/x-lab .lab .lb\nAddType image/avif .avif\n",
            "Header always add X-Shop \"open\"\n",
            "SetEnv APP_KEY \"secret\"\n",
            "Header set X-Own 1\n",
            "<FilesMatch \"\\.(?!ph(?:p[0-9]*|tml|ar)$)[^.]+$\">\n<IfModule mod_expires.c>\nExpiresActive On\nExpiresDefault \"access plus 3600 seconds\"\n</IfModule>\n</FilesMatch>\n",
        ] {
            assert!(text.contains(line), "{line} in {text}");
        }
        assert!(text.ends_with("Options -Indexes\n"), "{text}");
        // The editor takes every line but a variable of the site's programs.
        let edited = text.replace("SetEnv APP_KEY \"secret\"\n", "");
        assert!(
            crate::htaccess_policy::inspect(&edited).unwrap().valid,
            "{text}"
        );
        // The directives send every visitor to HTTPS.
        assert_eq!(read.plan["domains"][0]["forceHttps"], true);
        // The names below a domain show the site whose directives hold them.
        assert_eq!(read.plan["domains"][0]["wildcard"], true);
        assert_eq!(read.plan["domains"][0]["wildcardDocRoot"], "own.example");
        // What no program of the source answers for comes in a notice of its own.
        let rest = said(&read.plan, "web-config-not-imported");
        assert_eq!(rest.len(), 2, "{rest:?}");
        let rest = rest.concat();
        for left in [
            "DirectoryIndex /cgi-bin/index.pl",
            "AddHandler cgi-script .lcgi",
            "Header add X-Odd: 100%",
            "client_max_body_size 536870912",
            "SecRuleRemoveById 920350 941100",
            "proxy_pass http://127.0.0.1:3000",
            "proxy_read_timeout 300",
        ] {
            assert!(rest.contains(left), "{left} in {rest}");
        }
        assert!(!rest.contains("secret"));
    }

    #[test]
    fn a_zone_plesk_does_not_answer_for_is_named_and_the_others_keep_their_ttl() {
        let zone = |head: &str, name: &str, own: &str| {
            format!(
                r#"<dns-zone {head}<dns-zone-param name="ttl" unit="days" value="86400"/><dnsrec type="A" src="{name}." dst="192.0.2.30"/>{own}</dns-zone>"#
            )
        };
        let on = r#"type="master"><status><enabled/></status>"#;
        let off = r#"type="master"><status><disabled-by name="domadm"/></status>"#;
        let site = |name: &str, zone: &str| {
            format!(r#"<site name="{name}"><properties>{zone}</properties></site>"#)
        };
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example"><properties>{}</properties>
<phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences><sites>{}{}{}</sites></phosting></domain>"#,
            zone(
                on,
                "shop.example",
                r#"<dnsrec type="A" src="www.shop.example." dst="192.0.2.30" ttl="600"/><dnsrec type="A" src="www.shop.example." dst="192.0.2.31"/><dnsrec type="TXT" src="shop.example." dst="x" ttl="9999999"/>"#
            ),
            site("blog.shop.example", &zone(off, "blog.shop.example", "")),
            site("away.example", &zone(off, "away.example", "")),
            site(
                "copy.example",
                &zone(
                    r#"type="slave"><status><enabled/></status>"#,
                    "copy.example",
                    ""
                )
            ),
        ));
        let (read, _) = streamed_with(&xml, &[]);
        let zones = read.plan["dnsZones"].as_array().unwrap();
        assert_eq!(zones.len(), 1, "{zones:?}");
        let ttl: Vec<(&str, u64)> = zones[0]["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["name"].as_str().unwrap(), r["ttl"].as_u64().unwrap()))
            .collect();
        assert_eq!(
            ttl,
            [("@", 86_400), ("www", 600), ("www", 600), ("@", 604_800)]
        );
        // The records of the subdomain lie in the zone above it.
        assert_eq!(
            said(&read.plan, "zone-skipped"),
            [
                "the DNS zone of away.example was switched off at the source, so another server answers for it; its records are not imported",
                "the DNS zone of copy.example was a copy of the one another server keeps, and that server goes on answering for it; its records are not imported",
            ]
        );
    }

    #[test]
    fn mail_the_source_did_not_take_goes_on_and_an_alias_has_the_mail_of_its_domain() {
        let filter = r#"<spamassassin status="on" hits="5" action="move"><blacklist-member>*@bad.example</blacklist-member></spamassassin>"#;
        let limit = |value: &str| {
            format!(
                "<outgoing-messages><parameter><name>outgoing_messages_limit</name><value>{value}</value></parameter></outgoing-messages>"
            )
        };
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example">
<preferences><domain-alias name="also.example" mail="true"/><domain-alias name="web.example" mail="false"/>
  <subscription><properties><property><name>outgoing_messages_subscription_limit</name><value encoding="base64">{}</value></property><property><name>outgoing_messages_mbox_limit</name><value encoding="base64">{}</value></property></properties></subscription>
</preferences>
<mailsystem><properties><status><enabled/></status></properties>
  <mailusers><mailuser name="info"><preferences>{filter}{}</preferences></mailuser></mailusers>
  <preferences><catch-all>reject</catch-all>{}</preferences></mailsystem>
<phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences><sites>
  <site name="away.example"><mailsystem><properties><status><disabled-by name="domadm"/></status></properties></mailsystem></site>
  <site name="held.example"><properties><status><disabled-by name="admin"/></status></properties><mailsystem><properties><status><disabled-by name="admin"/></status></properties></mailsystem></site>
</sites></phosting></domain>"#,
            base64("500"),
            base64("default"),
            limit("20"),
            limit("default"),
        ));
        let (read, _) = streamed_with(&xml, &[]);
        let plan = &read.plan;
        assert_eq!(
            plan["mailRoutes"],
            json!([
                { "domain": "away.example", "mode": "remote" },
                { "domain": "web.example", "mode": "remote" },
            ])
        );
        let mail = plan["mail"].as_array().unwrap();
        assert_eq!(mail.len(), 1, "{mail:?}");
        assert_eq!(
            (&mail[0]["domain"], &mail[0]["forwardDomain"]),
            (&json!("also.example"), &json!("shop.example"))
        );
        let limits = plan["account"]["limits"].as_array().unwrap();
        let limits: Vec<(&str, &str)> = limits
            .iter()
            .map(|l| {
                let text = |key: &str| l[key].as_str().unwrap();
                (text("sourceName"), text("sourceValue"))
            })
            .collect();
        assert_eq!(
            limits,
            [
                ("outgoing_messages_limit (info@shop.example)", "20"),
                ("outgoing_messages_subscription_limit", "500"),
            ]
        );
        let spam = said(plan, "spam-not-carried");
        assert!(
            spam[0].contains(
                "info@shop.example: status=on hits=5 action=move, blacklist-member *@bad.example"
            ),
            "{spam:?}"
        );
        // Rejecting unknown recipients is what this server does by itself.
        assert_eq!(said(plan, "default-address-skipped"), [""; 0]);
    }

    #[test]
    fn a_mailbox_that_is_switched_off_keeps_its_mail_and_lets_nobody_in() {
        let user = |name: &str, forwards: bool, to: &str| {
            format!(
                r#"<mailuser name="{name}" forwarding-enabled="{forwards}"><properties><password type="plain">source-secret</password></properties><preferences><mailbox enabled="false" type="mdir"/>{to}</preferences></mailuser>"#
            )
        };
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example"><mailsystem><mailusers>{}{}{}</mailusers></mailsystem>
<phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences></phosting></domain>"#,
            user("old", false, "<alias>archive</alias>"),
            user("unused", false, ""),
            user("sales", true, "<forwarding>me@other.example</forwarding>"),
        ));
        let (read, home) = streamed_with(
            &xml,
            &[
                Item::File("mail/shop.example/old/Maildir/cur/1", b"Subject: one\n"),
                Item::File("mail/shop.example/unused/Maildir/subscriptions", b"Sent\n"),
                Item::File("mail/shop.example/sales/Maildir/new/2", b"Subject: two\n"),
            ],
        );
        let plan = &read.plan;
        assert_eq!(plan["mailboxes"].as_array().unwrap().len(), 1);
        let old = &plan["mailboxes"][0];
        assert_eq!(old["address"], "old@shop.example");
        assert_eq!(
            (&old["hasMaildir"], &old["authString"]),
            (&json!(true), &json!(null))
        );
        assert_eq!(home["mail/shop.example/old/cur/1"], b"Subject: one\n");
        assert!(said(plan, "mailbox-suspended")[0].contains("old@shop.example"));
        assert!(
            plan["mail"].to_string().contains(r#""old@shop.example""#),
            "its alias"
        );
        // An address that forwards goes on forwarding, and the mail it had is named.
        let orphans = said(plan, "maildir-orphan");
        assert_eq!(orphans.len(), 1, "{orphans:?}");
        assert!(orphans[0].contains("sales@shop.example"));
    }

    #[test]
    fn a_database_user_made_beside_plesk_comes_with_its_grants_and_password() {
        let xml = dump_xml(
            r#"<domain name="shop.example"><databases><database name="shop" type="mysql"><dbuser name="site"><password type="plain">source-secret</password></dbuser><dbuser name="listed"><password type="plain">source-secret</password></dbuser></database></databases>
<phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences></phosting></domain>"#,
        );
        let hash = format!("*{}", "A".repeat(40));
        let auth = json!({ "far": { "203.0.113.9": { "auth_plugin": "mysql_native_password", "pass_hash": hash } } });
        let stream = gz(&tar_of(&[
            Item::File("./vhost", b"/var/www/vhosts/shop.example\n"),
            Item::File("./addresses", b"203.0.113.4\n"),
            Item::File("./databases/shop.sql.gz", &gz(b"CREATE TABLE t (id int);\n")),
            Item::File(
                "./grants.sql",
                b"GRANT ALL PRIVILEGES ON `shop`.* TO `site`@`localhost`;\nGRANT ALL PRIVILEGES ON `shop`.* TO `site`@`203.0.113.9`;\nGRANT SELECT ON `shop`.* TO `far`@`203.0.113.9`;\n",
            ),
            Item::File("./grants-auth.json", auth.to_string().as_bytes()),
            Item::File("./backup_info_1.xml", xml.as_bytes()),
            Item::File("home/httpdocs/index.php", b"<?php"),
        ]));
        reads_in_any_order(&stream, &["home", "mail"]);
        let (read, _) = staged(&stream);
        let users = read.plan["dbUsers"].as_array().unwrap();
        let user = |name: &str| {
            let mut of = users.iter().filter(|u| u["sourceName"] == name);
            let found = of.next().unwrap_or_else(|| panic!("{name} in {users:?}"));
            assert!(of.next().is_none(), "{name} comes once");
            found
        };
        assert_eq!(user("far")["authString"], hash);
        assert_eq!(
            user("far")["grants"][0]["database"],
            read.plan["databases"][0]["name"]
        );
        // Its password is in Plesk's record alone, as on a server that keeps it in another column.
        assert_eq!(user("site")["authPlugin"], "mysql_native_password");
        // One the database server does not name comes as Plesk records it.
        assert_eq!(user("listed")["grants"].as_array().map(Vec::len), Some(1));
        // The address would let that one in too, so it is named and not opened.
        assert_eq!(read.plan["remoteDbHosts"], json!([]));
        assert!(
            read.plan["warnings"]
                .to_string()
                .contains("203.0.113.9 (far, site)")
        );
    }

    #[test]
    fn a_user_of_every_database_has_each_and_a_database_elsewhere_is_named() {
        let server = |host: &str| {
            format!(r#"<db-server type="mysql"><host>{host}</host><port>3306</port></db-server>"#)
        };
        let (here, away) = (server("localhost"), server("db.example"));
        let database = |name: &str, server: &str| {
            format!(r#"<database name="{name}" type="mysql">{server}</database>"#)
        };
        let user = |name: &str, server: &str| {
            format!(
                r#"<dbuser name="{name}"><password type="plain">secret</password>{server}</dbuser>"#
            )
        };
        let xml = dump_xml(&format!(
            r#"<domain name="shop.example" owner-name="jane" vendor-login="partner">
<databases>{}{}{}<dbusers>{}{}</dbusers></databases>
<phosting www-root="httpdocs"><preferences><sysuser name="shopuser"/></preferences></phosting></domain>"#,
            database("shop", &here),
            database("shop.old", &here),
            database("far", &away),
            user("every", &here),
            user("elsewhere", &away),
        ));
        let sql = gz(b"CREATE TABLE t (id int);\n");
        let (read, _) = streamed_with(
            &xml,
            &[
                Item::File("./databases/shop.sql.gz", &sql),
                Item::File("./databases/shop.old.sql.gz", &sql),
            ],
        );
        let plan = &read.plan;
        let databases: Vec<&str> = plan["databases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(databases.len(), 2, "{databases:?}");
        let users = plan["dbUsers"].as_array().unwrap();
        assert_eq!(users.len(), 1, "{users:?}");
        assert_eq!(users[0]["sourceName"], "every");
        let granted: Vec<&str> = users[0]["grants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["database"].as_str().unwrap())
            .collect();
        assert_eq!(granted, databases);
        assert_eq!(
            said(plan, "database-skipped"),
            [
                "far lies on the database server db.example:3306, which the old server only used, and is not imported; move it by hand, or let the site keep using that server"
            ]
        );
        // The customer, and the reseller above it.
        assert_eq!(plan["account"]["customer"], "jane");
        assert_eq!(plan["account"]["owner"], "partner");
    }

    #[test]
    fn what_a_stream_leaves_and_the_quotas_of_ftp_accounts_are_named() {
        let (read, _) = streamed_with(
            &described(false),
            &[
                Item::File(
                    "./left",
                    b"/srv/sites/shop.example/conf\n/srv/mail/away.example\n",
                ),
                Item::File("./quotas", b"deploy\t104857600\nbroken\n"),
                Item::File("home/httpdocs/index.php", b"<?php echo 1;"),
                Item::File("home/blog.shop.example/index.html", b"blog"),
            ],
        );
        assert_eq!(
            said(&read.plan, "files-not-in-backup"),
            [
                "these belong to another user of the old server or are links out of the site, and were not copied: /srv/sites/shop.example/conf, /srv/mail/away.example; copy what the site needs of them"
            ]
        );
        assert_eq!(
            said(&read.plan, "limit-not-carried"),
            [
                "an FTP account has no quota of its own here, only the account has one; at the source these had: deploy (100 MB)"
            ]
        );
    }
}
