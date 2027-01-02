//! A server with CloudPanel, which keeps its records in an SQLite file and sets up nginx, PHP-FPM
//! and the database server by them. [`super::generic`] asks the services; [`RECORDS`] adds the rows.
//! Each site has a Linux user of its own, so each is an account. CloudPanel runs no mail server and
//! no name server. Read against the package 2.5; tried on an installation of 2.5.4 on Debian 12.

use super::applications::Project;
use super::formats::php_of;
use super::generic::{Account, Redirect, Server};
use super::recorded::{Named, Recorded, text_of};
use super::web_config::{Directive, Site};
use super::*;

/// Prints the rows this module reads, before the answer of [`super::generic::FACTS`].
pub(crate) const RECORDS: &str = concat!(
    include_str!("../cpanel_fetch/database_login.sh"),
    include_str!("cloudpanel.sh")
);

/// The port of the Varnish that the panel sets in front of a site whose cache is on. Its record says
/// no more than that the site may have one.
const CACHE: &str = "6081";

/// The rows of the panel's tables.
struct Records(BTreeMap<String, Vec<Value>>);

impl Records {
    fn of(server: &Server) -> Self {
        let mut all: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for row in &server.records {
            if let [table, row] = row.as_slice()
                && let Ok(row) = serde_json::from_str(row)
            {
                all.entry(table.clone()).or_default().push(row);
            }
        }
        Self(all)
    }

    fn table(&self, name: &str) -> &[Value] {
        self.0.get(name).map_or(&[], Vec::as_slice)
    }

    /// The rows of table `name` that belong to site `id`.
    fn of_site(&self, name: &str, id: &str) -> impl Iterator<Item = &Value> {
        let rows = self.table(name).iter();
        rows.filter(move |row| text_of(row, "site_id") == id)
    }

    /// The account of one site; None where the system has no such user.
    fn account(
        &self,
        server: &Server,
        site: &Value,
        found: &mut Vec<Site>,
        redirects: &mut Vec<Redirect>,
    ) -> Option<Account> {
        let of = |key: &str| text_of(site, key);
        let (id, kind) = (of("id"), of("type"));
        let user = server.users.iter().find(|u| u.name == of("user"))?;
        let name = of("domain_name").to_lowercase();
        let name = idna::domain_to_ascii(&name).unwrap_or(name);
        // A site named by its `www`, to which the panel sends the visitors of the domain itself.
        let bare = name.strip_prefix("www.").filter(|bare| {
            let mut all = self.table("site").iter();
            is_domain(bare) && !all.any(|s| text_of(s, "domain_name").eq_ignore_ascii_case(bare))
        });
        let name = bare.map_or(name.clone(), str::to_owned);
        let mut recorded = Recorded {
            panel: "cloudpanel".to_owned(),
            ..Recorded::default()
        };
        let folder = of("root_directory");
        let root = match folder.trim_matches('/') {
            "" => String::new(),
            folder => format!("{}/htdocs/{folder}", user.home),
        };
        for (table, kind, version) in [
            ("nodejs_settings", "Node", "nodejs_version"),
            ("python_settings", "Python", "python_version"),
        ] {
            for row in self.of_site(table, &id) {
                recorded.projects.push(Project {
                    site: name.clone(),
                    kind: kind.to_owned(),
                    folder: root.clone(),
                    port: text_of(row, "port"),
                    version: text_of(row, version),
                    ..Project::default()
                });
            }
        }
        if kind == "reverse-proxy" {
            recorded.proxied.push(name.clone());
        }
        let (mut listed, mut elsewhere) = (Vec::new(), Vec::new());
        for row in self.of_site("database", &id) {
            let on = text_of(row, "database_server_id");
            let mut servers = self.table("database_server").iter();
            let host = servers.find(|s| text_of(s, "id") == on);
            let host = host.map_or(String::new(), |s| text_of(s, "host"));
            let db = text_of(row, "name");
            match server.is_local(&host) {
                true => listed.push(db),
                false => elsewhere.push(format!("{db} on {host}")),
            }
        }
        let mut php = self.of_site("php_settings", &id);
        let names = [Named {
            name: name.clone(),
            root,
            php: php.find_map(|row| php_of(&format!("php{}", text_of(row, "php_version")))),
            site: true,
            alias_of: None,
        }];
        let mut account =
            server.recorded(&user.name, &names, &listed, found, redirects, recorded)?;
        account.remote_databases.extend(elsewhere);
        account.remote_databases.sort();
        account.remote_databases.dedup();
        // The rule that hands every visitor to the cache, or on to the other address.
        let mut cached = false;
        for site in &mut account.sites {
            site.proxies.retain(|p| {
                let cache = p.path == "/" && p.to == CACHE;
                cached |= cache;
                !cache && (p.path != "/" || kind != "reverse-proxy")
            });
        }
        let tasks: Vec<String> = self
            .of_site("cron_job", &id)
            .map(|row| {
                let times = ["minute", "hour", "day", "month", "weekday"];
                let times = times.map(|key| text_of(row, key)).join(" ");
                format!("{times} {}\n", text_of(row, "command"))
            })
            .collect();
        let starts = |line: &&str| line.contains("pm2") && line.contains("resurrect");
        let (started, own): (Vec<&str>, Vec<&str>) = account.cron.lines().partition(starts);
        if let Some(r) = &mut account.recorded {
            r.pm2 = !started.is_empty();
            if cached {
                r.cached.push(name);
            }
        }
        let own = own.into_iter().map(|l| format!("{l}\n"));
        account.cron = own.chain(tasks).collect();
        for row in self.of_site("ftp_user", &id) {
            let login = text_of(row, "user_name");
            let folder = match text_of(row, "home_directory") {
                folder if folder.is_empty() => format!("/home/{login}"),
                folder => folder,
            };
            let hash = server.shadow.get(&login).cloned().unwrap_or_default();
            account.ftp_logins.push([login, folder, hash]);
        }
        let more = self.of_site("ssh_user", &id);
        let more = more.map(|row| format!("{} (SSH)", text_of(row, "user_name")));
        account.ftp.extend(more);
        Some(account)
    }
}

