//! CyberPanel website backups (`backup-<domain>-<date>.tar.gz`, written by
//! `plogical/backupUtilities.py`, CyberPanel 2.4 and later). No top folder: `meta.xml`
//! describes the site, `public_html/` is the whole `/home/<domain>`, `vmail/<user>/Maildir` the
//! main domain's mail, `<db>.sql` (or `.sql.gz`) the dumps and `<domain>.fullchain.pem` and
//! `<domain>.privkey.pem` the certificates.
//!
//! A backup has no place for the site's forwarders, FTP accounts, cron jobs and suspension, for
//! the mailboxes of its child domains, or for what each database user is granted, and its dumps
//! leave routines and events out. A transfer from the server over SSH sends them beside the
//! same files: `stream.json` holds the records, `child-vmail/<domain>/<user>/Maildir` the mail
//! of a child domain.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::OnceLock;

use regex::Regex;
use roxmltree::{Document, Node};
use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Source, Walk, account_json, add_domain, crypt_hash, db_hosts, db_user,
    forwarders_json, home_rel, join, mail_hash, mailbox_address, name_account, note_limits,
    parent_of, password_notices, php_of, rehome, remote_notice, under, zone_from_records,
};
use super::web_config::{Site, carry, litespeed_site, outer_folders, own_rules, places};
use super::{
    Held, Kind, MB, Planned, ReadResult, ReadState, Services, build_databases, build_db_users,
    build_mailboxes, clip, invalid, is_address, is_local_part, mail_route,
};

fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.has_tag_name(name))
}

fn text(n: Node<'_, '_>, name: &str) -> Option<String> {
    child(n, name)
        .and_then(|c| c.text())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

fn all<'a>(n: Node<'a, 'a>, list: &str, item: &str) -> Vec<Node<'a, 'a>> {
    child(n, list)
        .map(|l| l.children().filter(|c| c.has_tag_name(item)).collect())
        .unwrap_or_default()
}

/// The source's dump of database users: name, host and stored password per database.
type DbUsers = Vec<(String, Vec<(String, String, Option<String>)>)>;

/// What `meta.xml` says of the site. Its `token`, the owner's key to the old panel's API, is
/// never read.
struct Meta {
    master: String,
    user: String,
    /// The panel user that owns the site: the panel names FTP accounts after it.
    owner: Option<String>,
    /// That user may have customers of his own.
    reseller: bool,
    php: Option<String>,
    contact: Option<String>,
    /// The owner's stored panel password.
    password: Option<String>,
    children: Vec<Child>,
    aliases: Vec<String>,
    databases: DbUsers,
    records: Vec<(String, String, String, Option<u16>)>,
    emails: Vec<(String, Option<String>)>,
}

struct Child {
    domain: String,
    php: Option<String>,
    path: Option<String>,
    /// Switched off on its own.
    suspended: bool,
}

fn parse_meta(xml: &str) -> Result<Meta> {
    let doc = Document::parse(xml).map_err(|e| {
        invalid(format!(
            "meta.xml is not readable: {}",
            clip(&e.to_string(), 200)
        ))
    })?;
    let root = doc.root_element();
    if !root.has_tag_name("metaFile") {
        return Err(invalid("meta.xml is not a CyberPanel backup description"));
    }
    if text(root, "BackupWholeDir").as_deref() != Some("1") {
        return Err(invalid(
            "this CyberPanel backup comes from a version before 2.4; make it again on CyberPanel 2.4 or later",
        ));
    }
    let master = text(root, "masterDomain")
        .map(|d| d.to_ascii_lowercase())
        .ok_or_else(|| invalid("the archive has no valid main domain"))?;
    let user =
        text(root, "externalApp").ok_or_else(|| invalid("the archive has no account name"))?;
    let children = all(root, "ChildDomains", "domain")
        .into_iter()
        .filter_map(|d| {
            Some(Child {
                domain: text(d, "domain")?.to_ascii_lowercase(),
                php: text(d, "phpSelection"),
                path: text(d, "path"),
                suspended: text(d, "state").as_deref() == Some("0"),
            })
        })
        .collect();
    let aliases = all(root, "Aliases", "alias")
        .into_iter()
        .filter_map(|a| a.text().map(|t| t.trim().to_ascii_lowercase()))
        .collect();
    let mut databases = Vec::new();
    for d in all(root, "Databases", "database") {
        let Some(name) = text(d, "dbName") else {
            continue;
        };
        let mut users: Vec<(String, String, Option<String>)> = d
            .children()
            .filter(|c| c.has_tag_name("databaseUsers"))
            .filter_map(|u| {
                Some((
                    text(u, "dbUser")?,
                    text(u, "dbHost").unwrap_or_else(|| "localhost".to_owned()),
                    text(u, "password"),
                ))
            })
            .collect();
        // Backups before 2.1 name one user beside the database.
        if users.is_empty()
            && let Some(u) = text(d, "dbUser")
        {
            users.push((u, "localhost".to_owned(), text(d, "password")));
        }
        databases.push((name, users));
    }
    let records = all(root, "dnsrecords", "dnsrecord")
        .into_iter()
        .filter_map(|r| {
            Some((
                text(r, "type")?,
                text(r, "name")?,
                text(r, "content")?,
                text(r, "priority").and_then(|p| p.parse().ok()),
            ))
        })
        .collect();
    let emails = all(root, "emails", "emailAccount")
        .into_iter()
        .filter_map(|e| Some((text(e, "email")?, text(e, "password"))))
        .collect();
    Ok(Meta {
        master,
        user,
        owner: text(root, "userName"),
        reseller: text(root, "aclName").as_deref() == Some("reseller"),
        php: text(root, "phpSelection"),
        contact: text(root, "email"),
        password: text(root, "userPassword"),
        children,
        aliases,
        databases,
        records,
        emails,
    })
}

/// The records of `stream.json`, as the panel and the servers behind it hold them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Stream {
    suspended: bool,
    /// The addresses of the server: the one the panel writes into its zones, then its own.
    addresses: Vec<String>,
    /// The reseller above the site.
    owner: Option<String>,
    /// The panel user of the site where he is no reseller and has other sites too.
    customer: Option<String>,
    /// Whether the panel lets that user in; None where the stream does not say it.
    signs_in: Option<bool>,
    /// The names of the site the mail server takes mail for.
    mail_domains: Option<Vec<String>>,
    /// The web server's password files its sites name, by path.
    passwords: BTreeMap<String, String>,
    /// The site's package: its name and limits, by CyberPanel's names.
    package: BTreeMap<String, String>,
    /// The crontab of the site's system user.
    cron: String,
    ftp: Vec<FtpUser>,
    /// One row per destination; `@<domain>` as the source is the domain's catch-all.
    forwardings: Vec<(String, String)>,
    pipes: Vec<String>,
    patterns: Vec<String>,
    /// The mailboxes whose folder is no Maildir beside the others of its domain.
    mail_elsewhere: Vec<String>,
    /// The site's applications that run in containers.
    containers: Vec<String>,
    /// Each folder of the home with files the panel wrote there for itself, and their bytes.
    left_out: Vec<(String, u64)>,
    /// Type, name, content, priority and time of each DNS record below the site's names, and
    /// whether it is switched off. `meta.xml` holds the ones of one zone, without the last two.
    records: Vec<(String, String, String, Option<u16>, u32, bool)>,
    /// The mailboxes, with the ones of the child domains.
    emails: Vec<Email>,
    /// `SHOW GRANTS` of every account `meta.xml` names.
    grants: String,
}

#[derive(Deserialize)]
struct FtpUser {
    user: String,
    dir: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    active: bool,
}

#[derive(Deserialize)]
struct Email {
    email: String,
    #[serde(default)]
    password: Option<String>,
}

/// What the walk finds beside the files it stores.
#[derive(Default)]
struct Seen {
    stream: Option<Stream>,
}

/// A bcrypt hash as this server checks it at a sign-in, at a cost it accepts there (the API's
/// `movable_service_hash`).
fn bcrypt_hash(field: &str) -> Option<String> {
    static HASH: OnceLock<Regex> = OnceLock::new();
    let cost = super::re(&HASH, r"^\$2[aby]\$([0-9]{2})\$[./0-9A-Za-z]{53}$").captures(field)?[1]
        .parse::<u32>()
        .ok()?;
    (4..=13)
        .contains(&cost)
        .then(|| format!("{{BLF-CRYPT}}{field}"))
}

/// The mail domain, the mailbox and the path below it of a mail folder entry: `vmail/<user>/…`
/// belongs to the main domain, `child-vmail/<domain>/<user>/…` to a child domain.
fn mailbox_of<'a>(path: &'a str, m: &Meta) -> Option<(String, String, &'a str)> {
    let (domain, rest) = match under(path, "vmail") {
        Some(rest) => (m.master.clone(), rest),
        None => {
            let (domain, rest) = under(path, "child-vmail")?.split_once('/')?;
            let domain = domain.to_ascii_lowercase();
            (m.children.iter().any(|c| c.domain == domain)).then_some((domain, rest))?
        }
    };
    let (user, inner) = rest.split_once('/').unwrap_or((rest, ""));
    let user = user.to_ascii_lowercase();
    is_local_part(&user).then_some((domain, user, inner))
}

/// `<mailbox>/Maildir/<rest>` as `mail/<domain>/<user>/<rest>`.
fn maildir_rel(path: &str, m: &Meta) -> Option<String> {
    let (domain, user, inner) = mailbox_of(path, m)?;
    let inner = if inner == "Maildir" {
        ""
    } else {
        inner.strip_prefix("Maildir/")?
    };
    Some(join(&format!("mail/{domain}/{user}"), inner))
}

