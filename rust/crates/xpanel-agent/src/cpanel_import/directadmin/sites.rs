//! Where DirectAdmin's sites lie and what its web server does for each. The configuration the
//! server runs says it (`backup/server/` of a stream and of the in-place read); an archive from elsewhere has the domain's own records and the text an administrator
//! added to its sites, whose tokens DirectAdmin replaces.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;

use super::super::formats::{home_rel, key_values, php_of};
use super::super::web_config::{self, Directive, Site, Source};
use super::super::{MB, ReadState, clip, is_domain, re};
use super::{Da, Record, form_values};

/// The files DirectAdmin writes for the web servers of one account.
const GENERATED: [&str; 3] = ["httpd.conf", "nginx.conf", "openlitespeed.conf"];

/// The files of `backup/<domain>/` that say where its sites lie.
const SITE_RECORDS: [&str; 6] = [
    "domain.conf",
    "subdomain.list",
    "domain.subdomains.docroot.override",
    "domain.pointers",
    "domain.php.ini",
    "ftp.passwd",
];

/// Start of the names of the files an administrator adds to a domain's sites.
const CUSTOM: &str = "domain.cust_";

/// Whether the file at `path` of a backup is needed before the files of the sites.
pub(in crate::cpanel_import) fn read_first(path: &str) -> bool {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["backup", "user.conf"] | ["backup", "server", _] => true,
        ["backup", d, file] => {
            is_domain(&d.to_ascii_lowercase())
                && (SITE_RECORDS.contains(file) || file.starts_with(CUSTOM))
        }
        _ => false,
    }
}

/// The home folder of `user`: the server's own word, else the folder its FTP login opens.
pub(super) fn home_of(docs: &BTreeMap<String, String>, user: &str) -> String {
    let logins = || {
        docs.iter()
            .filter(|(path, _)| path.ends_with("/ftp.passwd"))
            .flat_map(|(_, text)| text.lines())
            .filter_map(|l| l.trim().split_once('='))
            .filter(|(login, _)| *login == user)
            .find_map(|(_, fields)| form_values(fields).remove("path"))
    };
    login(docs)
        .map(|(home, _)| home)
        .or_else(logins)
        .map(|home| home.trim_end_matches('/').to_owned())
        .filter(|home| home.starts_with('/') && home_rel(home, "").is_some())
        .unwrap_or_else(|| format!("/home/{user}"))
}

/// The home and the shell of the account's `/etc/passwd` line.
pub(super) fn login(docs: &BTreeMap<String, String>) -> Option<(String, String)> {
    let line = docs.get("backup/server/passwd")?.lines().next()?;
    let mut fields = line.split(':').skip(5).map(str::to_owned);
    Some((fields.next()?, fields.next()?))
}

/// What the server says of the account beside its sites.
pub(super) fn read_server(s: &mut ReadState, docs: &BTreeMap<String, String>) {
    let said = |file: &str| docs.get(&format!("backup/server/{file}"));
    let lines = |file: &str| said(file).into_iter().flat_map(|t| t.lines());
    s.grants = said("grants.sql").cloned();
    s.db_auth = said("grants-auth.json").cloned();
    // The databases whose names no dump file or query can hold.
    s.dumped.extend(lines("undumped").map(str::to_owned));
    let other: Vec<&str> = lines("other-databases").collect();
    if !other.is_empty() {
        s.warn(
            "databases-unassigned",
            format!("the account's database users may also use these databases, whose names are not the account's; move each one that belongs to its sites by hand: {}", clip(&other.join(", "), 400)),
            None,
        );
    }
    let left: Vec<String> = lines("left-out")
        .filter_map(|l| l.split_once('\t'))
        .filter_map(|(folder, bytes)| Some((folder, bytes.parse::<u64>().ok()?)))
        .map(|(folder, bytes)| format!("{} ({} MB)", clip(folder, 40), bytes.div_ceil(MB)))
        .collect();
    if !left.is_empty() {
        s.warn(
            "panel-files-skipped",
            format!(
                "the backups DirectAdmin made into these folders of the home do not become files of the account: {}",
                left.join(", ")
            ),
            None,
        );
    }
}

