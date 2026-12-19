//! DirectAdmin user backups (`user.<creator>.<user>.tar.gz`, `.tar.zst` or `.tar`). No top
//! folder: `backup/` holds `key=value` settings, per-domain folders and the SQL dumps,
//! `domains/` is `~/domains`, `imap/<domain>/<user>/Maildir` the mail (DirectAdmin 1.51 and
//! later; older backups keep it in `backup/<domain>/email/data/imap`), and
//! `backup/home.tar.gz` the rest of the home.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde_json::Value;
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Walk, account_json, add_domain, caps_of, crypt_hash, db_hosts, key_values,
    name_account, password_notices, remote_notice, under,
};
use super::{
    Kind, Planned, ReadResult, build_databases, build_mail, build_mailboxes, build_zones, clip,
    invalid, is_domain,
};

type Record = BTreeMap<String, String>;

/// DirectAdmin limit keys and the plan count each one sets here.
const CAPS: &[(&str, &str)] = &[
    ("vdomains", "addonDomains"),
    ("domainptr", "aliasDomains"),
    ("nsubdomains", "subdomains"),
    ("nemails", "mailboxes"),
    ("mysql", "databases"),
    ("ftp", "ftpAccounts"),
    ("nemailml", "mailingLists"),
];

/// `backup/` files that hold nothing an xPanel account uses.
const IGNORED: &[&str] = &[
    "backup_options.list",
    "user.usage",
    "bandwidth.tally",
    "ticket.conf",
    "non_readable_files.list",
];

#[derive(Default)]
struct Da {
    user: Record,
    shadow: bool,
    domains: BTreeMap<String, Record>,
    subdomains: BTreeMap<String, Vec<String>>,
    pointers: BTreeMap<String, Vec<(String, String)>>,
    passwd: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    ftp: bool,
    confs: BTreeMap<String, String>,
    cron: Option<String>,
    certs: BTreeMap<String, String>,
    chains: BTreeMap<String, String>,
}

