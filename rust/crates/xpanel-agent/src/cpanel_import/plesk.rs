//! Plesk subscription backups (`pleskbackup`, exported as one tar). Each level of the backed-up
//! tree has an XML description (`<migration-dump>`), and each item's files are a content
//! archive (`.tzst` since Plesk 18.0.40, `.tgz` before) the XML names by a `<cid>`: the folder
//! of the XML, the cid's `path` and its `<content-file>`. One subscription is one account here.
//!
//! Plesk publishes no schema of these documents; this reader takes only the elements below and
//! lists what it leaves in the review. A password of type `sym` is encrypted with the source
//! server's own key and can never be read here.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use roxmltree::{Document, Node};
use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Walk, account_json, add_domain, crypt_hash, db_user, forwarders_json,
    home_rel, join, name_account, parent_of, password_notices, php_of, unpacked, zone_from_records,
};
use super::{
    Kind, Planned, ReadResult, build_databases, build_mailboxes, clip, invalid, is_address,
};

#[derive(Debug, Clone)]
enum Content {
    Home,
    Dump(String),
    Mailbox(String, String),
}

#[derive(Default)]
struct MailUser {
    name: String,
    quota: Option<i64>,
    hash: Option<String>,
    aliases: Vec<String>,
    redirects: Vec<String>,
}

/// The users of a database: each login with its password hash.
type DbUsers = Vec<(String, Option<String>)>;

#[derive(Default)]
struct Site {
    name: String,
    www_root: Option<String>,
    php: Option<String>,
    records: Vec<(String, String, String, Option<String>)>,
    certs: Vec<(String, Option<String>, Option<String>)>,
    mail: Vec<MailUser>,
    catch_all: Option<String>,
}

#[derive(Default)]
struct Subscription {
    site: Site,
    sysuser: Option<String>,
    ip: Option<String>,
    aliases: Vec<String>,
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

/// The archive paths a `<content>` element's cids name, for `kind`.
fn cids(dir: &str, n: Node<'_, '_>, kind: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in n
        .descendants()
        .filter(|c| c.has_tag_name("cid") && c.attribute("type") == Some(kind))
    {
        let folder = attr(c, "path").unwrap_or_default();
        for f in kids(c, "content-file").filter_map(body_text) {
            out.push(join(dir, &join(folder.trim_matches('/'), &f)));
            out.push(join(dir, &f));
        }
    }
    out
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
    if let Some(zone) = kid(n, &["properties", "dns-zone"]) {
        for r in kids(zone, "dnsrec") {
            if let (Some(t), Some(src), Some(dst)) =
                (attr(r, "type"), attr(r, "src"), attr(r, "dst"))
            {
                site.records.push((t, src, dst, attr(r, "opt")));
            }
        }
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
            if let Some(p) = prefs {
                for path in cids(dir, p, "mailbox") {
                    content.insert(path, Content::Mailbox(name.clone(), local.clone()));
                }
            }
            site.mail.push(MailUser {
                name: local.clone(),
                quota: attr(u, "mailbox-quota").and_then(|q| q.parse().ok()),
                hash: stored_hash(kid(u, &["properties", "password"])),
                aliases: texts("alias"),
                redirects: texts("redirect"),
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
                    .filter_map(|a| attr(a, "name").map(|n| n.to_ascii_lowercase()))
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
                    .filter_map(|u| Some((attr(u, "name")?, stored_hash(kid(u, &["password"])))))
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

fn on_content(w: &mut Walk<'_>, c: &Content, e: &Entry, body: &mut dyn Read) -> Result<()> {
    match c {
        Content::Home => w.nested(body, &mut |w, e, body| {
            // The old server's web logs are not part of the account.
            if e.path == "logs" || e.path.starts_with("logs/") {
                return Ok(());
            }
            let same = |t: &str| Some(t.to_owned());
            w.home(&e.path, e, body, &same)
        }),
        Content::Mailbox(domain, local) => {
            let base = format!("mail/{domain}/{local}");
            w.nested(body, &mut |w, e, body| match maildir_inner(&e.path) {
                Some(inner) => {
                    let rel = join(&base, inner);
                    let base = base.clone();
                    let map = move |t: &str| maildir_inner(t).map(|i| join(&base, i));
                    w.home(&rel, e, body, &map)
                }
                None => {
                    w.s.warn_once(
                        "mailbox-layout",
                        "unsupported-item",
                        format!("{} is not imported", clip(&e.path, 80)),
                        Some(&e.path),
                    );
                    Ok(())
                }
            })
        }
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

fn on_entry(p: &Plesk, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    if e.kind != Kind::File || e.path.ends_with(".xml") {
        return Ok(());
    }
    if let Some(c) = p.content.get(&e.path) {
        return on_content(w, c, e, body);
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
    name_account(&mut w.s, "plesk", &source, target)?;
    w.tar(src, &mut |w, e, body| on_entry(&p, w, e, body))?;
    finish(p, w, now_iso)
}

fn finish(p: Plesk, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
    let s = &mut w.s;
    let sub = p.sub;
    let primary = sub.site.name.clone();
    let vhost = format!("/var/www/vhosts/{primary}");
    let root_of = |r: Option<&String>, fallback: &str| match r {
        Some(r) if r.starts_with('/') => home_rel(r, &vhost).unwrap_or_else(|| r.clone()),
        Some(r) => r.trim_matches('/').to_owned(),
        None => fallback.to_owned(),
    };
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
    for alias in &sub.aliases {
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
    for site in &all {
        if !own.contains(&site.name) {
            continue;
        }
        let mut records = Vec::new();
        for (kind, src, dst, opt) in &site.records {
            let kind = kind.to_ascii_uppercase();
            let priority = if kind == "MX" {
                opt.as_deref().and_then(|o| o.trim().parse().ok())
            } else {
                None
            };
            records.push(xpanel_os::types::RecordInput {
                zone: site.name.clone(),
                name: src.clone(),
                record_type: kind,
                ttl: 3600,
                content: dst.clone(),
                priority,
            });
        }
        if !records.is_empty() {
            zones.push(zone_from_records(s, &site.name, records));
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
            if !u.redirects.is_empty() {
                forwards.push((u.name.clone(), u.redirects.clone()));
            }
            for a in &u.aliases {
                forwards.push((a.clone(), vec![format!("{}@{}", u.name, site.name)]));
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
    use super::super::formats::tests::{Item, codes, plan_of, tar_of, zst};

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
        assert_eq!(plan["account"]["sourceIp"], "192.0.2.30");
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
        assert_eq!(plan["dbUsers"][0]["passwordResetRequired"], true);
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
}
