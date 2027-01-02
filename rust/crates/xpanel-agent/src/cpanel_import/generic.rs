//! A server with no control panel. [`FACTS`] asks its web servers, PHP, databases, cron and mail for
//! the settings each runs with, and [`Server`] makes accounts of the answer: a Linux user whose home
//! holds sites, or the folder of a site that lies in no user's home and belongs to the web server's
//! own user. An account travels as `generic.json` with its dumps (`databases/<name>.sql.gz`), the
//! certificates and password files its sites name (`files/<number>`) and its folder (`home/`); in
//! place the same description is read beside the files where they lie. Read against Rocky Linux with
//! nginx, Apache, PHP-FPM and MySQL, and the script against Debian's nginx and Apache.
//!
//! Virtualmin and CloudPanel set those same services, so their servers answer the same questions;
//! what their own records say comes first, and [`super::recorded`] makes the accounts by it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::Result;
use xpanel_lifecycle::inplace::model::{Host, Panel};
use xpanel_lifecycle::inplace::panels::panel_name;
use xpanel_os::validate::sanitize_php_ini;

use super::formats::{
    Entry, Origin, Source, WEBMAIL, Walk, add_domain, add_wildcard, add_wildcard_name, crypt_hash,
    home_rel, is_db_name, join, name_account, parent_of, password_notices, rehome, set_redirect,
    under, unlimited_account, unpacked,
};
use super::live::{Layout, Root, Settings, client, login, starts};
use super::recorded::Recorded;
use super::web_config::{self, Above, Directive, Guarded, Passenger, Proxy, Site, carry, places};
use super::{
    Held, Kind, PhpPool, Planned, ReadResult, Services, build_databases, build_db_users, clip,
    cloudpanel, invalid, is_domain, mail_route, virtualmin,
};

/// Prints what [`Server::parse`] reads.
pub(crate) const FACTS: &str = concat!(
    include_str!("../cpanel_fetch/trusted.sh"),
    include_str!("generic.sh")
);

/// Whether the accounts of `panel` are made of what the services of their server are set to: those
/// of a server without a panel, and of the panels that only set up the services.
pub(crate) fn asks_services(panel: &str) -> bool {
    matches!(panel, "linux" | "virtualmin" | "cloudpanel")
}

/// [`FACTS`] with the records of `panel` before them.
pub(crate) fn facts_of(panel: &str) -> String {
    let records = match panel {
        "virtualmin" => virtualmin::RECORDS,
        "cloudpanel" => cloudpanel::RECORDS,
        _ => "",
    };
    format!("{records}{FACTS}")
}

/// A password that opens the server's databases is no site's own.
pub(super) const SERVER_LOGINS: [&str; 7] = [
    "root",
    "mysql",
    "mariadb.sys",
    "mysql.sys",
    "mysql.session",
    "mysql.infoschema",
    "debian-sys-maint",
];

/// What one run of a web server is set to.
#[derive(Default)]
struct Web {
    apache: bool,
    /// Each file it reads, by its path, the main one first.
    files: Vec<(String, String)>,
    /// The words given at its start: `ServerRoot: "/etc/httpd"`, `Define: NAME=value`.
    run: Vec<String>,
    /// The PHP version that runs inside it.
    module: Option<String>,
}

struct Pool {
    version: String,
    listen: String,
    values: Vec<(String, String)>,
    allows: PhpPool,
}

pub(super) struct User {
    pub(super) name: String,
    uid: u32,
    pub(super) home: String,
    pub(super) real: String,
    shell: String,
}

/// The database the settings file of an application names.
pub(super) struct Use {
    pub(super) file: String,
    pub(super) db: String,
    pub(super) user: String,
    pub(super) host: String,
    /// `yes` when the database server knows this user by the password the file holds, `no`, or
    /// `postgresql`.
    pub(super) proof: String,
}

/// The answer of [`FACTS`].
#[derive(Default)]
pub(crate) struct Server {
    /// The panel whose records came before the answer, empty for none, and the rows of them.
    pub(super) panel: String,
    pub(super) records: Vec<Vec<String>>,
    webs: Vec<Web>,
    pools: Vec<Pool>,
    pub(super) users: Vec<User>,
    pub(super) shadow: BTreeMap<String, String>,
    pub(super) cron: BTreeMap<String, String>,
    /// Each folder a site is served from, as the configuration writes it, and where it lies.
    roots: BTreeMap<String, String>,
    /// The owner of each of those folders and of every folder above it.
    places: BTreeMap<String, u32>,
    pub(super) uses: Vec<Use>,
    /// The databases with their sizes.
    pub(crate) schemas: BTreeMap<String, Option<u64>>,
    /// User, host and database, whose name may end in `%`; `*` is every one.
    grants: Vec<[String; 3]>,
    auth: Vec<[String; 4]>,
    show: Vec<(String, String)>,
    /// `ok`, `none` where no database server runs, or `failed`.
    databases: String,
    pub(super) postgresql: Vec<String>,
    /// Each FTP login with its folder and, where the FTP server keeps it, its stored password.
    ftp: Vec<[String; 3]>,
    mail: BTreeSet<String>,
    /// Services that may hold sites and are not read, and web servers whose settings are not whole.
    others: Vec<String>,
    name: String,
    addresses: Vec<String>,
}

/// A name that sends every visitor to another address.
#[derive(Serialize, Deserialize)]
pub(super) struct Redirect {
    pub(super) name: String,
    pub(super) to: String,
    code: String,
    keep_path: bool,
}

/// One site of an account, as [`Site`] holds it.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Served {
    pub(super) name: String,
    pub(super) names: Vec<String>,
    /// Its folder below the account's.
    pub(super) root: String,
    /// The same folder as the web server names it, where that goes through a link of the account:
    /// a site put out release by release stays on the link that names the current one.
    #[serde(default)]
    linked: Option<String>,
    pub(super) php: Option<String>,
    force_https: bool,
    #[serde(default)]
    root_slash: bool,
    guarded: Vec<(Option<String>, String, String)>,
    index: Vec<String>,
    #[serde(default)]
    alone: bool,
    php_values: Vec<(String, String)>,
    #[serde(default)]
    php_pool: PhpPool,
    rewrites: Vec<String>,
    lines: Vec<String>,
    rest: Vec<String>,
    #[serde(default)]
    open: Vec<String>,
    #[serde(default)]
    pub(super) proxies: Vec<Proxy>,
    #[serde(default)]
    passenger: Vec<Passenger>,
}

/// One account of the server, which is also the document it travels with.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Account {
    /// The login, or the main domain of a folder that is no user's.
    pub(crate) name: String,
    pub(crate) domain: String,
    /// The folder that comes along, as the server's records write it and where it lies.
    home: String,
    pub(crate) real: String,
    /// The login's shell and stored password, for a user.
    shell: Option<String>,
    pub(super) shadow: Option<String>,
    pub(super) sites: Vec<Served>,
    pub(super) redirects: Vec<Redirect>,
    /// `cert`, `key` or `password`, and the path of each file the sites name; `record` for one that
    /// a panel's records name.
    pub(super) files: Vec<(String, String)>,
    pub(crate) databases: Vec<String>,
    grants: String,
    pub(super) auth: Value,
    /// Settings files that sign in to a database as the server's own administrator.
    pub(super) as_root: Vec<String>,
    pub(super) odd_databases: Vec<String>,
    /// The ones the settings of another account's sites sign in to as well. The logins of those
    /// sites come with the database, whichever account brings it.
    #[serde(default)]
    shared_databases: Vec<String>,
    pub(super) loose_databases: Vec<String>,
    pub(super) remote_databases: Vec<String>,
    pub(super) postgresql: Vec<String>,
    pub(super) cron: String,
    /// How many tasks of the same crontab name no folder of this account.
    cron_left: usize,
    /// Who else reaches the account's files and gets no login here.
    pub(super) ftp: Vec<String>,
    /// The FTP server's own logins below the account's folder: name, folder and stored password.
    #[serde(default)]
    pub(super) ftp_logins: Vec<[String; 3]>,
    mail: Vec<String>,
    /// The folder above this one, which stays behind.
    above: Option<String>,
    hostname: String,
    addresses: Vec<String>,
    /// What the panel of the server says of it.
    #[serde(default)]
    pub(super) recorded: Option<Recorded>,
}

fn malformed() -> xpanel_core::XpanelError {
    invalid("the source server did not answer what its services are set to")
}