fn on_entry(
    m: &Meta,
    seen: &mut Seen,
    w: &mut Walk<'_>,
    e: &Entry,
    body: &mut dyn Read,
) -> Result<()> {
    let path = e.path.as_str();
    if let Some(rel) = under(path, "public_html") {
        let map = |t: &str| under(t, "public_html").map(str::to_owned);
        return w.home(rel, e, body, &map);
    }
    if matches!(path, "public_html" | "vmail" | "child-vmail") {
        return Ok(());
    }
    if path.starts_with("vmail/") || path.starts_with("child-vmail/") {
        if let Some(rel) = maildir_rel(path, m) {
            return w.home(&rel, e, body, &|t| maildir_rel(t, m));
        }
        // Dovecot keeps a mailbox's Sieve scripts beside its Maildir: this server writes its
        // own from the filters and autoresponders saved here. Dovecot 2.4 has the link to the
        // script that runs, and its compiled form, beside that folder too.
        match mailbox_of(path, m) {
            Some((domain, user, inner))
                if matches!(inner, "sieve" | ".dovecot.sieve" | ".dovecot.svbin")
                    || inner.starts_with("sieve/") =>
            {
                w.sieve(format!("{user}@{domain}"), e, body)?;
            }
            _ if e.kind == Kind::Dir => {}
            _ => w.s.warn_once(
                "vmail",
                "mail-not-carried",
                format!("{} is not imported", clip(path, 80)),
                Some(path),
            ),
        }
        return Ok(());
    }
    if e.kind != Kind::File || path.contains('/') {
        if e.kind == Kind::File {
            w.s.warn_once(
                &format!("top:{path}"),
                "unsupported-item",
                format!("{} is not imported", clip(path, 80)),
                Some(path),
            );
        }
        return Ok(());
    }
    if path == "stream.json" {
        let read = w.text(body, super::GRANTS_CAP, path)?;
        // The parser's own words can quote the file, which holds password hashes.
        let stream = read.as_deref().map(serde_json::from_str::<Stream>);
        seen.stream = Some(
            stream
                .and_then(|s| s.ok())
                .ok_or_else(|| invalid("the stream's stream.json is not readable"))?,
        );
        return Ok(());
    }
    if let Some(db) = path.strip_suffix(".sql") {
        return w.dump(db, path, body, false);
    }
    if let Some(db) = path.strip_suffix(".sql.gz") {
        return w.dump(db, path, &mut super::formats::unpacked(body)?, true);
    }
    if path.ends_with(".fullchain.pem") {
        if let Some(p) = w.pem(body, path)? {
            w.s.certs.insert(path.to_owned(), p);
        }
        return Ok(());
    }
    if path.ends_with(".privkey.pem") {
        if let Some(p) = w.pem(body, path)? {
            w.s.keys.insert(path.to_owned(), p);
        }
        return Ok(());
    }
    // The description itself, web server files written for the old server, dump notes.
    let known = path == "meta.xml"
        || path.ends_with(".conf")
        || path.ends_with(".backup.json")
        || path.ends_with(".cert.pem");
    if !known {
        w.s.warn_once(
            &format!("top:{path}"),
            "unsupported-item",
            format!("{} is not imported", clip(path, 80)),
            Some(path),
        );
    }
    Ok(())
}

pub(super) fn read(
    src: Source<'_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    let xml = docs
        .get("meta.xml")
        .ok_or_else(|| invalid("the CyberPanel backup has no meta.xml"))?;
    let m = parse_meta(xml)?;
    name_account(
        &mut w.s,
        "cyberpanel",
        &m.user,
        target,
        &format!("/home/{}", m.master),
    )?;
    let sites = configured(docs, &m);
    for (name, site) in &sites {
        let root = site_root(&m, name, site);
        w.hold_htaccess(&root);
        for outer in outer_folders(&root) {
            w.hold_htaccess(outer);
        }
    }
    let mut seen = Seen::default();
    w.walk(src, &mut |w, e, body| on_entry(&m, &mut seen, w, e, body))?;
    finish(m, sites, seen, w, now_iso)
}

/// What OpenLiteSpeed's own file says of the main domain and of each child domain, by name.
fn configured(docs: &BTreeMap<String, String>, m: &Meta) -> BTreeMap<String, Site> {
    let home = format!("/home/{}", m.master);
    let children = m.children.iter().map(|c| c.domain.as_str());
    std::iter::once(m.master.as_str())
        .chain(children)
        .map(|name| {
            let file = match name == m.master {
                true => "vhost.conf".to_owned(),
                false => format!("{name}.vhost.conf"),
            };
            let site = docs.get(&file).map_or_else(Site::default, |t| {
                litespeed_site(&unsuspended(t), &home, name)
            });
            (name.to_owned(), site)
        })
        .collect()
}

/// A `vhost.conf` as it was before CyberPanel suspended the site: that puts a block of its own in
/// front, and the site's rewrite rules behind a `#`. Older releases rename the folder instead.
fn unsuspended(text: &str) -> String {
    const END: &str = "# End Website Suspension Configuration";
    let (mut added, mut hidden) = (false, false);
    let mut out = String::new();
    for line in text.lines() {
        match line.trim() {
            "# Website Suspension Configuration" => added = text.contains(END),
            END => added = false,
            "# Commented out during suspension"
            | "# CyberPanel original rewrite during suspension" => hidden = true,
            _ if added => {}
            _ => {
                let own = line.strip_prefix('#').filter(|_| hidden);
                hidden = own.is_some_and(|l| l != "}");
                out.push_str(own.unwrap_or(line));
                out.push('\n');
            }
        }
    }
    out
}

/// The folder of `name` below the home: the one its web server serves, or the one the panel's
/// record names. A path outside the old home stays as it is, so the review names it.
fn site_root(m: &Meta, name: &str, site: &Site) -> String {
    let home = format!("/home/{}", m.master);
    let child = m.children.iter().find(|c| c.domain == name);
    let served = site.root.as_deref().and_then(|p| home_rel(p, &home));
    let recorded = || {
        let path = child?.path.as_deref()?;
        Some(home_rel(path, &home).unwrap_or_else(|| path.to_owned()))
    };
    served.or_else(recorded).unwrap_or_else(|| match child {
        Some(c) => c.domain.clone(),
        None => "public_html".to_owned(),
    })
}

/// The database users of a backup: every account it names, with all privileges on its databases.
fn backup_db_users(
    s: &mut ReadState,
    m: &Meta,
    db_map: &BTreeMap<String, String>,
) -> (Vec<Value>, Vec<String>) {
    let mut remote = super::formats::RemoteHosts::new();
    let mut grouped: BTreeMap<String, (Vec<String>, Option<String>, super::formats::DbGrants)> =
        BTreeMap::new();
    for (db, users) in &m.databases {
        let Some(mapped) = db_map.get(db) else {
            continue;
        };
        for (user, host, password) in users {
            let entry = grouped.entry(user.clone()).or_default();
            entry.0.push(host.clone());
            entry.1 = entry.1.take().or_else(|| password.clone());
            if !entry.2.iter().any(|(d, _)| d == mapped) {
                entry.2.push((mapped.clone(), vec!["ALL".to_owned()]));
            }
        }
    }
    let mut db_users = Vec::new();
    let mut names = Vec::new();
    for (user, (hosts, hash, grants)) in grouped {
        let hosts = db_hosts(s, &user, &hosts, &mut remote);
        if hosts.is_empty() {
            continue;
        }
        if let Some(u) = db_user(s, &user, &hosts, grants, hash.as_deref()) {
            db_users.push(u);
            names.push(user);
        }
    }
    let remote = remote_notice(s, &remote, &db_users);
    if !names.is_empty() {
        s.warn(
            "grants-not-in-backup",
            format!(
                "the backup holds no database grants: {} get all privileges on their databases; review them",
                clip(&names.join(", "), 300)
            ),
            None,
        );
    }
    (db_users, remote)
}

/// The stored passwords of `meta.xml` as cPanel's `mysql.sql-auth.json` holds them, which the
/// reader of the stream's grants takes.
fn db_auth(m: &Meta) -> String {
    let mut users = serde_json::Map::new();
    for (user, host, password) in m.databases.iter().flat_map(|(_, users)| users) {
        if let (Some(hash), Value::Object(hosts)) = (
            password,
            users.entry(user.clone()).or_insert_with(|| json!({})),
        ) {
            hosts.insert(
                host.clone(),
                json!({ "auth_plugin": "mysql_native_password", "pass_hash": hash }),
            );
        }
    }
    Value::Object(users).to_string()
}

/// What the stream's forwardings give one mail domain.
#[derive(Default)]
struct Routing {
    forwarders: Vec<(String, Vec<String>)>,
    catch_all: Vec<String>,
}