/// `<user>/Maildir/<rest>` below a mail folder of `domain` as `mail/<domain>/<user>/<rest>`.
fn maildir_rel(rest: &str, domain: &str) -> Option<String> {
    let (user, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let user = user.to_ascii_lowercase();
    if !super::is_local_part(&user) || !is_domain(domain) {
        return None;
    }
    let inner = if rest == "Maildir" {
        ""
    } else {
        rest.strip_prefix("Maildir/")?
    };
    Some(super::formats::join(
        &format!("mail/{domain}/{user}"),
        inner,
    ))
}

/// A mail store entry, in either of the places DirectAdmin keeps it.
fn mail_rel(path: &str) -> Option<String> {
    if let Some(rest) = under(path, "imap") {
        let (domain, rest) = rest.split_once('/')?;
        return maildir_rel(rest, &domain.to_ascii_lowercase());
    }
    let rest = under(path, "backup")?;
    let (domain, rest) = rest.split_once('/')?;
    maildir_rel(
        under(rest, "email/data/imap")?,
        &domain.to_ascii_lowercase(),
    )
}

fn on_entry(h: &mut Da, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    let path = e.path.as_str();
    if under(path, "domains").is_some() {
        let same = |t: &str| under(t, "domains").map(|_| t.to_owned());
        return w.home(path, e, body, &same);
    }
    if let Some(rel) = mail_rel(path) {
        return w.home(&rel, e, body, &mail_rel);
    }
    if e.kind != Kind::File {
        return Ok(());
    }
    let seg: Vec<&str> = path.split('/').collect();
    match seg.as_slice() {
        ["backup", "user.conf"] => {
            if let Some(t) = w.text(body, super::META_CAP, path)? {
                h.user = key_values(&t);
            }
        }
        ["backup", ".shadow"] => h.shadow = true,
        ["backup", "crontab.conf"] => h.cron = w.text(body, super::META_CAP, path)?,
        ["backup", "home.tar.gz" | "home.tar.zst" | "home.tar"] => {
            w.nested(body, &mut |w, e, body| {
                let top = e.path.split('/').next().unwrap_or("");
                if matches!(top, "domains" | "imap") {
                    return Ok(());
                }
                let same = |t: &str| Some(t.to_owned());
                w.home(&e.path, e, body, &same)
            })?;
        }
        ["backup", name] if IGNORED.contains(name) => {}
        ["backup", name] => {
            if let Some(db) = name.strip_suffix(".sql") {
                return w.dump(db, path, body, false);
            }
            if let Some(db) = name.strip_suffix(".conf")
                && let Some(t) = w.text(body, super::GRANTS_CAP, path)?
            {
                h.confs.insert(db.to_owned(), t);
            }
        }
        ["backup", d, rest @ ..] => {
            let d = d.to_ascii_lowercase();
            if !is_domain(&d) {
                return Ok(());
            }
            let file = rest.join("/");
            let text = |w: &mut Walk<'_>, body: &mut dyn Read| w.text(body, super::META_CAP, path);
            match file.as_str() {
                "domain.conf" => {
                    if let Some(t) = text(w, body)? {
                        h.domains.insert(d, key_values(&t));
                    }
                }
                "subdomain.list" => {
                    if let Some(t) = text(w, body)? {
                        let labels = t
                            .lines()
                            .map(|l| l.trim().to_ascii_lowercase())
                            .filter(|l| !l.is_empty());
                        h.subdomains.insert(d, labels.collect());
                    }
                }
                "domain.pointers" => {
                    if let Some(t) = text(w, body)? {
                        let list = t.lines().filter_map(|l| {
                            let (name, rest) = l.trim().split_once('=')?;
                            let kind = rest.strip_prefix("type=").unwrap_or("alias");
                            Some((name.to_ascii_lowercase(), kind.to_owned()))
                        });
                        h.pointers.insert(d, list.collect());
                    }
                }
                "email/passwd" => {
                    if let Some(t) = text(w, body)? {
                        h.passwd.insert(d, t);
                    }
                }
                "email/aliases" => {
                    if let Some(t) = text(w, body)? {
                        h.aliases.insert(d, t);
                    }
                }
                "email/autoresponder.conf" | "email/vacation.conf" => {
                    if e.size > 0 {
                        w.s.warn_once(
                            "autoresponders",
                            "autoresponders-not-imported",
                            "autoresponders and vacation messages are not imported; set them again",
                            Some(path),
                        );
                    }
                }
                "ftp.passwd" => h.ftp |= e.size > 0,
                "domain.cert" => {
                    if let Some(p) = w.pem(body, path)? {
                        h.certs.insert(d, p);
                    }
                }
                "domain.cacert" => {
                    if let Some(p) = w.pem(body, path)? {
                        h.chains.insert(d, p);
                    }
                }
                "domain.key" => {
                    if let Some(p) = w.pem(body, path)? {
                        w.s.keys.insert(path.to_owned(), p);
                    }
                }
                f if f == format!("{d}.db") => {
                    if let Some(t) = text(w, body)? {
                        w.s.zones.insert(d, t);
                    }
                }
                _ => {}
            }
        }
        [top, ..] => w.s.warn_once(
            &format!("top:{top}"),
            "unsupported-item",
            format!("{} is not imported", clip(top, 80)),
            Some(path),
        ),
        [] => {}
    }
    Ok(())
}

pub(super) fn read(
    src: Box<dyn Read + '_>,
    mut w: Walk<'_>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    w.leftover = leftover;
    let mut h = Da::default();
    w.tar(src, &mut |w, e, body| on_entry(&mut h, w, e, body))?;
    finish(h, w, target, now_iso)
}

/// `create_tmp_table_priv` -> `CREATE TEMPORARY TABLES`, `lock_tables_priv` -> `LOCK TABLES`.
fn privilege_of(key: &str) -> Option<String> {
    let name = key.strip_suffix("_priv")?;
    Some(match name {
        "create_tmp_table" => "CREATE TEMPORARY TABLES".to_owned(),
        n => n.replace('_', " ").to_ascii_uppercase(),
    })
}

/// A user of a database: its name, privileges and password hash.
type ConfUser = (String, Vec<String>, Option<String>);

/// A database's users from `backup/<db>.conf`: `accesshosts=<n>=<host>` lines and
/// `<user>=<url-encoded privileges and passwd>` lines.
fn db_conf(s: &mut super::ReadState, text: &str) -> (Vec<String>, Vec<ConfUser>) {
    let mut hosts = Vec::new();
    let mut users = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if key == "accesshosts" {
            if let Some((_, host)) = value.split_once('=') {
                hosts.push(host.trim().to_owned());
            }
            continue;
        }
        if key == "db_collation" || !value.contains("_priv=") {
            continue;
        }
        let mut privileges = Vec::new();
        let mut hash = None;
        for (k, v) in url::form_urlencoded::parse(value.as_bytes()) {
            if k == "passwd" {
                hash = Some(v.into_owned());
                continue;
            }
            if v != "Y" {
                continue;
            }
            match privilege_of(&k) {
                Some(p) if p == "GRANT" => s.warn(
                    "grant-dropped",
                    format!("GRANT OPTION for {} is not imported", clip(key, 80)),
                    None,
                ),
                Some(p) => {
                    match xpanel_os::db::normalize_privileges(Some(std::slice::from_ref(&p))) {
                        Ok(list) => privileges.extend(list.into_iter().map(str::to_owned)),
                        Err(_) => s.warn(
                            "grant-dropped",
                            format!(
                                "privilege {} for {} is not allowed",
                                clip(&p, 60),
                                clip(key, 80)
                            ),
                            None,
                        ),
                    }
                }
                None => {}
            }
        }
        users.push((key.to_owned(), privileges, hash));
    }
    (hosts, users)
}

