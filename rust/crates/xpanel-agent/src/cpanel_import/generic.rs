//! A server with no control panel, read in place: the account is a Linux user whose home the web
//! server's sites serve. Its sites come from nginx's `server` blocks and Apache's `VirtualHost`
//! sections (names, document root, PHP-FPM socket, certificate), laid out as pkgacct lays an
//! account out so the cPanel reader reads them. Databases have no owner on such a server: the
//! plan names the server's databases and the operator assigns them. This reader is built from
//! the nginx and Apache documentation; no such server was read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use regex::Regex;
use std::sync::OnceLock;
use xpanel_core::Result;
use xpanel_lifecycle::inplace::model::{Host, Panel};

use super::live::{Layout, Root, Settings, client, login, names, record_text, shadow_hash, sql};
use super::{clip, invalid, is_domain, re};

/// A site of the web server.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Site {
    pub(super) names: Vec<String>,
    pub(super) root: Option<String>,
    pub(super) php: Option<String>,
    pub(super) cert: Option<String>,
    pub(super) key: Option<String>,
}

/// The `server` blocks of an nginx configuration file.
pub(super) fn nginx_sites(text: &str) -> Vec<Site> {
    let mut tokens = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        let spaced = line
            .replace('{', " { ")
            .replace('}', " } ")
            .replace(';', " ; ");
        tokens.extend(
            spaced
                .split_whitespace()
                .map(|t| t.trim_matches(['"', '\'']).to_owned()),
        );
    }
    let mut sites = Vec::new();
    // The open blocks, and for each whether it is a `server` block.
    let mut open: Vec<bool> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    for t in tokens {
        match t.as_str() {
            "{" => {
                let server = words.first().is_some_and(|w| w == "server");
                if server {
                    sites.push(Site::default());
                }
                open.push(server);
                words.clear();
            }
            "}" => {
                open.pop();
                words.clear();
            }
            ";" => {
                let in_server = open.iter().any(|s| *s);
                let at_server = open.last() == Some(&true);
                if let (true, Some(site), Some((name, args))) =
                    (in_server, sites.last_mut(), words.split_first())
                {
                    match name.as_str() {
                        "server_name" if at_server => site.names.extend(args.iter().cloned()),
                        "root" if at_server => site.root = args.first().cloned(),
                        "ssl_certificate" if at_server => site.cert = args.first().cloned(),
                        "ssl_certificate_key" if at_server => site.key = args.first().cloned(),
                        "fastcgi_pass" => site.php = site.php.take().or_else(|| php_of(args)),
                        _ => {}
                    }
                }
                words.clear();
            }
            _ => words.push(t),
        }
    }
    sites
}

/// The `VirtualHost` sections of an Apache configuration file.
pub(super) fn apache_sites(text: &str) -> Vec<Site> {
    let mut sites = Vec::new();
    let mut site: Option<Site> = None;
    for line in text.lines() {
        let line = line.trim();
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("<virtualhost") {
            site = Some(Site::default());
            continue;
        }
        if lower.starts_with("</virtualhost") {
            sites.extend(site.take());
            continue;
        }
        let Some(s) = site.as_mut() else {
            continue;
        };
        let words: Vec<String> = line
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']).to_owned())
            .collect();
        let Some((name, args)) = words.split_first() else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "servername" => s.names.insert(0, args.first().cloned().unwrap_or_default()),
            "serveralias" => s.names.extend(args.iter().cloned()),
            "documentroot" => s.root = args.first().cloned(),
            "sslcertificatefile" => s.cert = args.first().cloned(),
            "sslcertificatekeyfile" => s.key = args.first().cloned(),
            "sethandler" | "proxypassmatch" => s.php = s.php.take().or_else(|| php_of(args)),
            _ => {}
        }
    }
    sites
}

/// The PHP version a PHP-FPM socket or address names (`/run/php/php8.2-fpm.sock`).
fn php_of(args: &[String]) -> Option<String> {
    static PHP: OnceLock<Regex> = OnceLock::new();
    args.iter().find_map(|a| {
        re(&PHP, r"php-?(\d)\.?(\d)")
            .captures(a)
            .map(|c| format!("php{}.{}", &c[1], &c[2]))
    })
}

/// The site configuration files nginx and Apache read on Debian, Ubuntu and EL systems.
const SITE_FOLDERS: [&str; 5] = [
    "/etc/nginx/sites-enabled",
    "/etc/nginx/conf.d",
    "/etc/apache2/sites-enabled",
    "/etc/httpd/conf.d",
    "/etc/httpd/sites-enabled",
];