/// What the survey found of the account's sites.
pub(super) fn read_docs(docs: &BTreeMap<String, String>, user: &str, home: &str) -> Da {
    let mut h = Da::default();
    let mut custom: BTreeMap<String, Vec<(&str, &str)>> = BTreeMap::new();
    for (path, text) in docs {
        let seg: Vec<&str> = path.split('/').collect();
        let [_, d, file] = seg.as_slice() else {
            if path == "backup/user.conf" {
                h.user = key_values(text);
            }
            continue;
        };
        let d = d.to_ascii_lowercase();
        match (d.as_str(), *file) {
            ("server", "options.conf") => h.options = key_values(text),
            ("server", "dkim_selector") => {
                h.selector = Some(text.trim().to_owned()).filter(|t| {
                    !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                });
            }
            ("server", "admin.list") => h.admins = Some(text.to_owned()),
            ("server", "addresses") => h.addresses = text.lines().map(str::to_owned).collect(),
            ("server", "error-pages") => {
                h.error_pages = Some(text.lines().filter_map(|l| l.trim().parse().ok()).collect());
            }
            ("server", _) => {
                let slot = file.strip_prefix("php-fpm");
                if let Some(slot) = slot.and_then(|name| name.strip_suffix(".conf")) {
                    h.pools.insert(slot.to_owned(), text.to_owned());
                }
            }
            (_, "domain.conf") => {
                h.domains.insert(d, key_values(text));
            }
            (_, "subdomain.list") => {
                let labels = text
                    .lines()
                    .map(|l| l.trim().to_ascii_lowercase())
                    .filter(|l| !l.is_empty());
                h.subdomains.insert(d, labels.collect());
            }
            (_, "domain.subdomains.docroot.override") => {
                let list = key_values(text)
                    .into_iter()
                    .map(|(label, settings)| (label.to_ascii_lowercase(), form_values(&settings)));
                h.sub_settings.insert(d, list.collect());
            }
            (_, "domain.pointers") => {
                let list = text.lines().filter_map(|l| {
                    let (name, rest) = l.trim().split_once('=')?;
                    let kind = rest.strip_prefix("type=").unwrap_or("alias");
                    Some((name.to_ascii_lowercase(), kind.to_owned()))
                });
                h.pointers.insert(d, list.collect());
            }
            (_, "domain.php.ini") => {
                let values = key_values(text)
                    .into_iter()
                    .filter(|(name, _)| !name.starts_with([';', '[']))
                    .map(|(name, value)| (name, value.trim_matches('"').to_owned()));
                h.php_ini.insert(d, values.collect());
            }
            (_, name) if name.starts_with(CUSTOM) => {
                custom.entry(d).or_default().push((name, text));
            }
            _ => {}
        }
    }
    let (served, apart) = served(docs, home);
    h.private = apart;
    h.server_known = !served.is_empty();
    let yes =
        |r: Option<&Record>, key: &str| r.and_then(|c| c.get(key)).is_some_and(|v| v == "yes");
    let account_off = yes(Some(&h.user), "suspended");
    for (d, conf) in &h.domains {
        // DirectAdmin serves its own page from its own folder while a site is off.
        let off = account_off || yes(Some(conf), "suspended");
        let labels = h.subdomains.get(d).into_iter().flatten().map(Some);
        for label in std::iter::once(None).chain(labels) {
            let name = label.map_or_else(|| d.clone(), |l| format!("{l}.{d}"));
            let own_folder = label
                .and_then(|l| h.sub_settings.get(d)?.get(l)?.get("public_html"))
                .map(|p| format!("{home}/{}", p.trim_start_matches('/')));
            let usual = own_folder.unwrap_or_else(|| match label {
                Some(l) => format!("{home}/domains/{d}/public_html/{l}"),
                None => format!("{home}/domains/{d}/public_html"),
            });
            let tokens = [
                ("HOME", home),
                ("USER", user),
                ("DOMAIN", d.as_str()),
                ("SUB", label.map_or("", String::as_str)),
                ("DOCROOT", usual.as_str()),
            ];
            let pointers = h.pointers.get(d).into_iter().flatten().map(|(p, _)| p);
            let names: Vec<String> = std::iter::once(d)
                .chain(pointers)
                .map(|n| label.map_or_else(|| n.clone(), |l| format!("{l}.{n}")))
                .flat_map(|n| [format!("www.{n}"), n])
                .collect();
            let (set, added) = custom
                .get(d)
                .map(|files| with_tokens(files, &tokens, &names, home))
                .unwrap_or_default();
            let site = served.get(&name).cloned();
            let root = site
                .as_ref()
                .and_then(|s| s.root.clone())
                .filter(|_| !off)
                .or(set)
                .unwrap_or(usual);
            let below = home_rel(&root, home).filter(|r| !r.is_empty());
            h.roots.insert(name.clone(), below.unwrap_or(root));
            h.sites.insert(name, site.unwrap_or(added));
        }
    }
    for name in h.pointers.values().flatten().map(|(name, _)| name) {
        if let Some(site) = served.get(name) {
            h.sites.insert(name.clone(), site.clone());
        }
    }
    h.password_files = h
        .sites
        .values()
        .flat_map(|s| &s.guarded)
        .filter_map(|g| home_rel(&g.file, home))
        .collect();
    h
}