/// Rows of an address and one place its mail goes to, as each mail domain's forwarders and default
/// address. A row from an address back to itself keeps a copy in that mailbox, as a forwarder of a
/// mailbox always does here.
pub(super) fn mail_routing(
    s: &mut ReadState,
    own: &BTreeSet<String>,
    mailboxes: &[Value],
    forwardings: &[(String, String)],
) -> Vec<Value> {
    let mut domains: BTreeMap<String, Routing> = BTreeMap::new();
    let mut copied = BTreeSet::new();
    let mut forwarded = BTreeSet::new();
    for (source, to) in forwardings {
        let (source, to) = (
            source.trim().to_ascii_lowercase(),
            to.trim().to_ascii_lowercase(),
        );
        let Some((local, domain)) = source.split_once('@').filter(|(_, d)| own.contains(*d)) else {
            s.warn(
                "forwarder-skipped",
                format!("invalid forwarder source {}", clip(&source, 100)),
                None,
            );
            continue;
        };
        let routing = domains.entry(domain.to_owned()).or_default();
        if local.is_empty() {
            routing.catch_all.push(to);
        } else if to == source {
            copied.insert(source);
        } else {
            routing.forwarders.push((local.to_owned(), vec![to]));
            forwarded.insert(source);
        }
    }
    let moved: Vec<&str> = forwarded
        .difference(&copied)
        .filter(|a| mailboxes.iter().any(|m| m["address"] == a.as_str()))
        .map(String::as_str)
        .collect();
    if !moved.is_empty() {
        s.warn(
            "forwarder-keeps-copy",
            format!(
                "{} forward without keeping a copy at the source; a copy stays in the mailbox here",
                clip(&moved.join(", "), 300)
            ),
            None,
        );
    }
    domains
        .into_iter()
        .map(|(domain, routing)| {
            let places = routing.catch_all.len();
            if places > 1 {
                s.warn(
                    "default-address-truncated",
                    format!("mail for unknown addresses of {domain} went to {places} places; here it goes to the first"),
                    None,
                );
            }
            let default = match routing.catch_all.first() {
                Some(c) if is_address(c) => json!({ "kind": "forward", "to": [c] }),
                Some(c) => {
                    s.warn("default-address-skipped", format!("default address for {domain} ({}) is not imported; unknown recipients are rejected", clip(c, 100)), None);
                    json!({ "kind": "reject" })
                }
                None => json!({ "kind": "reject" }),
            };
            forwarders_json(s, &domain, routing.forwarders, default)
        })
        .collect()
}

/// What the stream names and an import does not make here.
fn name_the_rest(s: &mut ReadState, x: &Stream) {
    if !x.left_out.is_empty() {
        let folders = x.left_out.iter();
        let folders =
            folders.map(|(name, bytes)| format!("{} ({} MB)", clip(name, 40), bytes.div_ceil(MB)));
        s.warn(
            "panel-files-skipped",
            format!(
                "the files CyberPanel keeps for itself in these folders of the home (logs, backups and caches) do not become files of the account: {}",
                folders.collect::<Vec<_>>().join(", ")
            ),
            None,
        );
    }
    if !x.mail_elsewhere.is_empty() {
        s.warn(
            "mail-not-carried",
            format!(
                "the mail server keeps the mail of these mailboxes in folders of their own, which are not moved; copy their mail over IMAP: {}",
                clip(&x.mail_elsewhere.join(", "), 1000)
            ),
            None,
        );
    }
    for name in &x.containers {
        s.warn(
            "app-not-carried",
            format!(
                "{} runs in containers at the source, with a database of its own, and is not moved; move it by itself",
                clip(name, 100)
            ),
            None,
        );
    }
}

/// What the stream says of forwarding that is no address to another.
fn name_other_forwards(s: &mut ReadState, x: &Stream) {
    for source in &x.pipes {
        s.warn(
            "forwarder-unsafe",
            format!(
                "{} delivers to a {}; not imported and never executed",
                clip(source, 100),
                "pipe"
            ),
            None,
        );
    }
    for pattern in &x.patterns {
        s.warn(
            "forwarder-skipped",
            format!(
                "forwarding pattern {} is not imported; recreate it as forwarders",
                clip(pattern, 100)
            ),
            None,
        );
    }
}

/// The stream's FTP accounts. The panel names one `<owner>_<name>` and keeps its folder as a
/// path of the old server; here it signs in as `<name>@<main domain>`.
fn ftp_accounts(
    s: &mut ReadState,
    m: &Meta,
    own: &BTreeSet<String>,
    mailboxes: &mut [Value],
    x: &Stream,
) -> Vec<Value> {
    let prefix = m.owner.as_ref().map(|o| format!("{o}_"));
    let old_home = format!("/home/{}", m.master);
    let mut out = Vec::new();
    for f in &x.ftp {
        if !f.active {
            s.warn(
                "ftp-account-skipped",
                format!(
                    "FTP account {} is disabled at the source and is not imported",
                    clip(&f.user, 64)
                ),
                None,
            );
            continue;
        }
        let name = prefix
            .as_deref()
            .and_then(|p| f.user.strip_prefix(p))
            .unwrap_or(&f.user);
        let login = format!("{}@{}", name.to_ascii_lowercase(), m.master);
        super::add_ftp(
            s,
            own,
            mailboxes,
            &mut out,
            super::FtpLogin {
                login: &login,
                source: &f.user,
            },
            home_rel(&f.dir, &old_home),
            crypt_hash(&f.password),
        );
    }
    out
}

