//! HestiaCP user backups (`<user>.<date>.tar`, written by `v-backup-user`; VestaCP's keep its
//! configuration under `vesta/`). A plain tar of `KEY='value'` records and, per item, a nested
//! `.tar.zst` or `.tar.gz`: `web/<domain>/domain_data` is `~/web/<domain>`,
//! `mail/<domain>/accounts` is `~/mail/<domain>`, `user_dir/<name>` is `~/<name>`, and
//! `db/<db>/<db>.mysql.sql.*` is a dump; `dns/<domain>/hestia/<domain>.conf` holds the records.
//! A stream from a live server keeps the records and the dumps at these places and sends the
//! home itself as `home/`, in place of the nested archives, with what MariaDB grants each
//! database user in `hestia/grants.sql` and their stored passwords in `hestia/grants-auth.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Login, Responder, Source, Walk, account_json, add_domain, add_responder,
    add_wildcard_name, caps_of, db_hosts, db_user, forwarders_json, home_rel, join, kept_hash,
    mailbox_suspended, name_account, note_limits, parent_of, password_notices, php_of,
    quoted_pairs, remote_notice, set_redirect, under,
};
use super::web_config::{self, Directive, Guarded, Site};
use super::{
    Held, Kind, Limit, MB, PlanDomain, Planned, ReadResult, ReadState, Services, build_databases,
    build_mailboxes, clip, granted_db_users, invalid, is_address, is_domain, mail_route,
};

type Record = BTreeMap<String, String>;

#[derive(Default)]
struct Hestia {
    user: Record,
    web: BTreeMap<String, Record>,
    mail: BTreeMap<String, Record>,
    accounts: BTreeMap<String, Vec<Record>>,
    dkim: BTreeMap<String, String>,
    dbs: BTreeMap<String, Record>,
    /// The hosts each database user is granted from, as a backup's `db/<db>/conf/` lists them.
    db_hosts: BTreeMap<String, Vec<String>>,
    certs: BTreeMap<String, String>,
    chains: BTreeMap<String, String>,
    cron: Option<String>,
    dns: BTreeMap<String, Vec<Record>>,
    /// The time to live of the records of each zone that have none of their own.
    ttl: BTreeMap<String, u32>,
    /// What the files HestiaCP wrote for the web server say of each site.
    sites: BTreeMap<String, Site>,
    /// The web server's password files, by domain and file name.
    passwords: BTreeMap<(String, String), String>,
    /// The server's public addresses.
    addresses: Vec<String>,
    /// Each mailbox's autoreply text, by domain and local part.
    autoreply: BTreeMap<(String, String), String>,
    /// The PHP settings of each site's own pool, without the ones every site gets.
    php_ini: BTreeMap<String, BTreeMap<String, String>>,
    /// The sites whose redirect leads every request to one address, without the path asked for.
    one_address: BTreeSet<String>,
    /// The error pages of each site that are not HestiaCP's, by their file names.
    pages: BTreeMap<String, BTreeSet<String>>,
    /// The zones HestiaCP keeps off.
    zones_off: BTreeSet<String>,
    /// Whether the server runs no FTP service. A backup does not say, and HestiaCP installs one.
    without_ftp: bool,
}

/// The error pages of a site and the statuses each one answers that Error Pages here can set
/// (`ErrorDocument` of HestiaCP's `apache2.conf`).
const PAGES: [(&str, &[u16]); 4] = [
    ("403.html", &[403]),
    ("404.html", &[404]),
    ("410.html", &[]),
    ("50x.html", &[500, 502, 503]),
];

/// The first half of the SHA-256 of every error page HestiaCP 1.2 to 1.10 gave a new site: a site
/// keeps the ones of the release it was made under.
const STOCK_PAGES: [&str; 16] = [
    "14fa453d7d75c4dc",
    "18fccbefc09809c8",
    "2862451750efe3c5",
    "2e8deb28946a6b41",
    "363cc580fab279b7",
    "42c1ef033f84849c",
    "530b6a0a8c6fa725",
    "5f17fa8e1e401d35",
    "5f529cff6d1ba3db",
    "912ca2302e029ae2",
    "b04152eb47789ad4",
    "b2ec3cbddbfcd0bb",
    "d83150049382b6ec",
    "d9cd6dfca9428261",
    "e6af63173417849e",
    "f0a9128e6ac93207",
];

/// The users the records name of the databases that `wanted` takes: each database's own user,
/// granted all of it from the hosts the backup lists, or where none are listed from those
/// HestiaCP grants (`func/db.sh`): any host and localhost.
fn recorded_db_users(
    s: &mut ReadState,
    h: &Hestia,
    db_map: &BTreeMap<String, String>,
    wanted: impl Fn(&Record) -> bool,
    remote: &mut super::formats::RemoteHosts,
) -> Vec<Value> {
    let mut grouped: BTreeMap<String, (Option<String>, super::formats::DbGrants)> = BTreeMap::new();
    for (dir, conf) in &h.dbs {
        if conf.get("TYPE").is_some_and(|t| t != "mysql") || !wanted(conf) {
            continue;
        }
        let (Some(db), Some(user)) = (db_map.get(dir), conf.get("DBUSER")) else {
            continue;
        };
        let entry = grouped.entry(user.clone()).or_default();
        entry.0 = entry.0.take().or_else(|| conf.get("MD5").cloned());
        entry.1.push((db.clone(), vec!["ALL".to_owned()]));
    }
    let panel = [super::formats::ANY_HOST.to_owned(), "localhost".to_owned()];
    let mut db_users = Vec::new();
    for (user, (hash, grants)) in grouped {
        let granted = h.db_hosts.get(&user).map_or(&panel[..], Vec::as_slice);
        let hosts = db_hosts(s, &user, granted, remote);
        if hosts.is_empty() {
            continue;
        }
        db_users.extend(db_user(s, &user, &hosts, grants, hash.as_deref()));
    }
    db_users
}

fn nested_name(name: &str, stem: &str) -> bool {
    name.strip_prefix(stem)
        .is_some_and(|x| x == ".tar.zst" || x == ".tar.gz")
}

fn domain_dir(w: &mut Walk<'_>, raw: &str, path: &str) -> Option<String> {
    let d = raw.to_ascii_lowercase();
    if is_domain(&d) {
        return Some(d);
    }
    w.s.warn_once(
        &format!("domain:{d}"),
        "domain-skipped",
        format!("invalid domain {}", clip(&d, 100)),
        Some(path),
    );
    None
}

/// Puts one entry of the account's home at `rel` in the new home. A mailbox's Sieve scripts lie
/// among its mail, and `dovecot.sieve` beside them names the one that runs. A site's own error
/// pages, with what lies beside them, get the address they had: `/error/`.
fn home_entry(
    h: &Hestia,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    hardlink: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let seg: Vec<&str> = rel.splitn(5, '/').collect();
    match seg.as_slice() {
        ["mail", domain, local, "sieve" | "dovecot.sieve", ..] => {
            let mailbox = format!("{local}@{domain}").to_ascii_lowercase();
            return w.sieve(mailbox, e, body);
        }
        ["web", d, "document_errors", rest @ ..] => {
            let d = d.to_ascii_lowercase();
            let page = rest.join("/");
            let stock = PAGES.iter().any(|(name, _)| *name == page);
            if let Some(own) = h.pages.get(&d)
                && !page.is_empty()
                && (!stock || own.contains(&page))
            {
                let old_home = w.s.old_homes.first().cloned().unwrap_or_default();
                let root = site_root(h, &d, &old_home);
                return w.home(&join(&root, &format!("error/{page}")), e, body, hardlink);
            }
        }
        _ => {}
    }
    w.home(rel, e, body, hardlink)
}

/// The entries of a nested archive go below `base` in the new home.
fn into_home(
    h: &Hestia,
    w: &mut Walk<'_>,
    body: &mut dyn Read,
    base: String,
    first: Option<String>,
) -> Result<()> {
    w.nested(body, &mut |w, e, body| {
        if let Some(f) = &first
            && e.path != *f
            && !e.path.starts_with(&format!("{f}/"))
        {
            w.s.warn(
                "unsupported-item",
                format!("{} is not imported", clip(&e.path, 80)),
                Some(&e.path),
            );
            return Ok(());
        }
        let rel = join(&base, &e.path);
        let map = |t: &str| Some(join(&base, t));
        home_entry(h, w, &rel, e, body, &map)
    })
}

