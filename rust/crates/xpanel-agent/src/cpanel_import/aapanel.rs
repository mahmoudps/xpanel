//! One site of an aaPanel server, as `cpanel_fetch/aapanel.py` describes it: `aapanel.json` has the
//! panel's records of the site beside the live configuration of its web server and what that
//! includes, `databases/<name>.sql.gz` the dumps, `cert/` the certificate the web server names,
//! `home/` the site's folder and `mail/<domain>/<mailbox>/` its mail, wherever each lay.
//!
//! aaPanel has no accounts: all sites run as one system user, and each site becomes an account
//! here. The folder of a PHP site becomes `public_html`. An application in another language never
//! had its folder open to visitors, so it gets one beside `public_html`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde::Deserialize;
use serde_json::Value;
use xpanel_core::Result;

use super::cyberpanel::mail_routing;
use super::formats::{
    AccountFacts, Entry, Login, Responder, Source, Walk, account_json, add_domain, add_responder,
    add_wildcard, crypt_hash, home_rel, join, kept_hash, mailbox_address, mailbox_suspended,
    name_account, parent_of, password_notices, rehome, under, unpacked,
};
use super::web_config::{self, Directive, Site, carry, places};
use super::{
    Held, Kind, Planned, ReadResult, ReadState, Services, build_databases, build_db_users,
    build_mailboxes, build_zones, clip, invalid, program_of,
};

#[derive(Default, Deserialize)]
struct Described {
    /// The site's main name, in the form a browser asks for.
    name: String,
    names: Vec<String>,
    /// `nginx`, `apache` or `openlitespeed`: the one that serves the site.
    server: String,
    config: String,
    /// The texts of each file an `include` names, by the words it is named with.
    includes: BTreeMap<String, Vec<String>>,
    /// The folder OpenLiteSpeed calls `$VH_ROOT`.
    served: String,
    /// The folder that comes along, as the records write it and as the disk has it.
    folder: String,
    real: String,
    suspended: bool,
    app: Option<App>,
    passwords: BTreeMap<String, String>,
    /// Names that open a folder of the site.
    bindings: Vec<Binding>,
    /// Sites the panel keeps below a path of this one.
    children: Vec<String>,
    grants: String,
    auth: Value,
    odd_databases: Vec<String>,
    /// Databases of the server that no site has.
    loose_databases: Vec<String>,
    /// The database server did not say what it holds.
    loose_unread: bool,
    /// The folder the panel's record names, where the web server serves another one.
    recorded: String,
    postgresql: Vec<String>,
    other_databases: Vec<String>,
    ftp: Vec<FtpUser>,
    cron: String,
    tasks_left: Vec<String>,
    mailboxes: Vec<Mailbox>,
    /// An address, or `@<domain>` for every unknown one, and where its mail goes.
    forwards: Vec<(String, String)>,
    replies: Vec<Reply>,
    /// The signing key of each mail domain, under the selector `default`.
    dkim: BTreeMap<String, String>,
    /// The zone files of the panel's DNS server.
    zones: BTreeMap<String, String>,
    /// What of the mail settings has no place in this list.
    mail_left: Vec<String>,
    /// Mail domains of the server that no site is named after.
    loose_mail: Vec<String>,
    addresses: Vec<String>,
}

#[derive(Deserialize)]
struct Binding {
    name: String,
    folder: String,
}

#[derive(Deserialize)]
struct FtpUser {
    user: String,
    dir: String,
    password: String,
    active: bool,
}

#[derive(Deserialize)]
struct Mailbox {
    address: String,
    password: String,
    /// In bytes; 0 is no limit.
    quota: u64,
    active: bool,
}

#[derive(Deserialize)]
struct Reply {
    address: String,
    subject: String,
    text: String,
    active: bool,
    /// Seconds between two replies to one sender, and the Unix times it starts and stops at.
    interval: i64,
    start: i64,
    end: i64,
}

/// A project of another language than PHP.
#[derive(Deserialize)]
struct App {
    kind: String,
    command: String,
    port: String,
    version: String,
    /// The names of its variables: their values can be secrets and stay at the source.
    variables: Vec<String>,
}

pub(super) fn read(
    src: Source<'_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    // The parser's own words can quote the file, which holds password hashes.
    let d: Described = docs
        .get("aapanel.json")
        .and_then(|t| serde_json::from_str(t).ok())
        .ok_or_else(|| invalid("the stream's aapanel.json is not readable"))?;
    name_account(&mut w.s, "aapanel", &d.name, target, &d.folder)?;
    if d.real != d.folder {
        w.s.old_homes.push(d.real.clone());
    }
    let place = match &d.app {
        None => "public_html".to_owned(),
        Some(_) => "application".to_owned(),
    };
    w.s.old_home_place = place.clone();
    let sites = configured(&d);
    let main = main_site(&d, &sites);
    let root = join(&place, &root_of(&d, &main).unwrap_or_default());
    if d.app.is_none() {
        w.hold_htaccess(&root);
        for b in &d.bindings {
            w.hold_htaccess(&binding_root(&d, &sites, b, &place));
        }
    }
    w.walk(src, &mut |w, e, body| on_entry(&place, w, e, body))?;
    finish(d, &sites, &main, &root, &place, w, now_iso)
}