/// The folder an older DirectAdmin served over HTTPS alone.
pub(super) const PRIVATE: &str = "private_html";

/// Each site of the server's own configuration, by its name without `www.`, and the names whose
/// HTTPS side shows that folder while HTTP shows another.
fn served(
    docs: &BTreeMap<String, String>,
    home: &str,
) -> (BTreeMap<String, Site>, BTreeSet<String>) {
    let [httpd, nginx, litespeed] = GENERATED.map(|name| {
        docs.get(&format!("backup/server/{name}"))
            .map_or("", String::as_str)
    });
    // Where nginx passes a request on to the Apache behind it.
    let backends: Vec<&str> = httpd
        .lines()
        .filter_map(|l| l.trim().strip_prefix("<VirtualHost ")?.strip_suffix('>'))
        .flat_map(str::split_whitespace)
        .collect();
    let own = |d: &Directive| panels_own(d, &backends);
    let source = Source {
        include: &panels_file,
        own: &own,
    };
    let mut found = web_config::apache_sites(httpd, &source);
    found.extend(web_config::nginx_sites(nginx, &source));
    found.extend(
        litespeed_hosts(litespeed)
            .iter()
            .map(|text| web_config::litespeed_site(&with_rules_together(text), home, "")),
    );
    let mut out: BTreeMap<String, Site> = BTreeMap::new();
    let mut apart = BTreeSet::new();
    for mut site in found {
        // The rules of DirectAdmin's templates that reach PHP and its own pages.
        site.rest.retain(|rule| {
            let file = rule.strip_prefix("include ").and_then(panels_file);
            file.is_none()
                && ![
                    "skip_cache",
                    "/sockets/",
                    "extprocessor php-fpm",
                    "dainternal",
                    "/usr/local/directadmin/",
                    "context /cgi-bin/",
                ]
                .iter()
                .any(|own| rule.contains(own))
        });
        site.php_values.retain(|(name, _)| name != "engine");
        let names: BTreeSet<String> = site
            .names
            .iter()
            .map(|n| n.to_ascii_lowercase())
            .map(|n| n.strip_prefix("www.").map(str::to_owned).unwrap_or(n))
            .collect();
        for name in names {
            let here = out.entry(name.clone()).or_default();
            let private = |s: &Site| s.root.as_ref().map(|r| r.ends_with(PRIVATE));
            if let (Some(a), Some(b)) = (private(here), private(&site))
                && a != b
            {
                apart.insert(name);
            }
            here.add(site.clone());
        }
    }
    (out, apart)
}