fn on_entry(h: &mut Hestia, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    // A stream's home: every entry is where the nested archives of a backup put theirs.
    if let Some(rel) = under(&e.path, "home") {
        return home_entry(h, w, rel, e, body, &|t: &str| {
            under(t, "home").map(str::to_owned)
        });
    }
    if e.kind != Kind::File {
        return Ok(());
    }
    let seg: Vec<&str> = e.path.split('/').collect();
    let path = e.path.as_str();
    match seg.as_slice() {
        ["hestia" | "vesta", "user.conf"] => {
            if let Some(t) = w.text(body, super::META_CAP, path)? {
                h.user = quoted_pairs(&t);
            }
        }
        // The account's name and what is said of its sites: `read` took them from the survey.
        ["pam", "passwd"] | ["addresses"] => {}
        ["web", d, "hestia" | "vesta", name] => {
            let Some(d) = domain_dir(w, d, path) else {
                return Ok(());
            };
            if *name == format!("{d}.crt") {
                if let Some(p) = w.pem(body, path)? {
                    h.certs.insert(d, p);
                }
            } else if *name == format!("{d}.ca") {
                if let Some(p) = w.pem(body, path)? {
                    h.chains.insert(d, p);
                }
            } else if *name == format!("{d}.key")
                && let Some(p) = w.pem(body, path)?
            {
                w.s.keys.insert(path.to_owned(), p);
            }
        }
        ["web", d, name] if nested_name(name, "domain_data") => {
            if let Some(d) = domain_dir(w, d, path) {
                into_home(h, w, body, format!("web/{d}"), None)?;
            }
        }
        ["mail", d, "hestia" | "vesta", name] => {
            let Some(d) = domain_dir(w, d, path) else {
                return Ok(());
            };
            let Some(t) = w.text(body, super::META_CAP, path)? else {
                return Ok(());
            };
            if *name == "mail.conf" {
                h.mail.insert(d, quoted_pairs(&t));
            } else if *name == format!("{d}.conf") {
                let lines = t.lines().filter(|l| !l.trim().is_empty()).map(quoted_pairs);
                h.accounts.insert(d, lines.collect());
            } else if *name == format!("{d}.pem") && t.contains("PRIVATE KEY-----") {
                h.dkim.insert(d, t);
            } else if let Some(local) = name.strip_suffix(&format!("@{d}.msg")) {
                // The same text as `conf/autoreply.<local>.msg`, which a stream leaves out.
                h.autoreply.insert((d, local.to_ascii_lowercase()), t);
            }
        }
        ["mail", d, "conf", name] => {
            let local = name
                .strip_prefix("autoreply.")
                .and_then(|n| n.strip_suffix(".msg"));
            if let Some(local) = local
                && let Some(d) = domain_dir(w, d, path)
                && let Some(t) = w.text(body, super::RESPONDER_CAP, path)?
            {
                h.autoreply.insert((d, local.to_ascii_lowercase()), t);
            }
        }
        ["mail", d, name] if nested_name(name, "accounts") => {
            if let Some(d) = domain_dir(w, d, path) {
                into_home(h, w, body, format!("mail/{d}"), None)?;
            }
        }
        ["db", db, "hestia" | "vesta", "db.conf"] => {
            if let Some(t) = w.text(body, super::META_CAP, path)? {
                h.dbs.insert((*db).to_owned(), quoted_pairs(&t));
            }
        }
        ["db", db, name] => {
            for suffix in [".mysql.sql.zst", ".mysql.sql.gz"] {
                if name.strip_suffix(suffix) == Some(*db) {
                    return w.dump(db, path, &mut super::formats::unpacked(body)?, true);
                }
            }
            if name.contains(".pgsql.sql.") {
                w.s.postgresql.insert((*db).to_owned());
            }
        }
        // The records HestiaCP restores from; `conf/<domain>.db` is only written when this
        // server ran the zone, and is rendered from these.
        ["dns", d, "hestia" | "vesta", name] => {
            let Some(d) = domain_dir(w, d, path) else {
                return Ok(());
            };
            if *name == format!("{d}.conf") {
                if let Some(t) = w.text(body, super::META_CAP, path)? {
                    h.dns.insert(d, t.lines().map(quoted_pairs).collect());
                }
            } else if *name == "dns.conf"
                && let Some(t) = w.text(body, super::META_CAP, path)?
            {
                let zone = quoted_pairs(&t);
                if zone.get("SUSPENDED").is_some_and(|v| v == "yes") {
                    h.zones_off.insert(d.clone());
                }
                if let Some(ttl) = zone.get("TTL").and_then(|v| v.parse().ok()) {
                    h.ttl.insert(d, ttl);
                }
            }
        }
        ["cron", "cron.conf"] => h.cron = w.text(body, super::META_CAP, path)?,
        ["user_dir", name] => {
            let stem = name
                .strip_suffix(".tar.zst")
                .or_else(|| name.strip_suffix(".tar.gz"))
                .filter(|s| !s.is_empty());
            match stem {
                Some(stem) => into_home(h, w, body, String::new(), Some(stem.to_owned()))?,
                None => w.s.warn(
                    "unsupported-item",
                    format!("{} is not imported", clip(path, 80)),
                    Some(path),
                ),
            }
        }
        // `SHOW GRANTS` of the database's own user, one statement a line: `<db>.mysql.<user>`.
        ["db", db, "conf", name] if name.starts_with(&format!("{db}.mysql.")) => {
            if let Some(t) = w.text(body, super::META_CAP, path)? {
                let sql: String = t.lines().map(|l| format!("{l};\n")).collect();
                for g in super::parse_grants(&sql).grants {
                    let hosts = h.db_hosts.entry(g.user).or_default();
                    if !hosts.contains(&g.host) {
                        hosts.push(g.host);
                    }
                }
            }
        }
        ["hestia", "grants.sql"] => {
            let grants = w.text(body, super::GRANTS_CAP, path)?;
            w.s.grants = grants;
        }
        // The databases whose names no dump file or query can hold.
        ["hestia", "undumped"] => {
            let names = w.text(body, super::META_CAP, path)?.unwrap_or_default();
            w.s.dumped.extend(names.lines().map(str::to_owned));
        }
        ["hestia", "grants-auth.json"] => {
            let auth = w.text(body, super::GRANTS_CAP, path)?;
            w.s.db_auth = auth;
        }
        // The server's own templates, vhost files, copies of records read above, and logs.
        ["hestia" | "vesta" | "pam" | "cron" | ".zstd", ..]
        | ["web" | "mail" | "db" | "dns", ..] => {}
        _ => w.s.warn_once(
            &format!("top:{}", seg[0]),
            "unsupported-item",
            format!("{} is not imported", clip(seg[0], 80)),
            Some(path),
        ),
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
    w.leftover = leftover;
    let passwd = docs.get("pam/passwd").and_then(|t| t.lines().next());
    let source = passwd
        .and_then(|l| l.split(':').next())
        .filter(|l| !l.is_empty())
        .ok_or_else(|| invalid("the archive has no account name"))?;
    let shell = passwd
        .and_then(|l| l.split(':').nth(6))
        .map(|s| clip(s.trim(), 200));
    let old_home = passwd
        .and_then(|l| l.split(':').nth(5))
        .map(|home| home.trim_end_matches('/').to_owned())
        .filter(|home| home.starts_with('/'))
        .unwrap_or_else(|| format!("/home/{source}"));
    name_account(&mut w.s, "hestia", source, target, &old_home)?;
    w.s.shell = shell.or(w.s.shell.take());
    let mut h = read_docs(docs);
    h.pages = own_pages(docs, &old_home);
    for d in h.web.keys() {
        w.hold_htaccess(&site_root(&h, d, &old_home));
    }
    w.walk(src, &mut |w, e, body| on_entry(&mut h, w, e, body))?;
    finish(h, w, now_iso)
}

/// The error pages of each site that HestiaCP did not make, from the hashes a stream sends of
/// all of them and of the ones this HestiaCP gives a new site. A backup sends none.
fn own_pages(
    docs: &BTreeMap<String, String>,
    old_home: &str,
) -> BTreeMap<String, BTreeSet<String>> {
    let text = docs.get("hestia/error-pages").map_or("", String::as_str);
    let listed = || text.lines().filter_map(|l| l.split_once("  "));
    let sites = format!("{}/web/", old_home.trim_start_matches('/'));
    let stock: BTreeSet<&str> = listed()
        .filter(|(_, path)| path.contains("/skel/document_errors/"))
        .map(|(hash, _)| hash)
        .collect();
    let mut own: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (hash, path) in listed() {
        let site = path.strip_prefix(&sites);
        let Some((d, page)) = site.and_then(|p| p.split_once("/document_errors/")) else {
            continue;
        };
        let made = stock.contains(hash) || STOCK_PAGES.iter().any(|h| hash.starts_with(h));
        if !made && PAGES.iter().any(|(name, _)| *name == page) {
            let d = d.to_ascii_lowercase();
            own.entry(d).or_default().insert(page.to_owned());
        }
    }
    own
}

/// The PHP settings a site's pool holds beside the ones HestiaCP's templates give every site:
/// its folder for uploads and sessions, its sender, and the folders PHP may read.
fn pool_values(text: &str) -> BTreeMap<String, String> {
    let templates = |name: &str, value: &str| match name {
        "upload_tmp_dir" | "session.save_path" => value.ends_with("/tmp"),
        "sendmail_path" => value.contains(" -f admin@"),
        "open_basedir" => value.contains("/public_shtml"),
        _ => false,
    };
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("php_")?.split_once('='))
        .filter_map(|(name, value)| {
            let (kind, name) = name.trim().split_once('[')?;
            let known = matches!(kind, "value" | "flag" | "admin_value" | "admin_flag");
            let name = name.strip_suffix(']').filter(|_| known)?.trim();
            let value = value.trim().trim_matches('"');
            (!templates(name, value)).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// What the survey found of the account's sites: the panel's record of each, and the files it
/// wrote for the web server, which hold what its templates and an administrator added.
fn read_docs(docs: &BTreeMap<String, String>) -> Hestia {
    let mut h = Hestia::default();
    let mut files: BTreeMap<String, BTreeMap<&str, &str>> = BTreeMap::new();
    for (path, text) in docs {
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["addresses"] => h.addresses = text.lines().map(str::to_owned).collect(),
            ["hestia", "ftp-system"] => h.without_ftp = text.trim().is_empty(),
            ["web", d, _, "web.conf"] => {
                h.web.insert(d.to_ascii_lowercase(), quoted_pairs(text));
            }
            ["web", d, "conf", name] => {
                files
                    .entry(d.to_ascii_lowercase())
                    .or_default()
                    .insert(name, text);
            }
            _ => {}
        }
    }
    for (d, files) in &files {
        let mut site = configured(files);
        // A site that changed its PHP version can have a pool of the old one too.
        let version = site.php.as_deref().unwrap_or_default();
        let pool = files.get(format!("php-{version}.conf").as_str());
        let ini = pool.map(|text| pool_values(text)).unwrap_or_default();
        for line in pool.iter().flat_map(|text| text.lines()) {
            let (name, value) = line.split_once('=').unwrap_or_default();
            site.php_pool.set(name.trim(), value.trim());
        }
        if !ini.is_empty() {
            h.php_ini.insert(d.clone(), ini);
        }
        let redirect = ["nginx.conf_redirect", "nginx.ssl.conf_redirect"];
        let redirect = redirect.iter().find_map(|name| files.get(name));
        if redirect.is_some_and(|text| !text.contains("$request_uri")) {
            h.one_address.insert(d.clone());
        }
        h.sites.insert(d.clone(), site);
        for (name, text) in files.iter().filter(|(name, _)| name.contains("passwd")) {
            h.passwords
                .insert((d.clone(), (*name).to_owned()), (*text).to_owned());
        }
    }
    // The site's own record of its password holds without those files too.
    for (d, web) in &h.web {
        let site = h.sites.entry(d.clone()).or_default();
        let users = list_as_is(web.get("AUTH_USER"));
        let whole = |g: &Guarded| g.path.as_deref() == Some("/");
        if users.is_empty() {
            continue;
        }
        let hashes = list_as_is(web.get("AUTH_HASH"));
        let lines: Vec<String> = users
            .iter()
            .enumerate()
            .map(|(i, user)| format!("{user}:{}", hashes.get(i).copied().unwrap_or_default()))
            .collect();
        h.passwords
            .insert((d.clone(), RECORD.to_owned()), lines.join("\n"));
        site.guarded.retain(|g| !whole(g));
        site.guarded.push(Guarded {
            path: Some("/".to_owned()),
            title: d.clone(),
            file: RECORD.to_owned(),
        });
    }
    h
}

/// The name of the users `web.conf` holds, among the password files.
const RECORD: &str = "AUTH_USER";

fn list_as_is(raw: Option<&String>) -> Vec<&str> {
    raw.map(|r| r.split(':').filter(|x| !x.is_empty()).collect())
        .unwrap_or_default()
}

/// The folder of the page HestiaCP serves for a site that it keeps off.
const SUSPENDED: &str = "/templates/web/suspend";

/// What the web server's files of one site say, those of its HTTPS side first.
fn configured(files: &BTreeMap<&str, &str>) -> Site {
    // While a site is off, its nginx file serves one page for every address and leaves the
    // customer's own files out: they count again when the site is back.
    let off = files
        .iter()
        .any(|(name, text)| name.starts_with("nginx") && text.contains(SUSPENDED));
    // `include .../nginx.conf_*` names files of this folder.
    let include = |path: &str| {
        let (folder, name) = path.rsplit_once('/')?;
        if !folder.contains("/conf/web/") {
            return None;
        }
        let (start, any) = match name.split_once('*') {
            Some((start, _)) if off => (start.strip_suffix("lets").unwrap_or(start), true),
            Some((start, _)) => (start, true),
            None => (name, false),
        };
        let texts = files
            .iter()
            .filter(|(n, _)| {
                if any {
                    n.starts_with(start)
                } else {
                    **n == start
                }
            })
            .map(|(_, text)| (*text).to_owned());
        Some(texts.collect())
    };
    // Where nginx passes a request on to the Apache behind it.
    let backends: Vec<String> = [
        "apache2.conf",
        "apache2.ssl.conf",
        "httpd.conf",
        "httpd.ssl.conf",
    ]
    .iter()
    .filter_map(|name| files.get(name))
    .flat_map(|text| text.lines())
    .filter_map(|l| l.trim().strip_prefix("<VirtualHost ")?.strip_suffix('>'))
    .flat_map(str::split_whitespace)
    .map(str::to_owned)
    .collect();
    let own = |d: &Directive| {
        let word = d.args.last().map_or("", String::as_str);
        match d.name.as_str() {
            "proxy_pass" => {
                let to = word.split_once("://").map_or(word, |(_, to)| to);
                backends.iter().any(|b| b == to.trim_end_matches('/'))
            }
            "location" if off && word == "/" => d.block().iter().any(|x| x.name == "try_files"),
            "location" => matches!(word, "/error/" | "/vstats/"),
            "alias" | "scriptalias" => ["/stats/", "/document_errors/", "/cgi-bin/"]
                .iter()
                .any(|x| word.ends_with(x)),
            "directory" => word.ends_with("/stats") || word.ends_with("/document_errors"),
            "include" | "includeoptional" => word.starts_with("/etc/"),
            _ => false,
        }
    };
    let source = web_config::Source {
        include: &include,
        own: &own,
    };
    let mut site = Site::default();
    let apache = [
        "apache2.ssl.conf",
        "apache2.conf",
        "httpd.ssl.conf",
        "httpd.conf",
    ];
    for name in apache.iter().chain(&["nginx.ssl.conf", "nginx.conf"]) {
        let Some(text) = files.get(name) else {
            continue;
        };
        let found = if name.starts_with("nginx") {
            web_config::nginx_sites(text, &source)
        } else {
            web_config::apache_sites(text, &source)
        };
        for one in found {
            site.add(one);
        }
    }
    // HestiaCP's templates answer a replayed TLS 1.3 request of every HTTPS site this way, and ask
    // for HTTPS in the file of its HTTPS side alone.
    site.rest
        .retain(|rule| !rule.contains("$anti_replay") && rule != "sslrequiressl");
    site
}

/// The document root of `d` below the home: the folder its web server serves, or the one its
/// record names while HestiaCP keeps the site off.
fn site_root(h: &Hestia, d: &str, old_home: &str) -> String {
    let web = h.web.get(d);
    let served = h.sites.get(d).and_then(|s| s.root.as_deref());
    served
        .and_then(|r| home_rel(r, old_home))
        .or_else(|| {
            web.and_then(|w| w.get("CUSTOM_DOCROOT"))
                .filter(|r| !r.is_empty())
                .map(|r| home_rel(r, old_home).unwrap_or_else(|| r.clone()))
        })
        .unwrap_or_else(|| format!("web/{d}/public_html"))
}

fn list(raw: Option<&String>, sep: char) -> Vec<String> {
    raw.map(|r| {
        r.split(sep)
            .map(|x| x.trim().to_ascii_lowercase())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

fn finish(h: Hestia, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
    let s = &mut w.s;
    let source = s.source_user.clone();
    let old_home = s.old_homes.first().cloned().unwrap_or_default();

    // Every domain with a site, mail or DNS; parents before their subdomains. A name that a site
    // answers to as well is an alias of it, whatever zone or mail it has of its own.
    let mut names: BTreeSet<String> = h.mail.keys().chain(h.dns.keys()).cloned().collect();
    for web in h.web.values() {
        for alias in list(web.get("ALIAS"), ',') {
            names.remove(&alias);
        }
    }
    names.extend(h.web.keys().cloned());
    let mut ordered: Vec<String> = names.into_iter().collect();
    ordered.sort_by_key(|d| (d.matches('.').count(), d.clone()));
    let primary = ordered
        .iter()
        .find(|d| h.web.contains_key(*d))
        .or(ordered.first())
        .cloned()
        .ok_or_else(|| invalid("the archive has no valid main domain"))?;
    if ordered.len() > 1 {
        s.warn(
            "primary-domain-chosen",
            format!("{primary} is the main domain here; HestiaCP names none"),
            None,
        );
    }
    let mut domains = Vec::new();
    let mut aliases = Vec::new();
    let mut wildcards = Vec::new();
    let account_off = h.user.get("SUSPENDED").is_some_and(|v| v == "yes");
    for d in std::iter::once(&primary).chain(ordered.iter().filter(|d| **d != primary)) {
        let web = h.web.get(d);
        let root = site_root(&h, d, &old_home);
        if web.is_none() {
            s.warn(
                "domain-without-site",
                format!("{d} has no website at the source; it gets an empty site here"),
                None,
            );
        }
        // `BACKEND` names a pool template, often one without a version: the web server's files
        // name the socket the site uses.
        let php = h
            .sites
            .get(d)
            .and_then(|s| s.php.clone())
            .or_else(|| web.and_then(|w| w.get("BACKEND")).and_then(|b| php_of(b)));
        let (kind, parent) = if *d == primary {
            ("primary", None)
        } else {
            match parent_of(&domains, d) {
                Some(p) => ("subdomain", Some(p)),
                None => ("addon", None),
            }
        };
        add_domain(
            s,
            &mut domains,
            d,
            kind,
            parent.as_deref(),
            &root,
            php.clone(),
        );
        // Suspending a HestiaCP account switches each of its sites off as well: here the
        // account's own suspension holds them.
        let on = |key: &str| web.and_then(|w| w.get(key)).is_some_and(|v| v == "yes");
        if let Some(planned) = domains.iter_mut().find(|p| p.name == *d) {
            planned.without_site = web.is_none();
            planned.suspended = on("SUSPENDED") && !account_off;
            let sent = h.sites.get(d).is_some_and(|site| site.force_https);
            planned.force_https = on("SSL") && (on("SSL_FORCE") || sent);
        }
        if let Some(to) = web
            .and_then(|w| w.get("REDIRECT"))
            .filter(|r| !r.is_empty())
        {
            redirect(
                s,
                &mut domains,
                d,
                to,
                web.and_then(|w| w.get("REDIRECT_CODE")),
                !h.one_address.contains(d),
            );
        }
        // A site answers `www.` of its name by itself; every other name is a domain of its own.
        for alias in list(web.and_then(|w| w.get("ALIAS")), ',') {
            if alias.strip_prefix("www.") == Some(d.as_str()) {
                continue;
            }
            if let Some(base) = alias.strip_prefix("*.").filter(|b| is_domain(b)) {
                wildcards.push((base.to_owned(), d.clone()));
            } else if is_domain(&alias) {
                aliases.push((alias, d.clone(), root.clone()));
            } else {
                s.warn(
                    "domain-skipped",
                    format!("the alias {} of {d} is not imported", clip(&alias, 100)),
                    None,
                );
            }
        }
    }
    for (alias, site, root) in &aliases {
        add_domain(s, &mut domains, alias, "alias", Some(site), root, None);
    }
    for (base, site) in &wildcards {
        add_wildcard_name(s, &mut domains, base, site);
    }
    s.suspended = account_off;
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();

    let u = &h.user;
    note_limits(
        s,
        u,
        &[
            ("PACKAGE", None),
            ("DISK_QUOTA", Some("diskMb")),
            ("BANDWIDTH", Some("bandwidthMbMonth")),
            ("WEB_DOMAINS", Some("addonDomains")),
            ("WEB_ALIASES", Some("aliasDomains")),
            ("DNS_DOMAINS", None),
            ("DNS_RECORDS", None),
            ("MAIL_DOMAINS", None),
            ("MAIL_ACCOUNTS", Some("mailboxes")),
            ("DATABASES", Some("databases")),
            ("CRON_JOBS", None),
            ("BACKUPS", None),
            // They hold the user's own sessions there, and none of the PHP of its sites.
            ("CPU_QUOTA", None),
            ("MEMORY_LIMIT", None),
            ("SWAP_LIMIT", None),
        ],
    );
    // The system user's hash, which HestiaCP's own sign-in checks: yescrypt on a current Debian or
    // Ubuntu.
    s.account_shadow = u.get("MD5").and_then(|m| kept_hash(s, Login::Account, m));
    let account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: u.get("CONTACT").cloned(),
            plan: u.get("PACKAGE").cloned(),
            ips: h
                .web
                .get(&primary)
                .into_iter()
                .chain(h.web.values())
                .filter_map(|w| w.get("IP"))
                .chain(&h.addresses)
                .cloned()
                .collect(),
            disk_quota_mb: super::limit_of(u.get("DISK_QUOTA").map(String::as_str)),
            bandwidth_mb: super::limit_of(u.get("BANDWIDTH").map(String::as_str)),
            caps: caps_of(
                u,
                &[("MAIL_ACCOUNTS", "mailboxes"), ("DATABASES", "databases")],
            ),
        },
    );

    s.postgresql.extend(
        h.dbs
            .iter()
            .filter(|(_, conf)| conf.get("TYPE").is_some_and(|t| t != "mysql"))
            .map(|(db, _)| db.clone()),
    );
    let (databases, db_map) = build_databases(s);
    let mut remote = super::formats::RemoteHosts::new();
    let db_users = if s.grants.is_some() {
        let mut db_users = granted_db_users(s, &db_map, &mut remote);
        // HestiaCP takes from a database's own user what it is granted while the database is off.
        let off = |conf: &Record| conf.get("SUSPENDED").is_some_and(|v| v == "yes");
        for mut user in recorded_db_users(s, &h, &db_map, off, &mut remote) {
            let known = db_users
                .iter_mut()
                .find(|u| u["sourceName"] == user["sourceName"]);
            if let Some(known) = known {
                let more = user["grants"].as_array_mut().map(std::mem::take);
                if let Some(all) = known["grants"].as_array_mut() {
                    all.extend(more.unwrap_or_default());
                }
                continue;
            }
            // With the account it comes back as it was; alone it waits for a new password.
            if !account_off && let Some(fields) = user.as_object_mut() {
                fields.remove("authString");
                fields.insert("passwordResetRequired".to_owned(), json!(true));
            }
            db_users.push(user);
        }
        db_users
    } else {
        recorded_db_users(s, &h, &db_map, |_| true, &mut remote)
    };
    let remote = remote_notice(s, &remote, &db_users);

    let mut zones = Vec::new();
    for (d, records) in &h.dns {
        if !own.contains(d) {
            s.warn(
                "zone-skipped",
                format!("zone {} is not a domain of this account", clip(d, 100)),
                None,
            );
            continue;
        }
        if h.zones_off.contains(d) && !account_off {
            s.warn("zone-skipped", format!("the DNS zone of {d} was switched off at the source, so another server answers for it; its records are not imported"), None);
            continue;
        }
        let ttl = h.ttl.get(d).copied().unwrap_or(3600);
        let records = records
            .iter()
            // Suspending the account marks every record of it.
            .filter(|r| account_off || r.get("SUSPENDED").is_none_or(|v| v != "yes"))
            .map(|r| xpanel_os::types::RecordInput {
                zone: d.clone(),
                name: r.get("RECORD").cloned().unwrap_or_else(|| "@".to_owned()),
                record_type: r
                    .get("TYPE")
                    .cloned()
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
                ttl: r.get("TTL").and_then(|t| t.parse().ok()).unwrap_or(ttl),
                content: r.get("VALUE").cloned().unwrap_or_default(),
                priority: r.get("PRIORITY").and_then(|p| p.parse().ok()),
            })
            .collect();
        zones.push(super::formats::zone_from_records(s, d, records));
    }

    for (d, accounts) in &h.accounts {
        for a in accounts {
            let Some(local) = a.get("ACCOUNT").map(|l| l.to_ascii_lowercase()) else {
                continue;
            };
            s.mail_passwd
                .entry(d.clone())
                .or_default()
                .push(local.clone());
            let quota = a
                .get("QUOTA")
                .and_then(|q| q.parse::<u64>().ok())
                .unwrap_or(0);
            s.mail_quota
                .entry(d.clone())
                .or_default()
                .insert(local.clone(), quota * MB);
            let address = format!("{local}@{d}");
            if a.get("AUTOREPLY").is_some_and(|v| v == "yes") {
                // HestiaCP stores the text alone: its Exim answers every message, with the
                // subject "Autoreply" before the subject it answers.
                match h.autoreply.get(&(d.clone(), local.clone())) {
                    Some(text) => add_responder(
                        s,
                        &own,
                        Responder {
                            address: &address,
                            enabled: true,
                            subject: "Autoreply",
                            body: text,
                            html: false,
                            start: None,
                            end: None,
                            interval_hours: Some(1),
                        },
                    ),
                    None => s.warn(
                        "autoresponder-not-imported",
                        format!(
                            "the autoresponder of {} has no message this import can read and is not imported; set it again",
                            clip(&address, 100)
                        ),
                        None,
                    ),
                }
            }
            if a.get("SUSPENDED").is_some_and(|v| v == "yes") && !account_off {
                mailbox_suspended(s, &address);
            } else if let Some(hash) = a.get("MD5").and_then(|m| kept_hash(s, Login::Mailbox, m)) {
                s.mail_shadow
                    .entry(d.clone())
                    .or_default()
                    .insert(local, hash);
            }
        }
    }
    let mut mailboxes = build_mailboxes(s, &own);
    super::filters::add(s, &own);

    let mut ftp_accounts = Vec::new();
    for (d, conf) in &h.web {
        let users = conf.get("FTP_USER").map_or("", String::as_str).split(':');
        let hashes: Vec<&str> = conf
            .get("FTP_MD5")
            .map_or(Vec::new(), |m| m.split(':').collect());
        let paths: Vec<&str> = conf
            .get("FTP_PATH")
            .map_or(Vec::new(), |p| p.split(':').collect());
        for (i, user) in users.map(str::trim).filter(|u| !u.is_empty()).enumerate() {
            let lower = user.to_ascii_lowercase();
            let name = lower
                .strip_prefix(&format!("{}_", source.to_ascii_lowercase()))
                .unwrap_or(&lower);
            let login = format!("{name}@{d}");
            let sub = paths.get(i).copied().unwrap_or_default().trim_matches('/');
            let rel = home_rel(&format!("{old_home}/web/{d}/{sub}"), &old_home);
            let hash = hashes.get(i).and_then(|h| kept_hash(s, Login::Ftp, h));
            super::add_ftp(
                s,
                &own,
                &mut mailboxes,
                &mut ftp_accounts,
                super::FtpLogin {
                    login: &login,
                    source: user,
                },
                rel,
                hash,
            );
        }
    }
    // The FTP service of HestiaCP lets in every system user, the account's own among them.
    if !h.without_ftp {
        let password = h.user.get("MD5").map_or("", String::as_str);
        let (to, home) = (&mut ftp_accounts, Some(String::new()));
        super::add_own_ftp(s, &own, &mut mailboxes, to, &primary, home, password);
    }
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);

    let mut mail = Vec::new();
    let mut moved = Vec::new();
    for (d, accounts) in &h.accounts {
        if !own.contains(d) {
            continue;
        }
        let set = |key: &str| {
            h.mail
                .get(d)
                .and_then(|m| m.get(key))
                .map_or("", |v| v.trim())
        };
        if set("REJECT") == "yes" {
            s.spam.left.push(format!("{d}: REJECT=yes"));
        }
        // 200 messages an hour is what HestiaCP gives a domain by itself.
        if !matches!(set("RATE_LIMIT"), "" | "200") {
            s.source_limits.push(Limit {
                source_name: format!("RATE_LIMIT {d}"),
                source_value: clip(set("RATE_LIMIT"), 100),
                xpanel_name: None,
            });
        }
        if set("SUSPENDED") == "yes" && !account_off {
            s.warn(
                "forwarder-skipped",
                format!("the mail of {d} was switched off at the source; its forwarders, aliases and address for everyone else are not imported"),
                None,
            );
            continue;
        }
        let mut list_: Vec<(String, Vec<String>)> = Vec::new();
        for a in accounts {
            let Some(local) = a.get("ACCOUNT").map(|l| l.to_ascii_lowercase()) else {
                continue;
            };
            let fwd = list(a.get("FWD"), ',');
            if !fwd.is_empty() {
                if a.get("FWD_ONLY").is_some_and(|v| v == "yes") {
                    moved.push(format!("{local}@{d}"));
                }
                list_.push((local.clone(), fwd));
            }
            for alias in list(a.get("ALIAS"), ',') {
                list_.push((alias, vec![format!("{local}@{d}")]));
            }
        }
        let catchall = h
            .mail
            .get(d)
            .and_then(|m| m.get("CATCHALL"))
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty());
        let default = match catchall {
            Some(c) if is_address(&c) => json!({ "kind": "forward", "to": [c] }),
            Some(c) => {
                s.warn("default-address-skipped", format!("default address for {d} ({}) is not imported; unknown recipients are rejected", clip(&c, 100)), None);
                json!({ "kind": "reject" })
            }
            None => json!({ "kind": "reject" }),
        };
        mail.push(forwarders_json(s, d, list_, default));
    }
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

    for (d, pem) in h.dkim {
        let conf = h.mail.get(&d);
        if conf.and_then(|c| c.get("DKIM")).is_some_and(|v| v == "yes") {
            let selector = conf
                .and_then(|c| c.get("DKIM_SELECTOR"))
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| "mail".to_owned());
            s.dkim.insert(d, (selector, pem));
        }
    }
    for (d, cert) in h.certs {
        let pem = match h.chains.get(&d) {
            Some(ca) => format!("{}\n{ca}", cert.trim_end()),
            None => cert,
        };
        s.certs.insert(format!("web/{d}/hestia/{d}.crt"), pem);
    }
    if let Some(text) = &h.cron {
        let mut off = Vec::new();
        let lines: Vec<String> = text
            .lines()
            .map(quoted_pairs)
            .filter(|r| r.contains_key("CMD"))
            .map(|r| {
                let f = |k: &str| r.get(k).cloned().unwrap_or_default();
                let cmd = f("CMD").replace("%quote%", "'").replace("%dots%", ":");
                let line = format!(
                    "{} {} {} {} {} {cmd}",
                    f("MIN"),
                    f("HOUR"),
                    f("DAY"),
                    f("MONTH"),
                    f("WDAY")
                );
                if f("SUSPENDED") == "yes" && !account_off {
                    off.push(clip(&cmd, 60));
                    s.cron_held
                        .insert(line.trim().to_owned(), "cron-off-at-source");
                }
                line
            })
            .collect();
        s.cron = Some(lines.join("\n"));
        if !off.is_empty() {
            s.warn(
                "cron-off-at-source",
                format!(
                    "these scheduled tasks were switched off at the source; leave them paused: {}",
                    clip(&off.join("; "), 400)
                ),
                None,
            );
        }
    }
    let places = web_config::places(&domains);
    for d in domains.iter().filter(|d| d.kind != "alias") {
        if let Some(site) = h.sites.get(&d.name) {
            web_config::carry(&mut w, &d.name, &d.doc_root, site, &places, &|file| {
                let name = file.rsplit('/').next().unwrap_or(file);
                let key = (d.name.clone(), name.to_owned());
                h.passwords.get(&key).cloned()
            })?;
        }
        if let Some(own) = h.pages.get(&d.name) {
            let shown = PAGES.iter().filter(|(page, _)| own.contains(*page));
            let pages = shown
                .flat_map(|(page, codes)| codes.iter().map(move |c| (*c, format!("/error/{page}"))))
                .collect();
            w.error_pages(&d.doc_root, "error", pages);
        }
    }
    w.release_htaccess()?;
    w.dns_leftovers(
        &zones,
        &[("webmail", &["A", "AAAA", "CNAME"], super::formats::WEBMAIL)],
    );
    w.own_php(&domains, |name| h.php_ini.get(name));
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
    mail_route::off_the_list(&mut read.plan, &own, |d| h.mail.contains_key(d));
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let ini = d["name"].as_str().and_then(|name| h.php_ini.get(name));
        super::own_php_ini(d, ini.into_iter().flatten());
    }
    Ok(read)
}

