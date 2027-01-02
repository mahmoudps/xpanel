//! A server with Virtualmin. Virtualmin sets up Apache or nginx, Postfix, BIND and the databases as
//! an administrator would, and keeps a file of settings for each virtual server. [`super::generic`]
//! asks the services; [`RECORDS`] adds what the files and the mail server's tables say. An account
//! is a top-level virtual server with its sub-servers and aliases, which one Linux user owns. Read
//! against the source of Virtualmin 8.3, and tried on an installation of 8.3.0 with Apache on Debian 12.

use super::formats::{home_rel, join, php_of};
use super::generic::{Account, Redirect, Server};
use super::recorded::{Limits, Mailbox, Named, Recorded};
use super::web_config::{Directive, Site};
use super::*;

/// Prints the rows this module reads, before the answer of [`super::generic::FACTS`].
pub(crate) const RECORDS: &str = concat!(
    include_str!("../cpanel_fetch/database_login.sh"),
    include_str!("virtualmin.sh")
);

/// The names Virtualmin gives each server beside its own: for its webmail, for itself and for the
/// settings of mail programs.
const OWN_NAMES: [&str; 5] = [
    "mail.",
    "webmail.",
    "admin.",
    "autoconfig.",
    "autodiscover.",
];

type Settings<'a> = BTreeMap<&'a str, &'a str>;

struct Login<'a> {
    name: &'a str,
    uid: &'a str,
    gid: &'a str,
    /// Its home, with every link followed.
    home: &'a str,
    shell: &'a str,
    hash: &'a str,
}

/// Where the mail server takes a message to one address.
enum Place {
    /// The mailbox of a login.
    Box(String),
    To(String),
    /// An automatic answer, by its file.
    Reply(String),
    Program,
}

#[derive(Default)]
struct Records<'a> {
    /// The settings of each virtual server, by its number.
    domains: BTreeMap<&'a str, Settings<'a>>,
    plans: Settings<'a>,
    module: Settings<'a>,
    logins: Vec<Login<'a>>,
    tasks: Vec<(&'a str, u64)>,
    filtered: BTreeSet<&'a str>,
    /// The space each user number may take, in blocks of 1024 bytes.
    space: BTreeMap<&'a str, u64>,
    /// The folder of the mail below the home of each login; None where it lies elsewhere.
    store: Option<String>,
    addresses: Vec<(String, &'a str)>,
    aliases: BTreeMap<String, &'a str>,
    unread_tables: Vec<String>,
    zones: Settings<'a>,
    /// The folders for programs that hold one of the customer's.
    programs: BTreeSet<&'a str>,
    ftp: bool,
}

fn domain_name(record: &Settings<'_>) -> String {
    let name = record.get("dom").map_or("", |d| d.trim()).to_lowercase();
    idna::domain_to_ascii(&name).unwrap_or(name)
}

fn set<'a>(record: &Settings<'a>, key: &str) -> &'a str {
    record.get(key).map_or("", |v| v.trim())
}

fn on(record: &Settings<'_>, key: &str) -> bool {
    !matches!(set(record, key), "" | "0")
}

/// Whether the site of a server is switched off. `disabled` lists the features that are: one
/// without its name server or its mail alone still shows its site.
fn is_off(record: &Settings<'_>) -> bool {
    let has_site = on(record, "web") || on(record, "virtualmin-nginx");
    let mut all = set(record, "disabled").split(',').map(str::trim);
    match has_site {
        true => all.any(|f| matches!(f, "web" | "virtualmin-nginx" | "1")),
        false => on(record, "disabled"),
    }
}

/// Whether a line of a crontab names a time and a command.
fn is_task(line: &str) -> bool {
    let time = |w: &str| w.starts_with(|c: char| c.is_ascii_digit() || c == '*');
    let mut words = line.split_whitespace();
    (0..5).all(|_| words.next().is_some_and(time)) && words.next().is_some()
}

/// The stored password of a login. One that is switched off alone stays so; those of a whole account
/// that is off arrive as they were before, since the account itself is off here.
fn password_of(login: &Login<'_>, suspended: bool) -> String {
    match suspended {
        true => login.hash.trim_start_matches('!').to_owned(),
        false => login.hash.to_owned(),
    }
}

/// The folder a mail server's setting names below a home: `Maildir/`, `maildir:~/Maildir:INDEX=…`.
fn maildir(postfix: &str, dovecot: &str) -> Option<String> {
    let folder = match postfix.strip_suffix('/') {
        Some(folder) => folder,
        None if postfix.is_empty() => {
            let at = dovecot.strip_prefix("maildir:")?.split(':').next()?;
            at.strip_prefix("~/").or_else(|| at.strip_prefix("%h/"))?
        }
        None => return None,
    };
    let folder = folder.trim_matches('/');
    let plain = !folder.is_empty() && !folder.contains(['%', '$']) && !folder.contains("..");
    plain.then(|| folder.to_owned())
}