fn on_entry(place: &str, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    let path = e.path.as_str();
    if let Some(rel) = under(path, "home") {
        let map = |t: &str| under(t, "home").map(|t| join(place, t));
        return w.home(&join(place, rel), e, body, &map);
    }
    if let Some((domain, rest)) = under(path, "mail").and_then(|r| r.split_once('/')) {
        let mut parts = rest.splitn(3, '/');
        let (local, inner) = (parts.next().unwrap_or_default(), parts.next());
        // A mailbox's Sieve scripts lie among its mail.
        if matches!(inner, Some(".dovecot.sieve" | "sieve")) {
            return w.sieve(format!("{local}@{domain}"), e, body);
        }
        return w.home(path, e, body, &|t| under(t, "mail").map(|_| t.to_owned()));
    }
    if e.kind != Kind::File || path == "aapanel.json" {
        return Ok(());
    }
    if let Some(db) = under(path, "databases").and_then(|f| f.strip_suffix(".sql.gz")) {
        return w.dump(db, path, &mut unpacked(body)?, true);
    }
    if let Some(name) = under(path, "cert")
        && let Some(pem) = w.pem(body, path)?
    {
        let store = match name.contains("privkey") {
            true => &mut w.s.keys,
            false => &mut w.s.certs,
        };
        store.insert(path.to_owned(), pem);
    }
    Ok(())
}

/// Every server block of the site's configuration.
fn configured(d: &Described) -> Vec<Site> {
    let include = |path: &str| d.includes.get(path).cloned();
    // Folders the panel adds to every site for itself.
    let own = |x: &Directive| {
        let word = x.args.last().map_or("", String::as_str);
        match x.name.as_str() {
            "location" => word.starts_with("/purge") || word.starts_with("/.well-known"),
            "include" | "includeoptional" => word.contains("/vhost/"),
            // The way to the site's own application, which the review names with its port.
            "proxy_pass" | "proxypass" => d.app.as_ref().is_some_and(|app| {
                let port = word.trim_end_matches('/').rsplit(':').next();
                !app.port.is_empty() && port == Some(app.port.as_str())
            }),
            _ => false,
        }
    };
    let source = web_config::Source {
        include: &include,
        own: &own,
    };
    match d.server.as_str() {
        "apache" => web_config::apache_sites(&d.config, &source),
        "openlitespeed" => {
            vec![web_config::litespeed_site(
                &with_includes(d, &d.config, 0),
                &d.served,
                &d.name,
            )]
        }
        _ => web_config::nginx_sites(&d.config, &source),
    }
}