/// A site's `REDIRECT`: an address, or a host alone that HestiaCP redirects to in the scheme of
/// the request. A redirect between the site's own name and its `www.` name is the site itself
/// here, which answers both.
fn redirect(
    s: &mut ReadState,
    domains: &mut [PlanDomain],
    d: &str,
    to: &str,
    code: Option<&String>,
    keep_path: bool,
) {
    let to = to.trim();
    let to = match to.split_once("://") {
        Some(("http" | "https", _)) => to.to_owned(),
        Some((_, rest)) => format!("http://{rest}"),
        None => format!("http://{to}"),
    };
    let host = to
        .split_once("://")
        .map_or("", |(_, rest)| {
            rest.split(['/', '?', '#', ':']).next().unwrap_or("")
        })
        .to_ascii_lowercase();
    if host == d || host.strip_prefix("www.") == Some(d) {
        s.warn(
            "redirect-not-imported",
            format!(
                "{d} redirected to {} at the source; here the site answers its own name and its www name alike",
                clip(&host, 100)
            ),
            None,
        );
        return;
    }
    // HestiaCP writes `return <code> <target>$request_uri`, and leaves the path asked for out
    // where the target has one of its own.
    let code = code.map_or("", String::as_str);
    set_redirect(s, domains, d, &to, code, keep_path);
}

