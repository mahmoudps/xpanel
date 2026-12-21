//! Plesk subscription backups (`pleskbackup`, exported as one tar). Each level of the backed-up
//! tree has an XML description (`<migration-dump>`), and each item's files are a content
//! archive (`.tzst` since Plesk 18.0.40, `.tgz` before) the XML names by a `<cid>`: the folder
//! of the XML, the cid's `path` and its `<content-file>`. One subscription is one account here.
//!
//! Plesk publishes no schema of these documents; this reader takes only the elements below and
//! lists what it leaves in the review. A password of type `sym` is encrypted with the source
//! server's own key and can never be read here.
//!
//! One `backup_domainmail` archive holds every mailbox of a domain; a mailbox's cid names its
//! folder there as `offset`. A password-protected directory (`<pdir>`) is kept by Plesk in its
//! own web server configuration, with the users in `backup_pd`; here it becomes Directory
//! Privacy: the block in the folder's `.htaccess` and the users below `~/.htpasswds`.
//!
//! A stream from a live server holds a backup made without content (`pleskbackup -c`) and, in
//! place of the content archives, the folders themselves: `home/` is the subscription's folder,
//! `mail/<domain>/` a domain's mail folder with `<mailbox>/Maildir`, and
//! `databases/<database>.sql.gz` a dump.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use roxmltree::{Document, Node};
use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Walk, account_json, add_domain, crypt_hash, db_user, forwarders_json,
    home_rel, join, name_account, parent_of, password_notices, php_of, under, unpacked,
    zone_from_records,
};
use super::{
    Kind, Planned, ReadResult, build_databases, build_mailboxes, clip, invalid, is_address,
};

#[derive(Debug, Clone)]
enum Content {
    Home,
    Dump(String),
    /// A domain's mail: the mailbox of each folder of the archive; `""` is the archive itself.
    Mailbox(String, BTreeMap<String, String>),
    /// The users of a site's protected directories.
    Protected(String),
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
    autoreply: bool,
}

/// A password-protected directory of a site, below its document root.
struct Pdir {
    dir: String,
    title: String,
    users: Vec<String>,
}

type Records = Vec<(String, String, String, Option<String>)>;

/// The users of a database: each login with its password hash.
type DbUsers = Vec<(String, Option<String>)>;

#[derive(Default)]
struct Site {
    name: String,
    www_root: Option<String>,
    php: Option<String>,
    records: Records,
    certs: Vec<(String, Option<String>, Option<String>)>,
    mail: Vec<MailUser>,
    catch_all: Option<String>,
    protected: Vec<Pdir>,
}

#[derive(Default)]
struct Subscription {
    site: Site,
    sysuser: Option<String>,
    ip: Option<String>,
    aliases: Vec<(String, Records)>,
    sites: Vec<Site>,
    databases: Vec<(String, String, DbUsers)>,
    ftp_users: usize,
}

