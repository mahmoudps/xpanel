//! CyberPanel website backups (`backup-<domain>-<date>.tar.gz`, written by
//! `plogical/backupUtilities.py`, CyberPanel 2.4 and later). No top folder: `meta.xml`
//! describes the site, `public_html/` is the whole `/home/<domain>`, `vmail/<user>/Maildir` the
//! main domain's mail, `<db>.sql` (or `.sql.gz`) the dumps and `<domain>.fullchain.pem` and
//! `<domain>.privkey.pem` the certificates.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use roxmltree::{Document, Node};
use serde_json::Value;
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Walk, account_json, add_domain, crypt_hash, db_hosts, db_user, home_rel,
    mailbox_address, name_account, parent_of, password_notices, php_of, remote_notice, under,
    zone_from_records,
};
use super::{
    Kind, Planned, ReadResult, build_databases, build_mailboxes, clip, invalid, is_local_part,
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

struct Meta {
    master: String,
    user: String,
    php: Option<String>,
    contact: Option<String>,
    account_password: bool,
    children: Vec<(String, Option<String>, Option<String>)>,
    aliases: Vec<String>,
    databases: DbUsers,
    records: Vec<(String, String, String, Option<u16>)>,
    emails: Vec<(String, Option<String>)>,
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
            Some((
                text(d, "domain")?.to_ascii_lowercase(),
                text(d, "phpSelection"),
                text(d, "path"),
            ))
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
        php: text(root, "phpSelection"),
        contact: text(root, "email"),
        account_password: text(root, "userPassword").is_some(),
        children,
        aliases,
        databases,
        records,
        emails,
    })
}