impl Server {
    pub(crate) fn parse(said: &str) -> Result<Self> {
        if said.lines().next_back() != Some("end\tok") {
            return Err(malformed());
        }
        let mut s = Self::default();
        let mut pool = false;
        let mut records_end = false;
        let mut why = "";
        for line in said.lines() {
            let (kind, rest) = line.split_once('\t').unwrap_or((line, ""));
            let words: Vec<&str> = rest.split('\t').collect();
            let own = |at: usize| words.get(at).copied().unwrap_or_default().to_owned();
            match (kind, words.as_slice()) {
                ("record", ["panel", panel]) => s.panel = (*panel).to_owned(),
                ("record", ["end", ..]) => records_end = true,
                ("record", ["failed", reason]) => why = reason,
                ("record", _) => s
                    .records
                    .push(words.iter().map(|w| (*w).to_owned()).collect()),
                ("server", [server]) => s.webs.push(Web {
                    apache: *server == "apache",
                    ..Web::default()
                }),
                ("line", _) => {
                    let Some(web) = s.webs.last_mut() else {
                        continue;
                    };
                    let file = rest
                        .strip_prefix("# configuration file ")
                        .and_then(|p| p.strip_suffix(':'))
                        .filter(|p| p.starts_with('/'));
                    if let Some(path) = file {
                        web.files.push((path.to_owned(), String::new()));
                    } else if let Some((_, text)) = web.files.last_mut() {
                        text.push_str(rest);
                        text.push('\n');
                    }
                }
                ("run", _) => {
                    if let Some(web) = s.webs.last_mut() {
                        web.run.push(rest.to_owned());
                    }
                }
                ("module", [version]) if !version.is_empty() => {
                    if let Some(web) = s.webs.last_mut() {
                        web.module = Some((*version).to_owned());
                    }
                }
                ("failed", [name]) => s.others.push(format!("{name} (configuration test failed)")),
                ("other", [name]) => s.others.push((*name).to_owned()),
                ("pool", [version, ..]) => {
                    let text = rest[version.len()..].trim();
                    if let Some(name) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
                        pool = name != "global";
                        if pool {
                            s.pools.push(Pool {
                                version: (*version).to_owned(),
                                listen: String::new(),
                                values: Vec::new(),
                                allows: PhpPool::default(),
                            });
                        }
                        continue;
                    }
                    let (Some((name, value)), Some(last), true) =
                        (text.split_once('='), s.pools.last_mut(), pool)
                    else {
                        continue;
                    };
                    let (name, value) = (name.trim(), value.trim());
                    let setting = name.split_once('[').filter(|(n, _)| n.starts_with("php_"));
                    if name == "listen" {
                        last.listen = spot(value);
                    } else if let Some((_, php)) = setting {
                        let php = php.trim_end_matches(']').to_owned();
                        last.values.push((php, value.to_owned()));
                    } else {
                        last.allows.set(name, value);
                    }
                }
                ("user", [name, uid, home, real, _, shell]) => s.users.push(User {
                    name: (*name).to_owned(),
                    uid: uid.parse().map_err(|_| malformed())?,
                    home: home.trim_end_matches('/').to_owned(),
                    real: (*real).to_owned(),
                    shell: (*shell).to_owned(),
                }),
                ("shadow", [name, hash]) => {
                    s.shadow.insert((*name).to_owned(), (*hash).to_owned());
                }
                ("cron", [name, ..]) => {
                    let text = s.cron.entry((*name).to_owned()).or_default();
                    text.push_str(&words[1..].join("\t"));
                    text.push('\n');
                }
                ("root", [written, real]) => {
                    s.roots.insert((*written).to_owned(), (*real).to_owned());
                }
                ("place", [path, uid]) => {
                    let uid = uid.parse().map_err(|_| malformed())?;
                    s.places.insert((*path).to_owned(), uid);
                }
                ("schema", [name, size]) => {
                    s.schemas.insert((*name).to_owned(), size.parse().ok());
                }
                ("grant", [_, _, _]) => s.grants.push([own(0), own(1), own(2)]),
                ("auth", [_, _, _, _]) => s.auth.push([own(0), own(1), own(2), own(3)]),
                ("show", [user, ..]) => s.show.push(((*user).to_owned(), words[1..].join("\t"))),
                ("databases", [state]) => s.databases = (*state).to_owned(),
                ("postgresql", [name]) => s.postgresql.push((*name).to_owned()),
                ("uses", [_, _, _, _, _]) => s.uses.push(Use {
                    file: own(0),
                    db: own(1),
                    user: own(2),
                    host: own(3),
                    proof: own(4),
                }),
                ("ftp", [_, _] | [_, _, _]) => s.ftp.push([own(0), own(1), own(2)]),
                ("mail", [name]) => {
                    s.mail.insert(name.to_ascii_lowercase());
                }
                ("name", [name]) => s.name = name.to_ascii_lowercase(),
                ("address", [address]) => s.addresses.push((*address).to_owned()),
                _ => {}
            }
        }
        if !s.panel.is_empty() && !records_end {
            return Err(invalid(format!(
                "the records of {} on the source server were not read to their end{}{}",
                clip(&s.panel, 32),
                if why.is_empty() { "" } else { ": " },
                clip(why, 200)
            )));
        }
        Ok(s)
    }

    /// Whether the list of the databases is the server's own: not when it refused it.
    pub(crate) fn databases_read(&self) -> bool {
        self.databases != "failed"
    }

    /// The account `name` of [`Self::accounts`]. None is read while the server does not tell its
    /// databases.
    pub(crate) fn account(&self, name: &str) -> Result<Account> {
        self.checked()?;
        Self::chosen(self.accounts(false).0, name)
    }

    fn checked(&self) -> Result<()> {
        if !self.databases_read() {
            return Err(invalid(
                "the source's database server refused the list of its databases; let root sign in to it there without a password, or on CloudPanel make its own database server the active one",
            ));
        }
        Ok(())
    }

    fn chosen(accounts: Vec<Account>, name: &str) -> Result<Account> {
        accounts
            .into_iter()
            .find(|a| a.name == name)
            .ok_or_else(|| {
                invalid(format!(
                    "no site of the web server is served from the home of {}",
                    clip(name, 64)
                ))
            })
    }

    /// The accounts, and the name of each site and service that becomes none. A site in no user's
    /// home is an account of its own, or `in_place`, where its files stay, its owner's.
    pub(crate) fn accounts(&self, in_place: bool) -> (Vec<Account>, Vec<String>) {
        let mut left = self.others.clone();
        let (found, redirects) = self.sites(&mut left);
        let (accounts, apart) = match self.panel.as_str() {
            "virtualmin" => virtualmin::accounts(self, found, redirects),
            "cloudpanel" => cloudpanel::accounts(self, found, redirects),
            _ => self.by_folder(found, redirects, in_place),
        };
        left.extend(apart);
        left.sort();
        left.dedup();
        (accounts, left)
    }

    /// The accounts of a server without a panel, by the folder each site is served from.
    fn by_folder(
        &self,
        found: Vec<Site>,
        redirects: Vec<Redirect>,
        in_place: bool,
    ) -> (Vec<Account>, Vec<String>) {
        let mut left = Vec::new();
        let mut folders: BTreeMap<(String, String), Vec<(Site, String)>> = BTreeMap::new();
        let roots: BTreeSet<&str> = found
            .iter()
            .filter_map(|x| self.real_root(x).map(String::as_str))
            .collect();
        for site in found {
            let named = site.names.iter().find(|n| !n.starts_with("*."));
            let first = named.or_else(|| site.names.first()).cloned();
            let first = first.unwrap_or_default();
            let shown = site.root.clone().unwrap_or_default();
            let Some(real) = self.real_root(&site).filter(|r| !shared(r)).cloned() else {
                left.push(format!("{first} ({shown})"));
                continue;
            };
            let key = match self.user_of(&real, in_place) {
                Some(user) => (user.real.clone(), user.name.clone()),
                None => (self.top(&real, &roots), String::new()),
            };
            folders.entry(key).or_default().push((site, real));
        }
        let mut accounts = Vec::new();
        for ((folder, user), sites) in folders {
            match self.gathered(&folder, &user, sites) {
                Ok(account) => accounts.push(account),
                Err(names) => left.push(names),
            }
        }
        for r in redirects {
            let host = r.host();
            let bare = host.strip_prefix("www.").unwrap_or(host);
            let to = accounts.iter_mut().find(|a| {
                let mut names = a.sites.iter().flat_map(|s| s.names.iter());
                names.any(|n| n == host || n == bare)
            });
            match to {
                Some(account) => {
                    if !account.leads(&r) {
                        account.redirects.push(r);
                    }
                }
                None => left.push(format!("{} ({})", r.name, r.to)),
            }
        }
        self.add_databases(&mut accounts);
        self.add_tasks_and_logins(&mut accounts);
        (accounts, left)
    }

    pub(super) fn real_root(&self, site: &Site) -> Option<&String> {
        self.roots.get(site.root.as_deref()?)
    }

    /// The user in whose home `folder` lies: its owner before another, and of several logins of
    /// one user the one whose home holds the others'. `in_place` its owner will do.
    fn user_of(&self, folder: &str, in_place: bool) -> Option<&User> {
        let owner = self.places.get(folder);
        let own = |u: &&User| Some(&u.uid) == owner;
        let holds = |u: &&User| !shared(&u.real) && under(folder, &u.real).is_some();
        self.users
            .iter()
            .filter(|u| u.uid >= 1000 && (holds(u) || (in_place && own(u))))
            .min_by_key(|u| (!holds(u), !own(u), u.real.len()))
    }

    /// The highest folder above `root` that is still the site's own: it has the same owner or holds
    /// the settings of its application, and is no collection of folders with a site in each.
    fn top(&self, root: &str, roots: &BTreeSet<&str>) -> String {
        let mut at = root;
        while let Some(up) = parent(at).filter(|up| !shared(up)) {
            let settings = self.uses.iter().any(|u| parent(&u.file) == Some(up));
            let parts: BTreeSet<&str> = roots
                .iter()
                .filter_map(|r| r.strip_prefix(up)?.strip_prefix('/')?.split('/').next())
                .collect();
            if !settings && (self.places.get(up) != self.places.get(root) || parts.len() > 1) {
                break;
            }
            at = up;
        }
        at.to_owned()
    }

    /// The account of the sites in `folder`, or their names when none of them can be its main one.
    fn gathered(
        &self,
        folder: &str,
        user: &str,
        mut sites: Vec<(Site, String)>,
    ) -> std::result::Result<Account, String> {
        let user = self.users.iter().find(|u| u.name == user);
        // A name above another comes first, so the main domain is no subdomain of a second one; a
        // site outside the home, whose files do not come along, is the main one last.
        sites.sort_by_cached_key(|(s, real)| {
            let name = main_name(s);
            let outside = real != folder && under(real, folder).is_none();
            let order = name.as_ref().map(|n| (n.matches('.').count(), n.clone()));
            (name.is_none(), outside, order)
        });
        // The main one is the site of the account's web root, before the alphabet decides.
        if let Some(at) = web_root(&sites, folder, &main_name) {
            let site = sites.remove(at);
            sites.insert(0, site);
        }
        let Some(domain) = main_name(&sites[0].0) else {
            let names: Vec<String> = sites.iter().flat_map(|(s, _)| s.names.clone()).collect();
            return Err(names.join(", "));
        };
        Ok(self.described(user, folder, domain, sites))
    }

    /// The account of `sites` in `folder`, whose main one is `domain`.
    pub(super) fn described(
        &self,
        user: Option<&User>,
        folder: &str,
        domain: String,
        sites: Vec<(Site, String)>,
    ) -> Account {
        let mut account = Account {
            name: user.map_or(&domain, |u| &u.name).clone(),
            domain,
            home: user.map_or(folder, |u| &u.home).to_owned(),
            real: folder.to_owned(),
            shell: user.map(|u| u.shell.clone()),
            shadow: user.and_then(|u| self.shadow.get(&u.name)).cloned(),
            hostname: self.name.clone(),
            addresses: self.addresses.clone(),
            ..Account::default()
        };
        for (site, real) in sites {
            let named = [("cert", &site.cert), ("key", &site.key)]
                .into_iter()
                .filter_map(|(kind, path)| Some((kind, path.clone()?)))
                .chain(site.by_name.iter().cloned())
                .chain(site.guarded.iter().map(|g| ("password", g.file.clone())));
            for (kind, path) in named {
                let file = (kind.to_owned(), path);
                if plain_path(&file.1) && !account.files.contains(&file) {
                    account.files.push(file);
                }
            }
            let rewrites = site.rewrites();
            // One outside the home stays a path of the server, which the review names.
            let root = match real == folder {
                true => String::new(),
                false => home_rel(&real, folder).unwrap_or(real),
            };
            let named = site.root.as_deref().filter(|_| !root.starts_with('/'));
            let linked = named
                .and_then(|r| home_rel(r, &account.home).or_else(|| home_rel(r, folder)))
                .filter(|r| *r != root && !r.is_empty());
            account.sites.push(Served {
                name: main_name(&site)
                    .or_else(|| site.names.first().cloned())
                    .unwrap_or_default(),
                names: site.names,
                root,
                linked,
                php: site.php,
                force_https: site.force_https,
                root_slash: site.root_slash,
                guarded: site
                    .guarded
                    .into_iter()
                    .map(|g| (g.path, g.title, g.file))
                    .collect(),
                index: site.index,
                alone: site.alone,
                php_values: site.php_values,
                php_pool: site.php_pool,
                rewrites,
                lines: site.lines,
                rest: site.rest,
                open: site.open,
                proxies: site.proxies,
                passenger: site.passenger,
            });
        }
        let above = parent(folder).filter(|up| user.is_none() && !shared(up));
        account.above = above
            .filter(|up| self.places.get(*up) == self.places.get(folder))
            .map(str::to_owned);
        account
    }

    /// Whether `host` in the settings of a site is this server.
    pub(super) fn is_local(&self, host: &str) -> bool {
        let name = host.split(':').next().unwrap_or_default();
        matches!(host, "" | "::1" | "[::1]")
            || matches!(name, "localhost" | "127.0.0.1")
            || name.eq_ignore_ascii_case(&self.name)
            || self.addresses.iter().any(|a| a == name)
    }

    /// Gives each account the databases that are its own: the ones the settings of its sites sign in
    /// to, and, where no settings do, those its login's name heads. The rest are named in every review.
    fn add_databases(&self, accounts: &mut [Account]) {
        let may = |user: &str, db: &str| {
            let mut all = self.grants.iter();
            all.any(|[u, _, on]| u == user && covers(on, db))
        };
        let mut users: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); accounts.len()];
        let mut signers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let holds = |a: &Account, u: &Use| {
            let above = a.shell.is_none() && parent(&u.file) == parent(&a.real);
            under(&u.file, &a.real).is_some() || above
        };
        for (at, account) in accounts.iter_mut().enumerate() {
            let own: Vec<&Use> = self.uses.iter().filter(|u| holds(account, u)).collect();
            for u in own {
                if u.proof == "postgresql" {
                    account.postgresql.push(u.db.clone());
                } else if !self.is_local(&u.host) {
                    let named = format!("{} on {}", u.db, u.host);
                    account.remote_databases.push(named);
                } else if self.schemas.contains_key(&u.db)
                    && may(&u.user, &u.db)
                    && u.proof == "yes"
                {
                    account.databases.push(u.db.clone());
                    if SERVER_LOGINS.contains(&u.user.as_str()) {
                        account.as_root.push(u.file.clone());
                    } else {
                        users[at].insert(&u.user);
                        signers.entry(&u.db).or_default().insert(&u.user);
                    }
                }
            }
        }
        let proven: BTreeSet<String> = accounts.iter().flat_map(|a| a.databases.clone()).collect();
        for db in self.schemas.keys().filter(|db| !proven.contains(*db)) {
            let heads = |name: &&str| db.strip_prefix(*name).is_some_and(|d| d.starts_with('_'));
            // `ann_b_shop` is a database of `ann_b`, not of `ann`.
            let logins = self.users.iter().map(|u| u.name.as_str());
            let login = logins.filter(heads).max_by_key(|name| name.len());
            let mut all = accounts.iter_mut().filter(|a| a.shell.is_some());
            if let Some(account) = all.find(|a| Some(a.name.as_str()) == login) {
                account.databases.push(db.clone());
            }
        }
        let mut signed: BTreeMap<String, usize> = BTreeMap::new();
        for account in accounts.iter() {
            let own: BTreeSet<&String> = account.databases.iter().collect();
            for db in own {
                *signed.entry(db.clone()).or_default() += 1;
            }
        }
        for (account, mut users) in accounts.iter_mut().zip(users) {
            for all in [
                &mut account.databases,
                &mut account.postgresql,
                &mut account.remote_databases,
                &mut account.as_root,
            ] {
                all.sort();
                all.dedup();
            }
            (account.databases, account.odd_databases) = std::mem::take(&mut account.databases)
                .into_iter()
                .partition(|db| is_db_name(db));
            let shared = account.databases.iter().filter(|db| signed[*db] > 1);
            account.shared_databases = shared.cloned().collect();
            for db in &account.shared_databases {
                users.extend(signers.get(db.as_str()).into_iter().flatten());
            }
            self.grant(account, users);
        }
        self.name_loose(accounts);
    }

    /// Gives `account` the logins of `users` and of everyone else who may use its databases.
    pub(super) fn grant<'a>(&'a self, account: &mut Account, mut users: BTreeSet<&'a str>) {
        for [user, _, on] in &self.grants {
            if on != "*"
                && !SERVER_LOGINS.contains(&user.as_str())
                && account.databases.iter().any(|db| covers(on, db))
            {
                users.insert(user);
            }
        }
        (account.grants, account.auth) = self.logins(&users, &account.databases);
    }

    /// Names the databases that are none of `accounts`' in each of them.
    pub(super) fn name_loose(&self, accounts: &mut [Account]) {
        let all = |a: &Account| [&a.databases, &a.odd_databases, &a.postgresql].map(Clone::clone);
        let taken: BTreeSet<String> = accounts.iter().flat_map(all).flatten().collect();
        let loose: Vec<String> = self
            .schemas
            .keys()
            .filter(|db| !taken.contains(*db))
            .cloned()
            .chain(
                self.postgresql
                    .iter()
                    .filter(|db| !taken.contains(*db))
                    .map(|db| format!("{db} (PostgreSQL)")),
            )
            .collect();
        for account in accounts {
            account.loose_databases.clone_from(&loose);
        }
    }

    /// The grants of `users` and their stored passwords. A grant on every database, or on all whose
    /// names begin alike, is written for each of `databases`: it gives no more here.
    fn logins(&self, users: &BTreeSet<&str>, databases: &[String]) -> (String, Value) {
        let mut grants = BTreeSet::new();
        for (user, line) in &self.show {
            if !users.contains(user.as_str()) {
                continue;
            }
            let on = line
                .split_once(" ON ")
                .and_then(|(what, rest)| Some((what, rest.split_once(" TO ")?)));
            let Some((what, (on, to))) = on else {
                continue;
            };
            let whole = on.strip_suffix(".*").map(|d| d.trim_matches('`'));
            match whole.map(|d| d.replace('\\', "")) {
                Some(d) if d == "*" && what == "GRANT USAGE" => {}
                Some(d) if d == "*" || d.ends_with('%') => {
                    let to = to.split(" WITH ").next().unwrap_or(to);
                    let to = to.split(" IDENTIFIED ").next().unwrap_or(to);
                    for db in databases.iter().filter(|db| covers(&d, db)) {
                        grants.insert(format!("{what} ON `{db}`.* TO {to}"));
                    }
                }
                _ => {
                    grants.insert(line.clone());
                }
            }
        }
        let mut auth = json!({});
        for [user, host, plugin, stored] in &self.auth {
            if users.contains(user.as_str()) {
                let plugin = match plugin.as_str() {
                    "" => "mysql_native_password",
                    p => p,
                };
                auth[user][host] = json!({ "auth_plugin": plugin, "pass_hash": stored });
            }
        }
        let grants = grants.into_iter().map(|g| g + ";\n").collect();
        (grants, auth)
    }

    fn add_tasks_and_logins(&self, accounts: &mut [Account]) {
        let homes: Vec<String> = accounts.iter().map(|a| a.real.clone()).collect();
        let names: BTreeSet<String> = accounts.iter().map(|a| a.name.clone()).collect();
        let about = |line: &str, home: &str| rehome(line, &[home.to_owned()], "/").is_some();
        for account in accounts {
            let owner = self.places.get(&account.real);
            let tab = match account.shell {
                Some(_) => self.cron.get(&account.name),
                None => {
                    let owners = self.users.iter().filter(|u| Some(&u.uid) == owner);
                    owners.filter_map(|u| self.cron.get(&u.name)).next()
                }
            };
            for line in tab.into_iter().flat_map(|t| t.lines()) {
                let task = line.trim_start();
                let set = task.split(['=', ' ']).next().unwrap_or_default();
                let sets = task[set.len()..].trim_start().starts_with('=');
                let own = about(line, &account.real) || about(line, &account.home);
                let others = homes.iter().any(|h| {
                    *h != account.real && under(h, &account.real).is_none() && about(line, h)
                });
                let mine = own || (account.shell.is_some() && !others);
                if task.is_empty() || task.starts_with('#') || sets || mine {
                    account.cron.push_str(line);
                    account.cron.push('\n');
                } else if !others {
                    account.cron_left += 1;
                }
            }
            let system = self
                .users
                .iter()
                .filter(|u| u.uid >= 1000 && !names.contains(&u.name))
                .map(|u| (&u.name, &u.real));
            let (kept, other): (Vec<_>, Vec<_>) = self.ftp.iter().partition(|f| !f[2].is_empty());
            let within = |folder: &str| home_rel(folder, &account.real).is_some();
            let of_account = kept.iter().filter(|f| within(&f[1]));
            account.ftp_logins = of_account.map(|f| (*f).clone()).collect();
            let other = other.iter().filter(|o| !kept.iter().any(|k| k[0] == o[0]));
            for (login, folder) in system.chain(other.map(|f| (&f[0], &f[1]))) {
                if login == "*" {
                    account.ftp.push("vsftpd".to_owned());
                } else if within(folder) {
                    account.ftp.push(format!("{login} ({folder})"));
                }
            }
            let own = account.sites.iter().flat_map(|s| s.names.iter());
            account.mail = own.filter(|n| self.mail.contains(*n)).cloned().collect();
            if account.mail.is_empty() && self.mail.contains("*") {
                account.mail.push(account.domain.clone());
            }
        }
    }

    /// Each site of the web servers with every part of its configuration, and the names that only
    /// send their visitors elsewhere. A name that is neither goes to `left`.
    fn sites(&self, left: &mut Vec<String>) -> (Vec<Site>, Vec<Redirect>) {
        let mut ports = BTreeSet::new();
        let mut blocks = Vec::new();
        for web in self.webs.iter().filter(|w| w.apache) {
            blocks.extend(self.blocks(web, &mut ports, left));
        }
        for web in self.webs.iter().filter(|w| !w.apache) {
            blocks.extend(self.blocks(web, &mut ports, left));
        }
        // What serves files comes before what only stands in front of it or sends visitors on, and
        // the HTTPS side of a site before its HTTP side.
        blocks.sort_by_key(|b| (b.site.root.is_none(), b.site.cert.is_none()));
        let mut sites: Vec<Site> = Vec::new();
        let mut redirects = Vec::new();
        for Block { mut site, sent } in blocks {
            if site.names.is_empty() {
                // The page a web server shows before it has a site lies below /usr.
                left.extend(site.root.filter(|r| !r.starts_with("/usr/")));
                continue;
            }
            let known = sites
                .iter_mut()
                .find(|s| s.names.iter().any(|n| site.names.contains(n)));
            match (known, sent) {
                (Some(known), Some(Sent::Home)) => {
                    known.force_https = true;
                    known.add(Site {
                        names: site.names,
                        ..Site::default()
                    });
                }
                (known, Some(Sent::Away(to, code, keep_path))) if site.root.is_none() => {
                    let served = known.map(|s| s.names.clone()).unwrap_or_default();
                    for name in site.names.into_iter().filter(|n| !served.contains(n)) {
                        redirects.push(Redirect {
                            name,
                            to: to.clone(),
                            code: code.clone(),
                            keep_path,
                        });
                    }
                }
                (Some(known), _) => {
                    if known.root != site.root
                        && let Some(root) = site.root.take()
                    {
                        site.rest.push(format!("root {root}"));
                    }
                    known.add(site);
                }
                (None, _) if site.root.is_some() => sites.push(site),
                (None, _) => {
                    let what = site.rest.first().or(site.proxies.first().map(|p| &p.said));
                    let what = what.map(|r| format!(" ({r})"));
                    left.push(site.names.join(", ") + &what.unwrap_or_default());
                }
            }
        }
        (sites, redirects)
    }

    /// The `server` blocks or `VirtualHost` sections of one web server. `ports` holds the ones
    /// Apache answers on: a request nginx passes there stays with the site.
    fn blocks(
        &self,
        web: &Web,
        ports: &mut BTreeSet<String>,
        left: &mut Vec<String>,
    ) -> Vec<Block> {
        let Some((main, text)) = web.files.first() else {
            return Vec::new();
        };
        let said = |name: &'static str| web.run.iter().filter_map(move |l| l.strip_prefix(name));
        let base = said("ServerRoot: ").next().map(|r| r.trim_matches('"'));
        let base = base.or_else(|| parent(main)).unwrap_or("/etc");
        let defined: Vec<&str> = said("Define: ").collect();
        let set = |text: &str| {
            let values = defined.iter().filter_map(|d| d.split_once('='));
            values.fold(text.to_owned(), |t, (name, value)| {
                t.replace(&format!("${{{name}}}"), value)
            })
        };
        let include = |path: &str| {
            let found = named(&web.files, &absolute(path, base), web.apache);
            found.map(|texts| texts.into_iter().map(set).collect())
        };
        let nothing = |_: &Directive| false;
        let source = web_config::Source {
            include: &include,
            own: &nothing,
        };
        let Some(mut all) = web_config::whole(&set(text), &source, web.apache) else {
            left.push(format!("{main} (too large to read)"));
            return Vec::new();
        };
        let mut upstreams = Found::default();
        upstreams.walk(&all, &defined);
        let upstreams = upstreams.upstreams;
        name_programs(&mut all, &upstreams);
        if self.panel == "virtualmin" {
            virtualmin::without_own(self, &mut all);
        } else if self.panel == "cloudpanel" {
            cloudpanel::without_own(&mut all);
        }
        let mut found = Found::default();
        found.walk(&all, &defined);
        if self.panel == "cloudpanel" {
            // Its nginx hands the requests of a PHP site on to another port of itself.
            let listens = found.hosts.iter().flat_map(|h| h.block());
            let listens = listens.filter(|d| d.name == "listen");
            ports.extend(listens.filter_map(|d| d.args.first()).map(|at| port(at)));
        }
        ports.extend(found.ports);
        left.extend(found.macros);
        // Requests go on to Apache by its port.
        let own = |d: &Directive| {
            let to = d.args.first().and_then(|a| a.split_once("://"));
            let to = to.map_or("", |(_, to)| to.split('/').next().unwrap_or(to));
            let local = to
                .rsplit_once(':')
                .filter(|(host, _)| matches!(*host, "127.0.0.1" | "localhost" | "[::1]"));
            d.name == "proxy_pass" && local.is_some_and(|(_, port)| ports.contains(port))
        };
        let source = web_config::Source {
            include: &include,
            own: &own,
        };
        let mut out = Vec::new();
        for host in found.hosts {
            let mut site = web_config::one_host(&found.above.with(host), &source);
            let names = names(&site.names, &mut site.rest);
            site.set_names(names);
            let sent = sent(host.block(), &site);
            let socket = socket(host.block()).or_else(|| found.handler.clone());
            let socket = socket.map(|s| found.upstreams.get(&s).cloned().unwrap_or(s));
            if let Some(pool) = socket.and_then(|s| self.pool(&s)) {
                site.php = Some(pool.version.clone());
                // Pool values are defaults; per-site fastcgi_param PHP_VALUE overrides them.
                site.php_values.splice(0..0, pool.values.iter().cloned());
                site.php_pool = pool.allows;
            } else if web.apache && site.php.is_none() {
                site.php.clone_from(&web.module);
            }
            for (kind, file) in [("cert", &mut site.cert), ("key", &mut site.key)] {
                if let Some(files) = file.as_ref().and_then(|f| found.picked.get(f)) {
                    *file = files.first().cloned();
                    let more = files.iter().skip(1).map(|f| (kind, f.clone()));
                    site.by_name.extend(more);
                }
            }
            for path in [&mut site.root, &mut site.cert, &mut site.key]
                .into_iter()
                .flatten()
                .chain(site.by_name.iter_mut().map(|(_, file)| file))
                .chain(site.guarded.iter_mut().map(|g| &mut g.file))
            {
                *path = absolute(path.trim_end_matches('/'), base);
            }
            out.push(Block { site, sent });
        }
        out
    }

    fn pool(&self, socket: &str) -> Option<&Pool> {
        let port = |at: &str| at.rsplit(':').next().map(str::to_owned);
        self.pools.iter().find(|p| {
            p.listen == socket
                || (!socket.starts_with('/')
                    && !p.listen.starts_with('/')
                    && port(&p.listen) == port(socket))
        })
    }
}