/// The parts of the right side of a table of addresses, by the commas outside its quotes.
fn parts(text: &str) -> Vec<String> {
    let mut quoted = false;
    let ends = |c: char| {
        quoted ^= c == '"';
        c == ',' && !quoted
    };
    let all = text
        .split(ends)
        .map(|p| p.replace('"', "").trim().to_owned());
    all.filter(|p| !p.is_empty()).collect()
}

impl<'a> Records<'a> {
    fn of(server: &'a Server) -> Self {
        let mut r = Self::default();
        for row in &server.records {
            let words: Vec<&str> = row.iter().map(String::as_str).collect();
            match words.as_slice() {
                ["domain", id, key, value, ..] => {
                    r.domains.entry(id).or_default().insert(key, value);
                }
                ["plan", id, "name", name, ..] => _ = r.plans.insert(id, name),
                ["module", _, key, value, ..] => _ = r.module.insert(key, value),
                ["login", name, uid, gid, _, home, shell, hash] => r.logins.push(Login {
                    name,
                    uid,
                    gid,
                    home,
                    shell,
                    hash,
                }),
                ["tasks", name, tasks] => r.tasks.push((*name, tasks.parse().unwrap_or(1))),
                ["filters", name] => _ = r.filtered.insert(name),
                ["space", uid, blocks] => _ = r.space.insert(uid, blocks.parse().unwrap_or(0)),
                ["store", postfix, dovecot] => r.store = maildir(postfix, dovecot),
                ["virtual", address, to] => r.addresses.push((address.to_ascii_lowercase(), *to)),
                ["alias", name, to] => _ = r.aliases.insert(name.to_ascii_lowercase(), to),
                ["table", table] => r.unread_tables.push((*table).to_owned()),
                ["zone", zone, file] => _ = r.zones.insert(zone, file),
                ["programs", folder] => _ = r.programs.insert(folder),
                ["ftp", ..] => r.ftp = true,
                _ => {}
            }
        }
        r
    }