/// HestiaCP's own items in the home.
fn leftover(rel: &str, _: &Entry) -> Option<(String, &'static str)> {
    match rel.split('/').collect::<Vec<_>>().as_slice() {
        ["web", d, "document_errors", ..] => Some((
            format!("web/{d}/document_errors"),
            "HestiaCP's default error pages; this server shows its own",
        )),
        ["web", d, "stats", ..] => Some((
            format!("web/{d}/stats"),
            "HestiaCP's statistics pages; this server makes its own",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::cleanup;
    use super::super::formats::tests::{
        Item, codes, gz, plan_of, reads_in_any_order, staged, staged_as, tar_of, zst,
    };

    #[test]
    fn reads_a_hestia_backup_into_a_plan() {
        let hash = format!("$6$salt${}", "c".repeat(86));
        let site = tar_of(&[
            Item::Dir("./public_html"),
            Item::File("./public_html/index.php", b"<?php echo 1;"),
            Item::File("./document_errors/404.html", b"x"),
            Item::Symlink("./public_html/up", "../../../../etc"),
        ]);
        let mail = tar_of(&[Item::File("info/cur/1", b"Subject: hi\n")]);
        // HestiaCP packs each entry of the home on its own.
        let bashrc = tar_of(&[Item::File(".bashrc", b"x")]);
        let my_cnf = tar_of(&[Item::File(".my.cnf", b"[client]")]);
        let web_conf = format!(
            "DOMAIN='bob.example' IP='192.0.2.7' ALIAS='www.bob.example,bob-shop.example' CUSTOM_DOCROOT='' FTP_USER='bob_deploy' FTP_MD5='{hash}' FTP_PATH='/public_html' BACKEND='PHP-8_2' SSL='yes' SSL_FORCE='yes' SUSPENDED='no'\n"
        );
        let accounts = format!(
            "ACCOUNT='info' ALIAS='sales' AUTOREPLY='yes' FWD='boss@other.example' FWD_ONLY='' MD5='{{SHA512-CRYPT}}{hash}' QUOTA='100' SUSPENDED='no'\nACCOUNT='old' ALIAS='' FWD='' MD5='{{BLF-CRYPT}}$2y$05$abc' QUOTA='unlimited'\n"
        );
        let zone = b"ID='1' RECORD='@' TYPE='NS' PRIORITY='' VALUE='ns1.bob.example.' SUSPENDED='no' TIME='10:00:00' DATE='2026-12-19' TTL='86400'\nID='2' RECORD='@' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no' TTL='3600'\nID='3' RECORD='www' TYPE='CNAME' PRIORITY='' VALUE='bob.example.' SUSPENDED='no'\nID='4' RECORD='webmail' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no'\nID='5' RECORD='@' TYPE='MX' PRIORITY='10' VALUE='mail.bob.example.' SUSPENDED='no'\nID='6' RECORD='@' TYPE='TXT' PRIORITY='' VALUE='\"v=spf1 a mx -all\"' SUSPENDED='no'\nID='7' RECORD='old' TYPE='A' PRIORITY='' VALUE='192.0.2.9' SUSPENDED='yes'\n";
        let archive = tar_of(&[
            Item::Dir("./"),
            Item::File("./.zstd", b""),
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\nCONTACT='Bob@Bob.Example'\nMD5='$6$x$y'\nDISK_QUOTA='2048'\nBANDWIDTH='unlimited'\nMAIL_ACCOUNTS='50'\nDATABASES='5'\n"),
            Item::File("./web/bob.example/hestia/web.conf", web_conf.as_bytes()),
            Item::File("./web/bob.example/domain_data.tar.zst", &zst(&site)),
            Item::File("./web/blog.bob.example/hestia/web.conf", b"DOMAIN='blog.bob.example' ALIAS='*.bob.example' CUSTOM_DOCROOT='/home/bob/web/bob.example/public_html/blog' BACKEND='default'\n"),
            Item::File("./mail/bob.example/hestia/mail.conf", b"DOMAIN='bob.example' DKIM='yes' DKIM_SELECTOR='mail' CATCHALL='info@bob.example'\n"),
            Item::File("./mail/bob.example/hestia/bob.example.conf", accounts.as_bytes()),
            Item::File("./mail/bob.example/hestia/bob.example.pem", b"-----BEGIN RSA PRIVATE KEY-----\nx\n-----END RSA PRIVATE KEY-----\n"),
            Item::File("./mail/bob.example/conf/autoreply.info.msg", b"Away until Monday.\n"),
            Item::File("./mail/bob.example/accounts.tar.gz", &gz(&mail)),
            Item::File("./db/bob_stats/hestia/db.conf", b"DB='bob_stats' DBUSER='bob_stats' TYPE='pgsql'\n"),
            Item::File("./db/bob_wp/hestia/db.conf", b"DB='bob_wp' DBUSER='bob_wp' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' CHARSET='utf8mb4'\n"),
            Item::File("./db/bob_wp/bob_wp.mysql.sql.zst", &zst(b"CREATE TABLE t (id int);\n")),
            // `SHOW GRANTS` as HestiaCP writes it, a user granted from localhost and one address.
            Item::File("./db/bob_wp/conf/bob_wp.mysql.bob_wp", b"GRANT USAGE ON *.* TO `bob_wp`@`localhost` IDENTIFIED BY PASSWORD '*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9'\nGRANT ALL PRIVILEGES ON `bob\\\\_wp`.* TO `bob_wp`@`localhost`\nGRANT USAGE ON *.* TO `bob_wp`@`198.51.100.4` IDENTIFIED BY PASSWORD '*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9'\nGRANT ALL PRIVILEGES ON `bob\\\\_wp`.* TO `bob_wp`@`198.51.100.4`\n"),
            Item::File("./dns/bob.example/hestia/bob.example.conf", zone),
            Item::File("./cron/cron.conf", b"JOB='1' MIN='*/5' HOUR='*' DAY='*' MONTH='*' WDAY='*' CMD='php /home/bob/web/bob.example/public_html/cron.php %dots% x' SUSPENDED='no'\n"),
            Item::File("./user_dir/.bashrc.tar.zst", &zst(&bashrc)),
            Item::File("./user_dir/.my.cnf.tar.zst", &zst(&my_cnf)),
        ]);
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["format"], "hestia");
        assert_eq!(plan["sourceUsername"], "bob");
        let acc = &plan["account"];
        assert_eq!(acc["primaryDomain"], "bob.example");
        assert_eq!(acc["contactEmail"], "bob@bob.example");
        assert_eq!(acc["sourcePlan"], "default");
        assert_eq!(acc["sourceIps"], serde_json::json!(["192.0.2.7"]));
        assert_eq!(acc["diskQuotaMb"], 2048);
        assert_eq!(acc["caps"]["mailboxes"], 50);
        let d = plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "web/bob.example/public_html");
        assert_eq!(d[0]["phpVersion"], "8.2");
        let alias = d.iter().find(|x| x["name"] == "bob-shop.example").unwrap();
        assert_eq!(
            (&alias["kind"], &alias["parent"]),
            (
                &serde_json::json!("alias"),
                &serde_json::json!("bob.example")
            )
        );
        assert!(!d.iter().any(|x| x["name"] == "www.bob.example"));
        // The wildcard alias is its site answering every name below the domain.
        assert_eq!(d[0]["wildcard"], true);
        assert_eq!(d[0]["wildcardDocRoot"], d[1]["docRoot"]);
        assert_eq!(d[1]["wildcard"], false);
        assert_eq!(d[0]["forceHttps"], true);
        assert_eq!(d[1]["forceHttps"], false);
        assert!(!d.iter().any(|x| x["name"].as_str().unwrap().contains('*')));
        // The mailbox's autoreply is the text of its file, under the subject HestiaCP's Exim used.
        assert_eq!(
            plan["autoresponders"],
            serde_json::json!([{
                "address": "info@bob.example", "enabled": true, "subject": "Autoreply",
                "body": "Away until Monday.\n", "htmlBody": "", "startDate": null,
                "endDate": null, "replyIntervalHours": 1,
            }])
        );
        assert!(!codes(plan).iter().any(|c| c.starts_with("autoresponder")));
        assert_eq!(d[1]["name"], "blog.bob.example");
        assert_eq!(d[1]["kind"], "subdomain");
        assert_eq!(d[1]["docRoot"], "web/bob.example/public_html/blog");
        assert_eq!(plan["databases"][0]["name"], "bob_wp");
        let u = &plan["dbUsers"][0];
        assert_eq!(u["authString"], "*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9");
        assert_eq!(u["grants"][0]["database"], "bob_wp");
        assert_eq!(u["hosts"], serde_json::json!(["localhost", "198.51.100.4"]));
        assert_eq!(plan["remoteDbHosts"], serde_json::json!(["198.51.100.4"]));
        let remote: Vec<&serde_json::Value> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "remote-mysql-hosts-imported")
            .map(|w| &w["message"])
            .collect();
        assert_eq!(
            remote,
            [
                "every database user of this account could sign in from these addresses at the source, and Remote database access lets all of them in from there: 198.51.100.4"
            ]
        );
        let m = plan["mailboxes"].as_array().unwrap();
        let info = m
            .iter()
            .find(|x| x["address"] == "info@bob.example")
            .unwrap();
        assert_eq!(info["quotaMb"], 100);
        assert_eq!(info["hasMaildir"], true);
        assert_eq!(info["passwordResetRequired"], false);
        let old = m
            .iter()
            .find(|x| x["address"] == "old@bob.example")
            .unwrap();
        assert_eq!(old["passwordResetRequired"], true);
        assert!(
            plan["warnings"]
                .to_string()
                .contains("set a new one for each: old@bob.example")
        );
        assert_eq!(plan["ftpAccounts"][0]["login"], "deploy@bob.example");
        assert_eq!(plan["ftpAccounts"][0]["ftpLogin"], "bob_deploy");
        assert_eq!(
            plan["ftpAccounts"][0]["ftpDir"],
            "web/bob.example/public_html"
        );
        assert_eq!(plan["ftpAccounts"][0]["passwordResetRequired"], false);
        let fw = &plan["mail"][0];
        assert_eq!(fw["defaultAddress"]["to"][0], "info@bob.example");
        assert!(
            fw["forwarders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["local"] == "sales")
        );
        assert_eq!(plan["dnsZones"][0]["zone"], "bob.example");
        let records = plan["dnsZones"][0]["records"].as_array().unwrap();
        assert_eq!(
            records.len(),
            6,
            "a suspended record stays behind: {records:?}"
        );
        assert!(
            records
                .iter()
                .any(|r| r["type"] == "MX" && r["priority"] == 10)
        );
        assert_eq!(
            plan["dnsZones"][0]["sourceNameservers"][0],
            "ns1.bob.example"
        );
        assert_eq!(
            plan["cronJobs"][0]["command"],
            "php /home/bob/web/bob.example/public_html/cron.php : x"
        );
        assert_eq!(read.dkim["bob.example"].0, "mail");
        assert_eq!(plan["home"]["files"], 4);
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
                    "web/bob.example/document_errors".to_owned()
                ),
                ("dns-record".to_owned(), "webmail.bob.example A".to_owned())
            ]
        );

        let c = codes(plan);
        for code in [
            "symlink-escape",
            "credentials-file-skipped",
            "ftp-account-skipped",
            "password-not-kept",
            "cron-paused",
            "primary-domain-chosen",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
            assert!(!c.contains(&"ftp-account-renamed".to_owned()), "{c:?}");
            // Named from the panel's record, whether or not a dump came with it.
            let warnings = plan["warnings"].to_string();
            assert!(warnings.contains("not moved: bob_stats;"), "{warnings}");
        }
    }

    #[test]
    fn the_account_keeps_its_own_ftp_name_where_the_old_server_had_ftp() {
        let hash = format!("$6$salt${}", "h".repeat(86));
        let user = format!("NAME='Bob'\nCONTACT='bob@bob.example'\nMD5='{hash}'\n");
        let logins = |service: Option<&[u8]>| {
            let mut items = vec![
                Item::Dir("./"),
                Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
                Item::File("./hestia/user.conf", user.as_bytes()),
                Item::File(
                    "./web/bob.example/hestia/web.conf",
                    b"DOMAIN='bob.example' BACKEND='default'\n",
                ),
            ];
            items.extend(service.map(|name| Item::File("./hestia/ftp-system", name)));
            plan_of(&tar_of(&items)).unwrap().plan["ftpAccounts"].clone()
        };
        let own = serde_json::json!([{
            "login": "bob@bob.example", "sourceLogin": "bob", "ftpLogin": "bob", "ftpDir": "",
            "passwordResetRequired": false, "authString": format!("{{SHA512-CRYPT}}{hash}"),
        }]);
        assert_eq!(logins(None), own);
        assert_eq!(logins(Some(b"vsftpd\n")), own);
        assert_eq!(logins(Some(b"\n")), serde_json::json!([]));
    }

    #[test]
    fn a_stream_keeps_each_database_user_mariadb_grants_and_names_its_hosts() {
        let grants = b"GRANT USAGE ON *.* TO `bob_ro`@`localhost` IDENTIFIED BY PASSWORD '*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9';\nGRANT SELECT ON `bob\\_wp`.* TO `bob_ro`@`localhost`;\nGRANT USAGE ON *.* TO `bob_wp`@`%`;\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`%`;\nGRANT USAGE ON *.* TO `bob_wp`@`localhost`;\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`;\n";
        let auth = br#"{"bob_ro":{"localhost":{"auth_plugin":"mysql_native_password","pass_hash":"*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9"}}}"#;
        let stream = tar_of(&[
            Item::Dir("./"),
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\nCONTACT='bob@bob.example'\n"),
            Item::File("./hestia/grants.sql", grants),
            Item::File("./hestia/grants-auth.json", auth),
            Item::File("./addresses", b"203.0.113.4\n"),
            Item::File("./web/bob.example/hestia/web.conf", b"DOMAIN='bob.example' IP='192.0.2.7' ALIAS='' CUSTOM_DOCROOT='' BACKEND='PHP-8_2' SUSPENDED='no'\n"),
            Item::File("./db/bob_wp/hestia/db.conf", b"DB='bob_wp' DBUSER='bob_wp' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' CHARSET='utf8mb4'\n"),
            Item::File("./db/bob_wp/bob_wp.mysql.sql.gz", &gz(b"CREATE TABLE t (id int);\n")),
            Item::Dir("home"),
        ]);
        reads_in_any_order(&stream, &["home"]);
        let plan = plan_of(&gz(&stream)).unwrap().plan;
        assert_eq!(
            plan["account"]["sourceIps"],
            serde_json::json!(["192.0.2.7", "203.0.113.4"])
        );
        let user = |name: &str| {
            let users = plan["dbUsers"].as_array().unwrap();
            users
                .iter()
                .find(|u| u["sourceName"] == name)
                .unwrap()
                .clone()
        };
        // A user made beside the panel arrives with what MariaDB grants it, not all of it.
        let ro = user("bob_ro");
        assert_eq!(
            ro["grants"],
            serde_json::json!([{ "database": "bob_wp", "privileges": ["SELECT"] }])
        );
        assert_eq!(
            ro["authString"],
            "*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9"
        );
        assert_eq!(user("bob_wp")["hosts"], serde_json::json!(["localhost"]));
        assert_eq!(plan["remoteDbHosts"], serde_json::json!([]));
        let remote: Vec<&serde_json::Value> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "remote-mysql-hosts")
            .map(|w| &w["message"])
            .collect();
        assert_eq!(
            remote,
            [
                "remote MySQL access is not imported: % (bob_wp); this server refuses any host (%), and an address under Remote database access lets in every database user of the account, so add one only when all of them may sign in from it"
            ]
        );
    }

    #[test]
    fn a_source_that_cannot_read_its_own_database_users_is_named() {
        let grants = format!(
            "{}\nGRANT SELECT ON `bob\\_wp`.* TO `bob_wp`@`localhost`;\n",
            crate::cpanel_fetch::export::USERS_SHUT
        );
        let stream = tar_of(&[
            Item::Dir("./"),
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\n"),
            Item::File("./hestia/grants.sql", grants.as_bytes()),
            Item::File(
                "./web/bob.example/hestia/web.conf",
                b"DOMAIN='bob.example' IP='192.0.2.7'\n",
            ),
            Item::File(
                "./db/bob_wp/hestia/db.conf",
                b"DB='bob_wp' DBUSER='bob_wp' HOST='localhost' TYPE='mysql'\n",
            ),
            Item::File(
                "./db/bob_wp/bob_wp.mysql.sql.gz",
                &gz(b"CREATE TABLE t (id int);\n"),
            ),
            Item::Dir("home"),
        ]);
        let plan = plan_of(&gz(&stream)).unwrap().plan;
        assert_eq!(plan["dbUsers"][0]["name"], "bob_wp");
        let warnings = plan["warnings"].as_array().unwrap();
        let named = |code: &str| warnings.iter().any(|w| w["code"] == code);
        assert!(named("source-database-users-unreadable") && !named("grant-unparsed"));
    }

    #[test]
    fn an_address_opens_only_when_the_user_of_a_database_that_is_off_had_it_too() {
        let db = |name: &str, off: &str| {
            format!(
                "DB='{name}' DBUSER='{name}' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' SUSPENDED='{off}'\n"
            )
        };
        let (on, off) = (db("bob_wp", "no"), db("bob_off", "yes"));
        let dump = gz(b"CREATE TABLE t (id int);\n");
        let stream = tar_of(&[
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\n"),
            Item::File(
                "./hestia/grants.sql",
                b"GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`;\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`198.51.100.4`;\n",
            ),
            Item::File("./hestia/grants-auth.json", b"{}"),
            Item::File("./web/bob.example/hestia/web.conf", b"DOMAIN='bob.example' ALIAS='' SUSPENDED='no'\n"),
            Item::File("./db/bob_wp/hestia/db.conf", on.as_bytes()),
            Item::File("./db/bob_wp/bob_wp.mysql.sql.gz", &dump),
            Item::File("./db/bob_off/hestia/db.conf", off.as_bytes()),
            Item::File("./db/bob_off/bob_off.mysql.sql.gz", &dump),
            Item::Dir("home"),
        ]);
        let plan = plan_of(&gz(&stream)).unwrap().plan;
        assert_eq!(plan["dbUsers"].as_array().map(Vec::len), Some(2));
        assert_eq!(plan["remoteDbHosts"], serde_json::json!([]));
        assert!(codes(&plan).contains(&"remote-mysql-hosts".to_owned()));
    }

    #[test]
    fn a_hestia_site_is_what_its_web_server_serves_and_asks_for_its_password_here_too() {
        let hash = "abJnggxhB/yWI";
        let staff = format!(
            "DOMAIN='bob.example' IP='10.0.0.7' ALIAS='' AUTH_USER='ann:joe' AUTH_HASH='{hash}:{hash}' BACKEND='default'\n"
        );
        let nginx = b"server { listen 10.0.0.7:443 ssl; server_name bob.example;\n\
            include /home/bob/conf/web/bob.example/nginx.ssl.conf_*;\n\
            if ($anti_replay = 425) { return 425; }\n\
            location ~ /\\.(?!well-known\\/|file) { deny all; return 404; }\n\
            location / { proxy_pass https://10.0.0.7:8443;\n\
              location ~* ^.+\\.(css|js)$ { try_files $uri @fallback; root /home/bob/web/bob.example/app/public; expires max; } }\n\
            location @fallback { proxy_pass https://10.0.0.7:8443; }\n\
            location /error/ { alias /home/bob/web/bob.example/document_errors/; }\n\
            include /etc/nginx/conf.d/phpmyadmin.inc*; }";
        let apache = b"<VirtualHost 10.0.0.7:8443>\n ServerName bob.example\n\
            DocumentRoot /home/bob/web/bob.example/app/public\n <Directory /home/bob/web/bob.example/app/public>\n SSLRequireSSL\n </Directory>\n Alias /error/ /home/bob/web/bob.example/document_errors/\n\
            <FilesMatch \\.php$>\n SetHandler \"proxy:unix:/run/php/php8.3-fpm-bob.example.sock|fcgi://localhost\"\n </FilesMatch>\n\
            IncludeOptional /home/bob/conf/web/bob.example/apache2.ssl.conf_*\n</VirtualHost>";
        let own = b"location /live { proxy_pass http://127.0.0.1:3000; }\nrewrite ^/old/(.*)$ /new/$1 permanent;";
        let zone =
            b"ID='1' RECORD='@' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no' TTL='3600'\n";
        let settings = |web: &str| {
            vec![
                ("pam/passwd", b"bob:x:1:1::/home/bob:/bin/bash\n".to_vec()),
                ("hestia/user.conf", b"NAME='Bob'\n".to_vec()),
                ("web/bob.example/hestia/web.conf", web.as_bytes().to_vec()),
                ("web/bob.example/conf/nginx.ssl.conf", nginx.to_vec()),
                ("web/bob.example/conf/nginx.ssl.conf_own", own.to_vec()),
                ("web/bob.example/conf/apache2.ssl.conf", apache.to_vec()),
                ("dns/bob.example/hestia/bob.example.conf", zone.to_vec()),
            ]
        };
        let home: [(&str, &[u8]); 2] = [
            ("home/web/bob.example/app/public/index.php", b"<?php"),
            (
                "home/web/bob.example/app/public/.htaccess",
                b"Options -Indexes\n",
            ),
        ];
        let packed = |settings: &[(&str, Vec<u8>)]| {
            let mut items: Vec<Item<'_>> = settings.iter().map(|(p, b)| Item::File(p, b)).collect();
            items.extend(home.iter().map(|(p, b)| Item::File(p, b)));
            tar_of(&items)
        };
        let mut sent = settings(&staff);
        sent.push(("addresses", b"\n192.0.2.7\n".to_vec()));
        reads_in_any_order(&packed(&sent), &["home"]);
        let (read, files) = staged(&packed(&sent));
        let plan = &read.plan;
        let root = "web/bob.example/app/public";
        assert_eq!(plan["domains"][0]["docRoot"], root);
        assert_eq!(plan["domains"][0]["phpVersion"], "8.3");
        assert_eq!(
            plan["account"]["sourceIps"],
            serde_json::json!(["10.0.0.7", "192.0.2.7"])
        );
        let htaccess = String::from_utf8(files[&format!("{root}/.htaccess")].clone()).unwrap();
        assert!(htaccess.contains("AuthType Basic"), "{htaccess}");
        assert!(
            htaccess.contains(
                "RewriteCond %{REQUEST_URI} ^/old/(.*)$\nRewriteRule ^ /new/%1 [R=301,L]"
            ),
            "{htaccess}"
        );
        assert!(htaccess.ends_with("Options -Indexes\n"), "{htaccess}");
        let users = files[&format!(".htpasswds/{root}/passwd")].clone();
        assert_eq!(
            String::from_utf8(users).unwrap(),
            format!("ann:{hash}\njoe:{hash}\n")
        );
        let left: Vec<&str> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "web-config-not-imported")
            .map(|w| w["message"].as_str().unwrap())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].contains("location /live: proxy_pass http://127.0.0.1:3000;"));
        assert!(
            !codes(plan)
                .iter()
                .any(|c| c.starts_with("protected-directory"))
        );

        // A site as HestiaCP makes it keeps its files as they are. A backup names no address
        // but the server's own: the main domain's record gives the public one.
        let plain = settings("DOMAIN='bob.example' IP='10.0.0.7' BACKEND='default'\n");
        let plain: Vec<_> = plain
            .into_iter()
            .filter(|(path, _)| !path.ends_with("_own"))
            .collect();
        let (read, files) = staged(&packed(&plain));
        assert_eq!(
            read.plan["account"]["sourceIps"],
            serde_json::json!(["10.0.0.7", "192.0.2.7"])
        );
        assert_eq!(files[&format!("{root}/.htaccess")], b"Options -Indexes\n");
        assert!(!codes(&read.plan).contains(&"web-config-not-imported".to_owned()));
    }

    /// The home of `/etc/passwd`, and what the records say of mail, zones, tasks and databases.
    #[test]
    fn a_hestia_account_follows_its_records_and_the_home_the_server_gives_it() {
        let zone = |mx: &str| {
            format!(
                "ID='1' RECORD='@' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no'\nID='2' RECORD='@' TYPE='MX' PRIORITY='10' VALUE='{mx}.' SUSPENDED='no' TTL='60'\nID='3' RECORD='mail' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no'\n"
            )
        };
        let (own, other, here) = (
            zone("mail.bob.example"),
            zone("mx.mailhost.example"),
            zone("mail.shop.example"),
        );
        let archive = tar_of(&[
            Item::File("pam/passwd", b"bob:x:1:1::/srv/bob:/bin/bash\n"),
            Item::File("hestia/user.conf", b"NAME='Bob'\nSUSPENDED='no'\n"),
            Item::File("hestia/undumped", b"bob_a~b\n"),
            Item::File("web/bob.example/hestia/web.conf", b"DOMAIN='bob.example' IP='192.0.2.7' CUSTOM_DOCROOT='/srv/bob/web/bob.example/public_html/app/'\n"),
            Item::File("web/news.example/hestia/web.conf", b"DOMAIN='news.example' IP='192.0.2.7'\n"),
            Item::File("web/shop.example/hestia/web.conf", b"DOMAIN='shop.example' IP='192.0.2.7'\n"),
            Item::File("mail/bob.example/hestia/mail.conf", b"DOMAIN='bob.example' REJECT='yes' CATCHALL='' RATE_LIMIT='500' SUSPENDED='no'\n"),
            Item::File("mail/bob.example/hestia/bob.example.conf", b"ACCOUNT='info' ALIAS='' FWD='boss@other.example' FWD_ONLY='yes' AUTOREPLY='yes' SUSPENDED='no'\nACCOUNT='both' ALIAS='' FWD='boss@other.example' FWD_ONLY='' SUSPENDED='no'\n"),
            Item::File("mail/off.example/hestia/mail.conf", b"DOMAIN='off.example' REJECT='no' CATCHALL='boss@other.example' RATE_LIMIT='200' SUSPENDED='yes'\n"),
            Item::File("mail/off.example/hestia/off.example.conf", b"ACCOUNT='info' ALIAS='sales' FWD='boss@other.example' SUSPENDED='yes'\n"),
            Item::File("mail/bob.example/hestia/info@bob.example.msg", b"Back soon."),
            Item::File("dns/bob.example/hestia/dns.conf", b"DOMAIN='bob.example' IP='192.0.2.7' TTL='14400' SUSPENDED='no'\n"),
            Item::File("dns/bob.example/hestia/bob.example.conf", own.as_bytes()),
            Item::File("dns/news.example/hestia/news.example.conf", other.as_bytes()),
            Item::File("dns/shop.example/hestia/shop.example.conf", here.as_bytes()),
            Item::File("cron/cron.conf", b"JOB='1' MIN='5' HOUR='*' DAY='*' MONTH='*' WDAY='*' CMD='php /srv/bob/web/bob.example/run.php' SUSPENDED='no'\nJOB='2' MIN='6' HOUR='*' DAY='*' MONTH='*' WDAY='*' CMD='php /srv/bob/old.php' SUSPENDED='yes'\n"),
            Item::File("home/web/bob.example/public_html/app/index.php", b"<?php"),
        ]);
        let plan = plan_of(&archive).unwrap().plan;
        let d = plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "web/bob.example/public_html/app");
        assert!(!plan["cronJobs"].to_string().contains("/srv/bob"));
        assert_eq!(plan["autoresponders"][0]["body"], "Back soon.");
        let mail = plan["mail"].as_array().unwrap();
        assert_eq!(mail[0]["forwarders"].as_array().unwrap().len(), 2);
        assert_eq!(mail.len(), 1, "a domain that was off gets no mail rule");
        assert_eq!(
            plan["mailRoutes"],
            serde_json::json!([{ "domain": "news.example", "mode": "remote" }])
        );
        let records = plan["dnsZones"][0]["records"].as_array().unwrap();
        let ttl = |kind: &str| records.iter().find(|r| r["type"] == kind).unwrap()["ttl"].clone();
        assert_eq!((ttl("A"), ttl("MX")), (14400.into(), 60.into()));
        let limits = plan["account"]["limits"].as_array().unwrap();
        let named: Vec<&str> = limits
            .iter()
            .filter_map(|l| l["sourceName"].as_str())
            .filter(|n| n.starts_with("RATE_LIMIT"))
            .collect();
        assert_eq!(named, ["RATE_LIMIT bob.example"]);
        let warnings = plan["warnings"].as_array().unwrap();
        for (code, part) in [
            ("forwarder-keeps-copy", "info@bob.example forward"),
            (
                "forwarder-skipped",
                "the mail of off.example was switched off",
            ),
            ("spam-not-carried", "bob.example: REJECT=yes"),
            ("cron-off-at-source", "old.php"),
            ("database-skipped", "bob_a~b"),
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|w| w["code"] == code && w["message"].as_str().unwrap().contains(part)),
                "{code} {part}: {warnings:?}"
            );
        }
    }

    #[test]
    fn a_hestia_backup_without_its_account_name_is_refused() {
        let archive = tar_of(&[Item::File("./hestia/user.conf", b"PACKAGE='default'\n")]);
        assert!(
            plan_of(&archive)
                .unwrap_err()
                .message
                .contains("no account name")
        );
    }

    #[test]
    fn a_stream_puts_the_home_where_the_nested_archives_of_a_backup_put_it() {
        let records = [
            Item::Dir("./"),
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\nCONTACT='bob@bob.example'\nSUSPENDED='no'\n"),
            Item::File("./web/bob.example/hestia/web.conf", b"DOMAIN='bob.example' IP='192.0.2.7' ALIAS='www.bob.example' CUSTOM_DOCROOT='' BACKEND='PHP-8_2' SUSPENDED='no'\n"),
            Item::File("./mail/bob.example/hestia/mail.conf", b"DOMAIN='bob.example' DKIM='no' CATCHALL=''\n"),
            Item::File("./mail/bob.example/hestia/bob.example.conf", b"ACCOUNT='info' ALIAS='' FWD='' FWD_ONLY='' MD5='{SHA512-CRYPT}$6$x$y' QUOTA='100' SUSPENDED='no'\n"),
            Item::File("./db/bob_wp/hestia/db.conf", b"DB='bob_wp' DBUSER='bob_wp' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' CHARSET='utf8mb4' SUSPENDED='no'\n"),
            Item::File("./db/bob_wp/bob_wp.mysql.sql.gz", &gz(b"CREATE TABLE t (id int);\n")),
        ];
        let site = tar_of(&[
            Item::Dir("./public_html"),
            Item::File("./public_html/index.php", b"<?php echo 1;"),
            Item::Hardlink("./public_html/same.php", "./public_html/index.php"),
            Item::Symlink("./public_html/current", "index.php"),
            Item::File("./public_html/feed.xml", b"<rss/>"),
            Item::Dir("./logs"),
        ]);
        let mail = tar_of(&[Item::File("info/cur/1", b"Subject: hi\n")]);
        let bashrc = tar_of(&[Item::File(".bashrc", b"export EDITOR=vi\n")]);
        let (site, mail, bashrc) = (gz(&site), gz(&mail), gz(&bashrc));
        let mut backup = records.to_vec();
        backup.extend([
            Item::File("./web/bob.example/domain_data.tar.gz", &site),
            Item::File("./mail/bob.example/accounts.tar.gz", &mail),
            Item::File("./user_dir/.bashrc.tar.gz", &bashrc),
        ]);
        // The home as tar reads it from the disk: every folder on the way, then its entries.
        let mut stream = records.to_vec();
        stream.extend([
            Item::Dir("home"),
            Item::File("home/.bashrc", b"export EDITOR=vi\n"),
            Item::Dir("home/web"),
            Item::Dir("home/web/bob.example"),
            Item::Dir("home/web/bob.example/public_html"),
            Item::File(
                "home/web/bob.example/public_html/index.php",
                b"<?php echo 1;",
            ),
            Item::Hardlink(
                "home/web/bob.example/public_html/same.php",
                "home/web/bob.example/public_html/index.php",
            ),
            Item::Symlink("home/web/bob.example/public_html/current", "index.php"),
            Item::File("home/web/bob.example/public_html/feed.xml", b"<rss/>"),
            Item::Dir("home/web/bob.example/logs"),
            Item::Dir("home/mail"),
            Item::Dir("home/mail/bob.example"),
            Item::Dir("home/mail/bob.example/info"),
            Item::Dir("home/mail/bob.example/info/cur"),
            Item::File("home/mail/bob.example/info/cur/1", b"Subject: hi\n"),
        ]);
        let (from_backup, packed) = staged(&tar_of(&backup));
        let (from_stream, streamed) = staged(&gz(&tar_of(&stream)));
        assert_eq!(from_stream.plan["format"], "hestia");
        for part in [
            "account",
            "domains",
            "databases",
            "dbUsers",
            "mailboxes",
            "mail",
        ] {
            assert_eq!(from_stream.plan[part], from_backup.plan[part], "{part}");
        }
        // The stream names the folders on the way to a file; a backup's archives do not.
        let files = |home: &std::collections::BTreeMap<String, Vec<u8>>| -> Vec<(String, Vec<u8>)> {
            let kept = home.iter().filter(|(path, _)| {
                !matches!(
                    path.trim_end_matches('/'),
                    "web" | "web/bob.example" | "mail" | "mail/bob.example"
                ) && !path.starts_with("mail/bob.example/info")
                    || path.ends_with("/cur/1")
            });
            kept.map(|(path, bytes)| (path.clone(), bytes.clone()))
                .collect()
        };
        assert_eq!(files(&streamed), files(&packed));
        assert_eq!(
            streamed["web/bob.example/public_html/index.php"],
            b"<?php echo 1;"
        );
        assert_eq!(streamed["mail/bob.example/info/cur/1"], b"Subject: hi\n");
        assert_eq!(streamed[".bashrc"], b"export EDITOR=vi\n");
        assert!(streamed.contains_key("web/bob.example/public_html/same.php"));
    }

    #[test]
    fn what_the_old_panel_adds_between_two_syncs_goes_to_the_one_trash_item_of_the_move() {
        let id = "ba6f5f00-3c88-49e5-bcd3-536deae92ea0";
        let home = crate::test_dir::TestDir::new("xpanel-sync-trash");
        // The person emptied the trash: a sync may not fill an item without its record.
        assert!(!cleanup::in_trash(&home, id));
        std::fs::create_dir_all(home.join(cleanup::trash_item(id))).unwrap();
        assert!(!cleanup::in_trash(&home, id));
        std::fs::write(home.join(format!(".trash/{id}.meta")), "{}").unwrap();
        assert!(cleanup::in_trash(&home, id));

        let selected = [serde_json::json!({"kind":"file","target":"web/bob.example/stats"})];
        for page in ["monday.html", "tuesday.html"] {
            let path = format!("home/web/bob.example/stats/{page}");
            // Its folder has nothing new, so the source does not send it.
            let sync = gz(&tar_of(&[
                Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
                Item::File("./hestia/user.conf", b"NAME='Bob'\nSUSPENDED='no'\n"),
                Item::File(
                    "./web/bob.example/hestia/web.conf",
                    b"DOMAIN='bob.example' IP='192.0.2.7' SUSPENDED='no'\n",
                ),
                Item::File("home/web/bob.example/public_html/new.php", b"<?php"),
                Item::File(&path, b"visits"),
            ]));
            let (_, files) = staged_as(&sync, &selected, true, Some(id));
            let kept = format!(".trash/{id}.item/files/web/bob.example/stats/{page}");
            assert_eq!(
                files.keys().map(String::as_str).collect::<Vec<_>>(),
                [&kept, "web/bob.example/public_html/new.php"]
            );
        }
    }

    /// What HestiaCP writes that the first lab rounds lost: a name this server gives nobody, the
    /// PHP version behind a pool template, a redirect, a suspended account, site and mailbox,
    /// and yescrypt hashes, kept within a sign-in's bounds.
    #[test]
    fn a_hestia_account_keeps_its_php_redirect_suspension_and_a_name_this_server_gives() {
        let yes = "$y$j9T$abcdefgh$0123456789012345678901234567890123456789012";
        let slow = yes.replace("$j9T$", "$jFT$");
        let sha = format!("$6$salt${}", "c".repeat(86));
        let user_conf = format!(
            "NAME='Edge'\nPACKAGE='default'\nCONTACT='e@edge.example'\nMD5='{yes}'\nSUSPENDED='yes'\n"
        );
        let accounts = format!(
            "ACCOUNT='info' ALIAS='' AUTOREPLY='yes' FWD='' MD5='{{SHA512-CRYPT}}{sha}' QUOTA='10' SUSPENDED='yes'\nACCOUNT='desk' ALIAS='' AUTOREPLY='no' FWD='' MD5='{yes}' QUOTA='10' SUSPENDED='no'\n"
        );
        let shop = format!(
            "DOMAIN='shop.example' IP='192.0.2.7' ALIAS='www.shop.example' FTP_USER='hEdge-Long_Login-0123456789-Zz_up' FTP_MD5='{slow}' FTP_PATH='' BACKEND='default' REDIRECT='edge.example/new' REDIRECT_CODE='302' SUSPENDED='no'\n"
        );
        let archive = tar_of(&[
            Item::File(
                "./pam/passwd",
                b"hEdge-Long_Login-0123456789-Zz:x:1001:1001::/home/hEdge-Long_Login-0123456789-Zz:/bin/bash\n",
            ),
            Item::File("./hestia/user.conf", user_conf.as_bytes()),
            Item::File(
                "./web/edge.example/hestia/web.conf",
                b"DOMAIN='edge.example' IP='192.0.2.7' ALIAS='www.edge.example' BACKEND='default' REDIRECT='www.edge.example' REDIRECT_CODE='301' SUSPENDED='no'\n",
            ),
            Item::File(
                "./web/edge.example/conf/apache2.conf",
                b"<VirtualHost 192.0.2.7:8080>\n  <FilesMatch \\.php$>\n    SetHandler \"proxy:unix:/run/php/php8.3-fpm-edge.example.sock|fcgi://localhost\"\n  </FilesMatch>\n</VirtualHost>\n",
            ),
            Item::File("./web/shop.example/hestia/web.conf", shop.as_bytes()),
            Item::File(
                "./web/shop.example/conf/nginx.conf",
                b"server {\n  fastcgi_pass unix:/run/php/php7.4-fpm-shop.example.sock;\n}\n",
            ),
            Item::File(
                "./web/off.example/hestia/web.conf",
                b"DOMAIN='off.example' IP='192.0.2.7' ALIAS='' BACKEND='PHP-8_2' SUSPENDED='yes'\n",
            ),
            Item::File("./mail/edge.example/hestia/mail.conf", b"DOMAIN='edge.example'\n"),
            Item::File("./mail/edge.example/hestia/edge.example.conf", accounts.as_bytes()),
            Item::File(
                "./cron/cron.conf",
                b"JOB='1' MIN='0' HOUR='3' DAY='*' MONTH='*' WDAY='*' CMD='/home/hEdge-Long_Login-0123456789-Zz/bin/run' SUSPENDED='no'\n",
            ),
        ]);
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["sourceUsername"], "hEdge-Long_Login-0123456789-Zz");
        assert_eq!(plan["account"]["username"], "hedgelonglogin01");
        assert_eq!(
            plan["cronJobs"][0]["command"],
            "/home/hedgelonglogin01/bin/run"
        );
        // The whole account is off, so no site is marked on its own.
        assert_eq!(plan["account"]["suspended"], true);
        assert_eq!(plan["account"]["passwordResetRequired"], false);
        assert_eq!(plan["account"]["authString"], format!("{{CRYPT}}{yes}"));
        let domain = |name: &str| {
            plan["domains"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["name"] == name)
                .unwrap_or_else(|| panic!("{name}"))
        };
        assert_eq!(domain("edge.example")["phpVersion"], "8.3");
        assert_eq!(domain("shop.example")["phpVersion"], "7.4");
        assert_eq!(domain("off.example")["phpVersion"], "8.2");
        assert!(domain("edge.example")["redirect"].is_null());
        assert_eq!(
            domain("shop.example")["redirect"],
            serde_json::json!({ "to": "http://edge.example/new", "code": 302, "keepPath": true })
        );
        assert_eq!(domain("off.example")["suspended"], false);
        // Suspending the account marks its mailboxes too: their passwords come along.
        let reset = |address: &str| {
            plan["mailboxes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["address"] == address)
                .unwrap()["passwordResetRequired"]
                .clone()
        };
        assert_eq!(
            (reset("info@edge.example"), reset("desk@edge.example")),
            (false.into(), false.into())
        );
        // The FTP login loses the account's name whatever its capitals.
        assert_eq!(plan["ftpAccounts"][0]["login"], "up@shop.example");
        assert_eq!(
            plan["ftpAccounts"][0]["sourceLogin"],
            "hEdge-Long_Login-0123456789-Zz_up"
        );
        assert_eq!(
            plan["ftpAccounts"][0]["ftpLogin"],
            plan["ftpAccounts"][0]["sourceLogin"]
        );
        // The account has another name here, but none can take the old one, so it still signs in.
        assert_eq!(
            plan["ftpAccounts"][1]["login"],
            "hedge-long_login-0123456789-zz@edge.example"
        );
        assert_eq!(plan["ftpAccounts"][1]["ftpLogin"], plan["sourceUsername"]);
        assert_eq!(plan["ftpAccounts"][0]["passwordResetRequired"], true);
        let notes: Vec<(&str, &str)> = plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["code"].as_str().unwrap(), w["message"].as_str().unwrap()))
            .collect();
        let said =
            |code: &str, part: &str| notes.iter().any(|(c, m)| *c == code && m.contains(part));
        assert!(said("account-renamed", "hedgelonglogin01"), "{notes:?}");
        assert!(said("account-suspended", ""), "{notes:?}");
        assert!(!said("site-suspended", ""), "{notes:?}");
        assert!(said(
            "redirect-not-imported",
            "edge.example redirected to www.edge.example"
        ));
        // HestiaCP adds the path asked for, and so does the redirect here.
        assert!(!said("redirect-path-not-kept", ""));
        assert!(!said("mailbox-suspended", ""));
        assert!(said(
            "autoresponder-not-imported",
            "info@edge.example has no message"
        ));
        assert!(
            !said("mailbox-password-not-kept", "mailboxes whose"),
            "{notes:?}"
        );
        // A yescrypt hash that would take a sign-in 1 GiB of memory is named, not kept.
        assert!(said(
            "ftp-password-not-kept",
            "FTP accounts whose password hash (yescrypt)"
        ));
        assert!(
            !said("password-not-kept", "the account password"),
            "{notes:?}"
        );
        let tagged = |tag: &str, code: &str| {
            read.unmapped
                .iter()
                .any(|u| u["tag"] == tag && u["code"] == code)
        };
        assert!(tagged("paused", "account-suspended"), "{:?}", read.unmapped);
        assert!(tagged("changed", "account-renamed"), "{:?}", read.unmapped);
    }

    #[test]
    fn a_hestia_site_switched_off_on_its_own_arrives_suspended() {
        let archive = tar_of(&[
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"PACKAGE='default'\nSUSPENDED='no'\n"),
            Item::File(
                "./web/bob.example/hestia/web.conf",
                b"DOMAIN='bob.example' ALIAS='' BACKEND='PHP-8_2' SUSPENDED='no'\n",
            ),
            Item::File(
                "./web/off.example/hestia/web.conf",
                b"DOMAIN='off.example' ALIAS='' BACKEND='PHP-8_2' SUSPENDED='yes'\n",
            ),
        ]);
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["account"]["suspended"], false);
        let off: Vec<(&str, bool)> = plan["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["name"].as_str().unwrap(), d["suspended"] == true))
            .collect();
        assert_eq!(off, [("bob.example", false), ("off.example", true)]);
        assert!(codes(plan).contains(&"site-suspended".to_owned()));
        assert!(!codes(plan).contains(&"account-suspended".to_owned()));
    }

    /// `bob`, whose records and files are `more`; `suspended` is what HestiaCP says of the user.
    fn account(suspended: &str, more: &[(&str, &str)]) -> Vec<u8> {
        let user = format!("PACKAGE='default'\nSUSPENDED='{suspended}'\n");
        let mut items = vec![
            Item::File("pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("hestia/user.conf", user.as_bytes()),
        ];
        items.extend(
            more.iter()
                .map(|(path, text)| Item::File(path, text.as_bytes())),
        );
        tar_of(&items)
    }

    fn said(plan: &serde_json::Value, code: &str) -> Vec<String> {
        let all = plan["warnings"].as_array().unwrap().iter();
        all.filter(|w| w["code"] == code)
            .map(|w| w["message"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_name_a_hestia_site_answers_to_is_its_alias_whatever_zone_or_mail_it_has() {
        let zone = "ID='1' RECORD='@' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='no'\n";
        let archive = account(
            "no",
            &[
                (
                    "web/bob.example/hestia/web.conf",
                    "DOMAIN='bob.example' ALIAS='www.bob.example,shop.example,*.main.example'\n",
                ),
                (
                    "web/main.example/hestia/web.conf",
                    "DOMAIN='main.example' ALIAS='' BACKEND='PHP-8_3'\n",
                ),
                (
                    "web/bob.example/conf/nginx.conf",
                    "server { fastcgi_pass unix:/run/php/php8.1-fpm-bob.example.sock; }\n",
                ),
                (
                    "mail/shop.example/hestia/mail.conf",
                    "DOMAIN='shop.example' CATCHALL=''\n",
                ),
                (
                    "mail/shop.example/hestia/shop.example.conf",
                    "ACCOUNT='info' ALIAS='' FWD='' MD5='' QUOTA='100' SUSPENDED='no'\n",
                ),
                ("dns/shop.example/hestia/shop.example.conf", zone),
                ("dns/other.example/hestia/other.example.conf", zone),
            ],
        );
        let plan = plan_of(&archive).unwrap().plan;
        let domain = |name: &str| {
            let all = plan["domains"].as_array().unwrap();
            all.iter().find(|d| d["name"] == name).unwrap().clone()
        };
        let shop = domain("shop.example");
        assert_eq!(
            (&shop["kind"], &shop["parent"]),
            (&"alias".into(), &"bob.example".into())
        );
        assert_eq!(plan["mailboxes"][0]["address"], "info@shop.example");
        assert_eq!(plan["dnsZones"].as_array().unwrap().len(), 2);
        let empty = said(&plan, "domain-without-site");
        assert_eq!(empty.len(), 1, "{empty:?}");
        assert!(empty[0].starts_with("other.example "), "{empty:?}");
        // Nobody is sent to look for the files of a site that never was.
        assert_eq!(domain("other.example")["withoutSite"], true);
        assert_eq!(shop["withoutSite"], false);
        let sought = said(&plan, "files-not-in-backup");
        assert!(
            sought[0].ends_with(": bob.example, main.example"),
            "{sought:?}"
        );
        // The names below another domain are answered by the site that had them.
        let main = domain("main.example");
        assert_eq!(main["wildcard"], true);
        assert_eq!(main["wildcardDocRoot"], "web/bob.example/public_html");
        assert_eq!(domain("bob.example")["phpVersion"], "8.1");
    }

    #[test]
    fn a_hestia_redirect_adds_the_path_only_where_its_web_server_did() {
        let web = |to: &str| format!("DOMAIN='x' ALIAS='' REDIRECT='{to}' REDIRECT_CODE='302'\n");
        let page = web("http://new.example/about.html");
        let archive = account(
            "no",
            &[
                ("web/page.example/hestia/web.conf", &page),
                (
                    "web/page.example/conf/nginx.conf_redirect",
                    "return 302 http://new.example/about.html;\n",
                ),
                (
                    "web/site.example/hestia/web.conf",
                    &web("http://new.example"),
                ),
                (
                    "web/site.example/conf/nginx.conf_redirect",
                    "return 302 http://new.example$request_uri;\n",
                ),
                // An older release added the path to every target.
                ("web/old.example/hestia/web.conf", &page),
                (
                    "web/old.example/conf/nginx.conf_redirect",
                    "return 302 http://new.example/about.html$request_uri;\n",
                ),
            ],
        );
        let plan = plan_of(&archive).unwrap().plan;
        let kept: Vec<(&str, bool)> = plan["domains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["name"].as_str().unwrap(),
                    d["redirect"]["keepPath"] == true,
                )
            })
            .collect();
        assert_eq!(
            kept,
            [
                ("old.example", true),
                ("page.example", false),
                ("site.example", true)
            ]
        );
    }

    #[test]
    fn a_hestia_sites_own_php_settings_and_error_pages_come_along() {
        let pool = "[bob.example]\nlisten = /run/php/php7.4-fpm-bob.example.sock\n\
            pm = ondemand\npm.max_children = 24\n\
            php_admin_value[upload_tmp_dir] = /home/bob/tmp\n\
            php_admin_value[session.save_path] = /home/bob/tmp\n\
            php_admin_value[sendmail_path] = /usr/sbin/sendmail -t -i -f admin@bob.example\n\
            php_admin_value[open_basedir] = /home/bob/.composer:/home/bob/web/bob.example/public_html:/home/bob/web/bob.example/public_shtml:/tmp\n\
            ;php_admin_value[max_input_vars] = 9\nenv[TMP] = /home/bob/tmp\n\
            php_admin_value[memory_limit] = 300M\nphp_admin_flag[short_open_tag] = On\n";
        let page = |hash: &str, d: &str, name: &str| {
            format!("{hash:0<64}  home/bob/web/{d}/document_errors/{name}\n")
        };
        let skeleton = "usr/local/hestia/data/templates/web/skel/document_errors/50x.html";
        let pages = [
            format!("{:0<64}  {skeleton}\n", "aa"),
            page("bb", "bob.example", "404.html"),
            // The page of this release, and the one of the release the site was made under.
            page("aa", "bob.example", "50x.html"),
            page("b2ec3cbddbfcd0bb", "plain.example", "404.html"),
        ]
        .concat();
        let root = "web/bob.example/public_html";
        let archive = account(
            "no",
            &[
                (
                    "web/bob.example/hestia/web.conf",
                    "DOMAIN='bob.example' ALIAS=''\n",
                ),
                (
                    "web/bob.example/conf/nginx.conf",
                    "server { fastcgi_pass unix:/run/php/php7.4-fpm-bob.example.sock; }\n",
                ),
                ("web/bob.example/conf/php-7.4.conf", pool),
                (
                    "web/bob.example/conf/php-8.3.conf",
                    "php_admin_value[memory_limit] = 64M\n",
                ),
                (
                    "web/plain.example/hestia/web.conf",
                    "DOMAIN='plain.example' ALIAS=''\n",
                ),
                ("hestia/error-pages", &pages),
                ("home/web/bob.example/document_errors/404.html", "Ours"),
                ("home/web/bob.example/document_errors/50x.html", "Stock"),
                (
                    "home/web/bob.example/document_errors/img/logo.svg",
                    "<svg/>",
                ),
                ("home/web/bob.example/public_html/index.php", "<?php"),
                ("home/web/plain.example/document_errors/404.html", "Stock"),
                ("home/web/plain.example/public_html/index.php", "<?php"),
            ],
        );
        let (read, files) = staged(&archive);
        assert_eq!(
            read.plan["domains"][0]["phpIni"],
            serde_json::json!({ "memory_limit": "300M", "short_open_tag": "On" })
        );
        assert!(read.plan["domains"][1]["phpIni"].is_null());
        assert_eq!(read.plan["domains"][0]["phpWorkers"], 24);
        // The page keeps its address, `/error/404.html`, with what lies beside it.
        assert_eq!(files[&format!("{root}/error/404.html")], b"Ours");
        assert_eq!(files[&format!("{root}/error/img/logo.svg")], b"<svg/>");
        assert_eq!(files["web/bob.example/document_errors/50x.html"], b"Stock");
        assert_eq!(
            String::from_utf8(files[&format!("{root}/.htaccess")].clone()).unwrap(),
            "# BEGIN xPanel error-pages\nErrorDocument 404 /error/404.html\n# END xPanel error-pages\n"
        );
        assert_eq!(
            files["web/plain.example/document_errors/404.html"],
            b"Stock"
        );
        assert!(!files.contains_key("web/plain.example/public_html/.htaccess"));
    }

    #[test]
    fn the_sieve_scripts_among_a_hestia_mailboxs_mail_become_its_filters() {
        let rule = "require [\"fileinto\"];\n# rule:[Bills]\nif header :contains \"subject\" \"bill\"\n{\n\tfileinto \"Bills\";\n}\n";
        let text = |path| Item::File(path, rule.as_bytes());
        let archive = tar_of(&[
            Item::File("pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("hestia/user.conf", b"PACKAGE='default'\n"),
            Item::File(
                "web/bob.example/hestia/web.conf",
                b"DOMAIN='bob.example' ALIAS=''\n",
            ),
            Item::File(
                "mail/bob.example/hestia/mail.conf",
                b"DOMAIN='bob.example'\n",
            ),
            Item::File(
                "mail/bob.example/hestia/bob.example.conf",
                b"ACCOUNT='info' ALIAS='' FWD='' MD5='' QUOTA='100' SUSPENDED='no'\n",
            ),
            Item::Dir("home/mail/bob.example/info/sieve"),
            text("home/mail/bob.example/info/sieve/managesieve.sieve"),
            Item::Symlink(
                "home/mail/bob.example/info/dovecot.sieve",
                "sieve/managesieve.sieve",
            ),
            Item::File("home/mail/bob.example/info/cur/1", b"Subject: hi\n"),
        ]);
        let (read, files) = staged(&archive);
        let filters = read.plan["mailFilters"].as_array().unwrap();
        assert_eq!(filters.len(), 1, "{filters:?}");
        assert_eq!(filters[0]["mailbox"], "info@bob.example");
        assert_eq!(filters[0]["rule"]["enabled"], true, "{filters:?}");
        assert!(
            !files.keys().any(|path| path.contains("sieve")),
            "{files:?}"
        );
        assert!(files.contains_key("mail/bob.example/info/cur/1"));
    }

    /// What HestiaCP switches off with an account comes back with it: the review and the plan
    /// hold it as it was.
    #[test]
    fn what_a_suspended_hestia_account_has_is_kept_for_the_day_it_is_back() {
        let hash = format!("{{SHA512-CRYPT}}$6$salt${}", "c".repeat(86));
        let mailbox =
            format!("ACCOUNT='info' ALIAS='' FWD='' MD5='{hash}' QUOTA='10' SUSPENDED='yes'\n");
        let db = "DB='bob_wp' DBUSER='bob_wp' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' SUSPENDED='yes'\n";
        let nginx = "server { listen 192.0.2.7:80; server_name bob.example;\n\
            root /usr/local/hestia/data/templates/web/suspend;\n\
            location / { try_files $uri /index.html; }\n\
            location /error/ { alias /home/bob/web/bob.example/document_errors/; }\n\
            include /home/bob/conf/web/bob.example/nginx.conf_lets*; }\n";
        let site = |own: &'static str| {
            vec![
                (
                    "web/bob.example/hestia/web.conf",
                    "DOMAIN='bob.example' ALIAS='' SUSPENDED='yes'\n",
                ),
                ("web/bob.example/conf/nginx.conf", nginx),
                ("web/bob.example/conf/nginx.conf_own", own),
                ("home/web/bob.example/public_html/index.php", "<?php"),
            ]
        };
        let zone = "ID='1' RECORD='@' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='yes'\nID='2' RECORD='app' TYPE='A' PRIORITY='' VALUE='192.0.2.7' SUSPENDED='yes'\n";
        let mut more = site("rewrite ^/old/(.*)$ /new/$1 permanent;\n");
        more.extend([
            (
                "mail/bob.example/hestia/mail.conf",
                "DOMAIN='bob.example' SUSPENDED='yes'\n",
            ),
            ("mail/bob.example/hestia/bob.example.conf", &mailbox),
            (
                "dns/bob.example/hestia/dns.conf",
                "DOMAIN='bob.example' TTL='14400' SUSPENDED='yes'\n",
            ),
            ("dns/bob.example/hestia/bob.example.conf", zone),
            ("db/bob_wp/hestia/db.conf", db),
            ("db/bob_wp/bob_wp.mysql.sql", ""),
            // HestiaCP took the grants away.
            ("hestia/grants.sql", ""),
            ("hestia/grants-auth.json", "{}"),
        ]);
        let dump = gz(b"CREATE TABLE t (id int);\n");
        let with_dump = |suspended: &str| {
            let user = format!("PACKAGE='default'\nSUSPENDED='{suspended}'\n");
            let mut items = vec![
                Item::File("pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
                Item::File("hestia/user.conf", user.as_bytes()),
                Item::File("db/bob_wp/bob_wp.mysql.sql.gz", &dump),
            ];
            items.extend(
                more.iter()
                    .map(|(path, text)| Item::File(path, text.as_bytes())),
            );
            staged(&tar_of(&items))
        };
        let (read, files) = with_dump("yes");
        let plan = &read.plan;
        assert_eq!(plan["account"]["suspended"], true);
        assert_eq!(plan["mailboxes"][0]["passwordResetRequired"], false);
        assert_eq!(plan["dnsZones"][0]["records"].as_array().unwrap().len(), 2);
        let user = &plan["dbUsers"][0];
        assert_eq!(
            user["authString"],
            "*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9"
        );
        assert_eq!(user["grants"][0]["database"], "bob_wp");
        let rights = user["grants"][0]["privileges"].as_array().unwrap();
        assert!(rights.contains(&"INSERT".into()) && rights.contains(&"TRIGGER".into()));
        let root = "web/bob.example/public_html";
        assert_eq!(plan["domains"][0]["docRoot"], root);
        // The page of a site that is off is no rule of it; the customer's own rules are.
        let htaccess = String::from_utf8(files[&format!("{root}/.htaccess")].clone()).unwrap();
        assert!(
            htaccess.contains("RewriteRule ^ /new/%1 [R=301,L]"),
            "{htaccess}"
        );
        assert!(!htaccess.contains("index.html"), "{htaccess}");

        // Switched off on their own, the zone stays behind, and the mailbox and the database's
        // user wait for new passwords.
        let plan = with_dump("no").0.plan;
        assert_eq!(plan["dnsZones"], serde_json::json!([]));
        assert_eq!(
            said(&plan, "zone-skipped"),
            [
                "the DNS zone of bob.example was switched off at the source, so another server answers for it; its records are not imported"
            ]
        );
        assert_eq!(said(&plan, "mailbox-suspended").len(), 1);
        assert_eq!(plan["mailboxes"][0]["passwordResetRequired"], true);
        assert_eq!(plan["dbUsers"][0]["passwordResetRequired"], true);
        assert!(plan["dbUsers"][0]["authString"].is_null());
    }

    /// Every panel's home passes the same door: PHP lines Apache does not know here are guarded.
    #[test]
    fn php_lines_in_a_hestia_sites_htaccess_are_guarded_and_reach_its_user_ini() {
        let site = tar_of(&[
            Item::Dir("./public_html"),
            Item::File("./public_html/.htaccess", b"php_value memory_limit 256M\n"),
        ]);
        let archive = tar_of(&[
            Item::File("./pam/passwd", b"bob:x:1001:1001::/home/bob:/bin/bash\n"),
            Item::File("./hestia/user.conf", b"PACKAGE='default'\n"),
            Item::File(
                "./web/bob.example/hestia/web.conf",
                b"DOMAIN='bob.example' ALIAS='' BACKEND='PHP-8_2' SUSPENDED='no'\n",
            ),
            Item::File("./web/bob.example/domain_data.tar.gz", &gz(&site)),
        ]);
        let (read, home) = staged(&archive);
        let text = |path: &str| String::from_utf8(home[path].clone()).unwrap();
        assert_eq!(
            text("web/bob.example/public_html/.htaccess"),
            "<IfModule mod_php.c>\nphp_value memory_limit 256M\n</IfModule>\n"
        );
        assert!(text("web/bob.example/public_html/.user.ini").ends_with("\nmemory_limit = 256M\n"));
        let c = codes(&read.plan);
        assert!(c.contains(&"htaccess-php-settings".to_owned()), "{c:?}");
        assert!(!c.contains(&"php-settings-above-site".to_owned()), "{c:?}");
    }
}