/// The name a site has by itself: the first that is none for all names below another.
fn main_name(site: &Site) -> Option<String> {
    site.names.iter().find(|n| !n.starts_with("*.")).cloned()
}

/// Which of the account's sites is served from its web root: `public_html`, else the folder all its
/// other sites lie in. A name below the name of another site is no main one.
fn web_root(
    sites: &[(Site, String)],
    folder: &str,
    main: &dyn Fn(&Site) -> Option<String>,
) -> Option<usize> {
    let names: Vec<Option<String>> = sites.iter().map(|(s, _)| main(s)).collect();
    let below = |name: &str| {
        let mut all = names.iter().flatten();
        all.any(|o| {
            name.strip_suffix(o.as_str())
                .is_some_and(|n| n.ends_with('.'))
        })
    };
    let may = |at: &usize| names[*at].as_deref().is_some_and(|n| !below(n));
    let within = |path: &str, top: &str| path == top || under(path, top).is_some();
    let usual = format!("{folder}/public_html");
    let holds_all = |root: &str| {
        let mut inside = sites.iter().filter(|(_, r)| within(r, folder));
        within(root, folder) && inside.all(|(_, r)| within(r, root))
    };
    let mut all = 0..sites.len();
    all.clone()
        .find(|at| may(at) && sites[*at].1 == usual)
        .or_else(|| all.find(|at| may(at) && holds_all(&sites[*at].1)))
}

/// Where the visitors of a block go that only sends them on.
enum Sent {
    /// To the same name over HTTPS.
    Home,
    /// To another address, with a status, and with the path of the request where the last is true.
    Away(String, String, bool),
}

struct Block {
    site: Site,
    sent: Option<Sent>,
}

/// What the configuration of one web server holds.
#[derive(Default)]
struct Found<'a> {
    hosts: Vec<&'a Directive>,
    /// The first server behind each `upstream` name.
    upstreams: BTreeMap<String, String>,
    /// What each variable of a `map` can be.
    picked: BTreeMap<String, Vec<String>>,
    /// Where Apache sends the PHP files of every site that says nothing else.
    handler: Option<String>,
    ports: BTreeSet<String>,
    /// Sections made from a template, which is not read.
    macros: Vec<String>,
    /// What stands outside the sites and counts for each of them.
    above: Above<'a>,
}

impl<'a> Found<'a> {
    fn walk(&mut self, all: &'a [Directive], defined: &[&str]) {
        for d in all {
            let first = d.args.first().map_or("", String::as_str);
            self.above.keep(d);
            match d.name.as_str() {
                "server" if d.inner.is_some() => self.hosts.push(d),
                "http" | "ifmodule" | "ifversion" | "iffile" => self.walk(d.block(), defined),
                "ifdefine" => {
                    let is = |name: &str| {
                        let mut all = defined.iter().map(|d| d.split('=').next().unwrap_or(d));
                        all.any(|d| d == name)
                    };
                    let on = first
                        .strip_prefix('!')
                        .map_or_else(|| is(first), |n| !is(n));
                    if on {
                        self.walk(d.block(), defined);
                    }
                }
                "upstream" => {
                    let server = d.block().iter().find(|x| x.name == "server");
                    if let Some(at) = server.and_then(|x| x.args.first()) {
                        self.upstreams.insert(first.to_owned(), spot(at));
                    }
                }
                "map" => {
                    let values = d.block().iter().filter_map(|x| x.args.first()).cloned();
                    let variable = d.args.last().cloned().unwrap_or_default();
                    self.picked.entry(variable).or_default().extend(values);
                }
                "virtualhost" => {
                    self.hosts.push(d);
                    self.ports.extend(d.args.iter().map(|at| port(at)));
                }
                "listen" => self.ports.extend(d.args.first().map(|at| port(at))),
                "use" => self
                    .macros
                    .push(format!("Use {}", clip(&d.args.join(" "), 100))),
                "filesmatch" | "sethandler" if self.handler.is_none() => {
                    self.handler = socket(std::slice::from_ref(d));
                }
                _ => {}
            }
        }
    }
}