    /// The top-level server that owns server `id`.
    fn top(&self, id: &'a str) -> &'a str {
        let mut at = id;
        for _ in 0..8 {
            let Some(record) = self.domains.get(at) else {
                break;
            };
            match (set(record, "parent"), set(record, "alias")) {
                ("", "") => break,
                ("", target) => at = target,
                (parent, _) => at = parent,
            }
        }
        at
    }

    /// Where the mail of one address goes. `logins` are those of the account.
    fn places(&self, to: &str, logins: &BTreeSet<&str>, depth: usize) -> Vec<Place> {
        let mut out = Vec::new();
        for part in parts(to) {
            let own = part.starts_with('\\') && !part.starts_with("\\@");
            let name = part.trim_start_matches('\\').replace("\\@", "@");
            let further = self.aliases.get(&name.to_ascii_lowercase());
            if let Some(program) = part.strip_prefix('|') {
                let mut words = program.split_whitespace();
                let is_reply = words.next().is_some_and(|p| p.ends_with("/autoreply.pl"));
                out.push(match words.next().filter(|_| is_reply) {
                    Some(file) => Place::Reply(file.to_owned()),
                    None => Place::Program,
                });
            } else if part == "BOUNCE" || part.starts_with("BOUNCE ") {
                // Mail to an address nobody has is refused here as well.
            } else if part.starts_with(":include:") {
                out.push(Place::Program);
            } else if let Some(further) = further.filter(|_| !own && depth < 8) {
                out.extend(self.places(further, logins, depth + 1));
            } else if logins.contains(name.as_str()) {
                out.push(Place::Box(name));
            } else {
                out.push(Place::To(name));
            }
        }
        out
    }

    /// The mail of the domains of `family`, whose logins are `logins`, in `recorded`; gives the
    /// logins that have a mailbox.
    fn mail(
        &self,
        user: &super::generic::User,
        family: &[&Settings<'a>],
        logins: &[&Login<'a>],
        recorded: &mut Recorded,
        files: &mut Vec<(String, String)>,
    ) -> BTreeSet<String> {
        let taken: BTreeSet<String> = family
            .iter()
            .filter(|d| on(d, "mail"))
            .map(|d| domain_name(d))
            .collect();
        let names: BTreeSet<&str> = logins.iter().map(|l| l.name).collect();
        let mut rows: Vec<(String, Place)> = Vec::new();
        for (address, to) in &self.addresses {
            let domain = address.split_once('@').map_or("", |(_, d)| d);
            if taken.contains(domain) {
                let places = self.places(to, &names, 0);
                rows.extend(places.into_iter().map(|p| (address.clone(), p)));
            }
        }
        // `@alias.example  @shop.example`: every address of one domain is the same one of another.
        let mut whole = Vec::new();
        rows.retain(|(address, place)| match place {
            Place::To(to) => match (address.strip_prefix('@'), to.split_once('@')) {
                (Some(alias), Some(("" | "%1", target))) => {
                    whole.push((alias.to_owned(), target.to_ascii_lowercase()));
                    false
                }
                _ => true,
            },
            _ => true,
        });
        // The first address of a login is its mailbox: the one with its own name before the others,
        // and before the copies Virtualmin writes for each alias of the domain.
        let aliases: BTreeSet<String> = family
            .iter()
            .filter(|d| on(d, "alias"))
            .map(|d| domain_name(d))
            .collect();
        let is_copy = |a: &str| a.split_once('@').is_some_and(|(_, d)| aliases.contains(d));
        let mut boxes: BTreeMap<String, String> = BTreeMap::new();
        for login in logins {
            let is_box = |p: &Place| matches!(p, Place::Box(l) if l == login.name);
            let of_login = || rows.iter().filter(|(_, p)| is_box(p)).map(|(a, _)| a);
            let own_name = |a: &str| {
                let local = a.split('@').next().unwrap_or_default();
                let rest = login.name.to_ascii_lowercase();
                let rest = rest.strip_prefix(local).map(str::to_owned);
                rest.is_some_and(|r| r.is_empty() || r.starts_with(['.', '-', '_', '@', '%']))
            };
            let first = of_login()
                .filter(|a| !a.starts_with('@'))
                .min_by_key(|a| (is_copy(a), !own_name(a), (*a).clone()));
            // A login that only gets the mail to unknown addresses still needs an address.
            let address = first.cloned().or_else(|| {
                let every = of_login().next()?;
                Some(format!("{}{every}", login.name.split('@').next()?).to_ascii_lowercase())
            });
            let Some(address) = address else {
                continue;
            };
            let home = home_rel(login.home, &user.real);
            let owner = login.name == user.name;
            let open = !owner && self.ftp && login.shell != self.no_login();
            recorded.mailboxes.push(Mailbox {
                address: address.clone(),
                login: login.name.to_owned(),
                folder: home
                    .as_deref()
                    .zip(self.store.as_deref())
                    .map(|(h, f)| join(h, f)),
                password: password_of(login, recorded.suspended),
                quota: match owner {
                    true => 0,
                    false => self.space.get(login.uid).map_or(0, |blocks| blocks * 1024),
                },
                ftp: home.filter(|_| open),
            });
            if self.filtered.contains(login.name) {
                recorded.filtered.push(address.clone());
            }
            boxes.insert(login.name.to_owned(), address);
        }
        for (alias, target) in whole {
            let to_target = rows.iter().filter_map(|(address, place)| {
                let (local, domain) = address.split_once('@')?;
                (domain == target).then_some((local, address, place))
            });
            let mut same = BTreeSet::new();
            for (local, address, place) in to_target {
                let to = match (local, place) {
                    ("", Place::To(to)) => to.clone(),
                    ("", Place::Box(login)) => boxes.get(login).cloned().unwrap_or_default(),
                    ("", _) => continue,
                    _ => address.clone(),
                };
                same.insert((format!("{local}@{alias}"), to));
            }
            recorded.forwardings.extend(same);
        }
        for (address, place) in rows {
            match place {
                Place::Box(login) => {
                    if let Some(to) = boxes.get(&login) {
                        recorded.forwardings.push((address, to.clone()));
                    }
                }
                Place::To(to) => recorded.forwardings.push((address, to)),
                Place::Reply(file) => {
                    // The owner of the domain writes this path: one outside the home is not read.
                    let rel = home_rel(&file, &user.home).or_else(|| home_rel(&file, &user.real));
                    let file = rel.map_or(String::new(), |rel| format!("{}/{rel}", user.real));
                    if !file.is_empty() {
                        files.push(("record".to_owned(), file.clone()));
                    }
                    recorded.replies.push((address, file));
                }
                Place::Program => recorded.unsafe_forwards.push(address),
            }
        }
        recorded.mail = Some(taken.into_iter().collect());
        boxes.into_keys().collect()
    }

    /// The shell of a login that only reads its mail.
    fn no_login(&self) -> &str {
        self.module.get("shell").copied().unwrap_or("/dev/null")
    }

    fn limits(&self, top: &Settings<'a>) -> Limits {
        let blocks = set(top, "quota").parse::<u64>().unwrap_or(0);
        let bytes = set(top, "bw_limit").parse::<u64>().unwrap_or(0);
        let plan = self.plans.get(set(top, "plan"));
        let contact = ["emailto", "email"].map(|key| set(top, key));
        let mut limits = Limits {
            contact: contact
                .iter()
                .find(|c| !c.is_empty())
                .map(|c| (*c).to_owned()),
            plan: plan.map(|p| p.trim().to_owned()),
            disk_mb: Some(mb_of(blocks * 1024)),
            bandwidth_mb: Some(mb_of(bytes)),
            ..Limits::default()
        };
        if let Some(plan) = plan {
            limits
                .said
                .push(("plan".to_owned(), (*plan).to_owned(), None));
        }
        for (key, here) in [
            ("quota", Some("diskMb")),
            ("uquota", None),
            ("bw_limit", Some("bandwidthMbMonth")),
            ("mailboxlimit", Some("mailboxes")),
            ("aliaslimit", Some("forwarders")),
            ("dbslimit", Some("databases")),
            ("domslimit", None),
            ("aliasdomslimit", Some("aliasDomains")),
            ("realdomslimit", Some("addonDomains")),
        ] {
            let Some(value) = top.get(key).map(|v| v.trim()) else {
                continue;
            };
            if !value.is_empty() {
                let here = here.map(str::to_owned);
                limits.said.push((key.to_owned(), value.to_owned(), here));
            }
            // An empty number of these is no limit.
            let counted = matches!(key, "mailboxlimit" | "aliaslimit" | "dbslimit");
            if let Some(cap) = here.filter(|_| counted) {
                let value = if value.is_empty() { "unlimited" } else { value };
                if let Some(value) = limit_of(Some(value)) {
                    limits.caps.insert(cap.to_owned(), value);
                }
            }
        }
        limits
    }

    /// The account of the top-level server `id`; None where the system has no such user.
    fn account(
        &self,
        server: &Server,
        id: &'a str,
        found: &mut Vec<Site>,
        redirects: &mut Vec<Redirect>,
    ) -> Option<Account> {
        let top = self.domains.get(id)?;
        let mut family: Vec<&Settings<'a>> = self
            .domains
            .iter()
            .filter(|(other, _)| **other != id && self.top(other) == id)
            .map(|(_, d)| d)
            .collect();
        // A site comes before the aliases that show it.
        family.sort_by_cached_key(|d| (on(d, "alias"), domain_name(d)));
        family.insert(0, top);
        let sites = || family.iter().filter(|d| !on(d, "alias"));
        let user = server.users.iter().find(|u| u.name == set(top, "user"))?;

        let suspended = sites().all(|d| is_off(d));
        let mut recorded = Recorded {
            panel: "virtualmin".to_owned(),
            suspended,
            off: sites()
                .filter(|d| is_off(d))
                .map(|d| domain_name(d))
                .collect(),
            limits: Some(self.limits(top)),
            unread_tables: self.unread_tables.clone(),
            own_ftp: self.ftp,
            ..Recorded::default()
        };
        let mut files = Vec::new();
        let logins: Vec<&Login<'a>> = self
            .logins
            .iter()
            .filter(|l| [set(top, "gid"), set(top, "ugid")].contains(&l.gid))
            .collect();
        let with_mail = self.mail(user, &family, &logins, &mut recorded, &mut files);

        let mut zones = Vec::new();
        for d in family.iter().filter(|d| on(d, "dns")) {
            let name = domain_name(d);
            // A server below another can have its records in the zone of that one.
            if !set(d, "dns_subof").is_empty() {
                continue;
            }
            let off = format!("{name}.disabled");
            let file = self
                .zones
                .get(name.as_str())
                .or_else(|| self.zones.get(off.as_str()));
            match file {
                Some(file) => {
                    files.push(("record".to_owned(), (*file).to_owned()));
                    zones.push((name, (*file).to_owned()));
                }
                None => recorded.zones_elsewhere.push(name),
            }
        }
        recorded.zones = Some(zones);

        let names: Vec<Named> = family
            .iter()
            .map(|d| {
                let php = [set(d, "php_fpm_version"), set(d, "php_version")];
                let folder = set(d, "public_html_dir");
                Named {
                    name: domain_name(d),
                    root: match set(d, "public_html_path") {
                        "" if !folder.is_empty() => format!("{}/{folder}", set(d, "home")),
                        path => path.to_owned(),
                    },
                    php: (php.into_iter()).find_map(|version| php_of(&format!("php{version}"))),
                    site: on(d, "web") || on(d, "virtualmin-nginx"),
                    alias_of: self.domains.get(set(d, "alias")).map(domain_name),
                }
            })
            .collect();
        let (mut listed, mut elsewhere, mut postgresql) = (Vec::new(), Vec::new(), Vec::new());
        for d in &family {
            let module = set(d, "mysql_module");
            for db in set(d, "db_mysql")
                .split_whitespace()
                .filter(|_| on(d, "mysql"))
            {
                match module {
                    "" | "mysql" => listed.push(db.to_owned()),
                    other => elsewhere.push(format!("{db} on {other}")),
                }
            }
            let all = set(d, "db_postgres").split_whitespace();
            postgresql.extend(all.filter(|_| on(d, "postgres")).map(str::to_owned));
        }
        let unread = server.postgresql.iter().any(|db| db == "*");
        let has = |db: &String| unread || server.postgresql.contains(db);
        let (postgresql, gone): (Vec<_>, Vec<_>) = postgresql.into_iter().partition(has);
        recorded.gone = gone;
        for (login, tasks) in &self.tasks {
            if *login != user.name && logins.iter().any(|l| l.name == *login) {
                recorded.tasks.push(((*login).to_owned(), *tasks));
            }
        }

        let mut account =
            server.recorded(&user.name, &names, &listed, found, redirects, recorded)?;
        account.postgresql = postgresql;
        account.remote_databases.extend(elsewhere);
        for d in &family {
            let named = ("cert".to_owned(), set(d, "ssl_cert").to_owned());
            let chain = set(d, "ssl_chain");
            if chain.starts_with('/') && account.files.contains(&named) {
                files.push(("record".to_owned(), chain.to_owned()));
                if let Some(r) = &mut account.recorded {
                    r.chains.push((named.1, chain.to_owned()));
                }
            }
        }
        for file in files {
            if !account.files.contains(&file) {
                account.files.push(file);
            }
        }
        for l in &logins {
            let is_open = self.ftp && l.shell != self.no_login();
            if is_open && l.name != user.name && !with_mail.contains(l.name) {
                let password = password_of(l, suspended);
                let login = [l.name.to_owned(), l.home.to_owned(), password];
                account.ftp_logins.push(login);
            }
        }
        // What the panel puts in place of the passwords and the tasks of a server it switches off.
        if is_off(top) {
            let old = set(top, "disabled_oldpass");
            if old.starts_with('$') {
                account.shadow = Some(old.to_owned());
            }
            let old = set(top, "disabled_oldmysql");
            let logins = account.auth.get_mut(set(top, "mysql_user"));
            let logins = logins.and_then(Value::as_object_mut);
            for login in logins.into_iter().flat_map(|l| l.values_mut()) {
                if old.starts_with(['*', '$']) {
                    login["pass_hash"] = json!(old);
                }
            }
        }
        if suspended {
            let shut = account.shadow.take();
            account.shadow = shut.map(|hash| hash.trim_start_matches('!').to_owned());
            let lines = account.cron.lines().map(|line| {
                let task = line.trim_end().strip_suffix("# VIRTUALMIN DISABLE");
                task.map_or(line, |task| task.trim_end().trim_start_matches(['#', ' ']))
            });
            account.cron = lines.map(|l| format!("{l}\n")).collect();
        } else if let Some(r) = &mut account.recorded {
            // Webmin switches a task off with a mark at the start of its line.
            let off = account.cron.lines().filter_map(|l| l.strip_prefix('#'));
            r.stopped = off.filter(|l| is_task(l)).map(str::to_owned).collect();
        }
        Some(account)
    }
}

/// The accounts, and the name of each site and server that becomes none.
pub(super) fn accounts(
    server: &Server,
    mut found: Vec<Site>,
    mut redirects: Vec<Redirect>,
) -> (Vec<Account>, Vec<String>) {
    let records = Records::of(server);
    let (mut accounts, mut left) = (Vec::new(), Vec::new());
    for (id, record) in &records.domains {
        let top = records.top(id);
        if !records.domains.contains_key(top) {
            left.push(format!("{} (no record {top})", domain_name(record)));
        }
        if top != *id {
            continue;
        }
        match records.account(server, id, &mut found, &mut redirects) {
            Some(account) => accounts.push(account),
            None => left.push(format!("{} ({})", domain_name(record), set(record, "user"))),
        }
    }
    left.extend(server.unrecorded(&mut accounts, found));
    left.extend(redirects.iter().map(|r| format!("{} ({})", r.name, r.to)));
    (accounts, left)
}

/// Takes out of the web server's configuration what Virtualmin writes for itself: the names and
/// redirects of its own pages, the settings of mail programs, the page of a server it switched off,
/// and the lines that leave PHP to another program.
pub(super) fn without_own(server: &Server, all: &mut Vec<Directive>) {
    let records = Records::of(server);
    let names: BTreeMap<String, bool> = records
        .domains
        .values()
        .map(|d| (domain_name(d), is_off(d)))
        .collect();
    clean(&names, &records.programs, false, all);
}

fn clean(
    names: &BTreeMap<String, bool>,
    programs: &BTreeSet<&str>,
    off: bool,
    all: &mut Vec<Directive>,
) {
    let own_name = |name: &str| {
        let name = name.split(':').next().unwrap_or(name).to_lowercase();
        let of = OWN_NAMES.iter().find_map(|own| name.strip_prefix(own));
        !names.contains_key(&name) && of.is_some_and(|d| names.contains_key(d))
    };
    let named = |d: &Directive| matches!(d.name.as_str(), "servername" | "serveralias");
    let mut here = all.iter().filter(|d| named(d)).flat_map(|d| &d.args);
    let off = off || here.any(|name| names.get(&name.to_lowercase()) == Some(&true));
    // The conditions before a rule go with it.
    let mut dropped = false;
    all.retain_mut(|d| {
        let first = d.args.first().map_or("", String::as_str);
        let last = d.args.last().map_or("", String::as_str);
        let own = match d.name.as_str() {
            "rewritecond" => {
                let host = d.args.get(1).map_or("", |a| a.trim_start_matches('='));
                dropped = dropped || first == "%{HTTP_HOST}" && own_name(host);
                dropped
            }
            "rewriterule" => std::mem::take(&mut dropped),
            "if" => d
                .args
                .iter()
                .any(|a| own_name(a.trim_matches(['(', ')', '"']))),
            "proxypass" => first.starts_with("/.well-known") && last == "!",
            "aliasmatch" => last.ends_with("/disabled_by_virtualmin.html"),
            "redirectmatch" => off && first == "^/.*$",
            "php_value" | "php_admin_value" | "php_flag" | "php_admin_flag" => first == "engine",
            "scriptalias" => {
                let folder = last.trim_end_matches('/');
                folder.ends_with("/cgi-bin") && !programs.contains(folder)
            }
            "sethandler" => first.starts_with("proxy:unix:/var/fcgiwrap/"),
            "removehandler" | "ipccommtimeout" | "proxyfcgibackendtype" => true,
            _ => last.ends_with("/autoconfig.cgi"),
        };
        if matches!(
            d.name.as_str(),
            "servername" | "serveralias" | "server_name"
        ) {
            d.args.retain(|name| !own_name(name));
        }
        if let Some(inner) = &mut d.inner {
            clean(names, programs, off, inner);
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

    /// The programs Virtualmin's records are read with, for the server of `server.txt`.
    pub(crate) const PROGRAMS: &str = r##"
ps() { case $* in *-U*) cat "$ROOT/etc/running" ;; *pid=*) printf '%s\n' '4194304 mysqld' ;; *) echo proftpd ;; esac; }
postconf() {
    case $2 in
    home_mailbox) echo Maildir/ ;;
    virtual_alias_maps) echo 'hash:/etc/postfix/virtual, ldap:/etc/postfix/people.cf' ;;
    alias_maps) echo hash:/etc/aliases ;;
    esac
}
doveconf() { echo 'maildir:~/Maildir'; }
named-checkconf() { [ "$*" = '-p /etc/bind/named.conf' ] && cat "$ROOT/etc/named.txt"; }
repquota() { printf '%s\n' '*** Report' '#1001 -- 900 2097152 2097152 5 0 0' '#2001 -- 10 512000 1024000 1 0 0'; }
"##;

