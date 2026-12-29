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
    Entry, Login, Responder, Source, Walk, add_domain, add_responder, add_wildcard,
    add_wildcard_name, crypt_hash, home_rel, join, kept_hash, mailbox_address, mailbox_suspended,
    name_account, parent_of, password_notices, rehome, under, unlimited_account, unpacked,
};
use super::web_config::{self, Above, Directive, Site, carry, places};
use super::{
    Held, Kind, Planned, ReadResult, ReadState, Services, build_databases, build_db_users,
    build_mailboxes, build_zones, clip, invalid, mail_route, program_of,
};
use crate::directory_privacy::is_des_hash;

/// The end of the name that the script gives a site without a domain.
const MADE_UP: &str = ".internal";

#[derive(Default, Deserialize)]
struct Described {
    /// The site's main name, in the form a browser asks for.
    name: String,
    names: Vec<String>,
    /// The name of the panel's record: a project of another language has one that is no domain.
    #[serde(default)]
    recorded_name: String,
    /// The names a visitor writes with a port, as `name:port`.
    #[serde(default)]
    ports: Vec<String>,
    /// The day the panel switches the site off, as `YYYY-MM-DD`.
    #[serde(default)]
    ends: String,
    /// `nginx`, `apache` or `openlitespeed`: the one that serves the site.
    server: String,
    config: String,
    /// The texts of each file an `include` names, by the words it is named with.
    includes: BTreeMap<String, Vec<String>>,
    /// The web server's own file with those it includes, but for the files of the sites, each with
    /// its path: what stands outside every site counts for this one too.
    #[serde(default)]
    server_files: Vec<(String, String)>,
    /// The settings of the PHP-FPM pool of each PHP version, which all its sites share.
    #[serde(default)]
    php_pools: BTreeMap<String, BTreeMap<String, String>>,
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
    /// Sites of the panel's Docker page, which belong to none of the others.
    #[serde(default)]
    docker_sites: Vec<String>,
    grants: String,
    auth: Value,
    odd_databases: Vec<String>,
    /// Databases that are recorded with another site and that this one's settings sign in to.
    #[serde(default)]
    shared_databases: Vec<String>,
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
    /// The lines of `cron` that a crontab of the server itself holds, not the panel's list.
    #[serde(default)]
    cron_own: Vec<String>,
    tasks_left: Vec<String>,
    /// Whether the panel's mail server is installed; an older archive does not say.
    #[serde(default)]
    mail_server: Option<bool>,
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
    /// A mail domain that no site has a name of: it has no website at the source.
    #[serde(default)]
    mail_only: bool,
    /// The site's domains that the mail server takes mail for.
    mail_domains: Vec<String>,
    addresses: Vec<String>,
    /// The panel's firewall, where it is on for the site.
    #[serde(default)]
    firewall: Option<Firewall>,
}