/// The port of what a web server listens on.
fn port(at: &str) -> String {
    at.rsplit(':').next().unwrap_or(at).to_owned()
}

/// Writes the first server of each `upstream` where a `proxy_pass` has its name.
fn name_programs(all: &mut [Directive], upstreams: &BTreeMap<String, String>) {
    for d in all {
        if d.name == "proxy_pass"
            && let Some(to) = d.args.first_mut()
            && let Some((scheme, rest)) = to.split_once("://")
        {
            let (name, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            if let Some(server) = upstreams.get(name) {
                *to = match server.starts_with('/') {
                    true => format!("{scheme}://unix:{server}:{path}"),
                    false => format!("{scheme}://{server}{path}"),
                };
            }
        }
        name_programs(d.inner.as_deref_mut().unwrap_or_default(), upstreams);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PhpLocation {
    Main,
    InternalMain,
    Sub,
}

/// The socket or the address that runs the PHP files of a block.
fn socket(block: &[Directive]) -> Option<String> {
    socket_in(block, PhpLocation::Main)
        .or_else(|| socket_in(block, PhpLocation::InternalMain))
        .or_else(|| socket_in(block, PhpLocation::Sub))
}

fn socket_in(block: &[Directive], tier: PhpLocation) -> Option<String> {
    block.iter().find_map(|d| {
        if d.name == "location" {
            let kind = php_location_kind(d);
            let allowed = match tier {
                PhpLocation::Main => kind == PhpLocation::Main,
                PhpLocation::InternalMain => kind != PhpLocation::Sub,
                PhpLocation::Sub => true,
            };
            if !allowed {
                return None;
            }
        }
        let to = match d.name.as_str() {
            "fastcgi_pass" => d.args.first(),
            "sethandler" | "proxypassmatch" => d
                .args
                .iter()
                .find(|a| a.contains("unix:") || a.contains("fcgi://")),
            _ => None,
        };
        to.map(|t| spot(t)).or_else(|| socket_in(d.block(), tier))
    })
}

/// Classifies an nginx `location` as the site's direct main PHP handler, an `internal` root
/// front-controller (such as Symfony's `location ~ ^/index\.php(/|$) { internal; ... }`), or a
/// non-root sub-application / helper entrypoint.
fn php_location_kind(d: &Directive) -> PhpLocation {
    let is_internal = d.block().iter().any(|x| x.name == "internal");
    let (modifier, raw) = match (d.arg(0), d.arg(1)) {
        ("=" | "^~" | "~" | "~*", p) => (d.arg(0), p),
        (p, _) if p.starts_with("~*") => ("~*", &p[2..]),
        (p, _) if p.starts_with(['~', '=']) => (&p[..1], &p[1..]),
        (p, _) if p.starts_with("^~") => ("^~", &p[2..]),
        (p, _) => ("", p),
    };
    let is_main = match modifier {
        "=" => raw == "/index.php",
        "~" | "~*" => {
            let trimmed = raw.trim_start_matches('^').trim_start_matches('/');
            let has_subdir = trimmed
                .split(".php")
                .next()
                .is_some_and(|before| before.contains('/'));
            raw.contains(".php") && !has_subdir
        }
        _ => raw == "/" || raw == "/index.php",
    };
    match (is_main, is_internal) {
        (true, false) => PhpLocation::Main,
        (true, true) => PhpLocation::InternalMain,
        (false, _) => PhpLocation::Sub,
    }
}

/// A socket or an address in one form, however a web server or PHP-FPM writes it.
fn spot(text: &str) -> String {
    let text = text.trim_start_matches("proxy:");
    if let Some((_, path)) = text.split_once("unix:") {
        let path = path.split('|').next().unwrap_or(path);
        return spot(path);
    }
    if text.starts_with('/') {
        return text
            .strip_prefix("/var")
            .filter(|t| t.starts_with("/run/"))
            .unwrap_or(text)
            .to_owned();
    }
    let address = text.trim_start_matches("fcgi://");
    address.split('/').next().unwrap_or(address).to_owned()
}

/// Whether a condition asks for nothing but the name or the scheme a visitor came by.
fn of_name_or_scheme(args: &[&str]) -> bool {
    const NAMES: [&str; 8] = [
        "host",
        "http:x-forwarded-proto",
        "http_host",
        "http_x_forwarded_proto",
        "https",
        "request_scheme",
        "scheme",
        "server_",
    ];
    let said = args.join(" ").to_ascii_lowercase();
    said.split(['$', '%'])
        .skip(1)
        .map(|v| v.trim_start_matches('{'))
        .filter(|v| v.starts_with(|c: char| c.is_ascii_alphabetic()))
        .all(|v| NAMES.iter().any(|n| v.starts_with(n)))
}

/// Where a block sends all its visitors, when that is all it does with them. A condition on the
/// name or the scheme they came by counts, as the tools that make certificates write it.
fn sent(block: &[Directive], site: &Site) -> Option<Sent> {
    const ALL: [&str; 13] = [
        "/", "^", "^/", ".*", "(.*)", "^.*$", "^(.*)", "^(.*)$", "^/(.*)", "^/(.*)$", "^/?(.*)$",
        "^(/.*)$", "/(.*)",
    ];
    fn aims<'a>(block: &'a [Directive], out: &mut Vec<(&'a str, &'a str)>) {
        for d in block {
            let args: Vec<&str> = d.args.iter().map(String::as_str).collect();
            let all = |p: &str| ALL.contains(&p);
            match (d.name.as_str(), args.as_slice()) {
                ("return", [target]) if target.contains("://") => out.push(("302", target)),
                ("return", [code, target]) => out.push((code, target)),
                ("rewrite", [p, target, flag]) if all(p) => {
                    out.push((if *flag == "permanent" { "301" } else { "302" }, target));
                }
                ("redirect" | "redirectmatch", [p, target]) if all(p) => out.push(("302", target)),
                ("redirect" | "redirectmatch", [code, p, target]) if all(p) => {
                    out.push((
                        match code.to_ascii_lowercase().as_str() {
                            "permanent" => "301",
                            "temp" => "302",
                            _ => code,
                        },
                        target,
                    ));
                }
                ("redirectpermanent", [p, target]) if all(p) => out.push(("301", target)),
                ("redirecttemp", [p, target]) if all(p) => out.push(("302", target)),
                ("rewriterule", [p, target, flags]) if all(p) && flags.contains('R') => {
                    let moved = ["301", "permanent"].iter().any(|w| flags.contains(w));
                    out.push((if moved { "301" } else { "302" }, target));
                }
                ("if", _) if !of_name_or_scheme(&args) => {}
                ("if" | "ifmodule", _) | ("location", ["/"]) => aims(d.block(), out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    aims(block, &mut out);
    let (code, target) = out.iter().find(|(_, target)| target.contains("://"))?;
    let (scheme, rest) = target.split_once("://")?;
    let variable = rest.starts_with(['$', '%']);
    let host = rest.split(['/', '$', '%', ':']).next().unwrap_or_default();
    let host = host.to_ascii_lowercase();
    if variable || site.names.contains(&host) {
        // Over HTTPS already, the same address would only turn in a circle.
        return (scheme == "https" && site.cert.is_none()).then_some(Sent::Home);
    }
    let ends = [
        "$is_args$args",
        "$request_uri",
        "$uri",
        "%{REQUEST_URI}",
        "/$1",
        "$1",
    ];
    let mut to = *target;
    for end in ends {
        to = to.strip_suffix(end).unwrap_or(to);
    }
    // Apache adds the rest of the path to the target of a `Redirect` by itself.
    let adds = block.iter().any(|d| {
        matches!(
            d.name.as_str(),
            "redirect" | "redirectpermanent" | "redirecttemp"
        )
    });
    let keep = to != *target || adds;
    let to = to.replacen("$scheme://", "https://", 1);
    (!to.contains(['$', '%'])).then(|| Sent::Away(to, (*code).to_owned(), keep))
}

/// The names a block answers to, in the form a browser asks for. One that is an expression goes to
/// `rest`; a word that stands for every name, an address and this server itself are none.
fn names(all: &[String], rest: &mut Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in all {
        let lower = name.trim().to_lowercase();
        let lower = idna::domain_to_ascii(&lower).unwrap_or(lower);
        let bare = lower.split(':').next().unwrap_or(&lower);
        let of = match bare.strip_prefix('.') {
            // nginx: `.shop.example` is the domain and every name below it.
            Some(domain) => vec![domain.to_owned(), format!("*.{domain}")],
            None => vec![bare.to_owned()],
        };
        if of
            .iter()
            .all(|n| is_domain(n.strip_prefix("*.").unwrap_or(n)))
        {
            out.extend(of);
        } else if name.contains(['~', '*', '^']) {
            rest.push(format!("server_name {}", clip(name, 160)));
        }
    }
    let mut seen = BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

/// The texts of the files of `files` that `path` names, which may hold `*`, `?` and `[...]`; for
/// Apache it may be a folder with all below it. None when one named in full is not there.
fn named<'a>(files: &'a [(String, String)], path: &str, apache: bool) -> Option<Vec<&'a str>> {
    let mut pattern = regex::escape(path);
    for (from, to) in [
        (r"\[!", "[^"),
        (r"\[\^", "[^"),
        (r"\[", "["),
        (r"\]", "]"),
        (r"\-", "-"),
        (r"\*", "[^/]*"),
        (r"\?", "[^/]"),
    ] {
        pattern = pattern.replace(from, to);
    }
    let below = if apache { "(/.*)?" } else { "" };
    let pattern = regex::Regex::new(&format!("^{pattern}{below}$")).ok()?;
    let found: Vec<&str> = files
        .iter()
        .filter(|(at, _)| pattern.is_match(at))
        .map(|(_, text)| text.as_str())
        .collect();
    (!found.is_empty() || path.contains(['*', '?', '['])).then_some(found)
}

fn absolute(path: &str, base: &str) -> String {
    if path.starts_with('/') || path.is_empty() {
        path.to_owned()
    } else {
        format!("{base}/{path}")
    }
}

fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/')
        .map(|(up, _)| up)
        .filter(|up| !up.is_empty())
}

/// Whether `path` is a folder of the server itself, which holds what belongs to many.
fn shared(path: &str) -> bool {
    const OF_THE_SERVER: [&str; 24] = [
        "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64", "/media", "/mnt", "/opt",
        "/proc", "/root", "/run", "/sbin", "/srv", "/srv/www", "/sys", "/tmp", "/usr", "/var",
        "/var/lib", "/var/opt", "/var/www",
    ];
    OF_THE_SERVER.contains(&path) || path.starts_with("/usr/") || path.starts_with("/etc/")
}

/// Whether a grant on `on` holds for database `db`.
fn covers(on: &str, db: &str) -> bool {
    on == "*"
        || on == db
        || on
            .strip_suffix('%')
            .is_some_and(|head| db.starts_with(head))
}

/// Whether a script may be given `path` as one word of a line.
fn plain_path(path: &str) -> bool {
    path.starts_with('/') && !path.chars().any(char::is_control)
}

impl Served {
    /// The folder the site opens here.
    fn named_root(&self) -> &str {
        self.linked.as_deref().unwrap_or(&self.root)
    }

    fn site(&self) -> Site {
        let mut site = Site {
            names: self.names.clone(),
            php: self.php.clone(),
            force_https: self.force_https,
            guarded: self
                .guarded
                .iter()
                .map(|(path, title, file)| Guarded {
                    path: path.clone(),
                    title: title.clone(),
                    file: file.clone(),
                })
                .collect(),
            index: self.index.clone(),
            alone: self.alone,
            php_values: self.php_values.clone(),
            php_pool: self.php_pool,
            lines: self.lines.clone(),
            rest: self.rest.clone(),
            open: self.open.clone(),
            proxies: self.proxies.clone(),
            passenger: self.passenger.clone(),
            ..Site::default()
        };
        site.push_rules(self.rewrites.iter().cloned());
        site
    }
}

impl Redirect {
    /// The host it leads to.
    pub(super) fn host(&self) -> &str {
        let host = self.to.split("://").nth(1).unwrap_or_default();
        host.split(['/', ':']).next().unwrap_or_default()
    }
}

/// Whether `a` and `b` are one name with and without its `www`.
pub(super) fn is_www_of(a: &str, b: &str) -> bool {
    a.strip_prefix("www.") == Some(b) || b.strip_prefix("www.") == Some(a)
}

impl Account {
    /// Takes a redirect between a site's name and its `www`, which both answer here, as a rule of
    /// that site. False for any other redirect.
    pub(super) fn leads(&mut self, r: &Redirect) -> bool {
        let host = r.host();
        if !is_www_of(&r.name, host) {
            return false;
        }
        let own = |n: &String| *n == host || *n == r.name;
        let Some(served) = self.sites.iter_mut().find(|s| s.names.iter().any(own)) else {
            return false;
        };
        let mut site = served.site();
        let led = site.lead(&r.name, &r.to, &r.code, r.keep_path);
        served.rewrites = site.rewrites();
        led
    }

    /// What the stream takes along, one fact a line as the source's script reads it.
    pub(crate) fn takes(&self) -> Result<String> {
        if !plain_path(&self.real) {
            return Err(invalid("the folder of the source account cannot be named"));
        }
        let mut out = format!(
            "doc\t{}\nhome\t{}\n",
            serde_json::to_string(self).map_err(|_| malformed())?,
            self.real
        );
        for (at, (kind, path)) in self.files.iter().enumerate() {
            out.push_str(&format!("file\t{at}\t{kind}\t{path}\n"));
        }
        for db in &self.databases {
            out.push_str(&format!("database\t{db}\n"));
        }
        Ok(out)
    }

    /// Every name the server answers for it, those it sends on to its sites included.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        let served = self.sites.iter().flat_map(|s| s.names.iter());
        let sent = self.redirects.iter().map(|r| &r.name);
        served.chain(sent).map(String::as_str)
    }

    /// Whether it is a login's, and no folder named by its domain.
    pub(crate) fn is_user(&self) -> bool {
        self.shell.is_some()
    }

    /// The plan the panel of the server gives it.
    pub(crate) fn plan(&self) -> Option<&str> {
        self.recorded.as_ref()?.limits.as_ref()?.plan.as_deref()
    }

    /// Whether the panel of the server has it switched off.
    pub(crate) fn is_suspended(&self) -> bool {
        self.recorded.as_ref().is_some_and(|r| r.suspended)
    }

    /// The folder of the new home that the account's own becomes. A web root cannot be the home.
    fn place(&self) -> &'static str {
        if self.shell.is_none() || self.sites.iter().any(|s| s.root.is_empty()) {
            "public_html"
        } else {
            ""
        }
    }
}

/// The account `user` of this server, which runs `panel` or none, read where it lies.
pub(super) fn layout(host: &dyn Host, panel: Panel, user: &str) -> Result<Layout> {
    let login = login(host, user)?
        .ok_or_else(|| invalid(format!("the system has no user {}", clip(user, 64))))?;
    if login.uid == 0 {
        return Err(invalid(format!(
            "the home of {} belongs to root and no login of that name lives in it",
            clip(user, 80)
        )));
    }
    let root = host.root().to_string_lossy();
    let below = root.trim_end_matches('/');
    let words = ["/bin/bash", "-s", "--", "whole", below];
    let said = host
        .run(&words, Some(facts_of(panel_name(panel)).as_bytes()))
        .map_err(|e| invalid(format!("the services of this server were not asked: {e}")))?;
    let server = Server::parse(&String::from_utf8_lossy(&said.stdout))?;
    server.checked()?;
    let (all, left) = server.accounts(true);
    // Two accounts cannot hold one database where it lies.
    let others: BTreeSet<String> = all
        .iter()
        .filter(|a| a.name != user)
        .flat_map(|a| a.databases.iter().cloned())
        .collect();
    let mut account = Server::chosen(all, user)?;
    let (shared, own) = std::mem::take(&mut account.databases)
        .into_iter()
        .partition(|db| others.contains(db));
    account.databases = own;
    account.loose_databases.extend::<Vec<String>>(shared);
    account.shared_databases.clear();
    let mut t = Settings::new();
    t.add(
        "generic.json",
        serde_json::to_string(&account)
            .map_err(|_| malformed())?
            .as_bytes(),
    )?;
    let mut certificates = Vec::new();
    for (at, (kind, path)) in account.files.iter().enumerate() {
        if (kind != "password" || account.recorded.is_some())
            && let Ok(pem) = named_file(host, Path::new(path))
        {
            t.add(&format!("files/{at}"), &pem)?;
            if kind == "cert" {
                certificates.push(PathBuf::from(path));
            }
        }
    }
    let logs = account
        .sites
        .iter()
        .flat_map(|s| {
            ["/var/log/nginx", "/var/log/apache2", "/var/log/httpd"]
                .map(|dir| (dir.to_owned(), starts(s.name.clone())))
        })
        .collect();
    Ok(Layout {
        reader: Some(Origin::Generic),
        settings: t.finish()?,
        roots: vec![Root::new("home", &account.real)],
        home: PathBuf::from(&account.real),
        databases: account.databases,
        client: client(host, panel),
        certificates,
        backups: Vec::new(),
        logs,
        notices: match left.is_empty() {
            true => Vec::new(),
            false => vec![(
                "web-config-not-imported",
                format!(
                    "the web server also serves what belongs to no account and is not taken over: {}",
                    clip(&left.join("; "), 1000)
                ),
            )],
        },
        server: Value::Null,
    })
}

/// A file the web server's configuration names, of at most [`super::PEM_CAP`] bytes. A link on its
/// way that root did not make could name any file of the server, so it is not followed.
fn named_file(host: &dyn Host, path: &Path) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let root = std::fs::symlink_metadata(host.root())?.uid();
    let refused = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let parts = |p: &Path| -> Vec<std::ffi::OsString> {
        let parts = p.iter().filter(|c| *c != "/" && *c != ".");
        parts.map(|c| c.to_owned()).rev().collect()
    };
    let (mut at, mut left, mut links) = (PathBuf::from("/"), parts(path), 0);
    while let Some(part) = left.pop() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        let found = std::fs::symlink_metadata(host.path(&next))?;
        if !found.is_symlink() {
            at = next;
            continue;
        }
        links += 1;
        if found.uid() != root || links > 40 {
            return Err(refused());
        }
        let to = std::fs::read_link(host.path(&next))?;
        if to.is_absolute() {
            at = PathBuf::from("/");
        }
        left.extend(parts(&to));
    }
    // A pipe in its place is not waited for.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(host.path(&at))?;
    // What was opened is the file that was looked at, whatever its folders became since.
    let opened = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    let mut bytes = Vec::new();
    if opened == host.path(&at) && file.metadata()?.is_file() {
        file.take(super::PEM_CAP + 1).read_to_end(&mut bytes)?;
    }
    if bytes.is_empty() || bytes.len() as u64 > super::PEM_CAP {
        return Err(refused());
    }
    Ok(bytes)
}