fn finish(
    m: Meta,
    sites: BTreeMap<String, Site>,
    seen: Seen,
    mut w: Walk<'_>,
    now_iso: &str,
) -> Result<ReadResult> {
    let s = &mut w.s;
    let Seen { stream } = seen;
    // The web server's file names the PHP a site runs; the record is what the panel last set.
    let served = |s: &mut ReadState, name: &str, php: Option<&str>| {
        let site = &sites[name];
        let root = site_root(&m, name, site);
        let recorded = php.and_then(php_of);
        if let (Some(runs), Some(set)) = (&site.php, &recorded)
            && runs != set
        {
            s.warn(
                "php-version-differs",
                format!("{name} runs PHP {runs} at the source and CyberPanel's record says {set}; here it runs {runs}"),
                None,
            );
        }
        (root, site.php.clone().or(recorded))
    };
    let mut domains = Vec::new();
    let (root, php) = served(s, &m.master, m.php.as_deref());
    add_domain(s, &mut domains, &m.master, "primary", None, &root, php);
    let primary_root = domains
        .first()
        .map(|d| d.doc_root.clone())
        .unwrap_or_default();
    let mut children: Vec<&Child> = m.children.iter().collect();
    children.sort_by_key(|c| (c.domain.matches('.').count(), &c.domain));
    for Child {
        domain: name, php, ..
    } in children
    {
        let (root, php) = served(s, name, php.as_deref());
        let (kind, parent) = match parent_of(&domains, name) {
            Some(p) => ("subdomain", Some(p)),
            None => ("addon", None),
        };
        add_domain(s, &mut domains, name, kind, parent.as_deref(), &root, php);
    }
    for alias in &m.aliases {
        add_domain(
            s,
            &mut domains,
            alias,
            "alias",
            Some(&m.master),
            &primary_root,
            None,
        );
    }
    if domains.is_empty() {
        return Err(invalid("the archive has no valid main domain"));
    }
    // CyberPanel switches a suspended site off with its child domains; its mail goes on, so the
    // account itself is not suspended. An alias follows its site.
    let site_off = stream.as_ref().is_some_and(|x| x.suspended);
    for d in domains.iter_mut().filter(|d| d.kind != "alias") {
        let child_off = |c: &Child| c.suspended && c.domain == d.name;
        d.suspended = site_off || m.children.iter().any(child_off);
        d.force_https = sites.get(&d.name).is_some_and(|site| site.force_https);
    }
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    s.source_owner = match &stream {
        Some(x) => x.owner.clone(),
        None => m.owner.clone().filter(|_| m.reseller),
    };
    let none = BTreeMap::new();
    let package = stream.as_ref().map_or(&none, |x| &x.package);
    // CyberPanel writes 0 for no limit.
    let limit = |key: &str| {
        super::limit_of(package.get(key).map(String::as_str))
            .map(|l| if l == json!(0) { json!("unlimited") } else { l })
    };
    let on = |key: &str| package.get(key).is_some_and(|v| v != "0");
    let disk = limit("diskSpace").map(|l| {
        if on("enforceDiskLimits") || l == json!("unlimited") {
            return l;
        }
        s.warn(
            "disk-limit-not-enforced",
            "CyberPanel did not enforce the disk limit of this account's package, so the account has none here; set one on its plan to enforce it",
            None,
        );
        json!("unlimited")
    });
    let mut caps = serde_json::Map::new();
    for (key, cap) in [
        ("emailAccounts", "mailboxes"),
        ("dataBases", "databases"),
        ("ftpAccounts", "ftpAccounts"),
        ("allowedDomains", "subdomains"),
        ("allowedDomains", "addonDomains"),
    ] {
        if let Some(l) = limit(key) {
            caps.insert(cap.to_owned(), l);
        }
    }
    if package.contains_key("allowFullDomain") && !on("allowFullDomain") {
        caps.insert("addonDomains".to_owned(), json!(0));
    }
    // The box "enforce" of a package is the one for all its limits. Without it nothing holds them.
    let limits = on("enforceDiskLimits");
    note_limits(
        s,
        package,
        &[
            ("diskSpace", Some("diskMb")),
            ("bandwidth", Some("bandwidthMbMonth")),
            ("emailAccounts", Some("mailboxes")),
            ("dataBases", Some("databases")),
            ("ftpAccounts", Some("ftpAccounts")),
            ("allowedDomains", Some("addonDomains")),
            ("memoryLimitMB", limits.then_some("memoryMb")),
            ("cpuCores", limits.then_some("cpuPercent")),
            ("procHardLimit", limits.then_some("maxProcesses")),
            ("ioLimitMBPS", None),
            ("inodeLimit", None),
        ],
    );
    let mut account = account_json(
        s,
        &m.master,
        AccountFacts {
            contact: m.contact.clone(),
            plan: package.get("packageName").cloned(),
            ips: stream.as_ref().map_or(Vec::new(), |x| x.addresses.clone()),
            disk_quota_mb: disk,
            bandwidth_mb: limit("bandwidth"),
            caps,
        },
    );
    if limits {
        let value = |key: &str| package.get(key).filter(|v| v.as_str() != "0");
        account["resources"] = super::formats::slice_limits(
            value("cpuCores").map(|n| format!("{n}00%")).as_deref(),
            value("memoryLimitMB").map(|n| format!("{n}M")).as_deref(),
            value("procHardLimit").map(String::as_str),
        );
    }
    if let Some(customer) = stream.as_ref().and_then(|x| x.customer.as_deref()) {
        account["customer"] = json!(clip(customer, 64));
    }
    // The site's owner signs in here with the password of the old panel.
    let shut_out = stream.as_ref().is_some_and(|x| x.signs_in == Some(false));
    match m.password.as_deref().and_then(bcrypt_hash) {
        Some(_) if shut_out => s.warn(
            "password-not-kept",
            "the panel user of this site is suspended at the source and could not sign in; the account arrives without a password, so nobody signs in until one is set",
            None,
        ),
        Some(kept) => {
            account["authString"] = json!(kept);
            account["passwordResetRequired"] = json!(false);
        }
        None => s.warn(            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        ),
    }

    let (databases, db_map) = build_databases(s);
    let (db_users, remote) = match &stream {
        Some(x) => {
            s.grants = Some(x.grants.clone());
            s.db_auth = Some(db_auth(&m));
            build_db_users(s, &db_map)
        }
        None => backup_db_users(s, &m, &db_map),
    };

    // Each record belongs to the zone of the longest domain it falls under.
    let mut zones: BTreeMap<String, Vec<xpanel_os::types::RecordInput>> = BTreeMap::new();
    let mut records = stream.as_ref().map_or_else(Vec::new, |x| x.records.clone());
    if records.is_empty() {
        let described = m.records.iter().cloned();
        records.extend(
            described.map(|(kind, name, content, prio)| (kind, name, content, prio, 0, false)),
        );
    }
    // A zone here has an SOA record of its own.
    records.retain(|r| !r.0.eq_ignore_ascii_case("SOA"));
    for (kind, name, content, priority, _, off) in &records {
        let name = name.trim();
        if *off {
            s.warn(
                "dns-record-skipped",
                format!(
                    "{} {} is switched off at the source and is not imported",
                    clip(name, 100),
                    clip(kind, 10)
                ),
                None,
            );
            continue;
        }
        let fqdn = name.trim_end_matches('.').to_ascii_lowercase();
        let zone = own
            .iter()
            .filter(|d| fqdn == **d || fqdn.ends_with(&format!(".{d}")))
            .max_by_key(|d| d.len());
        let Some(zone) = zone else {
            s.warn(
                "zone-skipped",
                format!("zone {} is not a domain of this account", clip(&fqdn, 100)),
                None,
            );
            continue;
        };
        zones
            .entry(zone.clone())
            .or_default()
            .push(xpanel_os::types::RecordInput {
                zone: zone.clone(),
                name: format!("{fqdn}."),
                record_type: kind.to_ascii_uppercase(),
                // The records of one name and type share one time here.
                ttl: records
                    .iter()
                    .filter(|r| (&r.0, r.1.trim()) == (kind, name) && r.4 > 0 && !r.5)
                    .map(|r| r.4)
                    .min()
                    .unwrap_or(3600),
                // Its DKIM tool puts each string of a value on a line of its own.
                content: content.trim().replace(['\n', '\r', '\t'], " "),
                priority: *priority,
            });
    }
    let zones: Vec<Value> = zones
        .into_iter()
        .map(|(zone, records)| zone_from_records(s, &zone, records))
        .collect();

    let streamed = stream.iter().flat_map(|x| &x.emails);
    let emails: Vec<(&String, &Option<String>)> = (m.emails.iter().map(|(e, p)| (e, p)))
        .chain(streamed.map(|e| (&e.email, &e.password)))
        .collect();
    for (email, password) in &emails {
        let Some((local, domain)) = mailbox_address(s, &own, email) else {
            continue;
        };
        s.mail_passwd
            .entry(domain.clone())
            .or_default()
            .push(local.clone());
        if let Some(h) = password.as_deref().and_then(mail_hash) {
            s.mail_shadow.entry(domain).or_default().insert(local, h);
        }
    }
    if !emails.is_empty() {
        s.warn(
            "mail-quota-unknown",
            "the backup holds no mailbox quotas; the imported mailboxes have no quota",
            None,
        );
    }
    let mut mailboxes = build_mailboxes(s, &own);
    super::filters::add(s, &own);
    let streamed = stream.is_some();
    let (ftp_accounts, mail) = match &stream {
        Some(x) => {
            // A job names its files below the old home, which is not the new user's name.
            let new_home = s.new_home();
            let cron = rehome(&x.cron, &s.old_homes, &new_home);
            s.cron = Some(cron.unwrap_or_else(|| x.cron.clone()));
            let ftp = ftp_accounts(s, &m, &own, &mut mailboxes, x);
            let mail = mail_routing(s, &own, &mailboxes, &x.forwardings);
            name_other_forwards(s, x);
            name_the_rest(s, x);
            (ftp, mail)
        }
        None => {
            // What this backup could have held and has no place for; a kind the site cannot
            // have (mail of child domains without one, grants without a database) is not named.
            // Each dump says itself what it was made without.
            let lacks = match (m.children.is_empty(), databases.is_empty()) {
                (true, true) => {
                    "this CyberPanel backup holds no forwarders, FTP accounts or cron jobs and not the site's suspension; recreate them after the import, or transfer the site from its server over SSH"
                }
                (false, true) => {
                    "this CyberPanel backup holds no forwarders, FTP accounts, cron jobs or mailboxes of child domains and not the site's suspension; recreate them after the import, or transfer the site from its server over SSH"
                }
                (true, false) => {
                    "this CyberPanel backup holds no forwarders, FTP accounts, cron jobs or database grants and not the site's suspension; recreate them after the import, or transfer the site from its server over SSH"
                }
                (false, false) => {
                    "this CyberPanel backup holds no forwarders, FTP accounts, cron jobs, mailboxes of child domains or database grants and not the site's suspension; recreate them after the import, or transfer the site from its server over SSH"
                }
            };
            s.warn("not-in-backup", lacks, None);
            (Vec::new(), Vec::new())
        }
    };
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);
    let none = BTreeMap::new();
    let passwords = stream.as_ref().map_or(&none, |x| &x.passwords);
    let places = places(&domains);
    for d in domains.iter().filter(|d| d.kind != "alias") {
        if let Some(site) = sites.get(&d.name) {
            carry(&mut w, &d.name, &d.doc_root, site, &places, &|file| {
                passwords.get(file).cloned()
            })?;
        }
    }
    for d in domains.iter().filter(|d| d.kind != "alias") {
        own_rules(&mut w, &d.doc_root);
    }
    w.release_htaccess()?;
    web_logs(&mut w);
    w.dns_leftovers(
        &zones,
        &[("default._domainkey", &["TXT"], super::formats::OLD_DKIM)],
    );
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
            mail: Held::when(streamed),
            dns: Held::Read,
            ftp: Held::when(streamed),
            cron: Held::when(streamed),
            certificates: Held::Read,
            limits: Held::Read,
        },
    };
    let mut read = w.finish(planned, now_iso)?;
    if let Some(listed) = stream.and_then(|x| x.mail_domains) {
        let listed = |d: &str| listed.iter().any(|x| x.eq_ignore_ascii_case(d));
        mail_route::off_the_list(&mut read.plan, &own, listed);
    } else {
        mail_route::leave_to_dns(&mut read.plan, |_| false);
    }
    Ok(read)
}