/// An OpenLiteSpeed configuration with the files it includes in their places, a file of rewrite
/// rules as the `rules` they are.
fn with_includes(d: &Described, text: &str, depth: usize) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let named = line.trim().strip_prefix("include ").map(str::trim);
        match named.and_then(|n| d.includes.get(n)) {
            Some(texts) if depth < 8 => {
                for t in texts {
                    let text = with_includes(d, t, depth + 1);
                    let rules = text.lines().any(|l| l.trim().starts_with("Rewrite"));
                    out.push_str(&match rules {
                        true => format!("rules <<<END_rules\n{text}\nEND_rules\n"),
                        false => text + "\n",
                    });
                }
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// The `ServerName` aaPanel makes for each Apache site: eight hexadecimal digits before its domain.
fn apache_own_name(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(label, _)| label.len() == 8 && label.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_bindings(d: &Described, site: &Site) -> bool {
    let bound = |n: &String| d.bindings.iter().any(|b| b.name == ascii(n));
    !site.names.is_empty() && site.names.iter().all(bound)
}

/// What the blocks of the site itself say together: its HTTP side beside its HTTPS side.
fn main_site(d: &Described, sites: &[Site]) -> Site {
    let mut main = Site::default();
    for site in sites.iter().filter(|s| !is_bindings(d, s)) {
        main.add(site.clone());
    }
    main
}

/// The folder the web server serves, below the one that came along.
fn root_of(d: &Described, site: &Site) -> Option<String> {
    let root = site.root.as_deref()?;
    home_rel(root, &d.folder).or_else(|| home_rel(root, &d.real))
}

fn binding_root(d: &Described, sites: &[Site], b: &Binding, place: &str) -> String {
    let live = sites
        .iter()
        .find(|s| s.names.iter().any(|n| ascii(n) == b.name));
    let recorded = || home_rel(&format!("{}/{}", d.folder, b.folder), &d.folder);
    let rel = live.and_then(|s| root_of(d, s)).or_else(recorded);
    join(place, &rel.unwrap_or_default())
}

/// The form of `name` a browser asks for. The panel writes a name as it was typed.
fn ascii(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    idna::domain_to_ascii(&lower).unwrap_or(lower)
}

fn finish(
    d: Described,
    sites: &[Site],
    main: &Site,
    root: &str,
    place: &str,
    mut w: Walk<'_>,
    now_iso: &str,
) -> Result<ReadResult> {
    let s = &mut w.s;
    let mut domains = Vec::new();
    // The server refuses a site whose folder is the application's own.
    let served = if d.app.is_some() { "public_html" } else { root };
    add_domain(
        s,
        &mut domains,
        &d.name,
        "primary",
        None,
        served,
        main.php.clone(),
    );
    if domains.is_empty() {
        return Err(invalid("the archive has no valid main domain"));
    }
    let mut bindings: Vec<(&Binding, String)> = Vec::new();
    for b in &d.bindings {
        let folder = binding_root(&d, sites, b, place);
        let php = sites
            .iter()
            .find(|s| s.names.iter().any(|n| ascii(n) == b.name))
            .and_then(|s| s.php.clone())
            .or_else(|| main.php.clone());
        let parent = parent_of(&domains, &b.name);
        let kind = if parent.is_some() {
            "subdomain"
        } else {
            "addon"
        };
        add_domain(
            s,
            &mut domains,
            &b.name,
            kind,
            parent.as_deref(),
            &folder,
            php,
        );
        bindings.push((b, folder));
    }
    let mut wildcards = Vec::new();
    // The web server's names count beside the record's: a name added by hand is only there.
    let live = main.names.iter().map(|n| ascii(n));
    let names: BTreeSet<String> = d.names.iter().cloned().chain(live).collect();
    for alias in names.iter().filter(|n| **n != d.name) {
        if alias.strip_prefix("www.") == Some(d.name.as_str()) || alias == "_" {
            continue;
        }
        match alias.strip_prefix("*.") {
            Some(parent) => wildcards.push(parent.to_owned()),
            None if !d.names.contains(alias) && apache_own_name(alias) => {}
            None => add_domain(s, &mut domains, alias, "alias", Some(&d.name), served, None),
        }
    }
    for parent in &wildcards {
        add_wildcard(s, &mut domains, parent, None, None);
    }
    domains[0].force_https = main.force_https;
    for x in domains.iter_mut().filter(|x| x.kind != "alias") {
        x.suspended = d.suspended;
    }
    let own: BTreeSet<String> = domains.iter().map(|x| x.name.clone()).collect();
    let account = account_json(
        s,
        &d.name,
        AccountFacts {
            contact: None,
            plan: None,
            ips: d.addresses.clone(),
            disk_quota_mb: None,
            bandwidth_mb: None,
            caps: serde_json::Map::new(),
        },
    );
    s.warn(
        "password-not-kept",
        "aaPanel has no sign-in for a site; set a password for the new account",
        None,
    );
    s.postgresql.extend(d.postgresql.iter().cloned());
    s.grants = Some(d.grants.clone());
    s.db_auth = Some(d.auth.to_string());
    let (databases, db_map) = build_databases(s);
    let (db_users, remote) = build_db_users(s, &db_map);
    let new_home = join(&s.new_home(), place);
    let cron = rehome(&d.cron, &s.old_homes, &new_home);
    s.cron = Some(cron.unwrap_or_else(|| d.cron.clone()));
    let mut mailboxes = mailboxes(s, &d, &own);
    let ftp_accounts = ftp_accounts(s, &d, &own, &mut mailboxes, place);
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);
    let mail = mail_routing(s, &own, &mailboxes, &d.forwards);
    s.zones.extend(d.zones.clone());
    let zones = build_zones(s, &own);
    for (domain, pem) in &d.dkim {
        s.dkim
            .insert(domain.clone(), ("default".to_owned(), pem.clone()));
    }
    name_the_rest(s, &d);
    let bound = bindings.iter().filter_map(|(b, folder)| {
        let mut live = sites.iter();
        let site = live.find(|x| x.names.iter().any(|n| ascii(n) == b.name))?;
        Some((b.name.as_str(), folder.as_str(), site))
    });
    let places = places(&domains);
    for (name, folder, site) in std::iter::once((d.name.as_str(), root, main)).chain(bound) {
        // No web server reads an `.htaccess` in the folder of an application.
        if d.app.is_some() {
            for (code, message) in site.named(name) {
                w.s.warn(code, message, None);
            }
        } else {
            let passwords = |file: &str| d.passwords.get(file).cloned();
            carry(&mut w, name, folder, site, &places, &passwords)?;
        }
    }
    w.release_htaccess()?;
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
            limits: Held::Never,
        },
    };
    w.finish(planned, now_iso)
}