/// What the panel's firewall refuses by rules it was not installed with.
#[derive(Deserialize)]
struct Firewall {
    folder: String,
    /// How many addresses and ranges are refused, and the first of them.
    blocked: u64,
    addresses: Vec<String>,
    /// The name of each kind of rule in the firewall's files, with how many there are.
    rules: Vec<String>,
    /// `<requests>/<seconds>`, behind a path where it is that path's alone.
    limits: Vec<String>,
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
    let sites = configured(&d);
    let main = main_site(&d, &sites);
    // In place the folder itself becomes the home, where the served one lies inside it, and that of
    // a mail domain without a site becomes the folder of its mail.
    let in_place = w.s.recorder.is_some();
    let inside = in_place && root_of(&d, &main).is_some_and(|r| !r.is_empty());
    let place = match &d.app {
        None if in_place && d.mail_only => format!("mail/{}", d.name),
        None if inside => String::new(),
        None => "public_html".to_owned(),
        Some(_) => "application".to_owned(),
    };
    w.s.old_home_place = place.clone();
    let new_home = w.s.new_home();
    w.s.recorded(|r| r.put_home_at(new_home, &place));
    let root = match d.mail_only {
        true => "public_html".to_owned(),
        false => join(&place, &root_of(&d, &main).unwrap_or_default()),
    };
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
    if d.server == "openlitespeed" {
        let config = with_includes(d, &d.config, 0);
        return vec![web_config::litespeed_site(&config, &d.served, &d.name)];
    }
    let read = |text: &str| match d.server.as_str() {
        "apache" => web_config::apache(text, &source),
        _ => web_config::nginx(text, &source),
    };
    // A file beside those of the sites stands inside the `http` block of nginx.
    let around = d.server_files.iter().map(|(path, text)| {
        let beside = path.contains("/vhost/") && d.server != "apache";
        let text = if beside {
            &format!("http {{\n{text}\n}}")
        } else {
            text
        };
        (path.as_str(), read(text))
    });
    let around: Vec<(&str, Vec<Directive>)> = around.collect();
    let mut above = Above::default();
    for (_, all) in &around {
        above.keep_all(all);
    }
    let config = read(&d.config);
    let mut sites: Vec<Site> = web_config::hosts(&config)
        .into_iter()
        .map(|host| web_config::one_host(&above.with(host), &source))
        .collect();
    for site in &mut sites {
        // The panel's own names would make each block one of some names of the site.
        let names = std::mem::take(&mut site.names).into_iter();
        let meant = |n: &String| d.names.contains(&ascii(n)) || !apache_own_name(&ascii(n));
        site.set_names(names.filter(meant).collect());
        for line in &mut site.rest {
            let holds = |all: &[Directive]| all.iter().any(|x| x.heads(line));
            if let Some((path, _)) = around.iter().find(|(_, all)| holds(all)) {
                *line = format!("{path}: {line}");
            }
        }
        for (path, all) in &around {
            // The files of the web server's own folder say how it works.
            let of_admin = path.contains("/vhost/");
            let lines = web_config::loose(all).into_iter();
            let lines =
                lines.filter(|l| of_admin || l.starts_with("if ") || l.starts_with("header "));
            site.rest.extend(lines.map(|l| format!("{path}: {l}")));
        }
    }
    sites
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

/// The `ServerName` aaPanel makes for each Apache site: eight hexadecimal digits before its domain,
/// and `SSL` for its HTTPS side.
fn apache_own_name(name: &str) -> bool {
    name.split_once('.').is_some_and(|(label, _)| {
        label == "ssl" || label.len() == 8 && label.bytes().all(|b| b.is_ascii_hexdigit())
    })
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
    let mut below = Vec::new();
    for b in &d.bindings {
        let folder = binding_root(&d, sites, b, place);
        let php = sites
            .iter()
            .find(|s| s.names.iter().any(|n| ascii(n) == b.name))
            .and_then(|s| s.php.clone())
            .or_else(|| main.php.clone());
        if let Some(base) = b.name.strip_prefix("*.") {
            below.push((base, folder.clone(), php));
            bindings.push((b, folder));
            continue;
        }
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
            None => add_domain(s, &mut domains, alias, "alias", Some(&d.name), served, None),
        }
    }
    for parent in &wildcards {
        add_wildcard_name(s, &mut domains, parent, &d.name);
    }
    for (parent, folder, php) in below {
        add_wildcard(s, &mut domains, parent, Some(&folder), php);
    }
    domains[0].force_https = main.force_https;
    domains[0].without_site = d.mail_only;
    domains[0].doc_root_slash = main.root_slash;
    for x in domains.iter_mut().filter(|x| x.kind != "alias") {
        x.suspended = d.suspended;
    }
    let own: BTreeSet<String> = domains.iter().map(|x| x.name.clone()).collect();
    let account = unlimited_account(s, &d.name, d.addresses.clone());
    for x in domains.iter().filter(|x| x.kind != "alias") {
        let version = x.php_version.as_ref();
        if let Some(settings) = version.and_then(|v| d.php_pools.get(v)) {
            let pool = s.php_pools.entry(x.name.clone()).or_default();
            for (name, value) in settings {
                pool.set(name, value);
            }
        }
    }
    s.warn(
        "password-not-kept",
        "aaPanel has no sign-in for a site; set a password for the new account",
        None,
    );
    s.postgresql.extend(d.postgresql.iter().cloned());
    let mut grants = d.grants.clone();
    if s.recorder.is_some() {
        // Two accounts cannot hold one database where it lies.
        for db in &d.shared_databases {
            s.sql.remove(db);
            let of_it = format!("`{db}`.");
            grants = (grants.split_inclusive('\n'))
                .filter(|line| !line.replace('\\', "").contains(&of_it))
                .collect();
        }
    }
    s.grants = Some(grants);
    s.db_auth = Some(d.auth.to_string());
    s.shared_databases.extend(d.shared_databases.clone());
    let (databases, db_map) = build_databases(s);
    let (db_users, remote) = build_db_users(s, &db_map);
    let new_home = join(&s.new_home(), place);
    let cron = rehome(&d.cron, &s.old_homes, &new_home);
    s.cron = Some(cron.unwrap_or_else(|| d.cron.clone()));
    for line in &d.cron_own {
        let line = rehome(line, &s.old_homes, &new_home).unwrap_or_else(|| line.clone());
        s.cron_held.insert(line, "cron-in-crontab");
    }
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
            // Its older versions hash a folder's password with the password as the salt.
            let files: BTreeSet<&String> = site.guarded.iter().map(|g| &g.file).collect();
            let texts = files.iter().filter_map(|file| d.passwords.get(*file));
            let kept = texts.flat_map(|text| text.lines().filter_map(|l| l.split_once(':')));
            let old = kept.filter(|(_, hash)| is_des_hash(hash.trim())).count();
            if old > 0 {
                w.s.warn(
                    "protected-directory-users",
                    format!("{old} passwords of protected folders of {name} are kept in an old form that begins with the first two characters of the password; set new ones in Directory Privacy"),
                    None,
                );
            }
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
            mail: if d.mail_server == Some(false) {
                Held::Never
            } else {
                Held::Read
            },
            dns: Held::Read,
            ftp: Held::Read,
            cron: Held::Read,
            certificates: Held::Read,
            limits: Held::Never,
        },
    };
    let mut read = w.finish(planned, now_iso)?;
    let listed = |name: &str| d.mail_domains.iter().any(|x| x == name);
    mail_route::off_the_list(&mut read.plan, &own, listed);
    Ok(read)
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
        super::add_ftp(
            s,
            own,
            mailboxes,
            &mut out,
            super::FtpLogin {
                login: &login,
                source: &f.user,
            },
            folder.map(|rel| join(place, &rel)),
            crypt_hash(&f.password),
        );
    }
    out
}