/// The account `user` of a server with no panel, in pkgacct's layout.
pub(super) fn layout(host: &dyn Host, user: &str) -> Result<Layout> {
    let login = login(host, user)?
        .ok_or_else(|| invalid(format!("the system has no user {}", clip(user, 64))))?;
    let home = login.home.clone();
    let inside = |root: &str| {
        let root = Path::new(root);
        root == home || root.starts_with(&home)
    };
    let mut sites: BTreeMap<String, Site> = BTreeMap::new();
    for folder in SITE_FOLDERS {
        for name in names(host, folder) {
            // Site files are often links into `sites-available`; this server's own folders.
            let path = host.path(&Path::new(folder).join(&name));
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let found = if folder.contains("nginx") {
                nginx_sites(&text)
            } else {
                apache_sites(&text)
            };
            for mut site in found {
                site.names.retain(|n| {
                    let n = n.to_ascii_lowercase();
                    is_domain(&n) || n.strip_prefix("*.").is_some_and(is_domain)
                });
                let Some(first) = site.names.first().map(|n| n.to_ascii_lowercase()) else {
                    continue;
                };
                if !site.root.as_deref().is_some_and(inside) || first.starts_with("*.") {
                    continue;
                }
                let entry = sites.entry(first).or_default();
                // nginx and Apache, or ports 80 and 443, describe one site twice.
                entry.names.extend(site.names);
                entry.root = entry.root.take().or(site.root);
                entry.php = entry.php.take().or(site.php);
                entry.cert = entry.cert.take().or(site.cert);
                entry.key = entry.key.take().or(site.key);
            }
        }
    }
    let Some(primary) = sites.keys().next().cloned() else {
        return Err(invalid(format!(
            "no site of the web server is served from the home of {}",
            clip(user, 64)
        )));
    };
    let top = format!("cpmove-{user}");
    let mut t = Settings::new();
    t.add(
        &format!("{top}/cp/{user}"),
        format!("USER={user}\nDNS={primary}\n").as_bytes(),
    )?;
    let addons: Vec<&String> = sites.keys().filter(|n| **n != primary).collect();
    let mut main = format!("---\nmain_domain: {primary}\n");
    if addons.is_empty() {
        main.push_str("addon_domains: {}\n");
    } else {
        main.push_str("addon_domains:\n");
        for name in addons {
            main.push_str(&format!("  {name}: {name}\n"));
        }
    }
    main.push_str("parked_domains: []\nsub_domains: []\n");
    t.add(&format!("{top}/userdata/main"), main.as_bytes())?;
    let mut certificates = Vec::new();
    for (name, site) in &sites {
        let mut aliases: Vec<String> = site
            .names
            .iter()
            .skip(1)
            .map(|n| n.to_ascii_lowercase())
            .collect();
        aliases.dedup();
        let mut text = format!(
            "---\ndocumentroot: {}\nhomedir: {}\nserveralias: {}\n",
            site.root.as_deref().unwrap_or_default(),
            home.display(),
            aliases.join(" ")
        );
        if let Some(php) = &site.php {
            text.push_str(&format!("phpversion: {php}\n"));
        }
        t.add(&format!("{top}/userdata/{name}"), text.as_bytes())?;
        let live = format!("/etc/letsencrypt/live/{name}");
        let cert = site
            .cert
            .clone()
            .unwrap_or_else(|| format!("{live}/fullchain.pem"));
        let key = site
            .key
            .clone()
            .unwrap_or_else(|| format!("{live}/privkey.pem"));
        // Certificates are root's files the web server names; links to them are followed.
        if let (Ok(c), Ok(k)) = (
            read_pem(&host.path(Path::new(&cert))),
            read_pem(&host.path(Path::new(&key))),
        ) {
            t.add(&format!("{top}/sslcerts/{name}.crt"), &c)?;
            t.add(&format!("{top}/sslkeys/{name}.key"), &k)?;
            certificates.push(PathBuf::from(cert));
        }
    }
    if let Some(hash) = shadow_hash(host, user)? {
        t.add(&format!("{top}/shadow"), hash.as_bytes())?;
    }
    t.add(&format!("{top}/shell"), login.shell.as_bytes())?;
    for cron in [
        format!("/var/spool/cron/crontabs/{user}"),
        format!("/var/spool/cron/{user}"),
    ] {
        if let Some(text) = record_text(host, &cron)? {
            t.add(&format!("{top}/cron/{user}"), text.as_bytes())?;
            break;
        }
    }
    t.copy(host, &format!("{top}/meta/hostname"), "/etc/hostname")?;
    let client = client(host, Panel::Generic);
    // Nothing on such a server says which databases are the account's: the operator says.
    let unassigned: Vec<String> = sql(
        host,
        &client,
        "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys')",
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|r| r.into_iter().next())
    .collect();
    let notices = if unassigned.is_empty() {
        Vec::new()
    } else {
        vec![(
            "databases-unassigned",
            format!(
                "no record says which databases are this account's; assign each of {} to its account",
                clip(&unassigned.join(", "), 400)
            ),
        )]
    };
    let logs = sites
        .keys()
        .flat_map(|d| {
            ["/var/log/nginx", "/var/log/apache2", "/var/log/httpd"]
                .map(|dir| (dir.to_owned(), super::live::starts(d.clone())))
        })
        .collect();
    Ok(Layout {
        reader: None,
        settings: t.finish()?,
        roots: vec![Root::new(format!("{top}/homedir"), &home)],
        home,
        databases: Vec::new(),
        client,
        certificates,
        backups: Vec::new(),
        logs,
        notices,
    })
}

/// A regular file of at most [`super::PEM_CAP`] bytes; a pipe in its place is not waited for.
fn read_pem(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let mut bytes = Vec::new();
    if file.metadata()?.is_file() {
        file.take(super::PEM_CAP + 1).read_to_end(&mut bytes)?;
    }
    if bytes.is_empty() || bytes.len() as u64 > super::PEM_CAP {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}