/// Whether a rule is one DirectAdmin's templates give every site.
fn panels_own(d: &Directive, backends: &[&str]) -> bool {
    let names = |what: &str| d.args.iter().any(|a| a.contains(what));
    match d.name.as_str() {
        "proxy_pass" => {
            let word = d.args.first().map_or("", String::as_str);
            let to = word.split_once("://").map_or(word, |(_, to)| to);
            backends.contains(&to.trim_end_matches('/')) || names("/directadmin/shared/")
        }
        "proxypass" | "proxypassmatch" => names("/directadmin/shared/"),
        "location" => names("/nginx_static_files") || names("/.well-known/"),
        "scriptalias" => d.args.first().is_some_and(|a| a == "/cgi-bin/"),
        _ => false,
    }
}

/// The files DirectAdmin's templates include for every site say nothing of this one.
fn panels_file(path: &str) -> Option<Vec<String>> {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "webapps.conf" | "webapps.ssl.conf" | "nginx_limits.conf" | "httpd-alias.conf"
    )
    .then(Vec::new)
}

/// An OpenLiteSpeed text with its rewrite rules in the one value the shared reader takes them
/// from: DirectAdmin writes each as a line of its own, and an administrator's text for the inside
/// of a `rewrite` block comes without that block. The rule to DirectAdmin's own pages stays out.
fn with_rules_together(text: &str) -> String {
    let mut out = String::new();
    let (mut rules, mut conditions) = (String::new(), String::new());
    // The word that ends a value of several lines.
    let mut end: Option<&str> = None;
    let mut depth = 0usize;
    // The last line closes the rules before it and is not written.
    for line in text.lines().map(str::trim).chain(["END_OF_TEXT"]) {
        if let Some(word) = end {
            end = (line != word).then_some(word);
        } else {
            let name = line.split_whitespace().next().unwrap_or_default();
            if name.is_empty() || name.starts_with('#') {
                continue;
            }
            if name.eq_ignore_ascii_case("RewriteCond") {
                conditions += &format!("{line}\n");
                continue;
            }
            if name.eq_ignore_ascii_case("RewriteRule") {
                if !line.contains("//dainternal/") {
                    rules += &format!("{conditions}{line}\n");
                }
                conditions.clear();
                continue;
            }
            if !rules.is_empty() {
                let value = format!("rules <<<END_OF_RULES\n{rules}END_OF_RULES\n");
                out += &match depth {
                    0 => format!("rewrite {{\n{value}}}\n"),
                    _ => value,
                };
                rules.clear();
            }
            if line == "END_OF_TEXT" {
                break;
            }
            match line {
                "}" => depth = depth.saturating_sub(1),
                _ => depth += usize::from(line.ends_with('{')),
            }
            end = line.split_once("<<<").map(|(_, word)| word.trim());
        }
        out += &format!("{line}\n");
    }
    out
}

/// The text inside each `virtualHost` block of an OpenLiteSpeed configuration.
fn litespeed_hosts(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut body = String::new();
    let mut depth = 0usize;
    for line in text.lines().map(str::trim) {
        if depth == 0 {
            let host = line.to_ascii_lowercase().starts_with("virtualhost ");
            depth = usize::from(host && line.ends_with('{'));
            continue;
        }
        if line == "}" {
            depth -= 1;
            if depth == 0 {
                out.push(std::mem::take(&mut body));
                continue;
            }
        } else if line.ends_with('{') {
            depth += 1;
        }
        body.push_str(line);
        body.push('\n');
    }
    out
}