#[derive(Default)]
struct Plesk {
    sub: Subscription,
    contact: Option<String>,
    others: BTreeSet<String>,
    content: BTreeMap<String, Content>,
    /// The password file of each (site, directory), as the walk meets `backup_pd`.
    passwords: RefCell<BTreeMap<(String, String), String>>,
    /// The protected folders whose `.htaccess` the home held and now carries the block.
    blocked: RefCell<BTreeSet<String>>,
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

fn records_of(zone: Option<Node<'_, '_>>) -> Records {
    zone.into_iter()
        .flat_map(|z| kids(z, "dnsrec"))
        .filter_map(|r| {
            Some((
                attr(r, "type")?,
                attr(r, "src")?,
                attr(r, "dst")?,
                attr(r, "opt"),
            ))
        })
        .collect()
}

fn read_site(n: Node<'_, '_>, dir: &str, content: &mut BTreeMap<String, Content>) -> Site {
    let name = attr(n, "name").unwrap_or_default().to_ascii_lowercase();
    let mut site = Site {
        name: name.clone(),
        www_root: kid(n, &["phosting"]).and_then(|p| attr(p, "www-root")),
        php: kid(n, &["phosting", "limits-and-permissions", "scripting"])
            .and_then(|s| attr(s, "php_handler_id")),
        ..Site::default()
    };
    site.records = records_of(kid(n, &["properties", "dns-zone"]));
    if let Some(ph) = kid(n, &["phosting"]) {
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
            .filter_map(|d| {
                Some(Pdir {
                    dir: attr(d, "name")?.trim_matches('/').to_owned(),
                    title: attr(d, "title").unwrap_or_default(),
                    users: kids(d, "pduser").filter_map(|u| attr(u, "name")).collect(),
                })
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
        site.catch_all = kid(ms, &["preferences", "catch-all"]).and_then(body_text);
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
                hash: stored_hash(kid(u, &["properties", "password"])),
                aliases: texts("alias"),
                redirects,
                autoreply: prefs.is_some_and(|p| {
                    p.descendants().any(|a| {
                        a.has_tag_name("autoresponder") && a.attribute("status") == Some("on")
                    })
                }),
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
            let mut sub = Subscription {
                sysuser: kid(ph, &["preferences", "sysuser"]).and_then(|u| attr(u, "name")),
                ip: kid(d, &["properties", "ip", "ip-address"]).and_then(body_text),
                aliases: kid(d, &["preferences"])
                    .into_iter()
                    .flat_map(|pr| kids(pr, "domain-alias"))
                    .filter_map(|a| {
                        let name = attr(a, "name")?.to_ascii_lowercase();
                        Some((name, records_of(kid(a, &["dns-zone"]))))
                    })
                    .collect(),
                ftp_users: kid(ph, &["ftpusers"]).map_or(0, |f| kids(f, "ftpuser").count()),
                ..Subscription::default()
            };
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
                let (Some(name), kind) = (attr(db, "name"), attr(db, "type").unwrap_or_default())
                else {
                    continue;
                };
                for path in cids(dir, db, "sqldump") {
                    p.content.insert(path, Content::Dump(name.clone()));
                }
                let users = kids(db, "dbuser")
                    .filter_map(|u| Some((attr(u, "name")?, database_hash(kid(u, &["password"])))))
                    .collect();
                sub.databases.push((name, kind, users));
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

/// The most of an `.htaccess` or a password file that is read.
const HTACCESS_MAX: u64 = 64 * 1024;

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

/// The document root of a site, relative to the home.
fn doc_root(primary: &str, www_root: Option<&String>, fallback: &str) -> String {
    match www_root {
        Some(r) if r.starts_with('/') => {
            home_rel(r, &format!("/var/www/vhosts/{primary}")).unwrap_or_else(|| r.clone())
        }
        Some(r) => r.trim_matches('/').to_owned(),
        None => fallback.to_owned(),
    }
}

impl Plesk {
    /// Each protected folder, relative to the home, with its site and directory.
    fn protected(&self) -> Vec<(String, &Site, &Pdir)> {
        let primary = &self.sub.site.name;
        let main = (&self.sub.site, "httpdocs");
        std::iter::once(main)
            .chain(self.sub.sites.iter().map(|x| (x, x.name.as_str())))
            .flat_map(|(site, fallback)| {
                let root = doc_root(primary, site.www_root.as_ref(), fallback);
                site.protected
                    .iter()
                    .map(move |d| (join(&root, &d.dir), site, d))
            })
            .collect()
    }
}

/// The Directory Privacy block of a protected folder, or None when its name cannot be one here.
fn privacy_block(target: &str, folder: &str, title: &str) -> Option<Vec<String>> {
    crate::directory_privacy::assert_folder(folder).ok()?;
    let title: String = title
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .take(128)
        .collect();
    let title = match title.trim() {
        "" => "Protected",
        t => t,
    };
    Some(crate::directory_privacy::render_block(
        &format!("/home/{target}"),
        folder,
        true,
        title,
    ))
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
    protected: Vec<(String, &'a Site, &'a Pdir)>,
    /// The maildir folder of each mailbox by domain, as a domain's mail folder holds them.
    boxes: BTreeMap<&'a str, BTreeMap<String, String>>,
}

impl<'a> Places<'a> {
    fn of(p: &'a Plesk) -> Self {
        let boxes = std::iter::once(&p.sub.site)
            .chain(&p.sub.sites)
            .map(|site| {
                let boxes = site.mail.iter().filter(|m| m.mailbox);
                let folders = boxes.map(|m| (format!("{}/Maildir", m.name), m.name.clone()));
                (site.name.as_str(), folders.collect())
            })
            .collect();
        Self {
            protected: p.protected(),
            boxes,
        }
    }
}

/// Where a path of a domain's mail folder goes in the new home; None beside the maildirs, where
/// Plesk keeps its own delivery files.
fn mail_place(domain: &str, boxes: &BTreeMap<String, String>, path: &str) -> Option<String> {
    let (local, inner) = mailbox_of(boxes, path)?;
    Some(join(&format!("mail/{domain}/{local}"), &inner))
}

/// Puts one entry of the subscription's folder at `rel` in the new home. The old server's web
/// logs stay behind, and the `.htaccess` of a protected folder gets this server's block.
fn home_entry(
    p: &Plesk,
    places: &Places<'_>,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    link: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    if rel == "logs" || rel.starts_with("logs/") {
        return Ok(());
    }
    let block = rel
        .strip_suffix("/.htaccess")
        .filter(|_| e.kind == Kind::File)
        .and_then(|folder| places.protected.iter().find(|(f, ..)| f == folder))
        .and_then(|(folder, _, d)| Some((folder, privacy_block(&w.s.target, folder, &d.title)?)));
    let Some((folder, block)) = block else {
        return w.home(rel, e, body, link);
    };
    let mut head = Vec::new();
    (&mut *body)
        .take(HTACCESS_MAX + 1)
        .read_to_end(&mut head)
        .map_err(super::unreadable)?;
    let text = match String::from_utf8(head) {
        Ok(t) if t.len() as u64 <= HTACCESS_MAX => t,
        // Not a file to edit: it passes as it is and `protect` names the folder.
        other => {
            let head = other.map_or_else(|e| e.into_bytes(), String::into_bytes);
            p.blocked.borrow_mut().insert(format!("{folder}/"));
            return w.home(rel, e, &mut Cursor::new(head).chain(body), link);
        }
    };
    let text = crate::htaccess_blocks::Htaccess::parse(&text)
        .with_block(crate::directory_privacy::BLOCK, &block);
    p.blocked.borrow_mut().insert(folder.clone());
    let e = Entry {
        size: text.len() as u64,
        ..e.clone()
    };
    w.home(rel, &e, &mut text.as_bytes(), link)
}

fn on_content(
    p: &Plesk,
    places: &Places<'_>,
    w: &mut Walk<'_>,
    c: &Content,
    e: &Entry,
    body: &mut dyn Read,
) -> Result<()> {
    match c {
        Content::Home => w.nested(body, &mut |w, e, body| {
            home_entry(p, places, w, &e.path, e, body, &|t: &str| {
                Some(t.to_owned())
            })
        }),
        Content::Mailbox(domain, boxes) => w.nested(body, &mut |w, e, body| {
            let place = |t: &str| mail_place(domain, boxes, t);
            match place(&e.path) {
                Some(rel) => w.home(&rel, e, body, &place),
                None => Ok(()),
            }
        }),
        Content::Protected(site) => w.nested(body, &mut |w, e, body| {
            // `d..httpdocs@<directory>`, with `@` for each `/` of the directory.
            let dir = e
                .path
                .strip_prefix("d..httpdocs@")
                .or_else(|| e.path.strip_prefix("d..httpsdocs@"));
            if let (Kind::File, Some(dir)) = (e.kind, dir) {
                if let Some(text) = w.text(body, HTACCESS_MAX, &e.path)? {
                    p.passwords
                        .borrow_mut()
                        .insert((site.clone(), dir.replace('@', "/")), text);
                }
            }
            Ok(())
        }),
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
        return home_entry(p, places, w, rel, e, body, &link);
    }
    if under(&e.path, "mail").is_some() {
        let place = |t: &str| {
            let (domain, inner) = under(t, "mail")?.split_once('/')?;
            mail_place(domain, places.boxes.get(domain)?, inner)
        };
        return match place(&e.path) {
            Some(rel) => w.home(&rel, e, body, &place),
            None => Ok(()),
        };
    }
    if e.kind != Kind::File || e.path.ends_with(".xml") {
        return Ok(());
    }
    let streamed_dump = under(&e.path, "databases")
        .and_then(|name| name.strip_suffix(".sql.gz"))
        .filter(|db| !db.contains('/'));
    if let Some(db) = streamed_dump {
        return on_content(p, places, w, &Content::Dump(db.to_owned()), e, body);
    }
    if let Some(c) = p.content.get(&e.path) {
        return on_content(p, places, w, c, e, body);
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
    src: Box<dyn Read + '_>,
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
    let vhost = format!("/var/www/vhosts/{}", p.sub.site.name);
    name_account(&mut w.s, "plesk", &source, target, &vhost)?;
    let places = Places::of(&p);
    w.tar(src, &mut |w, e, body| on_entry(&p, &places, w, e, body))?;
    protect(&p, &mut w)?;
    finish(p, w, now_iso)
}

/// Writes what the walk could not: the block of a protected folder that had no `.htaccess`,
/// and each folder's users. A folder that cannot be protected here is named in the review.
fn protect(p: &Plesk, w: &mut Walk<'_>) -> Result<()> {
    use crate::directory_privacy as privacy;
    let (passwords, blocked) = (p.passwords.borrow(), p.blocked.borrow());
    // A sync holds only what changed: the import wrote the block of a folder whose `.htaccess`
    // is not in it, and writing a bare block again would replace that file.
    let delta = w.sink.as_ref().is_some_and(|s| s.cleanup.delta);
    let file = |path: String, text: &str, mode: u32| Entry {
        path,
        kind: Kind::File,
        mode,
        mtime: 0,
        size: text.len() as u64,
        link: None,
    };
    for (folder, site, d) in p.protected() {
        let block = privacy_block(&w.s.target, &folder, &d.title)
            .filter(|_| !blocked.contains(&format!("{folder}/")));
        let Some(block) = block else {
            w.s.warn(
                "protected-directory-open",
                format!("{folder} asks for a password at the source and could not be protected here; protect it before the site is served"),
                None,
            );
            continue;
        };
        if !blocked.contains(&folder) && !delta {
            let text =
                crate::htaccess_blocks::Htaccess::parse("").with_block(privacy::BLOCK, &block);
            let e = file(format!("{folder}/.htaccess"), &text, 0o644);
            w.home(&e.path, &e, &mut text.as_bytes(), &|_| None)?;
        }
        let users: Vec<(String, String)> = passwords
            .get(&(site.name.clone(), d.dir.clone()))
            .into_iter()
            .flat_map(|t| t.lines())
            .filter_map(|line| line.split_once(':'))
            .filter(|(user, hash)| {
                d.users.iter().any(|u| u == user)
                    && privacy::is_htpasswd_username(user)
                    && privacy::is_htpasswd_hash(hash)
            })
            .map(|(user, hash)| (user.to_owned(), hash.to_owned()))
            .collect();
        if users.len() < d.users.len() {
            w.s.warn(
                "protected-directory-users",
                format!("{folder} is protected here; {} of its {} users need a new password in Directory Privacy", d.users.len() - users.len(), d.users.len()),
                None,
            );
        }
        let text = privacy::render_passwd(&users);
        let e = file(privacy::passwd_path(&folder), &text, 0o640);
        w.home(&e.path, &e, &mut text.as_bytes(), &|_| None)?;
    }
    Ok(())
}

fn finish(p: Plesk, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
    let s = &mut w.s;
    let sub = p.sub;
    let primary = sub.site.name.clone();
    let root_of = |r: Option<&String>, fallback: &str| doc_root(&primary, r, fallback);
    let mut domains = Vec::new();
    let php = |site: &Site| site.php.as_deref().and_then(php_of);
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
    let mut sites: Vec<&Site> = sub.sites.iter().collect();
    sites.sort_by_key(|x| (x.name.matches('.').count(), x.name.clone()));
    for site in &sites {
        let (kind, parent) = match parent_of(&domains, &site.name) {
            Some(parent) => ("subdomain", Some(parent)),
            None => ("addon", None),
        };
        let root = root_of(site.www_root.as_ref(), &site.name);
        add_domain(
            s,
            &mut domains,
            &site.name,
            kind,
            parent.as_deref(),
            &root,
            php(site),
        );
    }
    for (alias, _) in &sub.aliases {
        add_domain(
            s,
            &mut domains,
            alias,
            "alias",
            Some(&primary),
            &primary_root,
            None,
        );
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
    s.warn(
        "password-not-kept",
        "the account password is not imported; a reset is required",
        None,
    );
    let account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: p.contact.clone(),
            plan: None,
            ip: sub.ip.clone(),
            disk_quota_mb: None,
            bandwidth_mb: None,
            caps: serde_json::Map::new(),
        },
    );

    for (name, kind, _) in &sub.databases {
        if kind != "mysql" {
            s.warn_once(
                "psql",
                "postgresql-unsupported",
                "PostgreSQL databases are not supported",
                None,
            );
        } else if !s.sql.contains_key(name) {
            s.warn(
                "database-skipped",
                format!("the dump of {} is not in the archive", clip(name, 80)),
                None,
            );
        }
    }
    let (databases, db_map) = build_databases(s);
    let mut grouped: BTreeMap<String, (Option<String>, super::formats::DbGrants)> = BTreeMap::new();
    for (name, _, users) in &sub.databases {
        let Some(mapped) = db_map.get(name) else {
            continue;
        };
        for (user, hash) in users {
            let entry = grouped.entry(user.clone()).or_default();
            entry.0 = entry.0.take().or_else(|| hash.clone());
            entry.1.push((mapped.clone(), vec!["ALL".to_owned()]));
        }
    }
    let db_users: Vec<Value> = grouped
        .into_iter()
        .filter_map(|(user, (hash, grants))| {
            db_user(s, &user, &["localhost".to_owned()], grants, hash.as_deref())
        })
        .collect();

    let all: Vec<&Site> = std::iter::once(&sub.site).chain(sub.sites.iter()).collect();
    let mut zones = Vec::new();
    let mut mail = Vec::new();
    let named = all.iter().map(|site| (&site.name, &site.records));
    for (zone, held) in named.chain(sub.aliases.iter().map(|(name, r)| (name, r))) {
        if !own.contains(zone) {
            continue;
        }
        let mut records = Vec::new();
        for (kind, src, dst, opt) in held {
            let kind = kind.to_ascii_uppercase();
            // `opt` is the priority of an MX record and "priority weight port" of an SRV one.
            let opt: Vec<&str> = opt.as_deref().unwrap_or("").split_whitespace().collect();
            let (priority, content) = match (kind.as_str(), opt.as_slice()) {
                ("MX", [p]) => (p.parse().ok(), dst.clone()),
                ("SRV", [p, weight, port]) => (p.parse().ok(), format!("{weight} {port} {dst}")),
                _ => (None, dst.clone()),
            };
            records.push(xpanel_os::types::RecordInput {
                zone: zone.clone(),
                name: src.clone(),
                record_type: kind,
                ttl: 3600,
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
        let mut forwards: Vec<(String, Vec<String>)> = Vec::new();
        for u in &site.mail {
            if u.autoreply {
                s.warn_once(
                    "autoresponders",
                    "autoresponders-not-imported",
                    "autoresponders and vacation messages are not imported; set them again",
                    None,
                );
            }
            if u.mailbox {
                s.mail_passwd
                    .entry(site.name.clone())
                    .or_default()
                    .push(u.name.clone());
                let quota = u.quota.filter(|q| *q > 0).map_or(0, |q| q as u64);
                s.mail_quota
                    .entry(site.name.clone())
                    .or_default()
                    .insert(u.name.clone(), quota);
                if let Some(h) = u.hash.as_deref().and_then(crypt_hash) {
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
            let to = if u.mailbox {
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
    let mailboxes = build_mailboxes(s, &own);
    if sub.ftp_users > 0 {
        s.warn(
            "ftp-accounts-not-imported",
            "FTP accounts are not imported; recreate them",
            None,
        );
    }
    let logins: Vec<&Value> = mailboxes.iter().collect();
    password_notices(s, &db_users, &logins);
    s.warn(
        "plesk-items-not-imported",
        "Plesk scheduled tasks, limits, mailing lists and web users are not imported; recreate them after the import",
        None,
    );
    w.dns_leftovers(
        &zones,
        &[
            ("webmail", &["A", "AAAA", "CNAME"], super::formats::WEBMAIL),
            (
                "lists",
                &["A", "AAAA", "CNAME"],
                "Plesk's mailing list pages; mailing lists here have no site of their own",
            ),
            ("default._domainkey", &["TXT"], super::formats::OLD_DKIM),
        ],
    );
    let planned = Planned {
        account,
        domains,
        databases,
        db_users,
        remote: Vec::new(),
        zones,
        mailboxes,
        ftp_accounts: Vec::new(),
        mail,
    };
    w.finish(planned, now_iso)
}

/// Plesk's own items in the home.
fn leftover(rel: &str, _: &Entry) -> Option<(String, &'static str)> {
    (rel == "error_docs" || rel.starts_with("error_docs/")).then(|| {
        (
            "error_docs".to_owned(),
            "Plesk's default error pages; this server shows its own",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{
        Item, codes, gz, plan_of, staged, staged_sync, tar_of, zst,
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
  <phosting www-root="httpdocs">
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
            Item::File("error_docs/not_found.html", b"x"),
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
            "ftp-accounts-not-imported",
            "unsupported-item",
            "plesk-items-not-imported",
            "password-not-kept",
            "database-renamed",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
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
      <preferences><pdir name="plesk-stat" title="Domain statistics"><pduser name="shopftp"/></pdir></preferences>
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
        let srv = zone("shop.example");
        let srv = srv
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
        let warned = |code: &str, part: &str| {
            plan["warnings"].as_array().unwrap().iter().any(|w| {
                w["code"] == code && w["message"].as_str().is_some_and(|m| m.contains(part))
            })
        };
        assert!(warned(
            "protected-directory-users",
            "httpdocs/team/open is protected here; 1 of its 2 users"
        ));
        assert!(warned("protected-directory-open", "httpdocs/my files"));
        assert!(warned("autoresponders-not-imported", ""));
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
    fn described(content: bool) -> String {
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

    fn passwords() -> Vec<u8> {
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
        let mail = zst(&tar_of(&[
            Item::File("info/.qmail", b"| true"),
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
}