/// What the site has at the source and an import does not make here.
fn name_the_rest(s: &mut ReadState, d: &Described) {
    if d.mail_only {
        s.warn(
            "domain-without-site",
            format!(
                "{} has no website at the source; it gets an empty site here",
                d.name
            ),
            None,
        );
    } else if d.config.is_empty() {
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
    if d.name.ends_with(MADE_UP) && !d.names.contains(&d.name) {
        s.warn(
            "primary-domain-chosen",
            format!(
                "{} has no domain of its own in aaPanel, so {} is its main domain here, a made-up name that opens nowhere; add its real domain to this account",
                clip(&d.recorded_name, 200),
                d.name
            ),
            None,
        );
    }
    if let Some(names) = named(&d.ports) {
        s.warn(
            "web-config-not-carried",
            format!("visitors reached this site at a port of its own, where nothing answers here; give them an address without a port: {names}"),
            None,
        );
    }
    if !d.ends.is_empty() {
        s.warn(
            "web-config-not-carried",
            format!(
                "aaPanel switches {} off on {}; here nothing does, so suspend the account that day when it still should end",
                d.name, d.ends
            ),
            None,
        );
    }
    let proxy = |app: &&App| matches!(app.kind.as_str(), "proxy" | "dk_proxy");
    if d.app.as_ref().is_some_and(|app| proxy(&app)) {
        s.warn(
            "app-not-carried",
            format!(
                "{} passes its visitors on to another address, and nothing here does yet; set it up again in Reverse proxy",
                d.name
            ),
            None,
        );
    }
    if let Some(app) = d.app.as_ref().filter(|app| !proxy(app)) {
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
    if let Some(wall) = &d.firewall {
        let (folder, blocked) = (clip(&wall.folder, 200), wall.blocked);
        if blocked > 0 {
            s.warn(
                "web-config-not-imported",
                format!(
                    "aaPanel's firewall refuses visitors of {} from {blocked} addresses or ranges, and nothing here does yet; add each that is still needed in IP Blocker (all of them are in {folder}/rule): {}",
                    d.name,
                    clip(&wall.addresses.join(", "), 1000)
                ),
                None,
            );
        }
        if let Some(rules) = named(&wall.rules) {
            s.warn(
                "web-config-not-imported",
                format!(
                    "aaPanel's firewall has rules of its own for {}, for web addresses, file types, browsers or countries, and none of them is moved; read each in {folder}: {rules}",
                    d.name
                ),
                None,
            );
        }
        if let Some(limits) = named(&wall.limits) {
            s.warn(
                "web-config-not-imported",
                format!(
                    "aaPanel's firewall limits how many requests one visitor sends to {}, and that is not moved (requests/seconds, from {folder}): {limits}",
                    d.name
                ),
                None,
            );
        }
    }
    if let Some(names) = named(&d.docker_sites) {
        s.warn(
            "app-not-carried",
            format!("aaPanel opens these sites from Docker containers; neither they nor their containers are moved with any account, so set each up here by itself: {names}"),
            None,
        );
    }
    if s.recorder.is_none() {
        super::name_shared_databases(s, &d.shared_databases);
    } else if let Some(names) = named(&d.shared_databases) {
        s.warn(
            "database-shared",
            format!("the settings of this site sign in to databases that aaPanel records with another site: each belongs to the account of that site here, and this site goes on using it: {names}"),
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
        let message = match s.recorder {
            None => format!(
                "aaPanel does not say which site these databases of the old server belong to; when one is this site's, give it to the site there and transfer the site again: {names}"
            ),
            Some(_) => format!(
                "aaPanel does not say which site these databases belong to: they stay in the database server with their users, and no account has them here; give one to its site in aaPanel first if an account should have it: {names}"
            ),
        };
        s.warn("databases-unassigned", message, None);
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
            format!("these tasks of aaPanel are not imported, each being switched off, a backup or a restart of its own, a request that sends data, a script of several lines, one that runs with the panel's programs or one that names no site: {names}"),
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
pub(super) mod tests {
    use serde_json::{Value, json};

    use super::super::formats::tests::{
        Item, codes, gz, plan_of, reads_in_any_order, staged, tar_of,
    };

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

    pub(crate) fn site() -> Value {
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
            "cron": "5 3 * * * /www/server/php/82/bin/php /data/web/bob/job.php\n6 3 * * * php /data/web/bob/own.php",
            "cron_own": ["6 3 * * * php /data/web/bob/own.php"],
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
            "mail_left": ["relayhost [relay.example]:587"],
            "docker_sites": ["cloud.example"],
            "zones": { "bob.example": "$TTL 86400\nbob.example. IN SOA ns1.host.example. admin.bob.example. ( 2026122701 3600 1800 1209600 1800 )\nbob.example. 86400 IN NS ns1.host.example.\nbob.example. 14400 IN A 192.0.2.9\nwww 14400 IN A 192.0.2.9\nwww 600 IN A 192.0.2.8\nmail IN MX ten mail.bob.example.\n" },
            "mail_domains": ["bob.example"],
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
        let stream = stream(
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
        );
        reads_in_any_order(&stream, &["home", "mail"]);
        let (read, files) = staged(&stream);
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
        // The hash begins with two characters of the password, so the review asks for a new one.
        assert!(codes(plan).contains(&"protected-directory-users".to_owned()));

        assert_eq!(plan["databases"][0]["name"], "bob-site.db");
        assert_eq!(plan["dbUsers"].as_array().map(Vec::len), Some(1));
        let cron = plan["cronJobs"].to_string();
        assert!(!cron.contains("/data/web/bob"), "{cron}");
        assert!(cron.contains("public_html/job.php"), "{cron}");
        assert_eq!(plan["cronJobs"][1]["held"], "cron-in-crontab");
        let ftp = plan["ftpAccounts"].as_array().unwrap();
        assert_eq!(ftp.len(), 1);
        assert!(ftp[0].to_string().contains("public_html/public/up"));
        assert_eq!(ftp[0]["ftpLogin"], "uploads");

        let boxes = plan["mailboxes"].as_array().unwrap();
        let info = boxes
            .iter()
            .find(|m| m["address"] == "info@bob.example")
            .unwrap();
        assert_eq!(info["quotaMb"], 1024, "{info}");
        assert_eq!(
            info["authString"],
            "{MD5-CRYPT}$1$abcdefgh$0123456789abcdefghijkl"
        );
        let said = plan["warnings"].to_string();
        assert!(
            said.contains("a new password is stored in a strong one: info@bob.example"),
            "{said}"
        );
        assert!(!said.contains("0123456789abcdefghijkl"));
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
        // One record that cannot be read costs no other, and one name has one TTL for its addresses.
        let records = plan["dnsZones"][0]["records"].as_array().unwrap();
        let of =
            |name: &str| -> Vec<&Value> { records.iter().filter(|r| r["name"] == name).collect() };
        let www = of("www");
        assert!(www.len() == 2 && www.iter().all(|r| r["ttl"] == 14400));
        assert!(of("mail").is_empty());
        assert!(codes(plan).contains(&"dns-record-skipped".to_owned()));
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
                "cron read 2",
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
    fn a_site_without_a_domain_a_port_and_an_end_day_are_named() {
        let mut described = site();
        described["ports"] = json!(["shop.example:8080"]);
        described["ends"] = json!("2027-01-31");
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert!(!codes(&read.plan).contains(&"primary-domain-chosen".to_owned()));
        let said = read.plan["warnings"].to_string();
        assert!(said.contains("without a port: shop.example:8080"), "{said}");
        assert!(said.contains("switches bob.example off on 2027-01-31"));
        assert!(said.contains("Docker containers") && said.contains("cloud.example"));

        described["name"] = json!("chat-bot.internal");
        described["recorded_name"] = json!("Chat_bot");
        described["names"] = json!([]);
        described["config"] = json!("");
        described["bindings"] = json!([]);
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(read.plan["domains"][0]["name"], "chat-bot.internal");
        let said = read.plan["warnings"].to_string();
        assert!(
            said.contains("Chat_bot has no domain of its own in aaPanel, so chat-bot.internal is")
        );

        described["mail_only"] = json!(true);
        for of_a_site in ["ports", "children"] {
            described[of_a_site] = json!([]);
        }
        described["ends"] = json!("");
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert!(codes(&read.plan).contains(&"domain-without-site".to_owned()));
        assert!(!codes(&read.plan).contains(&"web-config-not-imported".to_owned()));
        assert_eq!(read.plan["domains"][0]["withoutSite"], true);
    }

    #[test]
    fn the_rules_of_the_panels_firewall_are_named_by_kind_with_their_files() {
        let mut described = site();
        described["firewall"] = json!({
            "folder": "/www/server/btwaf", "blocked": 60, "addresses": ["192.0.2.10-192.0.2.20", "2001:db8::/32"],
            "rules": ["url_rule (1)"], "limits": ["/login 10/60"],
        });
        let said = |described: &Value| {
            let (read, _) = staged(&stream(described, &[Item::Dir("home")]));
            read.plan["warnings"].to_string()
        };
        let all = said(&described);
        for part in [
            "bob.example from 60 addresses or ranges",
            "/www/server/btwaf/rule): 192.0.2.10-192.0.2.20, 2001:db8::/32",
            "read each in /www/server/btwaf: url_rule (1)",
            "from /www/server/btwaf): /login 10/60",
        ] {
            assert!(all.contains(part), "{part} in {all}");
        }
        described["firewall"] = json!({
            "folder": "/www/server/free_waf", "blocked": 0, "addresses": [], "rules": [], "limits": [],
        });
        assert!(!said(&described).contains("firewall"));
    }

    #[test]
    fn a_domain_off_the_mail_servers_list_keeps_its_mail_at_the_server_its_zone_names() {
        let mut described = site();
        let zone = described["zones"]["bob.example"].as_str().unwrap();
        described["zones"]["bob.example"] = json!(format!(
            "{zone}bob.example. 3600 IN MX 10 mx.other.example.\n"
        ));
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(read.plan["mailRoutes"], json!([]));
        described["mail_domains"] = json!([]);
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(
            read.plan["mailRoutes"],
            json!([{ "domain": "bob.example", "mode": "remote" }])
        );
    }

    #[test]
    fn a_new_signing_key_is_named_only_for_a_domain_whose_mail_or_key_the_source_has() {
        let mut described = site();
        described["dkim"] = json!({});
        let named = |described: &Value| {
            let (read, _) = staged(&stream(described, &[Item::Dir("home")]));
            let held = read.plan["services"][3]["held"]
                .as_str()
                .unwrap()
                .to_owned();
            let said = read.plan["warnings"].as_array().unwrap().clone();
            let said = said.iter().find(|w| w["code"] == "dkim-keys-not-imported");
            let said = said.map(|w| w["message"].as_str().unwrap().to_owned());
            (held, said)
        };
        let of = |names: &str| {
            let said = format!("{names} get a new DKIM key; publish its DKIM TXT record");
            ("read".to_owned(), Some(said))
        };
        assert_eq!(named(&described), of("bob.example"));
        described["zones"]["shop.example"] = json!(
            "$TTL 600\nshop.example. IN SOA ns1.host.example. admin.shop.example. ( 1 3600 1800 1209600 1800 )\ndefault._domainkey IN TXT \"v=DKIM1; k=rsa; p=MIIB\"\n"
        );
        assert_eq!(named(&described), of("bob.example, shop.example"));
        described["mailboxes"] = json!([]);
        described["forwards"] = json!([]);
        assert_eq!(named(&described), of("shop.example"));
        described["mail_server"] = json!(false);
        assert_eq!(named(&described), ("never".to_owned(), None));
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
    fn a_reverse_proxy_is_no_application_and_the_address_behind_it_is_named() {
        let mut described = site();
        described["config"] = json!(
            "server { listen 80; server_name bob.example; location / { proxy_pass http://192.0.2.7:9000; } }"
        );
        described["bindings"] = json!([]);
        described["children"] = json!([]);
        described["app"] = json!({
            "kind": "proxy", "command": "", "port": "", "version": "", "variables": [],
        });
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        let said = read.plan["warnings"].to_string();
        for part in ["set it up again in Reverse proxy", "192.0.2.7:9000"] {
            assert!(said.contains(part), "{part} in {said}");
        }
        assert!(!said.contains("Application Manager"), "{said}");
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

    /// The panel writes one after the folder of a site's HTTPS side alone.
    #[test]
    fn a_slash_after_the_document_root_of_one_side_counts_for_the_site() {
        let of = |root: &str| {
            let mut described = site();
            described["server"] = json!("apache");
            described["bindings"] = json!([]);
            let host = |port: u16, root: &str| {
                format!(
                    "<VirtualHost *:{port}>\n    ServerName bob.example\n    DocumentRoot \"{root}\"\n</VirtualHost>\n"
                )
            };
            described["config"] = json!(host(80, "/data/web/bob/public") + &host(443, root));
            let items = [Item::Dir("home"), Item::File("home/public/a.php", b"<?php")];
            let plan = plan_of(&stream(&described, &items)).unwrap().plan;
            let main = &plan["domains"][0];
            (main["docRoot"].clone(), main["docRootSlash"].clone())
        };
        let (root, slash) = of("/data/web/bob/public/");
        assert_eq!(
            (slash, of("/data/web/bob/public")),
            (json!(true), (root, json!(false)))
        );
    }

    #[test]
    fn a_wildcard_bound_to_a_folder_shows_that_folder() {
        let mut described = site();
        described["bindings"] = json!([
            { "name": "forum.example", "folder": "forum" },
            { "name": "*.bob.example", "folder": "wild" },
        ]);
        let (read, _) = staged(&stream(
            &described,
            &[Item::Dir("home"), Item::Dir("home/wild")],
        ));
        let main = &read.plan["domains"][0];
        assert_eq!(main["name"], "bob.example");
        assert_eq!(main["wildcard"], true);
        assert_eq!(main["wildcardDocRoot"], "public_html/wild");
        assert!(!codes(&read.plan).contains(&"domain-skipped".to_owned()));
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

    /// An administrator writes rules against an attack straight into Apache: into the site's own
    /// file, or into one of his own beside it.
    #[test]
    fn what_an_administrator_wrote_into_apache_stays_in_force_or_is_named_with_its_file() {
        let mut described = site();
        described["bindings"] = json!([]);
        described["server"] = json!("apache");
        let host = |port: u16, name: &str, more: &str| {
            format!(
                "<VirtualHost *:{port}>\n ServerName {name}.bob.example\n ServerAlias bob.example www.bob.example\n DocumentRoot \"/data/web/bob/public\"\n{more}</VirtualHost>\n"
            )
        };
        let challenge = "<IfModule mod_rewrite.c>\n RewriteEngine On\n RewriteCond %{REQUEST_METHOD} =GET\n RewriteCond %{HTTP_COOKIE} !(^|;\\s*)seen=1\n RewriteCond %{REQUEST_URI} ^/forum/(index|search)\\.php\n RewriteRule ^ /wait.html [L]\n</IfModule>\n";
        described["config"] = json!(
            host(80, "dc8cf507", "") + &host(443, "SSL", &format!("SSLEngine On\n{challenge}"))
        );
        described["includes"] = json!({});
        let beside = "/www/server/panel/vhost/apache/0-uploads.conf";
        let paths = "(?i)^/(?:.*/)?uploads?/[^?]*\\.(?:php[0-9]*|phtml)(?:/|$)";
        described["server_files"] = json!([
            [
                "/www/server/apache/conf/httpd.conf",
                "ServerRoot \"/www/server/apache\"\nListen 80\nTimeout 600\n<Directory />\n AllowOverride All\n Require all granted\n</Directory>\n<Files \".ht*\">\n Require all denied\n</Files>\n"
            ],
            [
                beside,
                format!(
                    "<LocationMatch \"{paths}\">\n Require all denied\n</LocationMatch>\n<LocationMatch \"^/old\">\n ForceType text/plain\n</LocationMatch>\nHeader always set X-Frame-Options DENY\n"
                )
            ],
        ]);
        let (read, files) = staged(&stream(
            &described,
            &[
                Item::Dir("home"),
                Item::File("home/public/.htaccess", b"RewriteEngine on\n"),
                Item::File("home/public/forum/mod/.htaccess", b"rewriteengine On\n"),
                Item::File("home/public/forum/.htaccess", b"RewriteEngine off\n"),
            ],
        ));
        let rules = String::from_utf8(files["public_html/public/.htaccess"].clone()).unwrap();
        let refused = format!("RewriteCond %{{REQUEST_URI}} {paths}\nRewriteRule ^ - [F]\n");
        assert_eq!(rules.matches(&refused).count(), 2, "{rules}");
        let challenge = "RewriteCond %{HTTPS} on\nRewriteCond %{ENV:REDIRECT_STATUS} ^$\nRewriteCond %{REQUEST_METHOD} =GET\nRewriteCond %{HTTP_COOKIE} !(^|;\\s*)seen=1\nRewriteCond %{REQUEST_URI} ^/forum/(index|search)\\.php\nRewriteRule ^ /wait.html [L]\n";
        assert!(rules.contains(challenge), "{rules}");
        // They count for every name of the site, and the names the panel made up are none.
        assert!(!rules.contains("HTTP_HOST"), "{rules}");
        let said: Vec<(&str, &str)> = read.plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| Some((w["code"].as_str()?, w["message"].as_str()?)))
            .filter(|(_, text)| text.contains("the old web server's own configuration"))
            .collect();
        assert_eq!(said.len(), 3, "{said:?}");
        let of = |code: &str| said.iter().find(|(c, _)| *c == code).unwrap().1;
        assert!(of("web-config-kept").ends_with(" folder public_html/public"));
        let apart = of("web-config-not-everywhere");
        assert!(
            apart.contains(": public_html/public/forum/mod; write"),
            "{apart}"
        );
        let left = of("web-config-not-imported");
        for line in [
            "locationmatch ^/old: forcetype text/plain",
            "header always set X-Frame-Options DENY",
        ] {
            assert_eq!(
                left.matches(&format!("{beside}: {line}")).count(),
                1,
                "{left}"
            );
        }
        assert!(
            !left.contains("httpd.conf") && !left.contains("uploads?"),
            "{left}"
        );
    }

    #[test]
    fn a_site_the_panel_sets_no_limits_has_none_and_keeps_the_size_of_its_php_pool() {
        let mut described = site();
        let pool = |seconds: &str| json!({ "pm.max_children": "100", "request_terminate_timeout": seconds });
        described["php_pools"] = json!({ "8.2": pool("100"), "8.1": pool("5m") });
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        let account = &read.plan["account"];
        for key in ["diskQuotaMb", "bandwidthMbMonth"] {
            assert_eq!(account[key], "unlimited", "{key}");
        }
        for key in ["memoryMb", "cpuPercent", "maxProcesses"] {
            assert_eq!(account["resources"][key], "unlimited", "{key}");
        }
        assert_eq!(account["caps"]["phpWorkers"], "unlimited");
        assert_eq!(read.plan["domains"][0]["phpWorkers"], 100);
        let said = |code: &str| -> Vec<String> {
            let all = read.plan["warnings"].as_array().unwrap().iter();
            all.filter(|w| w["code"] == code)
                .filter_map(|w| w["message"].as_str().map(str::to_owned))
                .collect()
        };
        assert_eq!(said("no-limits").len(), 1);
        assert!(said("php-workers").is_empty());
        // Five minutes are what a page has here: only a source that gave it more is named.
        for (at_source, told) in [
            ("100", None),
            ("5m", None),
            ("10m", Some("it after 600 seconds")),
            ("0", Some("none")),
        ] {
            described["php_pools"] = json!({ "8.2": pool(at_source) });
            let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
            let all = read.plan["warnings"].as_array().unwrap().iter();
            let mut said = all.filter(|w| w["code"] == "php-time-limit");
            let message = said.next().map(|w| w["message"].as_str().unwrap());
            assert_eq!(message.is_some(), told.is_some(), "{at_source}");
            if let (Some(message), Some(told)) = (message, told) {
                assert!(
                    message.ends_with(&format!("the old server ended {told}")),
                    "{message}"
                );
            }
            assert!(said.next().is_none());
        }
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
            "<VirtualHost *:80>\n    ServerName dc8cf507.bob.example\n    ServerAlias bob.example www.bob.example\n    DocumentRoot \"/data/web/bob/public\"\n    <FilesMatch \\.php$>\n        SetHandler \"proxy:unix:/tmp/php-cgi-82.sock|fcgi://localhost\"\n    </FilesMatch>\n</VirtualHost>\n<VirtualHost *:443>\n    ServerName SSL.bob.example\n    ServerAlias bob.example\n    DocumentRoot \"/data/web/bob/public\"\n    SSLEngine On\n</VirtualHost>\n"
        );
        described["includes"] = json!({});
        let (read, _) = staged(&stream(&described, &[Item::Dir("home")]));
        assert_eq!(read.plan["domains"][0]["docRoot"], "public_html/public");
        assert_eq!(read.plan["domains"][0]["phpVersion"], "8.2");
        let names = read.plan["domains"].to_string();
        for own in ["dc8cf507.bob.example", "ssl.bob.example"] {
            assert!(!names.contains(own), "{names}");
        }
    }
}