/// `vmail/<user>/Maildir/<rest>` as `mail/<domain>/<user>/<rest>`.
fn maildir_rel(path: &str, master: &str) -> Option<String> {
    let rest = under(path, "vmail")?;
    let (user, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let user = user.to_ascii_lowercase();
    if !is_local_part(&user) {
        return None;
    }
    let inner = if rest == "Maildir" {
        ""
    } else {
        rest.strip_prefix("Maildir/")?
    };
    Some(super::formats::join(
        &format!("mail/{master}/{user}"),
        inner,
    ))
}

fn on_entry(m: &Meta, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    let path = e.path.as_str();
    if let Some(rel) = under(path, "public_html") {
        let map = |t: &str| under(t, "public_html").map(str::to_owned);
        return w.home(rel, e, body, &map);
    }
    if path == "public_html" {
        return Ok(());
    }
    if path == "vmail" || path.starts_with("vmail/") {
        match maildir_rel(path, &m.master) {
            Some(rel) => {
                let master = m.master.clone();
                let map = move |t: &str| maildir_rel(t, &master);
                return w.home(&rel, e, body, &map);
            }
            None if e.kind == Kind::Dir => return Ok(()),
            None => {
                w.s.warn_once(
                    "vmail",
                    "unsupported-item",
                    format!("{} is not imported", clip(path, 80)),
                    Some(path),
                );
                return Ok(());
            }
        }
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
    src: Box<dyn Read + '_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    w.leftover = leftover;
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
    w.tar(src, &mut |w, e, body| on_entry(&m, w, e, body))?;
    finish(m, w, now_iso)
}

fn finish(m: Meta, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
    let s = &mut w.s;
    let old_home = format!("/home/{}", m.master);
    let mut domains = Vec::new();
    add_domain(
        s,
        &mut domains,
        &m.master,
        "primary",
        None,
        "public_html",
        m.php.as_deref().and_then(php_of),
    );
    let primary_root = domains
        .first()
        .map(|d| d.doc_root.clone())
        .unwrap_or_default();
    let mut children = m.children.clone();
    children.sort_by_key(|(d, _, _)| (d.matches('.').count(), d.clone()));
    for (name, php, path) in &children {
        // A path outside the old home stays as it is, so the review names it.
        let root = path
            .as_deref()
            .map(|p| home_rel(p, &old_home).unwrap_or_else(|| p.to_owned()))
            .unwrap_or_else(|| name.clone());
        let (kind, parent) = match parent_of(&domains, name) {
            Some(p) => ("subdomain", Some(p)),
            None => ("addon", None),
        };
        add_domain(
            s,
            &mut domains,
            name,
            kind,
            parent.as_deref(),
            &root,
            php.as_deref().and_then(php_of),
        );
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
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    if m.account_password {
        s.warn(
            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        );
    }
    let account = account_json(
        s,
        &m.master,
        AccountFacts {
            contact: m.contact.clone(),
            plan: None,
            ip: None,
            disk_quota_mb: None,
            bandwidth_mb: None,
            caps: serde_json::Map::new(),
        },
    );

    let (databases, db_map) = build_databases(s);
    let mut remote = BTreeSet::new();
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
    for (user, (hosts, hash, grants)) in grouped {
        let hosts = db_hosts(s, &user, &hosts, &mut remote);
        if hosts.is_empty() {
            continue;
        }
        if let Some(u) = db_user(s, &user, &hosts, grants, hash.as_deref()) {
            db_users.push(u);
        }
    }
    remote_notice(s, &remote);

    // Each record belongs to the zone of the longest domain it falls under.
    let mut zones: BTreeMap<String, Vec<xpanel_os::types::RecordInput>> = BTreeMap::new();
    for (kind, name, content, priority) in &m.records {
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
                ttl: 3600,
                content: content.clone(),
                priority: *priority,
            });
    }
    let zones: Vec<Value> = zones
        .into_iter()
        .map(|(zone, records)| zone_from_records(s, &zone, records))
        .collect();

    for (email, password) in &m.emails {
        let Some((local, domain)) = mailbox_address(s, &own, email) else {
            continue;
        };
        s.mail_passwd
            .entry(domain.clone())
            .or_default()
            .push(local.clone());
        if let Some(h) = password.as_deref().and_then(crypt_hash) {
            s.mail_shadow.entry(domain).or_default().insert(local, h);
        }
    }
    if !m.emails.is_empty() {
        s.warn(
            "mail-quota-unknown",
            "the backup holds no mailbox quotas; the imported mailboxes have no quota",
            None,
        );
    }
    let mailboxes = build_mailboxes(s, &own);
    let logins: Vec<&Value> = mailboxes.iter().collect();
    password_notices(s, &db_users, &logins);
    s.warn(
        "not-in-backup",
        "CyberPanel backups hold no forwarders, FTP accounts or cron jobs; recreate them after the import",
        None,
    );
    w.dns_leftovers(
        &zones,
        &[("default._domainkey", &["TXT"], super::formats::OLD_DKIM)],
    );
    let planned = Planned {
        account,
        domains,
        databases,
        db_users,
        remote: remote.into_iter().collect(),
        zones,
        mailboxes,
        ftp_accounts: Vec::new(),
        mail: Vec::new(),
    };
    w.finish(planned, now_iso)
}

/// CyberPanel's own items in the home.
fn leftover(rel: &str, _: &Entry) -> Option<(String, &'static str)> {
    (rel == "logs" || rel.starts_with("logs/")).then(|| {
        (
            "logs".to_owned(),
            "CyberPanel's web server logs; this server keeps its own",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{Item, codes, gz, plan_of, staged, tar_of};

    const META: &str = r#"<?xml version="1.0" ?>
<metaFile>
  <VERSION>3.0</VERSION><BUILD>22</BUILD>
  <BackupWholeDir>1</BackupWholeDir>
  <masterDomain>shop.example</masterDomain>
  <phpSelection>PHP 8.2</phpSelection>
  <externalApp>shope1234</externalApp>
  <userName>admin</userName><userPassword>$2b$12$abc</userPassword>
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
            Item::File("./vmail/info/sieve/x", b"x"),
            Item::File("./shope_wp.sql", b"CREATE TABLE t (id int);\n"),
            Item::File("./shope_wp.backup.json", b"{}"),
            Item::File("./vhost.conf", b"x"),
            Item::File("./meta.xml", META.as_bytes()),
        ]));
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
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
        assert_eq!(plan["databases"][0]["name"], "shope1234_shope_wp");
        assert_eq!(
            plan["dbUsers"][0]["authString"],
            "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19"
        );
        let mb = &plan["mailboxes"][0];
        assert_eq!(mb["address"], "info@shop.example");
        assert_eq!(mb["hasMaildir"], true);
        assert_eq!(mb["passwordResetRequired"], true);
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
            "unsupported-item",
            "password-not-kept",
            "mail-quota-unknown",
            "not-in-backup",
            "database-renamed",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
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
        // The panel's records first, in no order of their own, then the two folders as tar
        // reads them from the disk; the panel's own top folders are left on the source.
        let stream = gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./blog.shop.example.vhost.conf", b"x"),
            Item::File("./shope_wp.backup.json", b"{}"),
            Item::File("./shope_wp.sql.gz", &packed_sql),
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
}