/// What the custom text of a domain says of its site that answers to `names`: the document root it
/// sets, and its rules. A line that only DirectAdmin can decide (`|*if`, a token it alone knows) stays behind
/// and is named.
fn with_tokens(
    files: &[(&str, &str)],
    tokens: &[(&str, &str)],
    names: &[String],
    home: &str,
) -> (Option<String>, Site) {
    static SET: OnceLock<Regex> = OnceLock::new();
    static IN_VALUE: OnceLock<Regex> = OnceLock::new();
    static IN_TEXT: OnceLock<Regex> = OnceLock::new();
    let set = re(&SET, r"^\|\?([A-Z0-9_]+)=(.*)\|$");
    let in_value = re(&IN_VALUE, r"`([A-Z0-9_]+)`");
    let in_text = re(&IN_TEXT, r"\|([A-Z0-9_]+)\|");
    let mut tokens: BTreeMap<String, String> = tokens
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let mut root = None;
    let mut site = Site::default();
    for (file, text) in files {
        let mut kept = String::new();
        let mut left = Vec::new();
        let mut undecided = 0usize;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line.starts_with("|*") {
                if line.starts_with("|*if") {
                    undecided += 1;
                    left.push(line.to_owned());
                } else if line.starts_with("|*endif") {
                    undecided = undecided.saturating_sub(1);
                }
                continue;
            }
            let fill = |token: &Regex, text: &str| {
                let value = |c: &regex::Captures| tokens.get(&c[1]).cloned();
                token
                    .replace_all(text, |c: &regex::Captures| {
                        value(c).unwrap_or_else(|| c[0].to_owned())
                    })
                    .into_owned()
            };
            if undecided > 0 {
                left.push(line.to_owned());
            } else if let Some(found) = set.captures(line) {
                let value = fill(in_value, &found[2]);
                if value.contains('`') {
                    left.push(line.to_owned());
                    continue;
                }
                if &found[1] == "DOCROOT" {
                    root = Some(value.trim_matches('"').to_owned());
                }
                tokens.insert(found[1].to_owned(), value);
            } else {
                let line = fill(in_text, line);
                if in_text.is_match(&line) {
                    left.push(line);
                } else {
                    kept.push_str(&line);
                    kept.push('\n');
                }
            }
        }
        let source = Source {
            include: &panels_file,
            own: &|_| false,
        };
        let mut found = if file.starts_with("domain.cust_nginx") {
            let whole = format!("server {{\nserver_name {};\n{kept}}}\n", names.join(" "));
            web_config::nginx_sites(&whole, &source)
                .pop()
                .unwrap_or_default()
        } else if file.starts_with("domain.cust_openlitespeed") {
            web_config::litespeed_site(&with_rules_together(&kept), home, "")
        } else {
            web_config::apache_site(&web_config::apache(&kept, &source), names, &source)
        };
        found
            .rest
            .extend(left.iter().map(|l| web_config::masked(l)));
        site.add(found);
    }
    (root.or_else(|| site.root.clone()), site)
}

/// The PHP settings of an account's pool beside the ones DirectAdmin's template gives every pool:
/// its sender and mail log, its folder for sessions, and the folders PHP may read.
pub(super) fn pool_settings(text: &str) -> impl Iterator<Item = (&str, &str)> {
    web_config::pool_values(text).filter(|(name, value)| match *name {
        "sendmail_path" => !value.contains(" -t -i -f "),
        "session.save_path" => !value.ends_with("/tmp"),
        "open_basedir" => !value.contains("/usr/local/lib/php/"),
        "mail.log" => !value.ends_with("/php-mail.log"),
        _ => true,
    })
}

/// The PHP version in place `slot` of the server's settings (`php2_release=7.4`); a place that is
/// switched off runs the first one.
pub(super) fn release(options: &Record, slot: &str) -> Option<String> {
    let version = |slot: &str| {
        let value = options.get(&format!("php{slot}_release"))?;
        php_of(&format!("php{value}"))
    };
    version(slot).or_else(|| version("1"))
}