pub(super) fn read(
    src: Source<'_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    // The parser's own words can quote the file, which holds password hashes.
    let d: Account = docs
        .get("generic.json")
        .and_then(|t| serde_json::from_str(t).ok())
        .ok_or_else(|| invalid("the stream's generic.json is not readable"))?;
    let format = d.recorded.as_ref().map_or("generic", Recorded::format);
    name_account(&mut w.s, format, &d.name, target, &d.home)?;
    if d.real != d.home {
        w.s.old_homes.push(d.real.clone());
    }
    let in_place = w.s.recorder.is_some();
    let place = if in_place { "" } else { d.place() };
    w.s.old_home_place = place.to_owned();
    // In place a server without a panel keeps its files as they are: what its web server adds is
    // named, not written. A panel that keeps the rules of its sites there writes none in their files.
    let only_named = in_place && d.recorded.is_none();
    if !only_named {
        for site in &d.sites {
            w.hold_htaccess(&join(place, &site.root));
        }
    }
    let mut texts = BTreeMap::new();
    w.walk(src, &mut |w, e, body| {
        on_entry(&d, place, &mut texts, w, e, body)
    })?;
    finish(&d, place, &texts, only_named, w, now_iso)
}

fn on_entry(
    d: &Account,
    place: &str,
    texts: &mut BTreeMap<String, String>,
    w: &mut Walk<'_>,
    e: &Entry,
    body: &mut dyn Read,
) -> Result<()> {
    let path = e.path.as_str();
    if let Some(rel) = under(path, "home") {
        let recorded = d.recorded.as_ref();
        if let Some(mailbox) = recorded.and_then(|r| r.filters_of(rel)) {
            return w.sieve(mailbox, e, body);
        }
        let to = |rel: &str| {
            let mail = recorded.and_then(|r| r.mail_place(rel));
            mail.unwrap_or_else(|| join(place, rel))
        };
        let map = |t: &str| under(t, "home").map(to);
        return w.home(&to(rel), e, body, &map);
    }
    if e.kind != Kind::File {
        return Ok(());
    }
    if let Some(db) = under(path, "databases").and_then(|f| f.strip_suffix(".sql.gz")) {
        return w.dump(db, path, &mut unpacked(body)?, true);
    }
    let file = under(path, "files").and_then(|n| d.files.get(n.parse::<usize>().ok()?));
    let Some((kind, source)) = file else {
        return Ok(());
    };
    if matches!(kind.as_str(), "password" | "record") {
        if let Some(text) = w.text(body, super::META_CAP, path)? {
            texts.insert(source.clone(), text);
        }
    } else if let Some(pem) = w.pem(body, source)? {
        let store = match kind.as_str() {
            "key" => &mut w.s.keys,
            _ => &mut w.s.certs,
        };
        store.insert(source.clone(), pem);
    }
    Ok(())
}

fn finish(
    d: &Account,
    place: &str,
    texts: &BTreeMap<String, String>,
    only_named: bool,
    mut w: Walk<'_>,
    now_iso: &str,
) -> Result<ReadResult> {
    let s = &mut w.s;
    let mut domains = Vec::new();
    for site in d.sites.iter().filter(|x| !x.name.starts_with("*.")) {
        let parent = parent_of(&domains, &site.name);
        let kind = match (domains.is_empty(), &parent) {
            (true, _) => "primary",
            (_, Some(_)) => "subdomain",
            _ => "addon",
        };
        let root = join(place, site.named_root());
        let php = site.php.clone();
        add_domain(
            s,
            &mut domains,
            &site.name,
            kind,
            parent.as_deref(),
            &root,
            php,
        );
        if domains.is_empty() {
            return Err(invalid("the archive has no valid main domain"));
        }
        if let Some(own) = domains.iter_mut().find(|x| x.name == site.name) {
            own.force_https = site.force_https;
            own.doc_root_slash = site.root_slash;
            s.php_pools.insert(site.name.clone(), site.php_pool);
        }
        // A name answers with its `www.` name here.
        let of_other = |n: &str| {
            n.strip_prefix("www.")
                .is_some_and(|bare| site.names.iter().any(|x| x == bare) || site.name == bare)
        };
        let aliases = site.names.iter();
        for alias in aliases.filter(|n| **n != site.name && !of_other(n)) {
            if !alias.starts_with("*.") {
                add_domain(
                    s,
                    &mut domains,
                    alias,
                    "alias",
                    Some(&site.name),
                    &root,
                    None,
                );
            }
        }
    }
    let sites = d.sites.iter().filter(|x| !x.name.starts_with("*."));
    if d.recorded.is_none() && sites.count() > 1 {
        s.warn(
            "primary-domain-chosen",
            format!(
                "{} is the main domain here; a server without a panel names none",
                d.domain
            ),
            None,
        );
    }
    for site in &d.sites {
        let root = join(place, site.named_root());
        for below in site.names.iter().filter_map(|n| n.strip_prefix("*.")) {
            // A block may hold the names below a domain alone.
            if site.name.starts_with("*.") {
                add_wildcard(s, &mut domains, below, Some(&root), site.php.clone());
            } else {
                add_wildcard_name(s, &mut domains, below, &site.name);
            }
        }
    }
    for r in &d.redirects {
        let bare = r.name.strip_prefix("www.").unwrap_or(&r.name);
        // The redirect of a domain is the one of its `www` here.
        let to = |r: &Redirect| (r.to.clone(), r.code.clone(), r.keep_path);
        let mut others = d.redirects.iter();
        if bare != r.name && others.any(|o| o.name == bare && to(o) == to(r)) {
            continue;
        }
        // Its `www` answers with the domain itself here.
        if !domains.iter().any(|x| x.name == r.name || x.name == bare) {
            let parent = parent_of(&domains, &r.name);
            let kind = if parent.is_some() {
                "subdomain"
            } else {
                "addon"
            };
            add_domain(
                s,
                &mut domains,
                &r.name,
                kind,
                parent.as_deref(),
                &r.name,
                None,
            );
        }
        set_redirect(s, &mut domains, &r.name, &r.to, &r.code, r.keep_path);
    }
    let recorded = d.recorded.as_ref();
    if let Some(r) = recorded {
        r.mark(s, &mut domains);
    }
    s.source_hostname = Some(d.hostname.clone()).filter(|n| !n.is_empty());
    s.shell.clone_from(&d.shell);
    s.account_shadow = d.shadow.clone().filter(|h| crypt_hash(h).is_some());
    if s.account_shadow.is_none() {
        s.warn(
            "password-not-kept",
            "the source has no password for this account that this server can check; set one for the new account",
            None,
        );
    }
    let account = match recorded {
        Some(r) => r.account(s, &d.domain, d.addresses.clone()),
        None => unlimited_account(s, &d.domain, d.addresses.clone()),
    };
    s.postgresql.extend(d.postgresql.iter().cloned());
    s.grants = Some(d.grants.clone());
    s.db_auth = Some(d.auth.to_string());
    s.shared_databases.extend(d.shared_databases.clone());
    let (databases, db_map) = build_databases(s);
    let (db_users, remote) = build_db_users(s, &db_map);
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    let kept = recorded.map(|r| r.kept(s, &own, texts)).unwrap_or_default();
    let mut mailboxes = kept.mailboxes;
    let mut ftp_accounts = ftp_accounts(s, d, &own, place);
    if let Some(r) = recorded {
        r.ftp(s, &own, &mut mailboxes, &mut ftp_accounts, d, place);
    }
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);
    let new_home = join(&s.new_home(), place);
    let cron = rehome(&d.cron, &s.old_homes, &new_home);
    s.cron = Some(cron.unwrap_or_else(|| d.cron.clone()));
    name_the_rest(s, d);
    let mut written = BTreeSet::new();
    let mut php_ini = BTreeMap::new();
    let places = places(&domains);
    for site in &d.sites {
        let folder = join(place, &site.root);
        let mut its = site.site();
        if !only_named {
            php_ini.insert(site.name.clone(), take_php_ini(&mut its));
        }
        if only_named || !written.insert(folder.clone()) {
            for (code, message) in its.named(&site.name) {
                w.s.warn(code, message, None);
            }
            w.s.applications.site(&site.name, &its);
        } else {
            let users = |file: &str| texts.get(file).cloned();
            carry(&mut w, &site.name, &folder, &its, &places, &users)?;
        }
    }
    w.own_php(&domains, |name| php_ini.get(name));
    w.release_htaccess()?;
    w.dns_leftovers(
        &kept.zones,
        &[("webmail", &["A", "AAAA", "CNAME"], WEBMAIL)],
    );
    let planned = Planned {
        account,
        domains,
        databases,
        db_users,
        remote,
        zones: kept.zones,
        mailboxes,
        ftp_accounts,
        mail: kept.mail,
        services: Services {
            web: Held::Read,
            php: Held::Read,
            databases: Held::Read,
            mail: if d.mail.is_empty() && recorded.is_none_or(|r| r.mail.is_none()) {
                Held::Never
            } else {
                Held::Read
            },
            dns: match recorded {
                Some(r) if r.zones.is_some() => Held::Read,
                Some(_) => Held::Never,
                None => Held::Unsaid,
            },
            ftp: Held::Read,
            cron: Held::Read,
            certificates: Held::Read,
            limits: match recorded.and_then(|r| r.limits.as_ref()) {
                Some(_) => Held::Read,
                None => Held::Never,
            },
        },
    };
    let mut read = w.finish(planned, now_iso)?;
    match recorded.and_then(|r| r.mail.as_ref()) {
        Some(mail) => {
            let listed = |name: &str| mail.iter().any(|x| x == name);
            mail_route::off_the_list(&mut read.plan, &own, listed);
        }
        None => {
            let listed = |name: &str| d.mail.iter().any(|x| x == name);
            mail_route::leave_to_dns(&mut read.plan, listed);
        }
    }
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let ini = d["name"].as_str().and_then(|name| php_ini.get(name));
        super::own_php_ini(d, ini.into_iter().flatten());
    }
    Ok(read)
}