    pub(crate) const ANSWERS: [(&str, &str); 7] = [
        ("@@socket", "/run/db.sock\t3306"),
        (
            "SCHEMA_NAME NOT IN",
            "schema\tshop_live\t500\nschema\told_db\t7\nschema\tstray\t1",
        ),
        (
            "mysql.db",
            "grant\tshop\tlocalhost\tshop_live\ngrant\tdata@shop.example\tlocalhost\tshop_live\ngrant\told\tlocalhost\told_db\ngrant\troot\tlocalhost\t*",
        ),
        (
            "Password, authentication_string",
            "shop\tlocalhost\tmysql_native_password\t*1EAED51A37F16DA5EB9B10D880CE2E8327A885E8\ndata@shop.example\tlocalhost\tmysql_native_password\t*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19\nold\tlocalhost\tmysql_native_password\t*0000000000000000000000000000000000000000",
        ),
        (
            "'shop'@'localhost'",
            "GRANT USAGE ON *.* TO `shop`@`localhost`\nGRANT ALL PRIVILEGES ON `shop\\_live`.* TO `shop`@`localhost`",
        ),
        (
            "'data@shop.example'@'localhost'",
            "GRANT SELECT ON `shop\\_live`.* TO `data@shop.example`@`localhost`",
        ),
        (
            "'old'@'localhost'",
            "GRANT ALL PRIVILEGES ON `old_db`.* TO `old`@`localhost`",
        ),
    ];