fn finish(h: Da, mut w: Walk<'_>, target: Option<&str>, now_iso: &str) -> Result<ReadResult> {
    let source = h
        .user
        .get("username")
        .cloned()
        .ok_or_else(|| invalid("the archive has no account name"))?;
    name_account(&mut w.s, "directadmin", &source, target)?;
    let s = &mut w.s;
    let primary = h
        .user
        .get("domain")
        .map(|d| d.to_ascii_lowercase())
        .or_else(|| {
            h.domains
                .iter()
                .find(|(_, c)| c.get("defaultdomain").is_some_and(|v| v == "yes"))
                .map(|(d, _)| d.clone())
        })
        .or_else(|| h.domains.keys().next().cloned())
        .filter(|d| is_domain(d))
        .ok_or_else(|| invalid("the archive has no valid main domain"))?;
    let mut domains = Vec::new();
    let mut names: Vec<String> = h.domains.keys().cloned().collect();
    if !names.contains(&primary) {
        names.push(primary.clone());
    }
    names.sort_by_key(|d| (*d != primary, d.clone()));
    for d in &names {
        let kind = if *d == primary { "primary" } else { "addon" };
        add_domain(
            s,
            &mut domains,
            d,
            kind,
            None,
            &format!("domains/{d}/public_html"),
            None,
        );
    }
    for d in &names {
        for label in h.subdomains.get(d).into_iter().flatten() {
            let root = format!("domains/{d}/public_html/{label}");
            add_domain(
                s,
                &mut domains,
                &format!("{label}.{d}"),
                "subdomain",
                Some(d),
                &root,
                None,
            );
        }
        for (pointer, kind) in h.pointers.get(d).into_iter().flatten() {
            if kind == "alias" {
                let root = format!("domains/{d}/public_html");
                add_domain(s, &mut domains, pointer, "alias", Some(d), &root, None);
            } else {
                s.warn(
                    "pointer-not-imported",
                    format!(
                        "{} redirects to {d} at the source; add it as a redirect here",
                        clip(pointer, 100)
                    ),
                    None,
                );
            }
        }
    }
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    if h.shadow {
        s.warn(
            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        );
    }
    let u = &h.user;
    let account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: u.get("email").cloned(),
            plan: u.get("package").cloned(),
            ip: u.get("ip").cloned(),
            disk_quota_mb: super::limit_of(u.get("quota").map(String::as_str)),
            bandwidth_mb: super::limit_of(u.get("bandwidth").map(String::as_str)),
            caps: caps_of(u, CAPS),
        },
    );

    let (databases, db_map) = build_databases(s);
    let mut remote = BTreeSet::new();
    let mut grouped: BTreeMap<String, (Vec<String>, Option<String>, super::formats::DbGrants)> =
        BTreeMap::new();
    for (db, text) in &h.confs {
        let Some(mapped) = db_map.get(db) else {
            continue;
        };
        let (hosts, users) = db_conf(s, text);
        for (user, privileges, hash) in users {
            if privileges.is_empty() {
                continue;
            }
            let entry = grouped.entry(user).or_default();
            entry.0.extend(hosts.iter().cloned());
            entry.1 = entry.1.take().or(hash);
            entry.2.push((mapped.clone(), privileges));
        }
    }
    let mut db_users = Vec::new();
    for (user, (hosts, hash, grants)) in grouped {
        let raw = if hosts.is_empty() {
            vec!["localhost".to_owned()]
        } else {
            hosts
        };
        let hosts = db_hosts(s, &user, &raw, &mut remote);
        if hosts.is_empty() {
            continue;
        }
        if let Some(u) = super::formats::db_user(s, &user, &hosts, grants, hash.as_deref()) {
            db_users.push(u);
        }
    }
    remote_notice(s, &remote);

    let zones = build_zones(s, &own);

    for (d, text) in &h.passwd {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut f = line.split(':');
            let local = f.next().unwrap_or_default().trim().to_ascii_lowercase();
            s.mail_passwd
                .entry(d.clone())
                .or_default()
                .push(local.clone());
            if let Some(hash) = f.next().and_then(crypt_hash) {
                s.mail_shadow
                    .entry(d.clone())
                    .or_default()
                    .insert(local, hash);
            }
        }
    }
    if !h.passwd.is_empty() {
        s.warn(
            "mail-quota-unknown",
            "the backup holds no mailbox quotas; the imported mailboxes have no quota",
            None,
        );
    }
    let mailboxes = build_mailboxes(s, &own);
    if h.ftp {
        s.warn(
            "ftp-accounts-not-imported",
            "FTP accounts are not imported; recreate them",
            None,
        );
    }
    let logins: Vec<&Value> = mailboxes.iter().collect();
    password_notices(s, &db_users, &logins);

    // DirectAdmin's aliases are cPanel's valiases without the domain on the left.
    for (d, text) in &h.aliases {
        let lines: Vec<String> = text
            .lines()
            .map(|l| match l.split_once(':') {
                Some((name, rest)) if !name.contains('@') && name.trim() != "*" => {
                    format!("{}@{d}:{rest}", name.trim())
                }
                _ => l.to_owned(),
            })
            .collect();
        s.valiases.insert(d.clone(), lines.join("\n"));
    }
    let mail = build_mail(s, &own);

    for (d, cert) in h.certs {
        let pem = match h.chains.get(&d) {
            Some(ca) => format!("{}\n{ca}", cert.trim_end()),
            None => cert,
        };
        s.certs.insert(format!("backup/{d}/domain.cert"), pem);
    }
    if let Some(text) = &h.cron {
        // `<id>=<schedule> <command>` lines; other `NAME=value` lines are variables.
        let lines: Vec<&str> = text
            .lines()
            .map(|l| match l.split_once('=') {
                Some((id, rest)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
                    rest
                }
                _ => l,
            })
            .collect();
        s.cron = Some(lines.join("\n"));
    }
    w.dns_leftovers(
        &zones,
        &[
            (
                "localhost",
                &["A", "AAAA"],
                "DirectAdmin adds localhost to every zone; it points at the visitor's own computer",
            ),
            ("x._domainkey", &["TXT"], super::formats::OLD_DKIM),
        ],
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
        mail,
    };
    w.finish(planned, now_iso)
}