/// Takes out of `site` the PHP settings the panel keeps for a site. In its folder they would go
/// with the next release that is put there.
fn take_php_ini(site: &mut Site) -> BTreeMap<String, String> {
    let kept =
        |one: &(String, String)| sanitize_php_ini(&BTreeMap::from([one.clone()]), None).is_ok();
    let all = std::mem::take(&mut site.php_values);
    let (own, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(kept);
    site.php_values = rest;
    own.into_iter().collect()
}

/// The FTP server's own logins, each on the account's main domain unless it names one of its own.
fn ftp_accounts(
    s: &mut super::ReadState,
    d: &Account,
    own: &BTreeSet<String>,
    place: &str,
) -> Vec<Value> {
    let mut out = Vec::new();
    for [source, folder, password] in &d.ftp_logins {
        let lower = source.to_ascii_lowercase();
        let login = match lower.split_once('@') {
            Some((_, domain)) if own.contains(domain) => lower,
            Some((name, _)) => format!("{name}@{}", d.domain),
            None => format!("{lower}@{}", d.domain),
        };
        let login = super::FtpLogin {
            login: &login,
            source,
        };
        let rel = home_rel(folder, &d.real).map(|rel| join(place, &rel));
        super::add_ftp(s, own, &mut [], &mut out, login, rel, crypt_hash(password));
    }
    out
}

/// What the account has at the source and an import does not make here.
fn name_the_rest(s: &mut super::ReadState, d: &Account) {
    if let Some(r) = &d.recorded {
        r.name_the_rest(s);
    }
    let named = |all: &[String], cap: usize| (!all.is_empty()).then(|| clip(&all.join(", "), cap));
    for (kind, path) in d
        .files
        .iter()
        .filter(|(kind, _)| matches!(kind.as_str(), "cert" | "key"))
    {
        let read = if kind == "key" {
            s.keys.contains_key(path)
        } else {
            s.certs.contains_key(path)
        };
        if !read {
            s.warn(
                "certificate-not-installed",
                format!("the web server names {} for its certificate and it was not read; get a certificate here", clip(path, 300)),
                None,
            );
        }
    }
    if let Some(names) = named(&d.loose_databases, 400) {
        s.warn(
            "databases-unassigned",
            format!("no record says which databases are this account's; assign each of {names} to its account"),
            None,
        );
    }
    super::name_shared_databases(s, &d.shared_databases);
    if let Some(names) = named(&d.odd_databases, 1000) {
        s.warn(
            "database-skipped",
            format!("these databases have names that cannot be dumped; rename each one at the source and transfer the site again: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.remote_databases, 1000) {
        s.warn(
            "database-skipped",
            format!("the sites sign in to databases on another server, which stay there; let this server's address in there: {names}"),
            None,
        );
    }
    if let Some(names) = named(&d.as_root, 1000) {
        s.warn(
            "grant-not-carried",
            format!("these settings files sign in to the database as the server's administrator, which no account has here; make a database user and write it in each: {names}"),
            None,
        );
    }
    if d.cron_left > 0 {
        s.warn(
            "cron-line-skipped",
            format!("{} tasks of the web server's own user name no site and are not imported; look through them at the source", d.cron_left),
            None,
        );
    }
    for login in &d.ftp {
        s.warn(
            "ftp-account-skipped",
            format!("the login {} reaches this account's files at the source and is not imported; make an FTP account for it here", clip(login, 200)),
            None,
        );
    }
    if let Some(names) = named(&d.mail, 1000) {
        s.warn(
            "mail-not-carried",
            format!("the old server also takes mail and its mailboxes are not moved; make the ones of these domains here and copy their mail: {names}"),
            None,
        );
    }
    if let Some(above) = &d.above {
        s.warn(
            "files-not-in-backup",
            format!(
                "only {} comes along; what else its site uses in {} stays at the source",
                clip(&d.real, 300),
                clip(above, 300)
            ),
            None,
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::formats::tests::{Item, codes, gz, reads_in_any_order, staged, tar_of};
    use super::*;
    use crate::test_dir::TestDir;

    /// The programs [`FACTS`] asks, for the server whose files lie below `$ROOT`: nginx and Apache
    /// read every `.conf` file of their folders, and `etc/owners` names the owner of a folder.
    const PROGRAMS: &str = r##"
files() { (cd "$ROOT" && find "etc/$1" -name '*.conf' ! -path "etc/$1/$1.conf" 2>/dev/null | sort) || :; }
nginx() {
    for f in etc/nginx/nginx.conf $(files nginx); do
        echo "# configuration file /$f:"
        cat "$ROOT/$f"
    done
}
apache2ctl() {
    case $* in *-M*) return ;; esac
    printf '%s\n' 'ServerRoot: "/etc/apache2"' 'Define: SITES=/srv' '  (*) /etc/apache2/apache2.conf'
    files apache2 | sed 's,^,    (1) /,'
}
apache2() { :; }
# Apache is asked by the name its process has where one runs.
[ ! -f "$ROOT/etc/running" ] || httpd() { apache2ctl "$@"; }
php-fpm() { echo 'PHP 8.2.9 (fpm-fcgi)'; }
runuser() { shift 3; "$@"; }
ps() { case $* in *-U*) cat "$ROOT/etc/running" 2>/dev/null ;; *) printf '%s\n' '4194304 mysqld' ;; esac; }
getent() {
    if [ $# -lt 2 ]; then cat "$ROOT/etc/passwd"; return; fi
    awk -F: -v k="$2" '$1 == k || $3 == k' "$ROOT/etc/$1" 2>/dev/null
}
crontab() { cat "$ROOT/var/spool/cron/$3" 2>/dev/null; }
hostname() { case $1 in -I) echo 192.0.2.9 ;; *) echo old.example ;; esac; }
stat() {
    if [ ! -f "$ROOT/etc/owners" ]; then command stat "$@"; return; fi
    local p=${*: -1}
    awk -v p="${p#"$ROOT"}/" 'index(p, $1 "/") == 1 && length($1) >= n { n = length($1); o = $2 } END { print o + 0 }' "$ROOT/etc/owners"
}
mysql() { mariadb "$@"; }
# `etc/signs` holds who gets in: the way, the user, the password and whom the server takes it for.
signs() {
    local word way= user=
    [ "$1" = --no-defaults ] || return 1
    for word; do
        case $word in
        *"$MYSQL_PWD"*) return 1 ;;
        --protocol=*) way=${word#*=} ;;
        --user=*) user=${word#*=} ;;
        esac
    done
    awk -F'\t' -v way="$way" -v user="$user" '$1 == way && $2 == user && $3 == ENVIRON["MYSQL_PWD"] { print $4; ok = 1 }
        END { exit !ok }' "$ROOT/etc/signs"
}
"##;

    /// What [`FACTS`] says of the server below `root`, whose database client answers a statement
    /// that holds the first of a pair with the second.
    pub(crate) fn facts(root: &Path, part: &str, answers: &[(&str, &str)]) -> String {
        let asks = r#"trusted "$at""#;
        assert_eq!(FACTS.matches(asks).count(), 1);
        said(&FACTS.replace(asks, "true"), root, part, answers)
    }

    fn said(facts: &str, root: &Path, part: &str, answers: &[(&str, &str)]) -> String {
        use std::io::Write as _;
        let mut script =
            PROGRAMS.to_owned() + "mariadb() {\ncase $* in\n*CURRENT_USER*) signs \"$@\" ;;\n";
        for (key, rows) in answers {
            script.push_str(&format!(
                "*{key:?}*) cat <<'ROWS'\n{}\nROWS\n;;\n",
                rows.trim_end()
            ));
        }
        script.push_str("esac\n}\n");
        // The processes of the test are no processes of this machine.
        let here = r#"[ "/proc/$1/root" -ef / ]"#;
        assert_eq!(facts.matches(here).count(), 1);
        script.push_str(&facts.replace(here, "true"));
        let mut ran = std::process::Command::new("bash")
            .args(["-s", "--", part])
            .arg(root)
            .env("ROOT", root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        ran.stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        String::from_utf8(ran.wait_with_output().unwrap().stdout).unwrap()
    }

    /// The hash of the password that the shop's settings hold.
    const SHOP: &str = "*1EAED51A37F16DA5EB9B10D880CE2E8327A885E8";

    /// A server with a user whose Apache site stands behind nginx, a shop of the web server's own
    /// user, and names that lead elsewhere.
    pub(crate) fn plain_server() -> TestDir {
        let dir = TestDir::new("xpanel-plain-server");
        let file = |path: &str, text: &str| {
            let at = dir.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        file(
            "etc/passwd",
            "root:x:0:0::/root:/bin/bash\nwww-data:x:33:33::/var/www:/usr/sbin/nologin\nann-b:x:1001:1001::/home/ann-b:/bin/bash\nup:x:1002:1002::/home/ann-b/up:/sbin/nologin\n",
        );
        file("etc/shadow", "ann-b:$6$salt$hash:1::::::\n");
        file("etc/owners", "/var/www/shop 33\n/home/ann-b 1001\n");
        file(
            "etc/running",
            "4194304 1 nginx nginx: master process /usr/sbin/nginx -c /etc/nginx/nginx.conf\n4194305 1 apache2 /usr/sbin/apache2 -k start\n4194306 4194305 apache2 /usr/sbin/apache2 -k start\n4194307 1 php-fpm8.2 php-fpm: master process (/etc/pools)\n",
        );
        file(
            "etc/pools",
            "[global]\n\tpid = /run/php.pid\n[shop]\n\tlisten = /run/php/shop.sock\n\tphp_admin_value[memory_limit] = 300M\n",
        );
        file(
            "etc/nginx/nginx.conf",
            "http {\n  server { listen 80 default_server; server_name _; root /usr/share/nginx/html; }\n  include conf.d/*.conf;\n}\n",
        );
        file("etc/nginx/conf.d/all.conf", "include vhosts/*/site.conf;\n");
        // Neither is included, so neither is served.
        file(
            "etc/nginx/conf.d/gone.conf.off",
            "server { server_name gone.example; root /home/ann-b/gone; }\n",
        );
        file(
            "etc/nginx/kept/old.conf",
            "server { server_name kept.example; root /home/ann-b/gone; }\n",
        );
        file("home/ann-b/gone/index.html", "gone");
        file(
            "etc/nginx/vhosts/shop/site.conf",
            r#"
map $ssl_server_name $shop_cert { default /etc/ssl/shop.crt; ~^[^.]+\.shop\.example$ /etc/ssl/below.crt; }
map $ssl_server_name $shop_key { default /etc/ssl/shop.key; ~^[^.]+\.shop\.example$ /etc/ssl/below.key; }
server { listen 80; server_name shop.example www.shop.example; return 301 https://$host$request_uri; }
server {
    listen 443 ssl;
    server_name shop.example www.shop.example *.shop.example;
    root /var/www/shop/public;
    ssl_certificate $shop_cert;
    ssl_certificate_key $shop_key;
    location / { try_files $uri /index.php; }
    location /staff { auth_basic "Staff"; auth_basic_user_file /etc/nginx/staff.pass; }
    location ~ \.php$ { fastcgi_pass unix:/var/run/php/shop.sock; }
}
server { server_name api.example; location / { proxy_pass http://127.0.0.1:3000; } }
server { server_name old-shop.example; return 301 https://shop.example$request_uri; }
server { server_name blog.example; location / { proxy_pass http://127.0.0.1:8080; } }
"#,
        );
        file(
            "etc/apache2/apache2.conf",
            "Listen 8080\nIncludeOptional sites-enabled/*.conf\n",
        );
        file(
            "etc/apache2/sites-enabled/blog.conf",
            "<VirtualHost *:8080>\n  ServerName blog.example\n  ServerAlias blog.example.net\n  DocumentRoot /home/ann-b/public_html\n</VirtualHost>\n",
        );
        file(
            "home/ann-b/public_html/wp-config.php",
            "<?php\ndefine( 'DB_NAME', 'blog' );\ndefine('DB_USER', 'blog_app');\ndefine('DB_PASSWORD', 'guessed');\ndefine('DB_HOST', 'localhost');\n",
        );
        file("var/www/shop/public/index.php", "<?php");
        file(
            "var/www/shop/.env",
            "DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_DATABASE=shop_live\nDB_USERNAME=shop_app\nDB_PASSWORD='pass \"word\" 1'\n",
        );
        file(
            "var/spool/cron/www-data",
            "MAILTO=ops@shop.example\n* * * * * php /var/www/shop/artisan schedule:run\n5 5 * * * /usr/local/bin/other\n",
        );
        file("var/spool/cron/ann-b", "0 1 * * * /home/ann-b/bin/night\n");
        std::fs::create_dir_all(dir.join("home/ann-b/up")).unwrap();
        dir
    }

    /// A server of `text`: `=== <path>` and a file's lines, for each file. `@HASH@` stands for the
    /// long end of a password's hash.
    pub(crate) fn server_of(text: &str) -> TestDir {
        let dir = TestDir::new("xpanel-recorded-server");
        for file in format!("\n{text}").split("\n=== ").skip(1) {
            let (path, lines) = file.split_once('\n').unwrap();
            let at = dir.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            let lines = lines.trim_end().replace("@HASH@", &"h".repeat(86));
            std::fs::write(at, lines + "\n").unwrap();
        }
        dir
    }

    /// As [`facts`], with the records of `panel` before them and the shell functions of `more`.
    pub(crate) fn recorded_facts(
        panel: &str,
        root: &Path,
        part: &str,
        answers: &[(&str, &str)],
        more: &str,
    ) -> String {
        let all = facts_of(panel).replace(r#"trusted "$at""#, "true");
        said(&format!("{more}\n{all}"), root, part, answers)
    }

    /// `account` of the server below `root`, sent as [`Account::takes`] asks and read again.
    pub(crate) fn moved(
        root: &Path,
        account: &Account,
    ) -> (super::super::ReadResult, BTreeMap<String, Vec<u8>>) {
        let below = |path: &str| root.join(path.trim_start_matches('/'));
        let doc = serde_json::to_vec(account).unwrap();
        let mut sent = vec![("./generic.json".to_owned(), doc)];
        for (at, (_, path)) in account.files.iter().enumerate() {
            if let Ok(file) = std::fs::read(below(path)) {
                sent.push((format!("./files/{at}"), file));
            }
        }
        for db in &account.databases {
            let dump = gz(b"CREATE TABLE t (id int);\n");
            sent.push((format!("./databases/{db}.sql.gz"), dump));
        }
        let home = below(&account.real);
        let mut folders = vec![home.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let rel = path.strip_prefix(&home).unwrap().to_str().unwrap();
                    sent.push((format!("home/{rel}"), std::fs::read(&path).unwrap()));
                }
            }
        }
        let files = sent.iter().map(|(path, data)| Item::File(path, data));
        staged(&gz(&tar_of(&files.collect::<Vec<_>>())))
    }

    pub(crate) const ANSWERS: [(&str, &str); 6] = [
        ("@@socket", "/run/db.sock\t3306"),
        (
            "SCHEMA_NAME NOT IN",
            "schema\tblog\t10\nschema\tshop_live\t500\nschema\tstray\tNULL",
        ),
        (
            "mysql.db",
            "grant\tshop_app\tlocalhost\tshop_live\ngrant\tblog_app\tlocalhost\tblog\ngrant\troot\tlocalhost\t*",
        ),
        (
            "Password, authentication_string",
            "shop_app\tlocalhost\tmysql_native_password\t*1EAED51A37F16DA5EB9B10D880CE2E8327A885E8\nblog_app\tlocalhost\t\t*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19",
        ),
        (
            "'shop_app'@'localhost'",
            "GRANT USAGE ON *.* TO `shop_app`@`localhost`\nGRANT SELECT, INSERT ON `shop\\_live`.* TO `shop_app`@`localhost`",
        ),
        (
            "'blog_app'@'localhost'",
            "GRANT ALL PRIVILEGES ON `blog`.* TO `blog_app`@`localhost`",
        ),
    ];

    #[test]
    fn a_condition_on_the_path_does_not_send_the_whole_site_on() {
        let source = web_config::Source {
            include: &|_| None,
            own: &|_| false,
        };
        let of = |text: &str| {
            let block = web_config::whole(text, &source, false).unwrap();
            sent(&block, &Site::default())
        };
        for home in ["$scheme != \"https\"", "$host = a.example"] {
            let text = format!("if ({home}) {{ return 301 https://$host$request_uri; }}");
            assert!(matches!(of(&text), Some(Sent::Home)), "{home}");
        }
        for some in ["$request_uri ~ ^/index\\.html$", "!-e $request_filename"] {
            let text = format!("if ({some}) {{ return 301 https://$host/; }}");
            assert!(of(&text).is_none(), "{some}");
        }
    }

    #[test]
    fn a_server_without_a_panel_offers_what_its_services_are_set_to() {
        let dir = plain_server();
        let server = Server::parse(&facts(&dir, "list", &ANSWERS)).unwrap();
        let (accounts, left) = server.accounts(false);
        let names: Vec<[&str; 3]> = accounts
            .iter()
            .map(|a| [a.name.as_str(), &a.domain, &a.real])
            .collect();
        assert_eq!(
            names,
            [
                ["ann-b", "blog.example", "/home/ann-b"],
                ["shop.example", "shop.example", "/var/www/shop"],
            ]
        );
        assert_eq!(
            left,
            ["api.example (location /: proxy_pass http://127.0.0.1:3000)"]
        );
        // A settings file whose password is not the one the server stores proves nothing.
        assert_eq!(accounts[0].databases, [""; 0]);
        assert_eq!(accounts[1].databases, ["shop_live"]);
        assert_eq!(accounts[1].loose_databases, ["blog", "stray"]);
        assert_eq!(server.schemas["shop_live"], Some(500));

        // A server that does not tell its databases gives no account, and no short answer counts.
        let refused = facts(&dir, "list", &ANSWERS).replace("databases\tok", "databases\tfailed");
        let refused = Server::parse(&refused).unwrap();
        assert!(!refused.databases_read());
        let error = refused.account("ann-b").err().unwrap();
        assert!(error.message.contains("refused the list of its databases"));
        assert!(Server::parse("server\tnginx\nline\tx").is_err());
    }

    #[test]
    fn a_service_whose_program_others_than_root_can_change_is_named_and_not_asked() {
        let dir = plain_server();
        let server = Server::parse(&said(FACTS, &dir, "list", &ANSWERS)).unwrap();
        let (accounts, left) = server.accounts(false);
        let names: Vec<&str> = accounts.iter().map(|a| a.name.as_str()).collect();
        assert!(!names.contains(&"shop.example"), "{names:?}");
        assert_eq!(
            left,
            ["httpd", "nginx", "php-fpm"]
                .map(|p| format!("{p}, which others than root can change"))
        );
    }

    #[test]
    fn a_password_only_the_database_server_can_compare_counts_when_it_signs_in() {
        let dir = plain_server();
        let given = |plugin: &str, signs: &str| {
            std::fs::write(dir.join("etc/signs"), signs).unwrap();
            let users = format!(
                "shop_app\tlocalhost\t{plugin}\t$A$005$x\nblog_app\tlocalhost\t{plugin}\t$A$005$y"
            );
            let mut answers: [(&str, &str); 6] = ANSWERS;
            for (key, rows) in &mut answers {
                if key.starts_with("Password") {
                    *rows = &users;
                }
            }
            let said = facts(&dir, "list", &answers);
            assert!(!said.contains("guessed") && !said.contains("word"));
            let (accounts, _) = Server::parse(&said).unwrap().accounts(false);
            assert_eq!(accounts[0].databases, [""; 0]);
            assert!(accounts[0].loose_databases.contains(&"blog".to_owned()));
            accounts[1].databases.clone()
        };
        let sha2 = "caching_sha2_password";
        // The blog's user is let in as nobody in particular, which proves nothing.
        let nobody = "socket\tblog_app\tguessed\t@localhost\n";
        for way in ["socket", "tcp"] {
            let right = format!("{nobody}{way}\tshop_app\tpass \"word\" 1\tshop_app@localhost\n");
            assert_eq!(given(sha2, &right), ["shop_live"], "{way}");
            assert_eq!(given("auth_socket", &right), [""; 0], "{way}");
        }
        let other = "socket\tshop_app\tanother\tshop_app@localhost\n";
        assert_eq!(given(sha2, other), [""; 0]);
    }

    #[test]
    fn a_name_gives_a_database_to_the_longest_login_that_heads_it() {
        let dir = plain_server();
        let passwd = dir.join("etc/passwd");
        let two = "ann-b_two:x:1003:1003::/home/ann-b_two:/bin/bash\n";
        let users = std::fs::read_to_string(&passwd).unwrap() + two;
        std::fs::write(passwd, users).unwrap();
        std::fs::create_dir_all(dir.join("home/ann-b_two")).unwrap();
        let said = facts(&dir, "list", &ANSWERS).replace(
            "schema\tstray\t",
            "schema\tann-b_x\t1\nschema\tann-b_two_x\t",
        );
        let (accounts, _) = Server::parse(&said).unwrap().accounts(false);
        assert_eq!(accounts[0].databases, ["ann-b_x"]);
        assert_eq!(accounts[0].loose_databases, ["ann-b_two_x", "blog"]);
    }

    #[test]
    fn a_database_the_sites_of_two_accounts_use_is_named_for_both() {
        let dir = plain_server();
        std::fs::write(
            dir.join("home/ann-b/public_html/wp-config.php"),
            "<?php\ndefine('DB_NAME', 'shop_live');\ndefine('DB_USER', 'shop_app');\ndefine('DB_PASSWORD', 'pass \"word\" 1');\ndefine('DB_HOST', 'localhost');\n",
        )
        .unwrap();
        let said = facts(&dir, "list", &ANSWERS);
        let server = Server::parse(&said).unwrap();
        let (accounts, _) = server.accounts(false);
        for account in &accounts {
            assert_eq!(account.databases, ["shop_live"], "{}", account.name);
            assert_eq!(account.shared_databases, ["shop_live"], "{}", account.name);
            let mut s = super::super::ReadState::default();
            name_the_rest(&mut s, account);
            let shared = s.warnings.iter().find(|w| w["code"] == "database-shared");
            let message = shared.unwrap()["message"].as_str().unwrap();
            assert!(message.ends_with(": shop_live"), "{message}");
        }
        // The first of them that is moved brings the login of the other's sites too, also one
        // that may use every database.
        let said = facts(&dir, "whole", &ANSWERS)
            .replacen(
                "\tshop_live\tshop_app\tlocalhost\tyes",
                "\tshop_live\tblog_app\tlocalhost\tyes",
                1,
            )
            .replace(
                "grant\tblog_app\tlocalhost\tblog",
                "grant\tblog_app\tlocalhost\t*",
            )
            .replace("PRIVILEGES ON `blog`.*", "PRIVILEGES ON *.*");
        let (accounts, _) = Server::parse(&said).unwrap().accounts(false);
        assert_eq!(accounts.len(), 2);
        for account in &accounts {
            for login in ["shop_app", "blog_app"] {
                assert!(account.grants.contains(login), "{}", account.grants);
            }
        }
    }

    #[test]
    fn what_the_server_says_outside_its_sites_counts_for_each_of_them() {
        let dir = plain_server();
        let add = |path: &str, text: &str| {
            let old = std::fs::read_to_string(dir.join(path)).unwrap();
            std::fs::write(dir.join(path), format!("{old}{text}")).unwrap();
        };
        add(
            "etc/apache2/apache2.conf",
            "<Directory /home/ann-b>\nRequire ip 192.0.2.7\n</Directory>\nAddDefaultCharset UTF-8\n",
        );
        add(
            "etc/nginx/conf.d/all.conf",
            "auth_basic \"All\";\nauth_basic_user_file /etc/nginx/all.pass;\ncharset windows-1256;\n",
        );
        let server = Server::parse(&facts(&dir, "list", &ANSWERS)).unwrap();
        let ann = server.account("ann-b").unwrap();
        let refused = ann.sites[0]
            .rewrites
            .iter()
            .any(|l| l == "RewriteRule ^ - [F]");
        assert!(refused, "{:?}", ann.sites[0].rewrites);
        assert!(
            ann.sites[0]
                .lines
                .contains(&"AddDefaultCharset UTF-8".to_owned())
        );
        let shop = server.account("shop.example").unwrap();
        let of_nginx = "AddDefaultCharset windows-1256".to_owned();
        assert!(shop.sites[0].lines.contains(&of_nginx));
        let guarded: Vec<_> = shop.sites[0]
            .guarded
            .iter()
            .map(|g| (g.0.as_deref(), g.2.as_str()))
            .collect();
        assert_eq!(
            guarded,
            [
                (Some("/"), "/etc/nginx/all.pass"),
                (Some("/staff"), "/etc/nginx/staff.pass"),
            ]
        );
    }

    #[test]
    fn a_folder_of_the_web_servers_own_user_moves_as_its_server_serves_it() {
        let dir = plain_server();
        let server = Server::parse(&facts(&dir, "whole", &ANSWERS)).unwrap();
        let account = server.account("shop.example").unwrap();
        let takes = account.takes().unwrap();
        for line in [
            "\nhome\t/var/www/shop\n",
            "\tcert\t/etc/ssl/shop.crt\n",
            "\tkey\t/etc/ssl/shop.key\n",
            "\tcert\t/etc/ssl/below.crt\n",
            "\tkey\t/etc/ssl/below.key\n",
            "\tpassword\t/etc/nginx/staff.pass\n",
            "\ndatabase\tshop_live\n",
        ] {
            assert!(takes.contains(line), "{line:?}");
        }
        assert!(
            !takes.contains("word\\\" 1") && !takes.contains("word\" 1"),
            "no password of a settings file is passed on"
        );
        let doc = takes.lines().next().unwrap().strip_prefix("doc\t").unwrap();
        let at = account
            .files
            .iter()
            .position(|(kind, _)| kind == "password");
        let password = format!("files/{}", at.unwrap());
        let stream = gz(&tar_of(&[
            Item::File("./generic.json", doc.as_bytes()),
            Item::File(&format!("./{password}"), b"ann:abJnggxhB/yWI\n"),
            Item::File(
                "./databases/shop_live.sql.gz",
                &gz(b"CREATE TABLE t (id int);\n"),
            ),
            Item::Dir("home"),
            Item::File("home/public/index.php", b"<?php"),
            Item::File("home/.env", b"APP_ROOT=/var/www/shop\n"),
        ]));
        reads_in_any_order(&stream, &["home"]);
        let (read, files) = staged(&stream);
        let plan = &read.plan;
        assert_eq!(plan["format"], "generic");
        let domains = plan["domains"].as_array().unwrap();
        let shop = &domains[0];
        assert_eq!(shop["name"], "shop.example");
        assert_eq!(shop["docRoot"], "public_html/public");
        assert_eq!(shop["phpVersion"], "8.2");
        assert_eq!(shop["forceHttps"], true);
        assert_eq!(shop["wildcard"], true);
        assert!(domains.iter().any(|d| d["name"] == "old-shop.example"));
        assert!(!domains.iter().any(|d| d["name"] == "api.example"));
        assert_eq!(plan["databases"][0]["sourceName"], "shop_live");
        let user = &plan["dbUsers"][0];
        assert_eq!(user["sourceName"], "shop_app");
        assert_eq!(user["authString"], SHOP);
        assert_eq!(user["grants"][0]["privileges"], json!(["SELECT", "INSERT"]));
        let command = plan["cronJobs"][0]["command"].as_str().unwrap();
        assert!(
            command.ends_with("/public_html/artisan schedule:run"),
            "{command}"
        );
        assert_eq!(plan["cronJobs"].as_array().unwrap().len(), 1);
        let htaccess = String::from_utf8(files["public_html/public/.htaccess"].clone()).unwrap();
        assert!(htaccess.contains("/index.php"), "{htaccess}");
        // A new release of the site does not take its PHP settings away.
        assert!(!htaccess.contains("php_value"), "{htaccess}");
        assert_eq!(shop["phpIni"], json!({ "memory_limit": "300M" }));
        assert!(files.contains_key("public_html/.env"));
        let c = codes(plan);
        for code in [
            "cron-line-skipped",
            "databases-unassigned",
            "certificate-not-installed",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }

        // A user's home comes whole, with the user's own login, shell and tasks.
        let ann = server.account("ann-b").unwrap();
        assert_eq!(ann.home, "/home/ann-b");
        assert_eq!(ann.shadow.as_deref(), Some("$6$salt$hash"));
        assert_eq!(ann.cron, "0 1 * * * /home/ann-b/bin/night\n");
        assert_eq!(ann.ftp, ["up (/home/ann-b/up)"]);
        assert_eq!(ann.sites[0].root, "public_html");
        assert_eq!(ann.sites[0].names, ["blog.example", "blog.example.net"]);
    }

    #[test]
    fn a_login_the_ftp_server_keeps_comes_with_its_name_and_its_password() {
        let dir = plain_server();
        let hash = format!("$6$salt${}", "h".repeat(86));
        let file = |path: &str, text: String| {
            let at = dir.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        file(
            "etc/proftpd/proftpd.conf",
            "<Global>\n  AuthUserFile /etc/proftpd/ftpd.passwd\n</Global>\n".to_owned(),
        );
        file(
            "etc/proftpd/ftpd.passwd",
            format!(
                "ann_up:{hash}:1001:1001::/home/ann-b/up:/bin/false\nelse:{hash}:33:33::/srv/else:/bin/false\n"
            ),
        );
        file(
            "etc/pure-ftpd/pureftpd.passwd",
            format!("all@blog.example:{hash}:1001:1001::/home/ann-b/./::::::::::::\n"),
        );
        assert!(!facts(&dir, "list", &ANSWERS).contains(&hash));
        let server = Server::parse(&facts(&dir, "whole", &ANSWERS)).unwrap();
        let ann = server.account("ann-b").unwrap();
        // The system's own login has no password the FTP server keeps: it is still only named.
        assert_eq!(ann.ftp, ["up (/home/ann-b/up)"]);
        let doc = serde_json::to_string(&ann).unwrap();
        let (read, _) = staged(&gz(&tar_of(&[
            Item::File("./generic.json", doc.as_bytes()),
            Item::Dir("home"),
        ])));
        let of = |f: &Value| ["login", "ftpLogin", "ftpDir", "authString"].map(|k| f[k].clone());
        let logins = read.plan["ftpAccounts"].as_array().unwrap();
        let kept = json!(format!("{{SHA512-CRYPT}}{hash}"));
        assert_eq!(
            logins.iter().map(of).collect::<Vec<_>>(),
            [
                [
                    json!("all@blog.example"),
                    Value::Null,
                    json!(""),
                    kept.clone()
                ],
                [
                    json!("ann_up@blog.example"),
                    json!("ann_up"),
                    json!("up"),
                    kept
                ],
            ]
        );
    }

    #[test]
    fn a_wildcard_with_a_folder_and_a_name_that_leads_elsewhere_arrive_as_they_were() {
        let dir = plain_server();
        for folder in ["another", "wild"] {
            std::fs::create_dir_all(dir.join("home/ann-b").join(folder)).unwrap();
        }
        std::fs::write(
            dir.join("etc/apache2/sites-enabled/more.conf"),
            r#"
<VirtualHost *:8080>
  ServerName another.example
  DocumentRoot /home/ann-b/another
</VirtualHost>
<VirtualHost *:8080>
  ServerName any.blog.example
  ServerAlias *.blog.example
  DocumentRoot /home/ann-b/wild
</VirtualHost>
<VirtualHost *:8080>
  ServerName moved.example
  ServerAlias www.moved.example
  Redirect 301 / https://blog.example/
</VirtualHost>
<VirtualHost *:8080>
  ServerName www.another.example
  Redirect 302 / https://blog.example/
</VirtualHost>
"#,
        )
        .unwrap();
        let server = Server::parse(&facts(&dir, "whole", &ANSWERS)).unwrap();
        let ann = server.account("ann-b").unwrap();
        // The site in `public_html`, not the first of the alphabet.
        assert_eq!(ann.domain, "blog.example");
        let doc = serde_json::to_string(&ann).unwrap();
        let (read, _) = staged(&gz(&tar_of(&[
            Item::File("./generic.json", doc.as_bytes()),
            Item::Dir("home"),
        ])));
        let site = |name: &str| {
            let all = read.plan["domains"].as_array().unwrap();
            all.iter().find(|d| d["name"] == name).unwrap()
        };
        assert_eq!(site("blog.example")["kind"], "primary");
        assert_eq!(site("blog.example")["wildcard"], true);
        assert_eq!(site("blog.example")["wildcardDocRoot"], "wild");
        assert_eq!(site("any.blog.example")["docRoot"], "wild");
        assert_eq!(site("any.blog.example")["wildcard"], false);
        assert_eq!(
            site("moved.example")["redirect"]["to"],
            "https://blog.example/"
        );
        // Only the `www` name that does something else than its domain here is named.
        let warnings = read.plan["warnings"].as_array().unwrap();
        let left: Vec<&str> = warnings
            .iter()
            .filter(|w| w["code"] == "redirect-not-imported")
            .map(|w| w["message"].as_str().unwrap())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].contains("www.another.example"), "{left:?}");
    }

    #[test]
    fn the_main_site_is_the_one_of_the_web_root() {
        let chosen = |sites: &[(&str, &str)]| {
            let sites: Vec<(Site, String)> = sites
                .iter()
                .map(|(name, root)| {
                    let names = vec![(*name).to_owned()];
                    let site = Site {
                        names,
                        ..Site::default()
                    };
                    (site, (*root).to_owned())
                })
                .collect();
            web_root(&sites, "/home/a", &|s| s.names.first().cloned())
        };
        let (web, html) = ("/home/a/web", "/home/a/public_html");
        assert_eq!(chosen(&[("a.test", web), ("b.test", html)]), Some(1));
        let inner = "/home/a/web/a";
        assert_eq!(chosen(&[("a.test", inner), ("b.test", web)]), Some(1));
        // One outside the home does not count; two apart from each other leave it to the alphabet.
        let outside = ("c.test", "/srv/c");
        assert_eq!(
            chosen(&[("a.test", inner), ("b.test", web), outside]),
            Some(1)
        );
        assert_eq!(chosen(&[("a.test", inner), ("b.test", html)]), Some(1));
        assert_eq!(chosen(&[("a.test", inner), ("b.test", "/home/a/b")]), None);
        // The main domain is never a name below another one of the account.
        assert_eq!(chosen(&[("b.test", web), ("a.b.test", html)]), None);
    }

    #[test]
    fn a_file_a_site_names_is_not_read_through_a_link_of_its_user() {
        struct Here(TestDir);
        impl Host for Here {
            fn root(&self) -> &Path {
                &self.0
            }
            fn run(
                &self,
                _: &[&str],
                _: Option<&[u8]>,
            ) -> std::io::Result<xpanel_lifecycle::inplace::model::Output> {
                Err(std::io::ErrorKind::NotFound.into())
            }
        }
        let host = Here(TestDir::new("xpanel-plain-link"));
        std::fs::create_dir_all(host.0.join("etc/ssl")).unwrap();
        std::fs::write(host.0.join("etc/ssl/a.pem"), "pem").unwrap();
        std::os::unix::fs::symlink("/etc/ssl", host.0.join("etc/live")).unwrap();
        // The owner of the server's root stands for root: here every link is its own.
        let read = |path: &str| named_file(&host, Path::new(path));
        assert_eq!(read("/etc/live/a.pem").unwrap(), b"pem");
        assert!(read("/etc/live/b.pem").is_err());
        assert!(read("/etc/live").is_err());
        if nix::unistd::geteuid().is_root() {
            return xpanel_core::testing::skip("only root owns the root folder");
        }
        // Below the machine's own root the same link is a user's.
        struct Machine;
        impl Host for Machine {
            fn root(&self) -> &Path {
                Path::new("/")
            }
            fn run(
                &self,
                _: &[&str],
                _: Option<&[u8]>,
            ) -> std::io::Result<xpanel_lifecycle::inplace::model::Output> {
                Err(std::io::ErrorKind::NotFound.into())
            }
        }
        let link = host.0.join("etc/link.pem");
        std::os::unix::fs::symlink(host.0.join("etc/ssl/a.pem"), &link).unwrap();
        let refused = named_file(&Machine, &link).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(named_file(&Machine, &host.0.join("etc/ssl/a.pem")).is_ok());
    }

    #[test]
    fn site_socket_ignores_internal_sub_app_and_fastcgi_php_value_beats_pool_defaults() {
        let conf = "server {
            listen 8080;
            server_name dev.example;
            root /home/devuser/htdocs/dev.example;
            location = /_sub_front_controller {
                internal;
                fastcgi_pass unix:/run/php/sub-fpm.sock;
            }
            location ~ \\.php$ {
                fastcgi_pass 127.0.0.1:19008;
                fastcgi_param PHP_VALUE \"memory_limit=512M;\nupload_max_filesize=64M;\nmax_execution_time=60;\";
            }
        }";
        let plain = web_config::Source {
            include: &|_| None,
            own: &|_| false,
        };
        let hosts = web_config::nginx(conf, &plain);
        let server_block = hosts[0].block();
        assert_eq!(socket(server_block).as_deref(), Some("127.0.0.1:19008"));

        // Verify pool values are prepended so per-site fastcgi_param PHP_VALUE takes precedence.
        let mut server = Server::default();
        server.pools.push(Pool {
            version: "8.4".to_owned(),
            listen: "127.0.0.1:19008".to_owned(),
            values: vec![
                ("memory_limit".to_owned(), "256M".to_owned()),
                ("display_errors".to_owned(), "off".to_owned()),
            ],
            allows: PhpPool::default(),
        });
        server.pools.push(Pool {
            version: "8.4".to_owned(),
            listen: "/run/php/sub-fpm.sock".to_owned(),
            values: vec![
                ("memory_limit".to_owned(), "128M".to_owned()),
                ("max_execution_time".to_owned(), "120".to_owned()),
            ],
            allows: PhpPool::default(),
        });
        let web = Web {
            apache: false,
            files: vec![(
                "/etc/nginx/sites-enabled/dev.conf".to_owned(),
                conf.to_owned(),
            )],
            run: Vec::new(),
            module: None,
        };
        let blocks = server.blocks(&web, &mut BTreeSet::new(), &mut Vec::new());
        let ini: BTreeMap<_, _> = blocks[0].site.php_values.iter().cloned().collect();
        assert_eq!(ini.get("memory_limit").map(String::as_str), Some("512M"));
        assert_eq!(
            ini.get("upload_max_filesize").map(String::as_str),
            Some("64M")
        );
        assert_eq!(
            ini.get("max_execution_time").map(String::as_str),
            Some("60")
        );
        assert_eq!(ini.get("display_errors").map(String::as_str), Some("off"));

        // Symfony / Drupal `internal` root front-controller and PATH_INFO patterns beat internal helpers and subdirectory PHP blocks,
        // and PHP_VALUE inside an exact non-root helper does not leak into site.php_values.
        let symfony_conf = "server {
            listen 8080;
            server_name symfony.example;
            root /srv/symfony/public;
            location = /_sub_front_controller {
                internal;
                fastcgi_pass unix:/run/php/sub-fpm.sock;
                fastcgi_param PHP_VALUE \"memory_limit=64M;\";
            }
            location ~ ^/pma/(.+\\.php)$ {
                fastcgi_pass unix:/run/php/pma.sock;
            }
            location ~ blog/.*\\.php$ {
                fastcgi_pass unix:/run/php/blog.sock;
            }
            location ~ ^/index\\.php(/|$) {
                fastcgi_pass 127.0.0.1:19008;
                internal;
            }
        }";
        let sf_hosts = web_config::nginx(symfony_conf, &plain);
        assert_eq!(
            socket(sf_hosts[0].block()).as_deref(),
            Some("127.0.0.1:19008")
        );
        let sf_web = Web {
            apache: false,
            files: vec![(
                "/etc/nginx/sites-enabled/sf.conf".to_owned(),
                symfony_conf.to_owned(),
            )],
            run: Vec::new(),
            module: None,
        };
        let sf_blocks = server.blocks(&sf_web, &mut BTreeSet::new(), &mut Vec::new());
        let sf_ini: BTreeMap<_, _> = sf_blocks[0].site.php_values.iter().cloned().collect();
        assert_eq!(sf_ini.get("memory_limit").map(String::as_str), Some("256M"));
    }
}