    pub(crate) fn server() -> TestDir {
        server_of(include_str!("virtualmin/server.txt"))
    }

    fn names(list: &Value, key: &str) -> Vec<String> {
        let all = list.as_array().unwrap().iter();
        all.map(|x| x[key].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn the_records_of_virtualmin_name_the_accounts_and_no_plain_password_is_read() {
        let dir = server();
        let said = recorded_facts("virtualmin", &dir, "list", &ANSWERS, PROGRAMS);
        assert!(!said.contains("-word") && !said.contains("$6$"), "{said}");
        let server = Server::parse(&said).unwrap();
        let (accounts, left) = server.accounts(false);
        let found: Vec<Value> = accounts
            .iter()
            .map(|a| {
                let sites = a.sites.iter().map(|s| json!([s.names, s.root, s.php]));
                json!([
                    a.name,
                    a.domain,
                    a.real,
                    a.plan(),
                    a.is_suspended(),
                    a.databases,
                    a.loose_databases,
                    sites.collect::<Vec<_>>()
                ])
            })
            .collect();
        assert_eq!(
            json!(found),
            json!([
                [
                    "shop",
                    "shop.example",
                    "/home/shop",
                    "Business",
                    false,
                    ["shop_live"],
                    ["stray"],
                    [
                        [
                            [
                                "shop.example",
                                "www.shop.example",
                                "shop.example.net",
                                "www.shop.example.net",
                                "a-shop.example"
                            ],
                            "public_html",
                            "8.2"
                        ],
                        [
                            ["blog.example", "www.blog.example"],
                            "domains/blog.example/public_html",
                            "7.4"
                        ],
                        [
                            ["kaffee.example"],
                            "domains/kaffee.example/\u{f6}ffentlich/web",
                            null
                        ],
                        [["post.example"], "post.example", null],
                    ]
                ],
                [
                    "old",
                    "old.example",
                    "/srv/moved/old",
                    null,
                    true,
                    ["old_db"],
                    ["stray"],
                    [[["old.example"], "public_html", null],]
                ],
            ])
        );
        assert_eq!(
            left,
            ["ghost.example (ghost)", "stray.example (/srv/stray)"]
        );

        // An answer that stops within the records is no answer.
        let cut = said.replace("record\tend", "record\tcut");
        assert!(Server::parse(&cut).is_err());
    }

    #[test]
    fn an_account_of_virtualmin_arrives_with_its_servers_its_mail_and_its_zones() {
        let dir = server();
        let said = recorded_facts("virtualmin", &dir, "whole", &ANSWERS, PROGRAMS);
        assert!(!said.contains("-word"));
        let server = Server::parse(&said).unwrap();
        let (read, files) = moved(&dir, &server.account("shop").unwrap());
        let plan = &read.plan;
        assert_eq!(plan["format"], "virtualmin");
        let account = &plan["account"];
        assert_eq!(
            [&account["contactEmail"], &account["suspended"]],
            [&json!("owner@shop.example"), &json!(false)]
        );
        let domains = plan["domains"].as_array().unwrap().iter();
        let domains: Vec<Value> = domains
            .map(|d| {
                json!([
                    d["name"],
                    d["kind"],
                    d["docRoot"],
                    d["phpVersion"],
                    d["suspended"],
                    d["withoutSite"]
                ])
            })
            .collect();
        assert_eq!(
            json!(domains),
            json!([
                [
                    "shop.example",
                    "primary",
                    "public_html",
                    "8.2",
                    false,
                    false
                ],
                [
                    "shop.example.net",
                    "alias",
                    "public_html",
                    null,
                    false,
                    false
                ],
                ["a-shop.example", "alias", "public_html", null, false, false],
                [
                    "blog.example",
                    "addon",
                    "domains/blog.example/public_html",
                    "7.4",
                    false,
                    false
                ],
                // No site here is served from a folder of that name, which a warning says.
                [
                    "kaffee.example",
                    "addon",
                    "kaffee.example",
                    null,
                    true,
                    false
                ],
                ["post.example", "addon", "post.example", null, false, true],
            ])
        );
        assert_eq!(
            names(&plan["mailboxes"], "address"),
            [
                "sue@blog.example",
                "shop@shop.example",
                "bob@shop.example",
                "far@shop.example"
            ]
        );
        let bob = &plan["mailboxes"][2];
        assert_eq!(
            [
                &bob["quotaMb"],
                &bob["hasMaildir"],
                &bob["passwordResetRequired"]
            ],
            [&json!(1000), &json!(true), &json!(false)]
        );
        for file in [
            "mail/shop.example/bob/cur/1",
            "mail/shop.example/shop/cur/1",
            "mail/blog.example/sue/cur/1",
            "public_html/index.php",
        ] {
            assert!(files.contains_key(file), "{file} in {:?}", files.keys());
        }
        let mail = plan["mail"].as_array().unwrap().iter();
        let shop = mail
            .clone()
            .find(|m| m["domain"] == "shop.example")
            .unwrap();
        let text = shop.to_string();
        for to in [
            "else@other.test",
            "bob@shop.example",
            "robert",
            "info",
            "help",
            "first@other.test",
        ] {
            assert!(text.contains(to), "{to} in {text}");
        }
        let alias = mail.clone().find(|m| m["domain"] == "shop.example.net");
        assert!(alias.unwrap().to_string().contains("robert"));
        assert!(!plan.to_string().contains("third.example"));
        let reply = &plan["autoresponders"][0];
        assert_eq!(
            json!([reply["address"], reply["body"], reply["replyIntervalHours"]]),
            json!([
                "sales@shop.example",
                "We answer tomorrow.\nReply-Tracking: is no setting here.\n",
                2
            ])
        );
        assert_eq!(
            names(&plan["mailFilters"], "mailbox")[..1],
            ["bob@shop.example"]
        );
        assert_eq!(
            names(&plan["dnsZones"], "zone"),
            ["blog.example", "kaffee.example", "shop.example"]
        );
        assert!(!plan["dnsZones"].to_string().contains(".disabled"));
        assert_eq!(names(&plan["databases"], "sourceName"), ["shop_live"]);
        assert_eq!(
            names(&plan["dbUsers"], "name"),
            ["shop", "data@shop.example"]
        );
        assert_eq!(names(&plan["cronJobs"], "command").len(), 1);
        // One that was switched off there has no password here.
        let ftp = plan["ftpAccounts"].as_array().unwrap().iter();
        let ftp: Vec<Value> = ftp
            .map(|f| {
                json!([
                    f["login"],
                    f["passwordResetRequired"],
                    f["authString"].is_null()
                ])
            })
            .collect();
        assert_eq!(
            json!(ftp),
            json!([
                ["up.shop@shop.example", false, false],
                ["shut.shop@shop.example", true, true]
            ])
        );
        // A login with a folder of its own and no mailbox reaches it over FTP.
        assert_eq!(plan["ftpAccounts"][0]["ftpDir"], "public_html/up");
        let written = String::from_utf8(files["public_html/.htaccess"].clone()).unwrap();
        assert!(written.contains("former"), "{written}");
        let shop = plan["domains"].as_array().unwrap().iter();
        let shop = shop.clone().find(|d| d["name"] == "shop.example").unwrap();
        assert_eq!(shop["phpIni"], json!({ "memory_limit": "300M" }));
        for own in ["20000", "10000", "autoconfig", "engine", "well-known"] {
            assert!(!written.contains(own), "{own} in {written}");
        }
        let said = plan["warnings"].to_string().to_lowercase();
        assert!(said.contains("still wanted: 5 4 * * 1-5 /home/shop/bin/week\""));
        for own in ["scriptalias", "fcgiwrap", "proxyfcgi"] {
            assert!(!said.contains(own), "{own} in {said}");
        }
        let c = codes(plan);
        for code in [
            "autoresponder-not-imported",
            "cron-line-skipped",
            "database-skipped",
            "docroot-name",
            "filters-not-imported",
            "forwarder-skipped",
            "forwarder-unsafe",
            "mail-not-carried",
            "zone-skipped",
        ] {
            assert!(
                c.contains(&code.to_owned()),
                "{code} in {}",
                plan["warnings"]
            );
        }
    }

    #[test]
    fn a_server_virtualmin_switched_off_arrives_off_with_what_it_had_before() {
        let dir = server();
        let said = recorded_facts("virtualmin", &dir, "whole", &ANSWERS, PROGRAMS);
        let account = Server::parse(&said).unwrap().account("old").unwrap();
        let (read, files) = moved(&dir, &account);
        let plan = &read.plan;
        assert_eq!(plan["account"]["suspended"], true);
        assert_eq!(plan["account"]["passwordResetRequired"], false);
        assert_eq!(plan["domains"][0]["redirect"], Value::Null);
        assert_eq!(plan["mailboxes"][0]["address"], "pat@old.example");
        assert_eq!(plan["mailboxes"][0]["passwordResetRequired"], false);
        assert_eq!(
            plan["dbUsers"][0]["authString"],
            "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19"
        );
        let command = plan["cronJobs"][0]["command"].as_str().unwrap();
        assert!(command.ends_with("/bin/night"), "{command}");
        assert_eq!(plan["dnsZones"][0]["zone"], "old.example");
        assert!(files.contains_key("mail/old.example/pat/cur/1"));
    }

    #[test]
    fn a_file_of_mailboxes_is_no_folder_of_mail() {
        assert_eq!(maildir("Maildir/", "").as_deref(), Some("Maildir"));
        assert_eq!(
            maildir("", "maildir:~/mail/in:INDEX=/x").as_deref(),
            Some("mail/in")
        );
        assert_eq!(
            maildir("", "maildir:%h/Maildir").as_deref(),
            Some("Maildir")
        );
        for other in [
            ("mbox", ""),
            ("", "mbox:~/mail"),
            ("", "maildir:/var/mail/%u"),
            ("../x/", ""),
        ] {
            assert_eq!(maildir(other.0, other.1), None, "{other:?}");
        }
    }

    #[test]
    fn the_database_server_gets_the_password_the_panel_holds_by_the_environment_alone() {
        let dir = server();
        // Lets root in with the password only, and refuses one its arguments show. CloudPanel's root
        // signs in by the address alone.
        let client = r#"
mariadb() { case $* in *-word*) echo shown; return 1 ;; --protocol=$way*) ;; *) return 1 ;; esac; [ "${MYSQL_PWD:-}" = 'Root-word 1' ] && echo "let in"; }
clpctl() { printf '%s\n' '+-----------+-------------+' "| Host      | $host   |" '| User Name | root        |' '| Password  | Root-word 1 |' '| Port      | 3306        |'; }
"#;
        let sql = super::super::generic::FACTS
            .split("\nsql() {")
            .nth(1)
            .unwrap();
        let sql = sql.split("\n}\n").next().unwrap();
        for (panel, host) in [
            ("virtualmin", ""),
            ("cloudpanel", "127.0.0.1"),
            // The panel's active server is another machine: its password is not this one's.
            ("cloudpanel", "db.other.test"),
            ("linux", ""),
        ] {
            let way = match panel {
                "cloudpanel" => "tcp --host=127.0.0.1 --port=3306",
                _ => "socket",
            };
            let script = format!(
                "set -uo pipefail\nway='{way}' host={host}\n{client}\n{}\nclient=mariadb under=$1\nsql() {{{sql}\n}}\ndatabase_login {panel}\nsql 'SELECT 1'\nprintf '%s\\n' \"${{MYSQL_PWD:-none}}\"\n",
                include_str!("../cpanel_fetch/database_login.sh"),
            );
            let ran = std::process::Command::new("bash")
                .args(["-c", &script, "bash"])
                .arg(&*dir)
                .env_remove("MYSQL_PWD")
                .output()
                .unwrap();
            let let_in = match (panel, host) {
                ("virtualmin", _) | ("cloudpanel", "127.0.0.1") => "let in\n",
                _ => "",
            };
            assert_eq!(
                String::from_utf8_lossy(&ran.stdout),
                format!("{let_in}none\n"),
                "{panel} {host}: {ran:?}"
            );
        }
    }
}