fn ftp_accounts(
    s: &mut ReadState,
    d: &Described,
    own: &BTreeSet<String>,
    mailboxes: &mut [Value],
    place: &str,
) -> Vec<Value> {
    let mut out = Vec::new();
    for f in &d.ftp {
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
        let login = format!("{}@{}", f.user.to_ascii_lowercase(), d.name);
        let folder = home_rel(&f.dir, &d.folder).or_else(|| home_rel(&f.dir, &d.real));
        let before = out.len();
        super::add_ftp(
            s,
            own,
            mailboxes,
            &mut out,
            &login,
            folder.map(|rel| join(place, &rel)),
            crypt_hash(&f.password),
        );
        if out.len() > before {
            s.warn(
                "ftp-account-renamed",
                format!(
                    "FTP account {} signs in as {} here",
                    clip(&f.user, 64),
                    clip(&login, 100)
                ),
                None,
            );
        }
    }
    out
}

/// What the site has at the source and an import does not make here.
fn name_the_rest(s: &mut ReadState, d: &Described) {
    if d.config.is_empty() {
        s.warn(
            "web-config-not-imported",
            format!(
                "the web server's own configuration of {} was not found; check its folder and its rules here",
                d.name
            ),
            None,
        );
    }
    let named = |all: &[String]| (!all.is_empty()).then(|| clip(&all.join(", "), 1000));
    if let Some(app) = &d.app {
        s.warn(
            "app-not-carried",
            format!(
                "{} is a {} application and does not start here by itself: its files are in the folder application; set it up in Application Manager with the command {}",
                d.name,
                clip(&app.kind, 40),
                clip(&program_of(&app.command), 200)
            ),
            None,
        );
        if !app.port.is_empty() || !app.version.is_empty() {
            s.warn(
                "app-not-carried",
                format!(
                    "the application of {} ran at the source on port {} with version {}",
                    d.name,
                    clip(&app.port, 20),
                    clip(&app.version, 60)
                ),
                None,
            );
        }
        if let Some(names) = named(&app.variables) {
            s.warn(
                "app-not-carried",
                format!("the application of {} needs these variables, whose values stayed at the source: {names}", d.name),
                None,
            );
        }
    }
    if let Some(paths) = named(&d.children) {
        s.warn(
            "web-config-not-imported",
            format!("these paths were sites of their own in aaPanel; here each is a folder of its site and runs the site's PHP version: {paths}"),
            None,
        );
    }
    if let Some(names) = named(&d.odd_databases) {
        s.warn(
            "database-skipped",
            format!("these databases have names that cannot be dumped; rename each one at the source and transfer the site again: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.other_databases) {
        s.warn(
            "database-skipped",
            format!("these databases are of a kind this server does not move: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.loose_databases) {
        s.warn(
            "databases-unassigned",
            format!("aaPanel does not say which site these databases of the old server belong to; when one is this site's, give it to the site there and transfer the site again: {names}"),
            None,
        );
    }
    if d.loose_unread {
        s.warn(
            "databases-unassigned",
            "the old database server did not list its databases, so one that aaPanel has no record of is not named here; look for it there",
            None,
        );
    }
    if !d.recorded.is_empty() {
        s.warn(
            "files-not-in-backup",
            format!(
                "aaPanel's record names the folder {} and the web server serves {}: only the second one is moved; copy what the site needs of the first",
                clip(&d.recorded, 300),
                clip(&d.folder, 300)
            ),
            None,
        );
    }
    if let Some(names) = named(&d.tasks_left) {
        s.warn(
            "scheduled-task-not-imported",
            format!("these tasks of aaPanel are not imported, each being switched off, a backup of its own, a script of several lines, one that runs with the panel's programs or one that names no site: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.mail_left) {
        s.warn(
            "mail-not-carried",
            format!("these mail settings of aaPanel are not moved; set each again here where it is still needed: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.loose_mail) {
        s.warn(
            "mail-not-carried",
            format!("no site of aaPanel has the name of these mail domains, so their mailboxes are not moved with any; make a site of that name there and transfer it: {names}"),
            None,
        );
    }
}

/// The mailboxes, their passwords, sizes, filters and automatic replies.
fn mailboxes(s: &mut ReadState, d: &Described, own: &BTreeSet<String>) -> Vec<Value> {
    for b in &d.mailboxes {
        let Some((local, domain)) = mailbox_address(s, own, &b.address) else {
            continue;
        };
        s.mail_passwd
            .entry(domain.clone())
            .or_default()
            .push(local.clone());
        s.mail_quota
            .entry(domain.clone())
            .or_default()
            .insert(local.clone(), b.quota);
        if !b.active {
            mailbox_suspended(s, &b.address);
        } else if let Some(hash) = kept_hash(s, Login::Mailbox, &b.password) {
            s.mail_shadow.entry(domain).or_default().insert(local, hash);
        }
    }
    for r in &d.replies {
        add_responder(
            s,
            own,
            Responder {
                address: &r.address,
                enabled: r.active,
                subject: &r.subject,
                body: &r.text,
                html: true,
                start: (r.start > 0).then_some(r.start),
                end: (r.end > 0).then_some(r.end),
                interval_hours: Some((r.interval + 3599) / 3600),
            },
        );
    }
    super::filters::add(s, own);
    build_mailboxes(s, own)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::formats::tests::{Item, codes, gz, plan_of, staged, tar_of};

    /// What the panel writes for each PHP site.
    const SITE: &str = r#"server
{
    listen 80;
    listen 443 ssl http2 ;
    server_name bob.example www.bob.example extra.bob.example;
    index index.php index.html index.htm default.php default.htm default.html;
    root /data/web/bob/public;
    include /www/server/panel/vhost/nginx/extension/bob.example/*.conf;
    #HTTP_TO_HTTPS_START
    if ($server_port !~ 443){
        rewrite ^(/.*)$ https://$host$1 permanent;
    }
    #HTTP_TO_HTTPS_END
    ssl_certificate    /www/server/panel/vhost/cert/bob.example/fullchain.pem;
    ssl_certificate_key    /www/server/panel/vhost/cert/bob.example/privkey.pem;
    ssl_protocols TLSv1.1 TLSv1.2 TLSv1.3;
    add_header Strict-Transport-Security "max-age=31536000";
    error_page 497  https://$host$request_uri;
	include /www/server/panel/vhost/nginx/dir_auth/bob.example/*.conf;
    include /www/server/panel/vhost/nginx/redirect/bob.example/*.conf;
    error_page 404 /404.html;
    error_page 502 /502.html;
    include enable-php-82.conf;
    include /www/server/panel/vhost/rewrite/bob.example.conf;
    location ~ ^/(\.user.ini|\.htaccess|\.git|\.env|\.svn|\.project|LICENSE|README.md)
    {
        return 404;
    }
    location ~ \.well-known{
        allow all;
    }
    if ( $uri ~ "^/\.well-known/.*\.(php|jsp|py|js|css|lua|ts|go|zip|tar\.gz|rar|7z|sql|bak)$" ) {
        return 403;
    }
    location ^~ /wiki {
        include enable-php-74.conf;
    }
    location ~ .*\.(gif|jpg|jpeg|png|bmp|swf)$
    {
        expires      30d;
        error_log /dev/null;
        access_log /dev/null;
    }
    access_log  /www/wwwlogs/bob.example.log;
    error_log  /www/wwwlogs/bob.example.error.log;
}
    server
    {
        listen 80;
        server_name forum.example;
        root /data/web/bob/forum;
        include enable-php-81.conf;
    }
"#;

    fn site() -> Value {
        let php = |v: &str| {
            format!(
                "location ~ [^/]\\.php(/|$) {{ try_files $uri =404; fastcgi_pass unix:/tmp/php-cgi-{v}.sock; fastcgi_index index.php; include fastcgi.conf; include pathinfo.conf; }}"
            )
        };
        json!({
            "name": "bob.example",
            "names": ["www.bob.example", "shop.example", "bob.example"],
            "server": "nginx",
            "config": SITE,
            "includes": {
                "enable-php-82.conf": [php("82")],
                "enable-php-81.conf": [php("81")],
                "enable-php-74.conf": [php("74")],
                "/www/server/panel/vhost/nginx/extension/bob.example/*.conf": [],
                "/www/server/panel/vhost/nginx/dir_auth/bob.example/*.conf": [
                    "location ^~ /admin {\n auth_basic \"Staff\";\n auth_basic_user_file /www/server/pass/bob.example/admin.pass;\n include enable-php-82.conf;\n}\n"
                ],
                "/www/server/panel/vhost/nginx/redirect/bob.example/*.conf": [
                    "rewrite ^/news(.*) https://bob.example/archive/$1 permanent;\n"
                ],
                "/www/server/panel/vhost/rewrite/bob.example.conf": [
                    "if (!-e $request_filename) { rewrite ^/(.*)$ /index.php/$1 last; }\n"
                ],
            },
            "served": "/data/web/bob", "folder": "/data/web/bob", "real": "/disk2/bob",
            "suspended": false, "app": null,
            "passwords": { "/www/server/pass/bob.example/admin.pass": "ann:abJnggxhB/yWI\n" },
            "bindings": [{ "name": "forum.example", "folder": "forum" }],
            "children": ["wiki"],
            "grants": "GRANT USAGE ON *.* TO `bob_u`@`localhost`;\nGRANT ALL PRIVILEGES ON `bob-site.db`.* TO `bob_u`@`localhost`;",
            "auth": { "bob_u": { "localhost": {
                "auth_plugin": "mysql_native_password",
                "pass_hash": "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19",
            } } },
            "odd_databases": [], "loose_databases": ["orphan"], "postgresql": [],
            "other_databases": ["cache (redis)"],
            "ftp": [
                { "user": "uploads", "dir": "/data/web/bob/public/up", "password": "$6$salt$abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz12345678", "active": true },
                { "user": "gone", "dir": "/data/web/bob", "password": "", "active": false },
            ],
            "cron": "5 3 * * * /www/server/php/82/bin/php /data/web/bob/job.php",
            "tasks_left": ["nightly backup"], "loose_unread": true, "recorded": "/data/web/bob-old",
            "mailboxes": [
                { "address": "info@bob.example", "password": "$1$abcdefgh$0123456789abcdefghijkl", "quota": 1073741824, "active": true },
                { "address": "gone@bob.example", "password": "$1$abcdefgh$0123456789abcdefghijkl", "quota": 0, "active": false },
            ],
            "forwards": [
                ["info@bob.example", "info@bob.example"], ["info@bob.example", "friend@elsewhere.example"],
                ["@bob.example", "info@bob.example"],
            ],
            "replies": [{ "address": "info@bob.example", "subject": "Away", "text": "<p>Back on Monday</p>", "active": true, "interval": 86400, "start": 0, "end": -1 }],
            "dkim": { "bob.example": "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n" },
            "mail_left": ["relayhost [relay.example]:587"], "loose_mail": ["other.example"],
            "zones": { "bob.example": "$TTL 86400\nbob.example. IN SOA ns1.host.example. admin.bob.example. ( 2026122701 3600 1800 1209600 1800 )\nbob.example. 86400 IN NS ns1.host.example.\nbob.example. 14400 IN A 192.0.2.9\nwww 14400 IN A 192.0.2.9\n" },
            "addresses": ["192.0.2.9"],
        })
    }

    fn stream(described: &Value, content: &[Item<'_>]) -> Vec<u8> {
        let text = described.to_string();
        let sql = gz(b"CREATE TABLE t (id int);\n");
        let mut items = vec![
            Item::Dir("./"),
            Item::File("./databases/bob-site.db.sql.gz", &sql),
            Item::File("./aapanel.json", text.as_bytes()),
        ];
        items.extend(content.iter().map(|i| match i {
            Item::File(p, d) => Item::File(p, d),
            Item::Dir(p) => Item::Dir(p),
            Item::Symlink(p, t) => Item::Symlink(p, t),
            Item::Hardlink(p, t) => Item::Hardlink(p, t),
        }));
        gz(&tar_of(&items))
    }

    #[test]
    fn a_site_of_aapanel_becomes_an_account_with_what_its_records_and_its_web_server_say() {
        let (read, files) = staged(&stream(
            &site(),
            &[
                Item::Dir("home"),
                Item::File("home/public/index.php", b"<?php"),
                Item::File("home/public/admin/index.php", b"<?php"),
                Item::File("home/forum/index.html", b"forum"),
                Item::Symlink("home/public/media", "/data/web/bob/media"),
                Item::File("home/media/a.txt", b"a"),
                Item::Dir("mail/bob.example"),
                Item::File("mail/bob.example/info/cur/1", b"Subject: hi\n"),
                Item::File(
                    "mail/bob.example/info/sieve/office.sieve",
                    b"require \"fileinto\";\nif header :contains \"subject\" \"bill\" { fileinto \"Bills\"; }\n",
                ),
                Item::Symlink("mail/bob.example/info/.dovecot.sieve", "sieve/office.sieve"),
            ],
        ));
        let plan = &read.plan;
        assert_eq!(plan["format"], "aapanel");
        assert_eq!(plan["account"]["sourceIps"], json!(["192.0.2.9"]));
        let domains = plan["domains"].as_array().unwrap();
        let named = |name: &str| domains.iter().find(|d| d["name"] == name);
        let main = named("bob.example").unwrap();
        assert_eq!(main["kind"], "primary");
        assert_eq!(main["docRoot"], "public_html/public");
        assert_eq!(main["phpVersion"], "8.2");
        assert_eq!(main["forceHttps"], true);
        // One name is only in the record, the other only in the web server's configuration.
        assert_eq!(named("shop.example").unwrap()["kind"], "alias");
        assert_eq!(named("extra.bob.example").unwrap()["kind"], "alias");
        assert!(named("www.bob.example").is_none());
        let forum = named("forum.example").unwrap();
        assert_eq!(forum["docRoot"], "public_html/forum");
        assert_eq!(forum["phpVersion"], "8.1");

        let text = |path: &str| {
            let found = files
                .get(path)
                .unwrap_or_else(|| panic!("{path} in {:?}", files.keys()));
            String::from_utf8(found.clone()).unwrap()
        };
        assert_eq!(text("public_html/public/index.php"), "<?php");
        let rules = text("public_html/public/.htaccess");
        assert!(rules.contains("/archive/"), "{rules}");
        assert!(rules.contains("index.php"), "{rules}");
        assert!(text("public_html/public/admin/.htaccess").contains("AuthName \"Staff\""));
        assert_eq!(
            text(".htpasswds/public_html/public/admin/passwd"),
            "ann:abJnggxhB/yWI\n"
        );

        assert_eq!(plan["databases"][0]["name"], "bobexample_bob_site_db");
        assert_eq!(plan["dbUsers"].as_array().map(Vec::len), Some(1));
        let cron = plan["cronJobs"].to_string();
        assert!(!cron.contains("/data/web/bob"), "{cron}");
        assert!(cron.contains("public_html/job.php"), "{cron}");
        let ftp = plan["ftpAccounts"].as_array().unwrap();
        assert_eq!(ftp.len(), 1);
        assert!(ftp[0].to_string().contains("public_html/public/up"));

        let boxes = plan["mailboxes"].as_array().unwrap();
        let info = boxes
            .iter()
            .find(|m| m["address"] == "info@bob.example")
            .unwrap();
        assert_eq!(info["quotaMb"], 1024, "{info}");
        assert_eq!(files["mail/bob.example/info/cur/1"], b"Subject: hi\n");
        assert!(!files.keys().any(|f| f.contains("sieve")));
        assert_eq!(
            plan["mail"][0]["defaultAddress"],
            json!({ "kind": "forward", "to": ["info@bob.example"] }),
            "{}",
            plan["mail"]
        );
        assert!(
            plan["mail"]
                .to_string()
                .contains("friend@elsewhere.example")
        );
        assert!(
            plan["autoresponders"]
                .to_string()
                .contains("Back on Monday")
        );
        assert!(plan["mailFilters"].to_string().contains("Bills"));
        assert_eq!(read.dkim["bob.example"].0, "default");
        assert_eq!(plan["dnsZones"][0]["zone"], "bob.example");
        // Every service is answered for: the panel has no limits, and only the server itself says
        // which programs run for the site.
        let held: Vec<String> = plan["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let word = |key: &str| s[key].as_str().unwrap().to_owned();
                format!("{} {} {}", word("service"), word("held"), s["found"])
            })
            .collect();
        assert_eq!(
            held,
            [
                "web read 2",
                "php read 2",
                "databases read 1",
                "mail read 3",
                "dns read 1",
                "ftp read 1",
                "cron read 1",
                "certificates read 0",
                "limits never 0",
                "programs unsaid 0",
            ]
        );

        let said = codes(plan);
        assert!(!said.contains(&"forwarder-keeps-copy".to_owned()));
        for code in [
            "mailbox-suspended",
            "web-config-not-imported",
            "databases-unassigned",
            "database-skipped",
            "ftp-account-skipped",
            "scheduled-task-not-imported",
            "files-not-in-backup",
            "mail-not-carried",
            "password-not-kept",
        ] {
            assert!(said.contains(&code.to_owned()), "{code} in {said:?}");
        }
        assert!(!plan["warnings"].to_string().contains("$6$salt$"));
    }

    #[test]
    fn a_link_into_the_old_folder_leads_to_the_new_one() {
        let (_, _) = staged(&stream(&site(), &[Item::Dir("home")]));
        let s = super::ReadState {
            old_homes: vec!["/data/web/bob".to_owned()],
            old_home_place: "public_html".to_owned(),
            ..super::ReadState::default()
        };
        let to = |target: &str, dir: &str| super::super::link_into_home(target, &s, dir);
        assert_eq!(
            to("/data/web/bob/media", "public_html/public").as_deref(),
            Some("../../public_html/media")
        );
        assert_eq!(to("/data/web/bobby/x", "public_html"), None);
    }

    #[test]
    fn an_application_keeps_its_files_out_of_the_public_folder_and_is_named() {
        let mut described = site();
        described["config"] = json!(
            "server { listen 80; server_name bob.example; location / { proxy_pass http://127.0.0.1:3903; } location /live { proxy_pass http://127.0.0.1:4000; } deny 192.0.2.7; }"
        );
        described["bindings"] = json!([]);
        described["children"] = json!([]);
        described["app"] = json!({
            "kind": "Node", "command": "npm run start", "port": "3903", "version": "v22.1.0",
            "variables": ["API_KEY"],
        });
        let (read, files) = staged(&stream(
            &described,
            &[
                Item::Dir("home"),
                Item::File("home/server.js", b"js"),
                Item::File("home/.env", b"API_KEY=x\n"),
            ],
        ));
        assert_eq!(read.plan["domains"][0]["docRoot"], "public_html");
        assert_eq!(files["application/server.js"], b"js");
        assert!(!files.keys().any(|f| f.starts_with("public_html/server")));
        let said = read.plan["warnings"].to_string();
        for part in ["npm run start", "3903", "v22.1.0", "API_KEY"] {
            assert!(said.contains(part), "{part} in {said}");
        }
        // The other lines of its web server are named: nothing reads an `.htaccess` here.
        for part in ["127.0.0.1:4000", "192\\\\.0\\\\.2\\\\.7"] {
            assert!(said.contains(part), "{part} in {said}");
        }
        assert!(!said.contains("proxy_pass http://127.0.0.1:3903"), "{said}");
    }

    #[test]
    fn the_rules_of_a_site_pass_over_a_site_in_its_folder_and_its_other_lines_are_named() {
        let mut described = site();
        let config = SITE.replace("/data/web/bob/forum", "/data/web/bob/public/forum");
        described["config"] = json!(config);
        described["bindings"] = json!([{ "name": "forum.example", "folder": "public/forum" }]);
        let (read, files) = staged(&stream(
            &described,
            &[
                Item::Dir("home"),
                Item::File("home/public/forum/index.html", b"forum"),
            ],
        ));
        let rules = String::from_utf8(files["public_html/public/.htaccess"].clone()).unwrap();
        let after = rules.split("RewriteEngine On\n").nth(1).unwrap();
        let mut lines = after.lines();
        assert_eq!(
            lines.next(),
            Some(r"RewriteCond %{HTTP_HOST} ^(?:www\.)?(?:forum\.example)(?::\d+)?$ [NC]")
        );
        let skipped = lines.next().unwrap();
        let count = lines.filter(|l| l.starts_with("RewriteRule ")).count();
        assert!(count > 0, "{rules}");
        assert_eq!(skipped, format!("RewriteRule ^ - [S={count}]"));
        let said = read.plan["warnings"].to_string();
        let start = "the folder of forum.example lies in the folder of bob.example, so these settings of that site now count for it too: ";
        let named = said.split(start).nth(1).unwrap().split('"').next().unwrap();
        assert!(named.contains("Strict-Transport-Security"), "{named}");
    }

    #[test]
    fn a_site_that_is_off_arrives_suspended_and_a_broken_record_is_refused_without_its_words() {
        let mut described = site();
        described["suspended"] = json!(true);
        let plan = plan_of(&stream(&described, &[Item::Dir("home")]))
            .unwrap()
            .plan;
        assert_eq!(plan["domains"][0]["suspended"], true);

        described["ftp"] = json!("$6$secret");
        let refused = plan_of(&stream(&described, &[Item::Dir("home")]))
            .err()
            .unwrap();
        assert!(!format!("{refused:?}").contains("secret"));
    }

    #[test]
    fn openlitespeed_and_apache_say_the_same_of_a_site() {
        let mut described = site();
        described["bindings"] = json!([]);
        described["server"] = json!("openlitespeed");
        described["served"] = json!("/data/web/bob");
        described["config"] = json!(
            "docRoot $VH_ROOT/public\nextprocessor bob.example {\n  type lsapi\n  path /usr/local/lsws/lsphp82/bin/lsphp\n}\nphpIniOverride  {\nphp_admin_value open_basedir \"/tmp/:/data/web/bob/\"\n}\nrewrite  {\n  enable 1\n  autoLoadHtaccess 1\n  include /www/rules/*.conf\n}\n"
        );
        described["includes"] =
            json!({ "/www/rules/*.conf": ["RewriteRule ^/go$ /there [R=302,L]\n"] });
        let (read, files) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(read.plan["domains"][0]["docRoot"], "public_html/public");
        assert_eq!(read.plan["domains"][0]["phpVersion"], "8.2");
        let rules = String::from_utf8(files["public_html/public/.htaccess"].clone()).unwrap();
        assert!(rules.contains("/there [R=302,L]"), "{rules}");

        described["server"] = json!("apache");
        described["config"] = json!(
            "<VirtualHost *:80>\n    ServerName dc8cf507.bob.example\n    ServerAlias bob.example www.bob.example\n    DocumentRoot \"/data/web/bob/public\"\n    <FilesMatch \\.php$>\n        SetHandler \"proxy:unix:/tmp/php-cgi-82.sock|fcgi://localhost\"\n    </FilesMatch>\n</VirtualHost>\n"
        );
        described["includes"] = json!({});
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(read.plan["domains"][0]["docRoot"], "public_html/public");
        assert_eq!(read.plan["domains"][0]["phpVersion"], "8.2");
        assert!(
            !read.plan["domains"]
                .to_string()
                .contains("dc8cf507.bob.example")
        );
    }
}