/// DirectAdmin's own items in the home.
fn leftover(rel: &str, e: &Entry) -> Option<(String, &'static str)> {
    match rel.split('/').collect::<Vec<_>>().as_slice() {
        ["domains", d, "stats", ..] => Some((
            format!("domains/{d}/stats"),
            "DirectAdmin's Webalizer statistics; this server makes its own",
        )),
        ["domains", _, "private_html"]
            if e.kind == Kind::Symlink
                && matches!(e.link.as_deref(), Some("./public_html" | "public_html")) =>
        {
            Some((
                rel.to_owned(),
                "DirectAdmin's link for its separate HTTPS folder; sites here serve HTTPS from public_html",
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{Item, codes, gz, plan_of, tar_of};

    #[test]
    fn reads_a_directadmin_backup_into_a_plan() {
        let hash = format!("$6$salt${}", "d".repeat(86));
        let passwd = format!(
            "info:{hash}:500:12::/home/fred/imap/fred.example/info:/bin/false\nold:$1$abc$def\n"
        );
        let home = gz(&tar_of(&[
            Item::File(".bashrc", b"x"),
            Item::File("domains/x", b"no"),
        ]));
        let zone = b"$TTL 14400\n@ IN SOA ns1.fred.example. root.fred.example. 1 7200 3600 1209600 3600\n@ IN NS ns1.fred.example.\n@ IN A 192.0.2.20\nlocalhost IN A 127.0.0.1\nx._domainkey IN TXT \"v=DKIM1; k=rsa; p=MIIB\"\n";
        let archive = gz(&tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\nemail=fred@fred.example\npackage=bronze\nquota=1000\nbandwidth=unlimited\nip=192.0.2.20\nnemails=20\nmysql=3\n"),
            Item::File("backup/.shadow", b"$6$x$y"),
            Item::File("backup/fred.example/domain.conf", b"domain=fred.example\ndefaultdomain=yes\n"),
            Item::File("backup/fred.example/subdomain.list", b"blog\n"),
            Item::File("backup/fred.example/domain.pointers", b"fred.net=type=alias\nfred.org=type=pointer\n"),
            Item::File("backup/fred.example/email/passwd", passwd.as_bytes()),
            Item::File("backup/fred.example/email/aliases", b"sales: info@fred.example,boss@other.example\nrun: \"|/bin/sh\"\n"),
            Item::File("backup/fred.example/ftp.passwd", b"fred@fred.example=passwd=$1$x&type=user\n"),
            Item::File("backup/fred.example/fred.example.db", zone),
            Item::File("backup/shop.example/domain.conf", b"domain=shop.example\n"),
            Item::File("backup/fred_wp.sql", b"CREATE TABLE t (id int);\n"),
            Item::File("backup/fred_wp.conf", b"accesshosts=0=localhost\naccesshosts=1=192.0.2.99\nfred_wpu=alter_priv=Y&create_tmp_table_priv=Y&grant_priv=Y&passwd=%2A2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19&select_priv=Y&update_priv=N\ndb_collation=utf8mb4_general_ci&SCHEMA_NAME=fred_wp\n"),
            Item::File("backup/crontab.conf", b"MAILTO=fred@fred.example\n1=*/10 * * * * /usr/bin/php /home/fred/domains/fred.example/public_html/cron.php\n"),
            Item::File("backup/home.tar.gz", &home),
            Item::File("domains/fred.example/public_html/index.php", b"<?php echo 1;"),
            Item::Symlink("domains/fred.example/private_html", "./public_html"),
            Item::File("domains/fred.example/stats/index.html", b"x"),
            Item::File("domains/fred.example/stats/usage.png", b"x"),
            Item::File("imap/fred.example/info/Maildir/cur/1", b"Subject: hi\n"),
            Item::File("backup/fred.example/email/data/imap/old/Maildir/new/2", b"Subject: old\n"),
        ]));
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["format"], "directadmin");
        let acc = &plan["account"];
        assert_eq!(acc["primaryDomain"], "fred.example");
        assert_eq!(acc["sourcePlan"], "bronze");
        assert_eq!(acc["diskQuotaMb"], 1000);
        assert_eq!(acc["bandwidthMbMonth"], "unlimited");
        assert_eq!(acc["caps"]["databases"], 3);
        let d = plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "domains/fred.example/public_html");
        let blog = d.iter().find(|x| x["name"] == "blog.fred.example").unwrap();
        assert_eq!(blog["docRoot"], "domains/fred.example/public_html/blog");
        assert!(
            d.iter()
                .any(|x| x["name"] == "fred.net" && x["kind"] == "alias")
        );
        assert!(
            d.iter()
                .any(|x| x["name"] == "shop.example" && x["kind"] == "addon")
        );
        let u = &plan["dbUsers"][0];
        assert_eq!(u["name"], "fred_wpu");
        assert_eq!(u["authString"], "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19");
        assert_eq!(u["hosts"].as_array().unwrap().len(), 2);
        let privs = u["grants"][0]["privileges"].as_array().unwrap();
        assert!(privs.iter().any(|p| p == "CREATE TEMPORARY TABLES"));
        assert!(!privs.iter().any(|p| p == "UPDATE"));
        let m = plan["mailboxes"].as_array().unwrap();
        let info = m
            .iter()
            .find(|x| x["address"] == "info@fred.example")
            .unwrap();
        assert_eq!(
            (
                info["hasMaildir"].as_bool(),
                info["passwordResetRequired"].as_bool()
            ),
            (Some(true), Some(false))
        );
        let old = m
            .iter()
            .find(|x| x["address"] == "old@fred.example")
            .unwrap();
        assert_eq!(
            (
                old["hasMaildir"].as_bool(),
                old["passwordResetRequired"].as_bool()
            ),
            (Some(true), Some(true))
        );
        let fw = plan["mail"][0]["forwarders"].as_array().unwrap();
        assert_eq!(fw[0]["local"], "sales");
        assert_eq!(fw[0]["to"].as_array().unwrap().len(), 2);
        assert_eq!(plan["cronJobs"].as_array().unwrap().len(), 1);
        assert_eq!(plan["dnsZones"][0]["zone"], "fred.example");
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
                (
                    "file".to_owned(),
                    "domains/fred.example/private_html".to_owned()
                ),
                ("file".to_owned(), "domains/fred.example/stats".to_owned()),
                (
                    "dns-record".to_owned(),
                    "localhost.fred.example A".to_owned()
                ),
                (
                    "dns-record".to_owned(),
                    "x._domainkey.fred.example TXT".to_owned()
                )
            ]
        );
        assert_eq!(plan["home"]["files"], 6);
        let c = codes(plan);
        for code in [
            "pointer-not-imported",
            "ftp-accounts-not-imported",
            "forwarder-unsafe",
            "grant-dropped",
            "remote-mysql-hosts",
            "mail-quota-unknown",
            "cron-variable-skipped",
            "password-not-kept",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
    }
}
