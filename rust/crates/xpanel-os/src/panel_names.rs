//! The names of the sites on the panel's own ports. A browser that opens `https://site.example:2083`
//! checks the certificate before it can be led on, so each name is answered with the certificate of
//! its own site and then led to the panel's address. The panel's site (`xpanel-management.conf`)
//! says on which addresses and ports, and stays the one that answers every other name.

use std::collections::{BTreeMap, BTreeSet};

use crate::mail::MailTls;

/// The file beside the panel's site that holds these servers.
pub const SITE_FILE: &str = "/etc/nginx/conf.d/xpanel-panel-names.conf";

/// What the panel's site says of the ports that lead other names to its address.
#[derive(Debug, Default, PartialEq, Eq)]
struct Doors<'a> {
    /// `listen` lines, without what makes a server the default one.
    listen: BTreeSet<String>,
    /// The panel's own name.
    name: &'a str,
    /// The names the panel's site answers itself.
    own: BTreeSet<&'a str>,
    /// The file of its TLS settings.
    policy: Option<&'a str>,
}

impl<'a> Doors<'a> {
    /// `None` where no port leads on: each panel has a name of its own, or there is no site.
    fn read(site: &'a str) -> Option<Self> {
        let mut doors = Self::default();
        for server in site.split("server {\n").skip(1) {
            let lines = || server.lines().map(str::trim);
            let names = lines().find_map(|l| l.strip_prefix("server_name ")?.strip_suffix(';'));
            doors.own.extend(names.filter(|n| *n != "_"));
            let to = server
                .split_once("return 307 https://")
                .and_then(|(_, rest)| rest.split_once("$request_uri;"));
            let listen = lines()
                .filter_map(|l| l.strip_suffix(" default_server;"))
                .map(|l| format!("{l};"));
            if let Some((name, _)) = to.and_then(|(address, _)| address.rsplit_once(':')) {
                let before = doors.listen.len();
                doors.listen.extend(listen);
                if doors.listen.len() > before {
                    doors.name = name;
                    doors.policy = lines().find(|l| l.starts_with("include "));
                }
            }
        }
        (!doors.listen.is_empty()).then_some(doors)
    }
}

/// The servers for `names`, each with the certificate that covers it, beside the panel's site.
/// `None` where nothing is to be answered.
pub fn render(site: &str, names: &BTreeMap<String, MailTls>) -> Option<String> {
    let doors = Doors::read(site)?;
    let mut by_pair: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for (name, tls) in names {
        if !doors.own.contains(name.as_str()) {
            let pair = (tls.cert_file.as_str(), tls.key_file.as_str());
            by_pair.entry(pair).or_default().push(name);
        }
    }
    let listen: String = doors.listen.iter().map(|l| format!("    {l}\n")).collect();
    let policy: String = doors.policy.iter().map(|l| format!("    {l}\n")).collect();
    let to = format!("https://{}:$server_port$request_uri", doors.name);
    let servers: Vec<String> = by_pair
        .into_iter()
        .map(|((cert, key), names)| {
            format!(
                "server {{\n{listen}    server_name {};\n    ssl_certificate {cert};\n    ssl_certificate_key {key};\n{policy}    error_page 497 =307 {to};\n    return 307 {to};\n}}\n",
                names.join(" ")
            )
        })
        .collect();
    (!servers.is_empty()).then(|| {
        format!(
            "# Managed by xPanel: the panel's ports answer the name of a site with its certificate\n{}",
            servers.join("\n")
        )
    })
}

/// Whether servers written beside an older site of the panel would hold an address or a port the
/// panel has left.
pub fn left_behind(servers: &str, site: &str) -> bool {
    let doors = Doors::read(site).unwrap_or_default();
    let to = format!("return 307 https://{}:$", doors.name);
    let mut lines = servers.lines().map(str::trim);
    lines.any(|l| {
        (l.starts_with("listen ") && !doors.listen.contains(l))
            || (l.starts_with("return ") && !l.starts_with(&to))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "map $a $b {}\n\nserver {\n    listen 443 ssl;\n    server_name panel.example.com;\n    location ~ ^/(?:whm)(?:/|$) { return 307 https://panel.example.com:2087/; }\n    location / {\n        return 307 https://panel.example.com:2083$request_uri;\n    }\n}\n\nserver {\n    listen 192.0.2.1:2083 ssl default_server;\n    server_name _;\n    ssl_certificate /c/fullchain.pem;\n    include /etc/nginx/policy.conf;\n    location / { return 307 https://panel.example.com:2083$request_uri; }\n}\nserver {\n    listen 192.0.2.1:2083 ssl;\n    server_name panel.example.com;\n}\nserver {\n    listen 192.0.2.1:2087 ssl default_server;\n    server_name _;\n    location / { return 403; }\n}\nserver {\n    listen 192.0.2.1:2087 ssl;\n    server_name admin.example.net;\n}\n";

    fn names(list: &[(&str, &str)]) -> BTreeMap<String, MailTls> {
        let tls = |id: &str| MailTls {
            cert_file: format!("/s/{id}/fullchain.pem"),
            key_file: format!("/s/{id}/privkey.pem"),
        };
        list.iter()
            .map(|(name, id)| ((*name).to_owned(), tls(id)))
            .collect()
    }

    #[test]
    fn a_site_is_answered_with_its_certificate_on_the_ports_that_lead_on() {
        let names = names(&[
            ("panel.example.com", "p"),
            ("shop.example", "s"),
            ("www.shop.example", "s"),
            ("blog.example", "b"),
        ]);
        let made = render(SITE, &names).unwrap();
        assert_eq!(made.matches("server {").count(), 2, "{made}");
        assert_eq!(made.matches("listen 192.0.2.1:2083 ssl;").count(), 2);
        // A panel with a name of its own is not told of, and the panel's names stay its own.
        assert!(!made.contains("2087") && !made.contains("panel.example.com;"));
        assert!(made.contains("server_name shop.example www.shop.example;\n    ssl_certificate /s/s/fullchain.pem;\n    ssl_certificate_key /s/s/privkey.pem;\n    include /etc/nginx/policy.conf;\n"));
        assert!(made.contains("return 307 https://panel.example.com:$server_port$request_uri;"));
        assert!(!left_behind(&made, SITE));
        for moved in [
            SITE.replace("192.0.2.1", "192.0.2.9"),
            SITE.replace("2083", "3083"),
            SITE.replace("panel.example.com", "new.example.com"),
            String::new(),
        ] {
            assert!(left_behind(&made, &moved), "{moved}");
        }
    }

    #[test]
    fn nothing_is_written_without_a_site_or_a_name() {
        assert_eq!(render(SITE, &names(&[])), None);
        assert_eq!(render(SITE, &names(&[("panel.example.com", "p")])), None);
        assert_eq!(render("", &names(&[("shop.example", "s")])), None);
    }
}