/// Lists the logs the old web server kept in the home: their folder, or each log beside files of the
/// customer's.
fn web_logs(w: &mut Walk<'_>) {
    let (logs, others): (BTreeSet<&str>, BTreeSet<&str>) = w.below("logs").partition(|n| {
        let log = n.contains(".access_log") || n.contains(".error_log") || *n == "bwmeta";
        log && !n.contains('/')
    });
    let found: Vec<String> = match others.is_empty() {
        true => logs
            .first()
            .map(|_| "logs".to_owned())
            .into_iter()
            .collect(),
        false => logs.iter().map(|n| format!("logs/{n}")).collect(),
    };
    for path in found {
        w.s.clean(
            "file",
            &path,
            "CyberPanel's web server logs; this server keeps its own",
        );
    }
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::{Value, json};

    use super::super::formats::tests::{
        Item, codes, gz, plan_of, reads_in_any_order, staged, staged_onto, tar_of,
    };

    pub(crate) const META: &str = r#"<?xml version="1.0" ?>
<metaFile>
  <VERSION>3.0</VERSION><BUILD>22</BUILD>
  <BackupWholeDir>1</BackupWholeDir>
  <masterDomain>shop.example</masterDomain>
  <phpSelection>PHP 8.2</phpSelection>
  <externalApp>shope1234</externalApp>
  <userName>admin</userName><userPassword>$2b$12$abc</userPassword>
  <token>Basic b2xkLXBhbmVsLWtleQ==</token>
  <email>Owner@Shop.Example</email>
  <ChildDomains>
    <domain><domain>blog.shop.example</domain><phpSelection>PHP 8.1</phpSelection><path>/home/shop.example/blog</path><state>1</state></domain>
    <domain><domain>other.example</domain><phpSelection>PHP 8.2</phpSelection><path>/etc</path></domain>
  </ChildDomains>
  <Databases>
    <database><dbName>shope_wp</dbName>
      <databaseUsers><dbUser>shope_wp</dbUser><dbHost>localhost</dbHost><password>*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19</password></databaseUsers>
    </database>
  </Databases>
  <Aliases><alias>shop.net</alias></Aliases>
  <dnsrecords>
    <dnsrecord><type>A</type><name>shop.example</name><content>192.0.2.10</content><priority>0</priority></dnsrecord>
    <dnsrecord><type>MX</type><name>shop.example</name><content>mail.shop.example</content><priority>10</priority></dnsrecord>
    <dnsrecord><type>A</type><name>elsewhere.test</name><content>192.0.2.11</content><priority>0</priority></dnsrecord>
    <dnsrecord><type>TXT</type><name>default._domainkey.shop.example</name><content>v=DKIM1; k=rsa; p=MIIB</content><priority>0</priority></dnsrecord>
  </dnsrecords>
  <emails>
    <emailAccount><email>info@shop.example</email><password>{CRYPT}$2b$12$abc</password></emailAccount>
  </emails>
</metaFile>"#;

    #[test]
    fn reads_a_cyberpanel_backup_into_a_plan() {
        let archive = gz(&tar_of(&[
            Item::Dir("./"),
            Item::Dir("./public_html"),
            Item::File("./public_html/public_html/index.php", b"<?php echo 1;"),
            Item::File("./public_html/blog/index.html", b"blog"),
            Item::File("./public_html/logs/shop.example.access_log", b"x"),
            Item::Hardlink(
                "./public_html/blog/copy.html",
                "./public_html/blog/index.html",
            ),
            Item::File("./vmail/info/Maildir/cur/1", b"Subject: hi\n"),
            Item::File(
                "./vmail/info/sieve/cyberpanel.sieve",
                b"require \"fileinto\";\n# Tagged\nif header :contains \"Subject\" \"[lab]\" { fileinto \"INBOX.Filtered\"; }\n",
            ),
            Item::Symlink("./vmail/info/sieve/.dovecot.sieve", "cyberpanel.sieve"),
            Item::File("./vmail/info/sieve/.dovecot.svbin", b"x"),
            Item::File("./vmail/info/notes", b"x"),
            Item::File(
                "./shope_wp.sql",
                b"-- MariaDB dump 10.19  Distrib 10.11.20-MariaDB\nCREATE TABLE t (id int);\n",
            ),
            Item::File("./shope_wp.backup.json", b"{}"),
            Item::File("./vhost.conf", b"x"),
            Item::File("./meta.xml", META.as_bytes()),
        ]));
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        // The owner's key to the old panel's API is in the description and nowhere in the plan.
        assert!(META.contains("b2xkLXBhbmVsLWtleQ"));
        for part in [plan.to_string(), format!("{:?}", read.unmapped)] {
            assert!(!part.contains("b2xkLXBhbmVsLWtleQ"));
        }
        assert_eq!(plan["format"], "cyberpanel");
        assert_eq!(plan["sourceUsername"], "shope1234");
        assert_eq!(plan["account"]["primaryDomain"], "shop.example");
        assert_eq!(plan["account"]["contactEmail"], "owner@shop.example");
        let d = plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "public_html");
        assert_eq!(d[0]["phpVersion"], "8.2");
        let blog = d.iter().find(|x| x["name"] == "blog.shop.example").unwrap();
        assert_eq!(
            (blog["kind"].as_str(), blog["docRoot"].as_str()),
            (Some("subdomain"), Some("blog"))
        );
        let other = d.iter().find(|x| x["name"] == "other.example").unwrap();
        assert_eq!(other["docRoot"], "other.example");
        let alias = d.iter().find(|x| x["name"] == "shop.net").unwrap();
        assert_eq!(
            (alias["kind"].as_str(), alias["parent"].as_str()),
            (Some("alias"), Some("shop.example"))
        );
        assert_eq!(plan["databases"][0]["name"], "shope_wp");
        assert_eq!(
            plan["dbUsers"][0]["authString"],
            "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19"
        );
        let mb = &plan["mailboxes"][0];
        assert_eq!(mb["address"], "info@shop.example");
        assert_eq!(mb["hasMaildir"], true);
        assert_eq!(mb["passwordResetRequired"], true);
        assert!(
            plan["warnings"]
                .to_string()
                .contains("set a new one for each: info@shop.example")
        );
        let zone = &plan["dnsZones"][0];
        assert_eq!(zone["zone"], "shop.example");
        assert_eq!(zone["records"].as_array().unwrap().len(), 3);
        assert_eq!(plan["home"]["files"], 5);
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
                ("file".to_owned(), "logs".to_owned()),
                (
                    "dns-record".to_owned(),
                    "default._domainkey.shop.example TXT".to_owned()
                )
            ]
        );

        let c = codes(plan);
        for code in [
            "docroot-outside-home",
            "zone-skipped",
            "mail-not-carried",
            "password-not-kept",
            "mail-quota-unknown",
            "not-in-backup",
            "grants-not-in-backup",
            "database-objects-not-dumped",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
        // The users that get every privilege for want of grants are named.
        assert!(privileges(&plan["dbUsers"][0]).contains(&"DROP"));
        assert!(message(plan, "grants-not-in-backup").contains(": shope_wp get all privileges"));
        assert!(
            message(plan, "not-in-backup")
                .contains("cron jobs, mailboxes of child domains or database grants and not")
        );
        // The panel's dump command passes neither --routines nor --events.
        assert_eq!(
            message(plan, "database-objects-not-dumped"),
            "shope_wp: the source dumped it without its functions, procedures and events; if it had any, create them again here"
        );
        let filter = &plan["mailFilters"][0];
        assert_eq!(filter["mailbox"], "info@shop.example");
        assert_eq!(
            (&filter["name"], &filter["rule"]["enabled"]),
            (&json!("Tagged"), &json!(true))
        );
        assert_eq!(
            filter["rule"]["actions"],
            json!([{ "type": "fileinto", "target": "Filtered" }])
        );
    }

    #[test]
    fn the_script_that_runs_is_known_by_the_link_beside_the_scripts_too() {
        let read = plan_of(&gz(&tar_of(&[
            Item::Dir("./public_html"),
            Item::File("./public_html/public_html/index.php", b"<?php echo 1;"),
            Item::Symlink("./vmail/info/.dovecot.sieve", "sieve/answer.sieve"),
            Item::File("./vmail/info/.dovecot.svbin", b"x"),
            Item::File(
                "./vmail/info/sieve/answer.sieve",
                b"require [\"fileinto\", \"vacation\"];\n# Tagged\nif header :contains \"Subject\" \"[lab]\" { fileinto \"INBOX.Filtered\"; }\nvacation :days 1 :subject \"Out\" \"Back soon\";\n",
            ),
            Item::File("./meta.xml", META.as_bytes()),
        ])))
        .unwrap();
        let plan = &read.plan;
        assert_eq!(plan["autoresponders"][0]["address"], "info@shop.example");
        assert_eq!(plan["autoresponders"][0]["enabled"], true);
        assert_eq!(plan["mailFilters"][0]["rule"]["enabled"], true);
        assert!(!codes(plan).contains(&"mail-not-carried".to_owned()));
    }

    #[test]
    fn an_older_cyberpanel_layout_is_refused() {
        let meta = META.replace("<BackupWholeDir>1</BackupWholeDir>", "");
        let archive = gz(&tar_of(&[Item::File("./meta.xml", meta.as_bytes())]));
        assert!(
            plan_of(&archive)
                .unwrap_err()
                .message
                .contains("before 2.4")
        );
        let archive = gz(&tar_of(&[Item::File(
            "./meta.xml",
            b"<!DOCTYPE x [<!ENTITY a 'b'>]><metaFile/>",
        )]));
        assert!(plan_of(&archive).is_err());
        // A description that cannot be read is refused without a word of what it holds.
        let broken = META.replace("</metaFile>", "");
        let refused = plan_of(&gz(&tar_of(&[Item::File("./meta.xml", broken.as_bytes())])));
        let said = refused.unwrap_err().message;
        assert!(said.starts_with("meta.xml is not readable: "), "{said}");
        assert!(
            !said.contains("b2xkLXBhbmVsLWtleQ") && !said.contains("$2b$"),
            "{said}"
        );
    }

    #[test]
    fn a_backup_names_only_the_kinds_its_site_could_have_had() {
        // No child domain and no database: nothing is said of their mail, grants or routines.
        let start = META.find("<ChildDomains>").unwrap();
        let end = META.find("<Aliases>").unwrap();
        let plain = format!("{}{}", &META[..start], &META[end..]);
        let archive = gz(&tar_of(&[Item::File("./meta.xml", plain.as_bytes())]));
        let plan = plan_of(&archive).unwrap().plan;
        assert_eq!(
            message(&plan, "not-in-backup"),
            "this CyberPanel backup holds no forwarders, FTP accounts or cron jobs and not the site's suspension; recreate them after the import, or transfer the site from its server over SSH"
        );
        assert!(!codes(&plan).contains(&"grants-not-in-backup".to_owned()));
    }

    #[test]
    fn a_live_site_names_its_package_and_limits_and_a_disk_limit_only_where_it_held() {
        let account = |package: Value| {
            let records = json!({ "package": package }).to_string();
            let stream = gz(&tar_of(&[
                Item::File("./stream.json", records.as_bytes()),
                Item::File("./meta.xml", META.as_bytes()),
            ]));
            let plan = plan_of(&stream).unwrap().plan;
            (plan["account"].clone(), codes(&plan))
        };
        let mut package = json!({
            "packageName": "small_sites", "diskSpace": "500", "enforceDiskLimits": "1",
            "bandwidth": "10240", "emailAccounts": "3", "dataBases": "0", "ftpAccounts": "2",
            "allowedDomains": "4", "allowFullDomain": "1",
            "memoryLimitMB": "1536", "cpuCores": "2", "procHardLimit": "500",
        });
        let (acc, notices) = account(package.clone());
        assert_eq!(
            acc["resources"],
            json!({ "cpuPercent": 200, "memoryMb": 1536, "maxProcesses": 500 })
        );
        assert_eq!(acc["sourcePlan"], "small_sites");
        assert_eq!(acc["diskQuotaMb"], 500);
        assert_eq!(acc["bandwidthMbMonth"], 10240);
        // CyberPanel writes 0 for no limit.
        assert_eq!(
            acc["caps"],
            json!({
                "mailboxes": 3, "databases": "unlimited", "ftpAccounts": 2,
                "subdomains": 4, "addonDomains": 4,
            })
        );
        assert!(!notices.contains(&"disk-limit-not-enforced".to_owned()));

        package["enforceDiskLimits"] = json!("0");
        package["allowFullDomain"] = json!("0");
        let (acc, notices) = account(package);
        assert_eq!(acc["diskQuotaMb"], "unlimited");
        assert_eq!(acc["caps"]["addonDomains"], 0);
        assert!(notices.contains(&"disk-limit-not-enforced".to_owned()));
    }

    #[test]
    fn a_cyberpanel_site_is_what_its_web_server_serves() {
        let main = b"docRoot $VH_ROOT/public_html/web\n\
            extprocessor shope1234 {\n  type lsapi\n  maxConns 10\n  path /usr/local/lsws/lsphp83/bin/lsphp\n}\n\
            phpIniOverride {\nphp_value memory_limit \"300M\"\n}\n\
            rewrite {\n  enable 1\n  rules <<<END_rules\nRewriteRule ^/go$ /there [R=302,L]\n  END_rules\n}\n";
        let blog = b"docRoot /home/shop.example/blog\nrealm Staff {\n  userDB {\n    location /usr/local/lsws/conf/staff\n  }\n}\n\
            context / {\n  realm Staff\n  authName Staff only\n}\n\
            extprocessor app {\n  type proxy\n  address 127.0.0.1:3000\n}\n";
        let records = json!({
            "addresses": ["192.0.2.9"],
            "passwords": { "/usr/local/lsws/conf/staff": "ann:abJnggxhB/yWI\n" },
        });
        let stream = gz(&tar_of(&[
            Item::File("./stream.json", records.to_string().as_bytes()),
            Item::File("./vhost.conf", main),
            Item::File("./blog.shop.example.vhost.conf", blog),
            Item::File("./shope_wp.sql.gz", &gz(b"CREATE TABLE t (id int);\n")),
            Item::File("./meta.xml", META.as_bytes()),
            Item::File("public_html/public_html/web/index.php", b"<?php"),
            Item::File("public_html/blog/index.html", b"blog"),
        ]));
        reads_in_any_order(&stream, &["public_html", "vmail", "child-vmail"]);
        let (read, files) = staged(&stream);
        let plan = &read.plan;
        let domains = plan["domains"].as_array().unwrap();
        let named = |name: &str| domains.iter().find(|d| d["name"] == name).unwrap();
        assert_eq!(named("shop.example")["docRoot"], "public_html/web");
        assert_eq!(named("shop.example")["phpVersion"], "8.3");
        assert_eq!(named("shop.example")["phpWorkers"], 10);
        assert_eq!(named("blog.shop.example")["phpVersion"], "8.1");
        assert_eq!(plan["account"]["sourceIps"], json!(["192.0.2.9"]));
        let text = |path: &str| String::from_utf8(files[path].clone()).unwrap();
        assert!(text("public_html/web/.htaccess").contains("RewriteRule ^/?go$ /there [R=302,L]"));
        assert!(text("blog/.htaccess").contains("AuthName \"Staff only\""));
        assert_eq!(text(".htpasswds/blog/passwd"), "ann:abJnggxhB/yWI\n");
        let left = message(plan, "web-config-not-imported");
        assert!(left.contains("blog.shop.example") && left.contains("127.0.0.1:3000"));
    }

    #[test]
    fn the_stream_of_a_live_site_reads_as_the_backup_it_mirrors() {
        let sql = b"CREATE TABLE t (id int);\n";
        let packed_sql = gz(sql);
        let backup = gz(&tar_of(&[
            Item::Dir("./"),
            Item::Dir("./public_html"),
            Item::File("./public_html/public_html/index.php", b"<?php echo 1;"),
            Item::File("./public_html/blog/index.html", b"blog"),
            Item::File("./vmail/info/Maildir/cur/1", b"Subject: hi\n"),
            Item::File("./shope_wp.sql", sql),
            Item::File("./vhost.conf", b"x"),
            Item::File("./meta.xml", META.as_bytes()),
        ]));
        // The server grants the one user what a backup assumes: all privileges on its database.
        let records = json!({
            "grants": "GRANT USAGE ON *.* TO `shope_wp`@`localhost` IDENTIFIED BY PASSWORD '*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19';\nGRANT ALL PRIVILEGES ON `shope\\_wp`.* TO `shope_wp`@`localhost`;\n",
        });
        // The panel's records first, in no order of their own, then the two folders as tar
        // reads them from the disk; the panel's own top folders are left on the source.
        let stream = gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./blog.shop.example.vhost.conf", b"x"),
            Item::File("./shope_wp.backup.json", b"{}"),
            Item::File("./shope_wp.sql.gz", &packed_sql),
            Item::File("./stream.json", records.to_string().as_bytes()),
            Item::File("./vhost.conf", b"x"),
            Item::File("./meta.xml", META.as_bytes()),
            Item::Dir("public_html"),
            Item::Dir("public_html/public_html"),
            Item::File("public_html/public_html/index.php", b"<?php echo 1;"),
            Item::Dir("public_html/blog"),
            Item::File("public_html/blog/index.html", b"blog"),
            Item::Dir("vmail"),
            Item::Dir("vmail/info"),
            Item::Dir("vmail/info/Maildir"),
            Item::Dir("vmail/info/Maildir/cur"),
            Item::File("vmail/info/Maildir/cur/1", b"Subject: hi\n"),
        ]));
        let (from_backup, packed) = staged(&backup);
        let (from_stream, streamed) = staged(&stream);
        assert_eq!(from_stream.plan["format"], "cyberpanel");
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
        assert!(!codes(&from_stream.plan).contains(&"unsupported-item".to_owned()));
        for (path, bytes) in &packed {
            assert_eq!(streamed.get(path), Some(bytes), "{path}");
        }
        assert_eq!(streamed["mail/shop.example/info/cur/1"], b"Subject: hi\n");
    }

    /// A bcrypt hash in shape only.
    const BCRYPT: &str = "$2b$12$abcdefghijklmnopqrstuvABCDEFGHIJKLMNOPQRSTUVWXYZ01234";
    const NATIVE: &str = "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19";

    /// The description of a site whose owner's password is one this server keeps, with the
    /// accounts the panel finds granted on its database.
    fn live_meta() -> String {
        let users = format!(
            "<databaseUsers><dbUser>shope_wp</dbUser><dbHost>203.0.113.7</dbHost><password>{NATIVE}</password></databaseUsers>\
             <databaseUsers><dbUser>shope_ro</dbUser><dbHost>localhost</dbHost><password>{NATIVE}</password></databaseUsers>\
             </database>"
        );
        META.replace(
            "$2b$12$abc</userPassword>",
            &format!("{BCRYPT}</userPassword>"),
        )
        .replace("</database>", &users)
    }

    /// What a database user may do on its first database.
    fn privileges(user: &Value) -> Vec<&str> {
        let list = user["grants"][0]["privileges"].as_array().unwrap();
        list.iter().map(|p| p.as_str().unwrap()).collect()
    }

    fn message(plan: &Value, code: &str) -> String {
        let w = plan["warnings"].as_array().unwrap();
        let w = w.iter().find(|w| w["code"] == code);
        w.unwrap_or_else(|| panic!("{code} in {:?}", codes(plan)))["message"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_stream_brings_what_a_backup_has_no_place_for() {
        let sha = format!("$6$salt${}", "f".repeat(86));
        let grants = format!(
            "GRANT USAGE ON *.* TO `shope_wp`@`203.0.113.7` IDENTIFIED BY PASSWORD '{NATIVE}';\n\
             GRANT ALL PRIVILEGES ON `shope\\_wp`.* TO `shope_wp`@`203.0.113.7`;\n\
             GRANT USAGE ON *.* TO `shope_wp`@`localhost` IDENTIFIED BY PASSWORD '{NATIVE}';\n\
             GRANT ALL PRIVILEGES ON `shope\\_wp`.* TO `shope_wp`@`localhost`;\n\
             GRANT USAGE ON *.* TO `shope_ro`@`localhost` IDENTIFIED BY PASSWORD '{NATIVE}';\n\
             GRANT SELECT ON `shope\\_wp`.* TO `shope_ro`@`localhost`;\n"
        );
        let records = json!({
            "suspended": true,
            "cron": "*/15 * * * * /usr/bin/php /home/shop.example/public_html/cron.php\n",
            "ftp": [
                { "user": "admin_uploads", "dir": "/home/shop.example/public_html/uploads", "password": sha, "active": true },
                { "user": "admin_etc", "dir": "/etc", "password": sha, "active": true },
                { "user": "admin_old", "dir": "/home/shop.example", "password": sha, "active": false },
            ],
            "forwardings": [
                ["info@shop.example", "info@shop.example"],
                ["info@shop.example", "someone@elsewhere.test"],
                ["sales@shop.example", "info@shop.example"],
                ["team@blog.shop.example", "someone@elsewhere.test"],
                ["@shop.example", "info@shop.example"],
                ["x@elsewhere.test", "info@shop.example"],
            ],
            "pipes": ["robot@shop.example"],
            "patterns": ["^order-.*@ (shop.example)"],
            "emails": [{ "email": "team@blog.shop.example", "password": format!("{{CRYPT}}{sha}") },
                { "email": "old@blog.shop.example", "password": "{CRYPT}$1$abcdefgh$0123456789012345678901" }],
            "grants": grants,
        });
        let meta = live_meta();
        let stream = gz(&tar_of(&[
            Item::Dir("./"),
            Item::File(
                "./shope_wp.sql.gz",
                &gz(b"-- MariaDB dump 10.19\n-- Dumping events for database 'shope_wp'\n-- Dumping routines for database 'shope_wp'\n"),
            ),
            Item::File("./stream.json", records.to_string().as_bytes()),
            Item::File("./meta.xml", meta.as_bytes()),
            Item::Dir("public_html"),
            Item::File("public_html/public_html/index.php", b"<?php echo 1;"),
            Item::Dir("vmail"),
            Item::File("vmail/info/Maildir/cur/1", b"Subject: hi\n"),
            Item::Dir("child-vmail"),
            Item::Dir("child-vmail/blog.shop.example"),
            Item::Dir("child-vmail/blog.shop.example/team"),
            Item::File(
                "child-vmail/blog.shop.example/team/Maildir/cur/2",
                b"Subject: team\n",
            ),
            Item::File(
                "child-vmail/blog.shop.example/team/sieve/.dovecot.sieve",
                b"vacation :days 2 :subject \"Out\" \"Back soon\";",
            ),
            Item::File(
                "child-vmail/elsewhere.test/x/Maildir/cur/3",
                b"Subject: not ours\n",
            ),
        ]));
        let (read, stored) = staged(&stream);
        let plan = &read.plan;
        let c = codes(plan);

        // The owner signs in with the password of the old panel.
        assert_eq!(
            plan["account"]["authString"],
            format!("{{BLF-CRYPT}}{BCRYPT}")
        );
        assert_eq!(plan["account"]["passwordResetRequired"], false);

        // Each database user has what the server grants it, from where it is granted.
        let user = |name: &str| {
            let users = plan["dbUsers"].as_array().unwrap();
            users
                .iter()
                .find(|u| u["sourceName"] == name)
                .unwrap()
                .clone()
        };
        assert!(privileges(&user("shope_wp")).contains(&"DROP"));
        assert_eq!(
            user("shope_wp")["hosts"],
            json!(["203.0.113.7", "localhost"])
        );
        assert_eq!(privileges(&user("shope_ro")), ["SELECT"]);
        assert_eq!(user("shope_ro")["grants"][0]["database"], "shope_wp");
        assert_eq!(user("shope_ro")["authString"], NATIVE);
        // `shope_ro` signs in from the source itself only, and the account's list is for every user.
        assert_eq!(plan["remoteDbHosts"], json!([]));
        assert!(
            message(plan, "remote-mysql-hosts")
                .starts_with("remote MySQL access is not imported: 203.0.113.7 (shope_wp); ")
        );

        // The mailbox of a child domain comes with its password and its mail.
        let boxes = plan["mailboxes"].as_array().unwrap();
        // An MD5-crypt password still opens a mailbox.
        let old = boxes
            .iter()
            .find(|m| m["address"] == "old@blog.shop.example")
            .unwrap();
        assert_eq!(
            old["authString"],
            "{MD5-CRYPT}$1$abcdefgh$0123456789012345678901"
        );
        let team = boxes
            .iter()
            .find(|m| m["address"] == "team@blog.shop.example")
            .unwrap();
        assert_eq!(team["hasMaildir"], true);
        assert_eq!(team["passwordResetRequired"], false);
        assert_eq!(
            stored["mail/blog.shop.example/team/cur/2"],
            b"Subject: team\n"
        );
        assert!(!stored.keys().any(|k| k.contains("elsewhere.test")));
        let reply = &plan["autoresponders"][0];
        assert_eq!(reply["address"], "team@blog.shop.example");
        assert_eq!(
            (&reply["enabled"], &reply["subject"]),
            (&json!(true), &json!("Out"))
        );

        // One FTP account moves; the two that cannot are named with the reason.
        assert_eq!(
            plan["ftpAccounts"],
            json!([{
                "login": "uploads@shop.example", "sourceLogin": "admin_uploads", "ftpLogin": "admin_uploads",
                "ftpDir": "public_html/uploads", "passwordResetRequired": false, "authString": format!("{{SHA512-CRYPT}}{sha}"),
            }])
        );
        assert!(!c.iter().any(|c| c == "ftp-account-renamed"));
        assert_eq!(c.iter().filter(|c| *c == "ftp-account-skipped").count(), 2);

        // A row from a mailbox to itself is the copy it keeps; `@domain` is the catch-all.
        assert_eq!(
            plan["mail"],
            json!([
                { "domain": "blog.shop.example", "defaultAddress": { "kind": "reject" },
                  "forwarders": [{ "local": "team", "to": ["someone@elsewhere.test"] }] },
                { "domain": "shop.example",
                  "defaultAddress": { "kind": "forward", "to": ["info@shop.example"] },
                  "forwarders": [
                      { "local": "info", "to": ["someone@elsewhere.test"] },
                      { "local": "sales", "to": ["info@shop.example"] },
                  ] },
            ])
        );
        assert!(
            message(plan, "forwarder-keeps-copy").starts_with("team@blog.shop.example forward")
        );
        assert!(
            message(plan, "forwarder-unsafe").starts_with("robot@shop.example delivers to a pipe")
        );

        // CyberPanel switches the site off with its child domains; the account keeps its mail.
        let off = |plan: &Value| -> Vec<String> {
            let domains = plan["domains"].as_array().unwrap().iter();
            domains
                .filter(|d| d["suspended"] == true)
                .map(|d| d["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            off(plan),
            ["shop.example", "other.example", "blog.shop.example"]
        );
        assert_eq!(plan["account"]["suspended"], false);
        assert!(message(plan, "site-suspended").contains("arrive suspended"));
        // A child domain can be off alone, which every backup says.
        let child_off = META.replace("<state>1</state>", "<state>0</state>");
        assert_ne!(child_off, META);
        let alone = plan_of(&gz(&tar_of(&[
            Item::File("./meta.xml", child_off.as_bytes()),
            Item::File("./vhost.conf", b"x"),
        ])))
        .unwrap()
        .plan;
        assert_eq!(off(&alone), ["blog.shop.example"]);

        // A job names its files in the new home.
        assert_eq!(
            plan["cronJobs"][0]["command"],
            "/usr/bin/php /home/shope1234/public_html/cron.php"
        );
        for code in [
            "site-suspended",
            "cron-paused",
            "forwarder-skipped",
            "mail-not-carried",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
        for code in [
            "not-in-backup",
            "grants-not-in-backup",
            "database-objects-not-dumped",
        ] {
            assert!(!c.contains(&code.to_owned()), "{code} in {c:?}");
        }
        // The one password still to set is the mailbox's, whose hash is not one kept here.
        assert!(
            !plan["warnings"]
                .to_string()
                .contains("the account password is not imported")
        );
    }

    #[test]
    fn a_stream_says_who_stands_above_the_site_and_where_its_mail_goes() {
        let read = |more: Value| {
            let mut records = json!({
                "addresses": ["203.0.113.5", "192.0.2.10"],
                "mail_domains": ["shop.example"],
                "records": [
                    ["SOA", "other.example", "ns1.host.example hostmaster.host.example 1 10800 3600 604800 3600", 0, 60, false],
                    ["MX", "other.example", "mx.elsewhere.test", 10, 60, false],
                    ["MX", "shop.example", "mx.elsewhere.test", 10, 60, false],
                    ["MX", "blog.shop.example", "mail.blog.shop.example", 10, 60, false],
                    ["A", "mail.blog.shop.example", "192.0.2.10", 0, 60, false],
                ],
            });
            let more = more.as_object().unwrap().clone();
            records.as_object_mut().unwrap().extend(more);
            plan_of(&gz(&tar_of(&[
                Item::File("./stream.json", records.to_string().as_bytes()),
                Item::File("./meta.xml", live_meta().as_bytes()),
            ])))
            .unwrap()
            .plan
        };
        let plan = read(json!({ "owner": "agency", "customer": "ann", "signs_in": true }));
        assert_eq!(plan["account"]["owner"], "agency");
        assert_eq!(plan["account"]["customer"], "ann");
        assert_eq!(plan["account"]["passwordResetRequired"], false);
        // The mail server takes no mail for the one, and the other has it on this server.
        assert_eq!(
            plan["mailRoutes"],
            json!([{ "domain": "other.example", "mode": "remote" }])
        );
        assert!(!codes(&plan).contains(&"dns-record-skipped".to_owned()));

        // Nobody above it, and a panel user who was not let in.
        let plan = read(json!({ "signs_in": false }));
        assert_eq!(plan["account"]["owner"], Value::Null);
        assert_eq!(plan["account"]["passwordResetRequired"], true);
        assert!(message(&plan, "password-not-kept").contains("suspended at the source"));
    }

    #[test]
    fn a_suspended_site_keeps_its_own_rules_and_not_the_ones_of_the_suspension() {
        let own = "docRoot $VH_ROOT/public_html\nrewrite  {\n  enable 1\n  rules <<<END_rules\n\
                   # its own\nRewriteRule ^/go$ /there [R=302,L]\n  END_rules\n}\nindex {\n  indexFiles a.html\n}\n";
        let added = "# Website Suspension Configuration\nrewrite {\n  enable 1\n  rules <<<END_rules\n\
                     RewriteRule ^ /cyberpanel_suspension_page.html [L]\nEND_rules\n}\n\
                     # End Website Suspension Configuration\n";
        let (before, rest) = own.split_at(own.find("rewrite").unwrap());
        let (rules, after) = rest.split_at(rest.find("index").unwrap());
        let hidden: String = rules.lines().map(|l| format!("#{l}\n")).collect();
        for (start, end) in [
            ("# Commented out during suspension\n", ""),
            (
                "# CyberPanel original rewrite during suspension\n",
                "# End CyberPanel original rewrite during suspension\n",
            ),
        ] {
            let suspended = format!("{added}{before}{start}{hidden}{end}{after}");
            let left = super::unsuspended(&suspended);
            assert_eq!(left.replace(end.trim_end(), "").replace("\n\n", "\n"), own);
        }
        assert_eq!(super::unsuspended(own), own);
    }

    #[test]
    fn the_rules_of_an_outer_folder_do_not_count_for_a_site_inside_it() {
        let blog = b"docRoot /home/shop.example/public_html/in/blog\n";
        let (_, files) = staged(&gz(&tar_of(&[
            Item::File("./stream.json", b"{}"),
            Item::File("./vhost.conf", b"docRoot $VH_ROOT/public_html\n"),
            Item::File("./blog.shop.example.vhost.conf", blog),
            Item::File("./meta.xml", META.as_bytes()),
            Item::File(
                "public_html/public_html/.htaccess",
                b"RewriteEngine On\nRewriteRule ^ https://shop.example/ [R=301,L]\n",
            ),
            Item::File(
                "public_html/public_html/in/blog/.htaccess",
                b"Options -Indexes\n",
            ),
        ])));
        let text = |path: &str| String::from_utf8(files[path].clone()).unwrap();
        assert_eq!(
            text("public_html/in/blog/.htaccess"),
            format!("{OWN_REWRITES}Options -Indexes\n")
        );
        assert!(!text("public_html/.htaccess").contains("IfModule"));
        assert!(!files.contains_key("public_html/in/.htaccess"));
    }

    /// The block that ends the rewrites of an outer folder.
    const OWN_REWRITES: &str = "# BEGIN xPanel site-rules\n<IfModule mod_rewrite.c>\n\
        RewriteEngine On\n</IfModule>\n# END xPanel site-rules\n";

    #[test]
    fn a_sync_with_one_file_of_the_pair_gives_a_site_inside_another_its_own_rules() {
        let outer: &[u8] = b"RewriteEngine On\nRewriteRule ^ https://shop.example/ [R=301,L]\n";
        let inner = "Options -Indexes\n";
        let (outer_path, inner_path) = ("public_html/.htaccess", "public_html/in/blog/.htaccess");
        // The files that lie here, and the ones the sync brings.
        let synced = |here: &[(&str, &[u8])], sent: &[(&str, &[u8])]| {
            let home = crate::test_dir::TestDir::new("xpanel-sync-home");
            for (path, text) in here {
                std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
                std::fs::write(home.join(path), text).unwrap();
            }
            let sent: Vec<(String, &[u8])> = sent
                .iter()
                .map(|(path, text)| (format!("public_html/{path}"), *text))
                .collect();
            let blog = b"docRoot /home/shop.example/public_html/in/blog\n";
            let mut items = vec![
                Item::File("./stream.json", b"{}"),
                Item::File("./vhost.conf", b"docRoot $VH_ROOT/public_html\n"),
                Item::File("./blog.shop.example.vhost.conf", blog),
                Item::File("./meta.xml", META.as_bytes()),
            ];
            items.extend(sent.iter().map(|(path, text)| Item::File(path, text)));
            staged_onto(&home, &gz(&tar_of(&items)))
        };
        let own = format!("{OWN_REWRITES}{inner}").into_bytes();
        // Only the inner file changed.
        let files = synced(&[(outer_path, outer)], &[(inner_path, inner.as_bytes())]);
        assert_eq!(files[inner_path], own);
        assert!(!files.contains_key(outer_path));
        // The outer file has its first rules, and the inner one lies here or nowhere.
        let files = synced(&[(inner_path, inner.as_bytes())], &[(outer_path, outer)]);
        assert_eq!(files[inner_path], own);
        let files = synced(&[], &[(outer_path, outer)]);
        assert_eq!(files[inner_path], OWN_REWRITES.as_bytes());
        // Nothing to add, and rules that went.
        let files = synced(&[(inner_path, &own)], &[(outer_path, outer)]);
        assert!(!files.contains_key(inner_path));
        let files = synced(&[(inner_path, &own)], &[(outer_path, b"# none\n")]);
        assert_eq!(files[inner_path], inner.as_bytes());
    }

    #[test]
    fn a_site_inside_a_closed_folder_asks_for_a_password_only_where_it_did() {
        let inner = |blog: &[u8]| {
            // The file of the child domain is the first of the archive.
            let (_, files) = staged(&gz(&tar_of(&[
                Item::File("./blog.shop.example.vhost.conf", blog),
                Item::File("./stream.json", b"{}"),
                Item::File("./vhost.conf", b"docRoot $VH_ROOT/public_html\n"),
                Item::File("./meta.xml", META.as_bytes()),
                Item::File(
                    "public_html/public_html/in/.htaccess",
                    b"AuthType Basic\nRequire valid-user\n",
                ),
                Item::File("public_html/public_html/in/blog/index.html", b"x"),
            ])));
            String::from_utf8(files["public_html/in/blog/.htaccess"].clone()).unwrap()
        };
        let open = "docRoot /home/shop.example/public_html/in/blog\n";
        assert_eq!(
            inner(open.as_bytes()),
            "# BEGIN xPanel site-rules\nRequire all granted\n# END xPanel site-rules\n"
        );
        let closed = format!(
            "{open}realm team {{\n  userDB  {{\n    location /home/shop.example/team\n  }}\n}}\n\
             context / {{\n  realm team\n  location $DOC_ROOT/\n}}\n"
        );
        let text = inner(closed.as_bytes());
        assert!(text.contains("Require valid-user"), "{text}");
        // For the day this folder's own protection is taken off.
        assert!(text.contains("\n# Require all granted\n"), "{text}");
    }

    #[test]
    fn a_stream_keeps_record_times_and_names_what_stays_at_the_source() {
        let records = json!({
            "records": [
                ["A", "shop.example", "192.0.2.10", 0, 300, false],
                ["A", "shop.example", "192.0.2.12", 0, 600, false],
                ["MX", "shop.example", "mail.shop.example", 10, 0, false],
                ["TXT", "off.shop.example", "gone", 0, 60, true],
                ["TXT", "_check.other.example", "\"kept\"", 0, 120, false],
                ["TXT", "_lines.other.example", "\"first \"\n\t  \"second\"", 0, 120, false],
            ],
            "forwardings": [["@shop.example", "a@elsewhere.test"], ["@shop.example", "b@elsewhere.test"]],
            "mail_elsewhere": ["old@shop.example"],
            "containers": ["shop-app"],
            "left_out": [["backup", 3_000_000], ["logs", 10]],
        });
        let plan = plan_of(&gz(&tar_of(&[
            Item::File("./stream.json", records.to_string().as_bytes()),
            Item::File(
                "./vhost.conf",
                b"docRoot $VH_ROOT/public_html\nextprocessor x {\n  type lsapi\n  path /usr/local/lsws/lsphp83/bin/lsphp\n}\n",
            ),
            Item::File("./meta.xml", META.as_bytes()),
        ])))
        .unwrap()
        .plan;
        let zones = plan["dnsZones"].as_array().unwrap();
        let zone = zones.iter().find(|z| z["zone"] == "shop.example").unwrap();
        // The zone of a child domain, which the site's description does not hold.
        let child = zones.iter().find(|z| z["zone"] == "other.example");
        assert_eq!(child.unwrap()["records"][0]["ttl"], 120);
        assert!(child.unwrap().to_string().contains("second"));
        let ttl = |kind: &str| {
            let mut all = zone["records"].as_array().unwrap().iter();
            all.find(|r| r["type"] == kind).unwrap()["ttl"].clone()
        };
        assert_eq!((ttl("A"), ttl("MX")), (json!(300), json!(3600)));
        assert!(!zone.to_string().contains("off.shop.example"));
        assert!(message(&plan, "dns-record-skipped").contains("off.shop.example TXT"));
        assert!(message(&plan, "default-address-truncated").contains("went to 2 places"));
        assert!(message(&plan, "mail-not-carried").contains("old@shop.example"));
        assert!(message(&plan, "app-not-carried").contains("shop-app"));
        let left = message(&plan, "panel-files-skipped");
        assert!(left.ends_with("backup (3 MB), logs (1 MB)"), "{left}");
        let php = message(&plan, "php-version-differs");
        assert!(
            php.contains("runs PHP 8.3") && php.contains("says 8.2"),
            "{php}"
        );
        assert_eq!(plan["domains"][0]["phpVersion"], "8.3");
    }

    #[test]
    fn a_stream_without_grants_gives_no_privilege_and_an_unreadable_one_is_refused() {
        let archive = |records: &[u8]| {
            gz(&tar_of(&[
                Item::File("./shope_wp.sql", b"CREATE TABLE t (id int);\n"),
                Item::File("./stream.json", records),
                Item::File("./meta.xml", META.as_bytes()),
            ]))
        };
        let plan = plan_of(&archive(b"{}")).unwrap().plan;
        let c = codes(&plan);
        // Records without grants give no user a privilege it may not have had.
        assert_eq!(plan["dbUsers"], json!([]));
        assert!(!c.contains(&"grants-not-in-backup".to_owned()), "{c:?}");

        let refused = plan_of(&archive(
            br#"{"ftp":[{"user":"a","password":"$6$not-shown"}]}"#,
        ));
        assert_eq!(
            refused.unwrap_err().message,
            "the stream's stream.json is not readable"
        );
    }
}