/// The accounts, and the name of each site that becomes none.
pub(super) fn accounts(
    server: &Server,
    mut found: Vec<Site>,
    mut redirects: Vec<Redirect>,
) -> (Vec<Account>, Vec<String>) {
    let records = Records::of(server);
    let (mut accounts, mut left) = (Vec::new(), Vec::new());
    for site in records.table("site") {
        match records.account(server, site, &mut found, &mut redirects) {
            Some(account) => accounts.push(account),
            None => {
                let (name, user) = (text_of(site, "domain_name"), text_of(site, "user"));
                left.push(format!("{name} ({user})"));
            }
        }
    }
    left.extend(server.unrecorded(&mut accounts, found));
    left.extend(redirects.iter().map(|r| format!("{} ({})", r.name, r.to)));
    (accounts, left)
}

/// Takes out of the web server's configuration what the panel writes into every site for itself: a
/// name nobody asked for, the PHP file of its cache, what it tells PHP and the browser of its own
/// server, and the site it answers with itself.
pub(super) fn without_own(all: &mut Vec<Directive>) {
    all.retain_mut(|d| {
        let first = d.args.first().map_or("", String::as_str);
        let value = d.args.get(1).map_or("", String::as_str);
        let own = match d.name.as_str() {
            "server" => d.block().iter().any(|x| {
                let root = x.args.first().filter(|_| x.name == "root");
                root.is_some_and(|r| r.starts_with("/home/clp/"))
            }),
            "fastcgi_param" => first == "MGT" || value.starts_with("$geoip_"),
            "add_header" => first.eq_ignore_ascii_case("alt-svc"),
            _ => false,
        };
        match d.name.as_str() {
            "server_name" => {
                let names = d.args.clone();
                d.args.retain(|name| {
                    let of = name.strip_prefix("www1.");
                    let bare = |n: &str| n.strip_prefix("www.").unwrap_or(n) == of.unwrap_or(n);
                    of.is_none() || !names.iter().any(|n| bare(n))
                });
            }
            "fastcgi_param" if first == "PHP_VALUE" => {
                let of_cache = |line: &&str| line.contains("/.varnish-cache/controller.php");
                let kept: Vec<&str> = value.lines().filter(|l| !of_cache(l)).collect();
                d.args[1] = kept.join("\n");
            }
            _ => {}
        }
        if let Some(inner) = &mut d.inner {
            without_own(inner);
        }
        !own
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::formats::tests::codes;
    use super::super::generic::tests::{moved, recorded_facts, server_of};
    use super::*;
    use crate::test_dir::TestDir;

    fn plain_files(files: &BTreeMap<String, Vec<u8>>) -> String {
        let all = files.iter().filter(|(name, _)| name.ends_with(".htaccess"));
        all.map(|(_, text)| String::from_utf8_lossy(text)).collect()
    }

    pub(crate) const ANSWERS: [(&str, &str); 5] = [
        ("@@socket", "/run/db.sock\t3306"),
        ("SCHEMA_NAME NOT IN", "schema\tshop_live\t500"),
        (
            "mysql.db",
            "grant\tshop\t%\tshop_live\ngrant\troot\tlocalhost\t*",
        ),
        (
            "Password, authentication_string",
            "shop\t%\tmysql_native_password\t*1EAED51A37F16DA5EB9B10D880CE2E8327A885E8",
        ),
        (
            "'shop'@'%'",
            "GRANT ALL PRIVILEGES ON `shop_live`.* TO `shop`@`%`",
        ),
    ];

    /// The server of `server.txt`, with the panel's own database.
    pub(crate) fn server() -> TestDir {
        let dir = server_of(include_str!("cloudpanel/server.txt"));
        let at = dir.join("home/clp/htdocs/app/data");
        std::fs::create_dir_all(&at).unwrap();
        let rows = std::fs::read_to_string(dir.join("records.sql")).unwrap();
        let db = rusqlite::Connection::open(at.join("db.sq3")).unwrap();
        db.execute_batch(&rows).unwrap();
        dir
    }

    #[test]
    fn the_records_of_cloudpanel_name_the_accounts_and_no_plain_password_is_read() {
        let dir = server();
        let said = recorded_facts("cloudpanel", &dir, "list", &ANSWERS, "");
        assert!(!said.contains("-word") && !said.contains("$6$"), "{said}");
        let (accounts, left) = Server::parse(&said).unwrap().accounts(false);
        let found: Vec<Value> = accounts
            .iter()
            .map(|a| {
                let site = &a.sites[0];
                json!([
                    a.name,
                    site.names,
                    site.root,
                    site.php,
                    a.databases,
                    a.remote_databases
                ])
            })
            .collect();
        assert_eq!(
            json!(found),
            json!([
                [
                    "shop",
                    ["shop.example"],
                    "htdocs/shop.example/public",
                    "8.2",
                    ["shop_live"],
                    []
                ],
                [
                    "blog",
                    ["blog.example"],
                    "htdocs/blog.example",
                    "7.4",
                    [],
                    ["blog-far on db.other.test"]
                ],
                ["app", ["app.example"], "htdocs/app.example", null, [], []],
                [
                    "snake",
                    ["snake.example"],
                    "htdocs/snake.example",
                    null,
                    [],
                    []
                ],
                [
                    "docs",
                    ["docs.example", "www.docs.example"],
                    "htdocs/docs.example/\u{f6}ffentlich",
                    null,
                    [],
                    []
                ],
                [
                    "gate",
                    ["gate.example"],
                    "htdocs/gate.example",
                    null,
                    [],
                    []
                ],
            ])
        );
        assert_eq!(left, ["ghost.example (ghost)"]);
    }

    #[test]
    fn records_that_cannot_be_read_say_why() {
        let dir = server();
        std::fs::write(dir.join("home/clp/htdocs/app/data/db.sq3"), "no database").unwrap();
        let said = recorded_facts("cloudpanel", &dir, "list", &ANSWERS, "");
        let Err(e) = Server::parse(&said) else {
            panic!("{said}")
        };
        let e = e.to_string();
        assert!(e.ends_with("to their end: file is not a database"), "{e}");
    }

    #[test]
    fn a_site_of_cloudpanel_arrives_with_its_tasks_and_what_it_leaves_is_named() {
        let dir = server();
        let said = recorded_facts("cloudpanel", &dir, "whole", &ANSWERS, "");
        assert!(!said.contains("-word"));
        let server = Server::parse(&said).unwrap();
        let of = |name: &str| moved(&dir, &server.account(name).unwrap());
        let (read, files) = of("shop");
        let plan = &read.plan;
        assert_eq!(plan["format"], "cloudpanel");
        let shop = &plan["domains"][0];
        assert_eq!(
            json!([
                shop["name"],
                shop["docRoot"],
                shop["phpVersion"],
                shop["forceHttps"],
                shop["redirect"]
            ]),
            json!([
                "shop.example",
                "htdocs/shop.example/public",
                "8.2",
                true,
                null
            ])
        );
        // The name `www1` in its configuration is the panel's own.
        assert_eq!(plan["domains"].as_array().unwrap().len(), 1);
        assert!(files.contains_key("htdocs/shop.example/public/index.php"));
        // Its web server read no `.htaccess`, and answered a folder with either page.
        let rules = &files["htdocs/shop.example/public/.htaccess"];
        let rules = String::from_utf8(rules.clone()).unwrap();
        let index = rules.lines().filter(|l| l.starts_with("DirectoryIndex"));
        assert!(
            index
                .clone()
                .all(|l| l == "DirectoryIndex index.php index.html"),
            "{rules}"
        );
        assert!(
            index.count() > 0 && rules.contains("Options -Indexes"),
            "{rules}"
        );
        assert_eq!(plan["databases"][0]["sourceName"], "shop_live");
        assert_eq!(
            plan["dbUsers"][0]["authString"],
            "*1EAED51A37F16DA5EB9B10D880CE2E8327A885E8"
        );
        let task = &plan["cronJobs"][0]["command"];
        assert!(task.as_str().unwrap().ends_with("artisan run"), "{task}");
        let ftp = &plan["ftpAccounts"][0];
        assert_eq!(
            json!([ftp["ftpLogin"], ftp["ftpDir"], ftp["passwordResetRequired"]]),
            json!(["shop-ftp", "htdocs/shop.example", false])
        );
        assert_eq!(plan["mailboxes"], json!([]));
        assert_eq!(plan["dnsZones"], json!([]));
        let warnings = plan["warnings"].to_string();
        for part in [
            "CloudPanel has no mail server",
            "Varnish",
            "shop_gone",
            "shop-dev (SSH)",
        ] {
            assert!(warnings.contains(part), "{part} in {warnings}");
        }
        // What the panel writes into every site is none of its own.
        let whole = format!("{plan} {}", plain_files(&files));
        for own in [
            "6081",
            "8080",
            "www1",
            "GEOIP",
            "MGT",
            "controller.php",
            "h3=",
        ] {
            assert!(!whole.contains(own), "{own} in {whole}");
        }
        assert_eq!(shop["phpIni"]["memory_limit"], "512M");
        assert_eq!(shop["phpIni"]["display_errors"], "off");

        let blog = of("blog").0.plan;
        // Its record allows a cache, which its configuration does not lead to.
        assert!(!blog["warnings"].to_string().contains("Varnish"));
        assert!(
            blog["warnings"]
                .to_string()
                .contains("blog-far on db.other.test")
        );
        let app = of("app").0.plan;
        assert_eq!(app["cronJobs"].as_array().unwrap().len(), 1);
        assert!(codes(&app).contains(&"cron-line-skipped".to_owned()));
        // It does not run and the panel holds no command of it, so only its notice comes.
        assert!(codes(&app).contains(&"application-not-carried".to_owned()));
        // A site named by its `www` answers to both names here.
        let (docs, files) = of("docs");
        let docs = docs.plan;
        assert_eq!(docs["domains"][0]["name"], "docs.example");
        assert_eq!(docs["domains"].as_array().unwrap().len(), 1);
        // The one that led to the other still does.
        let htaccess = files.keys().find(|k| k.ends_with(".htaccess")).cloned();
        let htaccess = htaccess.unwrap_or_else(|| panic!("{docs} {:?}", files.keys()));
        let rules = String::from_utf8(files[&htaccess].clone()).unwrap();
        assert!(
            rules.contains(
                "RewriteCond %{HTTP_HOST} ^docs\\.example$ [NC]\n\
                 RewriteRule ^ https://www.docs.example%{REQUEST_URI} [R=301,L]\n"
            ),
            "{rules}"
        );
        let gate = of("gate").0.plan;
        assert!(codes(&gate).contains(&"app-not-carried".to_owned()));
    }
}
