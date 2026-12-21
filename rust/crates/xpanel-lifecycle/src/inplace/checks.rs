//! The checks that decide whether a run stands (section 18.3, phases 3 to 5): each site, mailbox
//! and database probed before the cutover and again after it, what only the new server can
//! answer (its portals, certificates, grants, zones, mail servers), and the mapping report of
//! every account, read from what xPanel holds after the cutover.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::Result;
use crate::inplace::model::{
    Account, Check, CheckState, Host, Mapping, MappingState, Notice, Pass, Plan,
};
use crate::inplace::panels::stack;
use crate::inplace::panels::{
    db_client, list, mysql_program, panel_name, run_quiet, sql, text, unhex, xpanel_home,
};

/// Kinds probed before the cutover and compared after it.
const COMPARED: [&str; 6] = ["site", "mailbox", "database", "webmail", "dav", "backup"];

/// The largest Roundcube file of a mailbox that is opened.
const RCUBE_MAX_BYTES: u64 = 256 << 20;

/// xPanel's own sign-in to its database server, as its installer writes it.
const XPANEL_DB_SIGN_IN: &str = "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf";

pub(super) const XWHMAPI: &str = "/usr/local/bin/xwhmapi";
const XUAPI: &str = "/usr/local/bin/xuapi";

/// The portals and the port each answers on.
const PORTALS: [(u16, &str); 3] = [(2083, "xPanel"), (2087, "xWHM"), (2096, "xMail")];

/// The checks of one pass. Before the cutover: each site's answer, each mailbox's message count
/// and each database's tables and rows, as the old panel serves them. After it, and after
/// `cleanup`: the same as xPanel serves them, and what only xPanel answers.
pub fn probe(host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
    let addresses = server_addresses(host);
    let client = match pass {
        Pass::Before | Pass::BeforeAgain => db_client(host, plan.detection.panel),
        Pass::After | Pass::Final => vec![mysql_program(host), XPANEL_DB_SIGN_IN.to_owned()],
    };
    let contacts = Contacts::read(host, plan, &client, pass);
    let panel = panel_name(plan.detection.panel);
    let mut out: Vec<Check> = contacts
        .unread
        .iter()
        .map(|(store, why)| {
            check(
                "webmail",
                store,
                CheckState::NotProbed,
                true,
                None,
                None,
                Some(why.clone()),
            )
        })
        .collect();
    for a in &plan.inventory.accounts {
        let principals = match pass {
            Pass::Before | Pass::BeforeAgain => BTreeMap::new(),
            Pass::After | Pass::Final => principals_of(&account_service_users(host, a)),
        };
        for d in a.domains.iter().filter(|d| !d.name.starts_with("*.")) {
            out.push(answered(
                pass,
                "site",
                &d.name,
                true,
                site_answer(host, &addresses, &d.name),
            ));
        }
        for m in &a.mailboxes {
            let dir = match pass {
                Pass::Before | Pass::BeforeAgain => m.maildir.clone(),
                Pass::After | Pass::Final => xpanel_maildir(a, &m.address),
            };
            let count = count_messages(&host.path(&dir)).map(|n| format!("{n} messages"));
            out.push(answered(pass, "mailbox", &m.address, true, count));
            let was = contacts.total(&m.address);
            let n = match pass {
                Pass::Before | Pass::BeforeAgain => was,
                // No address book holds none of its contacts, which is all of them when it had none.
                Pass::After | Pass::Final => principals
                    .get(&m.address)
                    .and_then(|p| vcards(host, a, p))
                    .or(was.filter(|w| *w == 0)),
            };
            // A mailbox with no webmail contacts and no address book has nothing to compare.
            if was.is_some() || n.is_some_and(|n| n > 0) {
                let n = n.map(|n| format!("{n} contacts"));
                out.push(answered(pass, "webmail", &m.address, true, n));
            }
        }
        let carried: u64 = a
            .mailboxes
            .iter()
            .filter_map(|m| contacts.carried(&m.address))
            .sum();
        let dav = match pass {
            Pass::Before | Pass::BeforeAgain => dav_items(host, &a.home.join(".caldav"))
                .map(|(events, cards)| (events, cards + carried))
                .or((carried > 0).then_some((0, carried))),
            Pass::After | Pass::Final => {
                dav_items(host, &xpanel_home(a).join(".caldav/collection-root"))
            }
        };
        if let Some((events, cards)) = dav {
            let n = Some(format!("{events} events, {cards} cards"));
            out.push(answered(pass, "dav", &a.user, true, n));
        }
        if !a.backups.is_empty() {
            let found = a.backups.iter().filter(|b| match pass {
                Pass::Before | Pass::BeforeAgain => present(host, b),
                Pass::After | Pass::Final => backup_here(host, a, panel, b).is_some(),
            });
            out.push(answered(
                pass,
                "backup",
                &a.user,
                true,
                Some(format!("{} archives", found.count())),
            ));
        }
    }
    let wanted: Vec<(String, String)> = plan
        .inventory
        .accounts
        .iter()
        .flat_map(|a| a.databases.iter())
        .filter(|d| d.engine != "postgresql")
        .map(|d| {
            let here = match pass {
                Pass::Before | Pass::BeforeAgain => d.name.clone(),
                Pass::After | Pass::Final => {
                    d.xpanel_name.clone().unwrap_or_else(|| d.name.clone())
                }
            };
            (d.name.clone(), here)
        })
        .collect();
    let names: Vec<&str> = wanted.iter().map(|(_, here)| here.as_str()).collect();
    let counts = database_counts(host, &client, &names);
    for (source, here) in &wanted {
        out.push(answered(
            pass,
            "database",
            source,
            true,
            counts.get(here).cloned(),
        ));
    }
    if matches!(pass, Pass::After | Pass::Final) {
        out.extend(after_checks(host, plan, &addresses, &client));
    }
    Ok(out)
}

/// What only the new server answers.
fn after_checks(
    host: &dyn Host,
    plan: &Plan,
    addresses: &[String],
    client: &[String],
) -> Vec<Check> {
    let mut out = Vec::new();
    for (port, name) in PORTALS {
        out.push(portal(host, addresses, port, name));
    }
    let first = addresses
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let mut seen = BTreeSet::new();
    for a in &plan.inventory.accounts {
        for c in a
            .certificates
            .iter()
            .filter(|c| seen.insert(c.domain.clone()))
        {
            out.push(tls(host, &first, &c.domain));
        }
        for u in &a.database_users {
            let name = u.xpanel_name.as_deref().unwrap_or(&u.name);
            let grants = show_grants(host, client, name, &u.host);
            let missing: Vec<String> = u
                .grants
                .iter()
                .map(|g| database_here(a, &g.database))
                .filter(|db| {
                    !grants
                        .as_ref()
                        .is_some_and(|gs| gs.iter().any(|(on, _)| on == db))
                })
                .collect();
            let subject = format!("{}@{}", u.name, u.host);
            let (state, detail) = match (&grants, missing.is_empty()) {
                (None, _) => (
                    CheckState::Failed,
                    Some("the user is not on the database server".to_owned()),
                ),
                (Some(_), true) => (CheckState::Passed, None),
                (Some(_), false) => (
                    CheckState::Failed,
                    Some(format!("no grant on {}", missing.join(", "))),
                ),
            };
            let after = grants.map(|g| {
                g.iter()
                    .map(|(on, privs)| format!("{} on {on}", privs.join(", ")))
                    .collect::<Vec<_>>()
                    .join("; ")
            });
            out.push(check("grant", &subject, state, false, None, after, detail));
        }
        for z in &a.zones {
            let soa = run_quiet(host, &["dig", "+short", "SOA", z, &format!("@{first}")])
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_owned()
                })
                .filter(|s| !s.is_empty());
            let state = if soa.is_some() {
                CheckState::Passed
            } else {
                CheckState::Failed
            };
            out.push(check("dns", z, state, false, None, soa, None));
        }
        for m in &a.mailboxes {
            let found = run_quiet(host, &["doveadm", "user", &m.address]).is_some_and(|o| o.ok());
            let state = if found {
                CheckState::Passed
            } else {
                CheckState::Failed
            };
            let detail = (!found).then(|| "Dovecot does not find this mailbox".to_owned());
            out.push(check(
                "mail-user",
                &m.address,
                state,
                false,
                None,
                None,
                detail,
            ));
        }
    }
    if plan
        .inventory
        .accounts
        .iter()
        .any(|a| !a.mailboxes.is_empty())
    {
        out.push(banner(
            host,
            "smtp",
            &first,
            &format!("smtp://{first}:25/"),
            "< 220",
        ));
        out.push(banner(
            host,
            "imap",
            &first,
            &format!("imaps://{first}:993/"),
            "< * OK",
        ));
    }
    out
}

/// The before and after answers of each site, mailbox and database side by side, with every
/// check only the new server answers. What gave no answer before is `not-probed`, never passed;
/// what xPanel added and had no answer before is no difference.
pub fn compare(before: &[Check], after: &[Check]) -> Vec<Check> {
    let mut out = Vec::new();
    for b in before
        .iter()
        .filter(|c| COMPARED.contains(&c.kind.as_str()))
    {
        let a = after
            .iter()
            .find(|a| a.kind == b.kind && a.subject.eq_ignore_ascii_case(&b.subject));
        let now = a.and_then(|a| a.after.clone());
        let (state, detail) = match (&b.before, &now) {
            _ if b.state == CheckState::NotProbed => (
                CheckState::NotProbed,
                Some("the server before gave no answer to compare with".to_owned()),
            ),
            (Some(was), Some(is)) if was == is => (CheckState::Passed, None),
            (_, None) => (
                CheckState::Failed,
                Some("no answer after the cutover".to_owned()),
            ),
            (Some(was), Some(is)) => (CheckState::Failed, Some(format!("{was} before, {is} now"))),
            (None, Some(_)) => (CheckState::NotProbed, None),
        };
        out.push(Check {
            kind: b.kind.clone(),
            subject: b.subject.clone(),
            state,
            critical: b.critical,
            before: b.before.clone(),
            after: now,
            detail,
        });
    }
    out.extend(
        after
            .iter()
            .filter(|c| !COMPARED.contains(&c.kind.as_str()))
            .cloned(),
    );
    out
}

fn answered(
    pass: Pass,
    kind: &str,
    subject: &str,
    critical: bool,
    answer: Option<String>,
) -> Check {
    let state = match (pass, &answer) {
        (_, Some(_)) => CheckState::Passed,
        (Pass::Before, None) => CheckState::NotProbed,
        (_, None) => CheckState::Failed,
    };
    let (before, after) = match pass {
        Pass::Before => (answer, None),
        Pass::After | Pass::Final | Pass::BeforeAgain => (None, answer),
    };
    check(kind, subject, state, critical, before, after, None)
}

fn check(
    kind: &str,
    subject: &str,
    state: CheckState,
    critical: bool,
    before: Option<String>,
    after: Option<String>,
    detail: Option<String>,
) -> Check {
    Check {
        kind: kind.to_owned(),
        subject: subject.to_owned(),
        state,
        critical,
        before,
        after,
        detail,
    }
}

/// The server's own IPv4 addresses, then the loopback one.
fn server_addresses(host: &dyn Host) -> Vec<String> {
    let mut out: Vec<String> = run_quiet(host, &["hostname", "-I"])
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    out.push("127.0.0.1".to_owned());
    out.dedup();
    out
}

/// The status of `http://<domain>/` and the redirects before it, asked on each of the server's
/// addresses in turn: some web servers listen on the server's own address only.
fn site_answer(host: &dyn Host, addresses: &[String], domain: &str) -> Option<String> {
    for address in addresses {
        let (http, https) = (
            format!("{domain}:80:{address}"),
            format!("{domain}:443:{address}"),
        );
        let url = format!("http://{domain}/");
        let argv = [
            "curl",
            "-s",
            "-k",
            "-L",
            "--max-redirs",
            "3",
            "-o",
            "/dev/null",
            "--connect-timeout",
            "5",
            "-m",
            "20",
            "-w",
            "%{http_code} after %{num_redirects} redirects",
            "--resolve",
            &http,
            "--resolve",
            &https,
            &url,
        ];
        let answer = run_quiet(host, &argv)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        if !answer.is_empty() && !answer.starts_with("000") {
            return Some(answer);
        }
    }
    None
}

/// Message files below a Maildir: every file in a `cur` or `new` folder, in its folders too.
/// Links are not followed; None when the folder is not there.
pub(crate) fn count_messages(dir: &Path) -> Option<u64> {
    fn walk(dir: &Path, in_mail: bool, n: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                let name = e.file_name();
                walk(&e.path(), name == "cur" || name == "new", n);
            } else if t.is_file() && in_mail {
                *n += 1;
            }
        }
    }
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let mut n = 0;
    walk(dir, false, &mut n);
    Some(n)
}

fn present(host: &dyn Host, path: &Path) -> bool {
    std::fs::symlink_metadata(host.path(path)).is_ok()
}

/// The contacts each mailbox holds at the source, store by store: Roundcube's databases
/// (`<database>.contacts`), CyberPanel's `cyberpanel.wm_contacts`, a cPanel mailbox's own
/// `~/etc/<d>/<l>.rcube.db` and, before the cutover, its cPanel address book in `~/.caldav`.
/// The panel's databases stay until `cleanup`, so after the cutover these are still the source.
#[derive(Debug, Default)]
struct Contacts {
    stores: BTreeMap<String, Vec<(String, u64)>>,
    /// Stores that hold contacts this run cannot count per mailbox, with the reason.
    unread: Vec<(String, String)>,
}

impl Contacts {
    fn read(host: &dyn Host, plan: &Plan, client: &[String], pass: Pass) -> Self {
        let mut c = Self::default();
        let mut add = |address: String, store: String, n: u64| {
            c.stores
                .entry(address.to_ascii_lowercase())
                .or_default()
                .push((store, n));
        };
        for db in stack::WEBMAIL_DATABASES {
            let statement = format!(
                "SELECT HEX(u.username), COUNT(c.contact_id) FROM `{db}`.users u LEFT JOIN `{db}`.contacts c ON c.user_id = u.user_id AND c.del = 0 GROUP BY u.user_id, u.username"
            );
            for r in sql(host, client, &statement).unwrap_or_default() {
                let user = r.first().and_then(|h| unhex(h));
                let n = r.get(1).and_then(|n| n.parse::<u64>().ok());
                if let (Some(user), Some(n)) = (user, n) {
                    add(user, format!("{db}.contacts"), n);
                }
            }
        }
        let addresses: BTreeSet<String> = plan
            .inventory
            .accounts
            .iter()
            .flat_map(|a| a.mailboxes.iter().map(|m| m.address.to_ascii_lowercase()))
            .collect();
        match cyberpanel_contacts(host, client, &addresses) {
            Ok(found) => {
                for (address, n) in found {
                    add(address, "cyberpanel.wm_contacts".to_owned(), n);
                }
            }
            Err(why) => c.unread.push(("cyberpanel.wm_contacts".to_owned(), why)),
        }
        for a in &plan.inventory.accounts {
            let home = match pass {
                Pass::Before | Pass::BeforeAgain => a.home.clone(),
                Pass::After | Pass::Final => xpanel_home(a),
            };
            for m in &a.mailboxes {
                let Some((local, domain)) = m.address.rsplit_once('@') else {
                    continue;
                };
                let file = home
                    .join("etc")
                    .join(domain)
                    .join(format!("{local}.rcube.db"));
                if let Some(n) = rcube_contacts(host, &file) {
                    add(m.address.clone(), file.display().to_string(), n);
                }
                let book = a.home.join(".caldav").join(&m.address);
                if pass == Pass::Before
                    && let Some((_, n)) = dav_items(host, &book)
                {
                    add(m.address.clone(), book.display().to_string(), n);
                }
            }
        }
        c
    }

    /// Every contact of the mailbox at the source; None when no store names it.
    fn total(&self, address: &str) -> Option<u64> {
        self.stores
            .get(&address.to_ascii_lowercase())
            .map(|s| s.iter().map(|(_, n)| n).sum())
    }

    /// The contacts the cutover carries into the mailbox's address book from its webmail, which
    /// an address book of `~/.caldav` does not need.
    fn carried(&self, address: &str) -> Option<u64> {
        let stores = self.stores.get(&address.to_ascii_lowercase())?;
        Some(
            stores
                .iter()
                .filter(|(s, _)| !s.contains("/.caldav/"))
                .map(|(_, n)| n)
                .sum(),
        )
    }
}

/// Contacts in CyberPanel's webmail table by mailbox. Its mailbox column is the one text column
/// whose every value is a mailbox of the plan; an error says why the rows cannot be counted.
fn cyberpanel_contacts(
    host: &dyn Host,
    client: &[String],
    addresses: &BTreeSet<String>,
) -> std::result::Result<BTreeMap<String, u64>, String> {
    let rows = sql(host, client, "SELECT COUNT(*) FROM cyberpanel.wm_contacts")
        .and_then(|r| r.first()?.first()?.parse::<u64>().ok())
        .unwrap_or(0);
    if rows == 0 {
        return Ok(BTreeMap::new());
    }
    let columns = sql(
        host,
        client,
        "SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'cyberpanel' AND TABLE_NAME = 'wm_contacts' AND DATA_TYPE IN ('char', 'varchar', 'tinytext', 'text')",
    )
    .unwrap_or_default();
    let mut owners = Vec::new();
    for name in columns.iter().filter_map(|r| r.first()) {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let statement =
            format!("SELECT HEX(`{name}`), COUNT(*) FROM cyberpanel.wm_contacts GROUP BY `{name}`");
        let Some(found) = sql(host, client, &statement) else {
            continue;
        };
        let counts: Vec<(Option<String>, u64)> = found
            .iter()
            .map(|r| {
                let value = r
                    .first()
                    .and_then(|h| unhex(h))
                    .map(|v| v.to_ascii_lowercase());
                (value, r.get(1).and_then(|n| n.parse().ok()).unwrap_or(0))
            })
            .collect();
        if !counts.is_empty()
            && counts
                .iter()
                .all(|(v, _)| v.as_ref().is_some_and(|v| addresses.contains(v)))
        {
            owners.push(counts);
        }
    }
    match owners.as_slice() {
        [counts] => Ok(counts
            .iter()
            .filter_map(|(v, n)| Some((v.clone()?, *n)))
            .collect()),
        [] => Err(format!(
            "{rows} contacts, but no column of the table names their mailbox"
        )),
        _ => Err(format!(
            "{rows} contacts, and more than one column names a mailbox"
        )),
    }
}

/// The contacts in a cPanel mailbox's Roundcube file, opened read-only with SQLite's defensive
/// mode; None when there is no such plain file.
fn rcube_contacts(host: &dyn Host, file: &Path) -> Option<u64> {
    let real = host.path(file);
    let meta = std::fs::symlink_metadata(&real).ok()?;
    if !meta.is_file() || meta.len() > RCUBE_MAX_BYTES {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        &real,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .ok()?;
    conn.query_row("SELECT COUNT(*) FROM contacts WHERE del = 0", [], |r| {
        r.get::<_, i64>(0)
    })
    .ok()
    .and_then(|n| u64::try_from(n).ok())
}

/// Events (`.ics`) and cards (`.vcf`) in a calendar and contact store, links not followed; None
/// when the folder is not there.
fn dav_items(host: &dyn Host, dir: &Path) -> Option<(u64, u64)> {
    fn walk(dir: &Path, depth: usize, n: &mut (u64, u64)) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name();
            let name = name.to_string_lossy();
            if t.is_dir() && depth > 0 {
                walk(&e.path(), depth - 1, n);
            } else if t.is_file() && name.ends_with(".ics") {
                n.0 += 1;
            } else if t.is_file() && name.ends_with(".vcf") {
                n.1 += 1;
            }
        }
    }
    let real = host.path(dir);
    if !std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let mut n = (0, 0);
    walk(&real, 4, &mut n);
    Some(n)
}

/// The account's service users as xPanel holds them.
fn account_service_users(host: &dyn Host, a: &Account) -> Vec<Value> {
    let user = a.xpanel_user.as_deref().unwrap_or(&a.user);
    let Ok(found) = api(host, &[XWHMAPI, "GET", &format!("/api/accounts/{user}")]) else {
        return Vec::new();
    };
    let id = text(&found["account"]["id"]).unwrap_or_default();
    api(
        host,
        &[
            XWHMAPI,
            "GET",
            "/api/service-users",
            &format!("accountId={id}"),
        ],
    )
    .map(|d| list(&d["serviceUsers"]).cloned().collect())
    .unwrap_or_default()
}

/// The calendar and contact principal of each mailbox: its service user's id.
fn principals_of(users: &[Value]) -> BTreeMap<String, String> {
    users
        .iter()
        .filter(|u| u["services"]["email"] == Value::Bool(true))
        .filter_map(|u| Some((text(&u["login"])?.to_ascii_lowercase(), text(&u["id"])?)))
        .filter(|(_, id)| uuid::Uuid::parse_str(id).is_ok())
        .collect()
}

/// Contacts xPanel holds for a principal: the vCards of its address books, below
/// `~/.caldav/collection-root/<principal>/`. None when it has no address book.
fn vcards(host: &dyn Host, a: &Account, principal: &str) -> Option<u64> {
    let root = host.path(
        &xpanel_home(a)
            .join(".caldav/collection-root")
            .join(principal),
    );
    let mut n = None;
    for book in std::fs::read_dir(root).ok()?.flatten() {
        let props =
            std::fs::read_to_string(book.path().join(".Radicale.props")).unwrap_or_default();
        if !props.contains("VADDRESSBOOK") || !book.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let cards = std::fs::read_dir(book.path())
            .map(|e| {
                e.flatten()
                    .filter(|c| {
                        c.file_type().is_ok_and(|t| t.is_file())
                            && c.file_name().to_string_lossy().ends_with(".vcf")
                    })
                    .count() as u64
            })
            .unwrap_or(0);
        *n.get_or_insert(0) += cards;
    }
    n
}

/// Where a backup archive is after the cutover: where it lay, in the account's
/// `backups/<panel>/`, or at its place in the renamed home.
fn backup_here(host: &dyn Host, a: &Account, panel: &str, archive: &Path) -> Option<PathBuf> {
    let home = xpanel_home(a);
    let name = archive.file_name()?;
    let moved = archive.strip_prefix(&a.home).ok().map(|rel| home.join(rel));
    [
        Some(archive.to_path_buf()),
        Some(home.join("backups").join(panel).join(name)),
        moved,
    ]
    .into_iter()
    .flatten()
    .find(|p| present(host, p))
}

/// Where xPanel keeps a mailbox: `mail/<domain>/<local>` of the account's home.
fn xpanel_maildir(a: &Account, address: &str) -> PathBuf {
    let (local, domain) = address.rsplit_once('@').unwrap_or((address, ""));
    xpanel_home(a)
        .join("mail")
        .join(domain.to_ascii_lowercase())
        .join(local)
}

/// Tables and rows of each named database, as `N tables, M rows`. A name is data: the names are
/// sent as hex literals and read back as hex, and each table's name is quoted with its
/// backticks doubled. A database with a table that could not be counted has no answer.
fn database_counts(host: &dyn Host, client: &[String], names: &[&str]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if names.is_empty() {
        return out;
    }
    let wanted: Vec<String> = names
        .iter()
        .map(|n| format!("X'{}'", hex::encode(n)))
        .collect();
    let statement = format!(
        "SELECT HEX(s.schema_name), HEX(IFNULL(t.table_name, '')) FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema = s.schema_name AND t.table_type = 'BASE TABLE' WHERE s.schema_name IN ({})",
        wanted.join(", ")
    );
    let Some(rows) = sql(host, client, &statement) else {
        return out;
    };
    let mut tables: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows {
        let (Some(schema), Some(table)) = (r.first(), r.get(1)) else {
            continue;
        };
        let entry = tables.entry(schema.to_ascii_uppercase()).or_default();
        if !table.is_empty() {
            entry.push(table.clone());
        }
    }
    let quote = |h: &str| unhex(h).map(|n| format!("`{}`", n.replace('`', "``")));
    let mut script = String::new();
    for (schema, list) in &tables {
        for t in list {
            if let (Some(s), Some(t)) = (quote(schema), quote(t)) {
                script.push_str(&format!("SELECT '{schema}', COUNT(*) FROM {s}.{t};\n"));
            }
        }
    }
    let mut counted: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    if !script.is_empty() {
        let mut argv: Vec<&str> = client.iter().map(String::as_str).collect();
        argv.extend(["-N", "-B", "--force"]);
        if let Ok(o) = host.run(&argv, Some(script.as_bytes())) {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let Some((schema, n)) = line.split_once('\t') else {
                    continue;
                };
                if let Ok(n) = n.trim().parse::<u64>() {
                    let c = counted.entry(schema.to_ascii_uppercase()).or_default();
                    c.0 += 1;
                    c.1 += n;
                }
            }
        }
    }
    for (schema, list) in tables {
        let (n, rows) = counted.get(&schema).copied().unwrap_or_default();
        if let Some(name) = unhex(&schema).filter(|_| n == list.len()) {
            out.insert(name, format!("{} tables, {rows} rows", list.len()));
        }
    }
    out
}

/// A portal's health route, on the first address that answers.
fn portal(host: &dyn Host, addresses: &[String], port: u16, name: &str) -> Check {
    let subject = format!("{name} on {port}");
    for address in addresses {
        let url = format!("https://{address}:{port}/api/health");
        let Some(o) = run_quiet(
            host,
            &[
                "curl",
                "-s",
                "-k",
                "-m",
                "10",
                "-o",
                "-",
                "-w",
                "\n%{http_code}",
                &url,
            ],
        ) else {
            continue;
        };
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
        let code = code.trim();
        if code.is_empty() || code == "000" {
            continue;
        }
        let ok = code == "200" && body.replace(' ', "").contains("\"ok\":true");
        let state = if ok {
            CheckState::Passed
        } else {
            CheckState::Failed
        };
        let detail = (!ok).then(|| format!("{url} answered {code}"));
        return check(
            "portal",
            &subject,
            state,
            true,
            None,
            Some(code.to_owned()),
            detail,
        );
    }
    check(
        "portal",
        &subject,
        CheckState::Failed,
        true,
        None,
        None,
        Some("no address answered".to_owned()),
    )
}

/// The certificate the server gives for `domain`: its names must cover the domain, and it must
/// not have expired.
fn tls(host: &dyn Host, address: &str, domain: &str) -> Check {
    let connect = format!("{address}:443");
    let shown = host
        .run(
            &[
                "openssl",
                "s_client",
                "-connect",
                &connect,
                "-servername",
                domain,
            ],
            Some(b""),
        )
        .ok()
        .and_then(|o| {
            host.run(
                &[
                    "openssl",
                    "x509",
                    "-noout",
                    "-ext",
                    "subjectAltName",
                    "-enddate",
                ],
                Some(&o.stdout),
            )
            .ok()
        })
        .filter(|o| o.ok())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let Some(shown) = shown else {
        return check(
            "tls",
            domain,
            CheckState::Failed,
            false,
            None,
            None,
            Some("no certificate was given".to_owned()),
        );
    };
    let names: Vec<String> = shown
        .lines()
        .flat_map(|l| l.split(','))
        .filter_map(|n| n.trim().strip_prefix("DNS:"))
        .map(|n| n.trim().to_ascii_lowercase())
        .collect();
    let covered = names.iter().any(|n| covers(n, domain));
    let until = shown.lines().find_map(|l| l.strip_prefix("notAfter="));
    let valid = until.and_then(not_after).is_some_and(|end| end > now());
    let after = until.map(|u| format!("{} until {u}", names.join(" ")));
    let detail = match (covered, valid) {
        (true, true) => None,
        (false, _) => Some(format!(
            "its names ({}) do not cover {domain}",
            names.join(", ")
        )),
        (true, false) => Some("it has expired".to_owned()),
    };
    let state = if detail.is_none() {
        CheckState::Passed
    } else {
        CheckState::Failed
    };
    check("tls", domain, state, false, None, after, detail)
}

/// Whether a certificate name covers a host name: the same, or a wildcard of its parent.
fn covers(name: &str, domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    match name.strip_prefix("*.") {
        Some(parent) => domain
            .split_once('.')
            .is_some_and(|(_, rest)| rest == parent),
        None => name == domain,
    }
}

/// `Mar  1 12:00:00 2027 GMT` as (year, month, day, hour, minute, second).
fn not_after(text: &str) -> Option<(i32, u8, u8, u8, u8, u8)> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let w: Vec<&str> = text.split_whitespace().collect();
    let [month, day, clock, year, ..] = w.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|m| m == month)? as u8 + 1;
    let mut hms = clock.split(':').map(|p| p.parse::<u8>().ok());
    Some((
        year.parse().ok()?,
        month,
        day.parse().ok()?,
        hms.next()??,
        hms.next()??,
        hms.next()??,
    ))
}

fn now() -> (i32, u8, u8, u8, u8, u8) {
    let t = time::OffsetDateTime::now_utc();
    (
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
    )
}

/// A server's greeting, read by curl, which prints each line it receives after `< `.
fn banner(host: &dyn Host, kind: &str, address: &str, url: &str, greeting: &str) -> Check {
    let line = run_quiet(host, &["curl", "-s", "-v", "-k", "-m", "10", url]).and_then(|o| {
        String::from_utf8_lossy(&o.stderr)
            .lines()
            .find(|l| l.starts_with(greeting))
            .map(|l| l[2..].trim().to_owned())
    });
    let state = if line.is_some() {
        CheckState::Passed
    } else {
        CheckState::Failed
    };
    let detail = line.is_none().then(|| format!("{url} gave no greeting"));
    check(kind, address, state, false, None, line, detail)
}

/// The grants of `user@host` as (database, privileges); None when the server has no such user.
fn show_grants(
    host: &dyn Host,
    client: &[String],
    user: &str,
    from: &str,
) -> Option<Vec<GrantRow>> {
    let q = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
    let rows = sql(
        host,
        client,
        &format!("SHOW GRANTS FOR '{}'@'{}'", q(user), q(from)),
    )?;
    Some(
        rows.iter()
            .filter_map(|r| parse_grant(r.first()?))
            .collect(),
    )
}

/// `GRANT SELECT, INSERT ON `bob\_wp`.* TO ...` as (`bob_wp`, [SELECT, INSERT]).
fn parse_grant(line: &str) -> Option<(String, Vec<String>)> {
    let rest = line.strip_prefix("GRANT ")?;
    let (privs, rest) = rest.split_once(" ON ")?;
    let (target, _) = rest.split_once(" TO ")?;
    let db = target.rsplit_once('.').map_or(target, |(db, _)| db);
    let db = db
        .strip_prefix('`')
        .and_then(|d| d.strip_suffix('`'))
        .unwrap_or(db);
    let db = db
        .replace("``", "`")
        .replace("\\_", "_")
        .replace("\\%", "%");
    let privs = privs
        .split(", ")
        .map(|p| p.trim().to_ascii_uppercase())
        .collect();
    Some((db, privs))
}

/// The name a database of the account has here.
fn database_here(a: &Account, source: &str) -> String {
    a.databases
        .iter()
        .find(|d| d.name == source)
        .and_then(|d| d.xpanel_name.clone())
        .unwrap_or_else(|| source.to_owned())
}

// --- The mapping report -------------------------------------------------------------------------

/// The note of a limit xPanel has no field for: named, never a failure, since no account here
/// could carry it.
const NO_LIMIT_HERE: &str = "xPanel has no limit of this kind";

/// Kinds whose `not-carried` fails the verification: what the account is, and its customers'
/// data.
const CRITICAL_KINDS: [&str; 11] = [
    "account",
    "domain",
    "mailbox",
    "database",
    "database-user",
    "grant",
    "limit",
    "webmail",
    "dav",
    "mailing-list",
    "backup",
];

/// Whether a row fails the verification: an account, domain, mailbox, database, database user,
/// grant, limit, webmail data, calendar or contact store, mailing list or backup that is not
/// carried. A limit xPanel has no field for is named, not failed.
pub fn is_critical(row: &Mapping) -> bool {
    row.state == MappingState::NotCarried
        && CRITICAL_KINDS.contains(&row.kind.as_str())
        && row.note.as_deref() != Some(NO_LIMIT_HERE)
}

/// For every account, each item as the source had it and as xPanel holds it now: read from
/// xPanel's saved state through `xwhmapi` (and `xuapi` for the account's own schedule) and from
/// the database and mail servers, never from the plan alone.
pub fn mapping(host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
    let server = Server::read(host);
    let contacts = Contacts::read(host, plan, &server.client, Pass::After);
    let panel = panel_name(plan.detection.panel);
    let mut out = Vec::new();
    for a in &plan.inventory.accounts {
        let here = Held::read(host, &server, a);
        let mut rows = map_account(a, &here, &server, &plan.notices);
        rows.extend(map_files(host, a, &here, panel, &contacts, &plan.notices));
        out.extend(rows);
    }
    Ok(out)
}

/// What xPanel holds for every account at once.
#[derive(Debug, Default)]
struct Server {
    plans: Vec<Value>,
    feature_lists: Vec<Value>,
    resellers: Vec<Value>,
    zones: Vec<Value>,
    forwarders: Vec<Value>,
    /// The plugin of each database user, as the server's `mysql.user` names it.
    plugins: BTreeMap<(String, String), String>,
    client: Vec<String>,
}

impl Server {
    fn read(host: &dyn Host) -> Self {
        let get = |path: &str, key: &str| -> Vec<Value> {
            api(host, &[XWHMAPI, "GET", path])
                .map(|d| list(&d[key]).cloned().collect())
                .unwrap_or_default()
        };
        let client = vec![mysql_program(host), XPANEL_DB_SIGN_IN.to_owned()];
        let plugins = sql(
            host,
            &client,
            "SELECT HEX(User), HEX(Host), plugin FROM mysql.user",
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| Some(((unhex(r.first()?)?, unhex(r.get(1)?)?), r.get(2)?.clone())))
        .collect();
        Self {
            plans: get("/api/plans", "plans"),
            feature_lists: get("/api/feature-lists", "featureLists"),
            resellers: get("/api/resellers", "resellers"),
            zones: get("/api/dns/zones", "zones"),
            forwarders: get("/api/mail/forwarders", "forwarders"),
            plugins,
            client,
        }
    }
}

/// One database's privileges in a user's grants.
type GrantRow = (String, Vec<String>);

/// What xPanel holds for one account; all empty when the account is not there.
#[derive(Debug, Default)]
struct Held {
    account: Option<Value>,
    domains: Vec<Value>,
    service_users: Vec<Value>,
    databases: Vec<Value>,
    database_users: Vec<Value>,
    autoresponders: Vec<Value>,
    certificates: Vec<Value>,
    cron: Vec<Value>,
    /// Messages of each mailbox, as Dovecot counts them.
    messages: BTreeMap<String, u64>,
    grants: BTreeMap<(String, String), Vec<GrantRow>>,
}

impl Held {
    fn read(host: &dyn Host, server: &Server, a: &Account) -> Self {
        let user = a.xpanel_user.as_deref().unwrap_or(&a.user);
        let Ok(found) = api(host, &[XWHMAPI, "GET", &format!("/api/accounts/{user}")]) else {
            return Self::default();
        };
        let id = text(&found["account"]["id"]).unwrap_or_default();
        let by_account = |path: &str| {
            api(host, &[XWHMAPI, "GET", path, &format!("accountId={id}")]).unwrap_or(Value::Null)
        };
        let dbs = by_account("/api/databases");
        let mut held = Self {
            domains: list(&found["domains"]).cloned().collect(),
            service_users: list(&by_account("/api/service-users")["serviceUsers"])
                .cloned()
                .collect(),
            databases: list(&dbs["databases"]).cloned().collect(),
            database_users: list(&dbs["databaseUsers"]).cloned().collect(),
            autoresponders: list(&by_account("/api/mail/autoresponders")["autoresponders"])
                .cloned()
                .collect(),
            certificates: api(
                host,
                &[XWHMAPI, "GET", &format!("/api/accounts/{user}/ssl")],
            )
            .map(|d| list(&d["certificates"]).cloned().collect())
            .unwrap_or_default(),
            cron: api(
                host,
                &[XUAPI, &format!("--user={user}"), "GET", "/api/account/cron"],
            )
            .map(|d| list(&d["jobs"]).cloned().collect())
            .unwrap_or_default(),
            account: Some(found["account"].clone()),
            ..Self::default()
        };
        for m in &a.mailboxes {
            if let Some(n) = dovecot_messages(host, &m.address) {
                held.messages.insert(m.address.clone(), n);
            }
        }
        for u in &a.database_users {
            let name = u.xpanel_name.clone().unwrap_or_else(|| u.name.clone());
            if let Some(g) = show_grants(host, &server.client, &name, &u.host) {
                held.grants.insert((name, u.host.clone()), g);
            }
        }
        held
    }
}

/// The data of an `xwhmapi` or `xuapi` answer (`{"status", "data"}`), or the API's reason.
fn api(host: &dyn Host, argv: &[&str]) -> std::result::Result<Value, String> {
    let o = host.run(argv, None).map_err(|e| e.to_string())?;
    let v: Value =
        serde_json::from_slice(&o.stdout).map_err(|_| "the API gave no answer".to_owned())?;
    if o.ok() && v.get("data").is_some() {
        return Ok(v["data"].clone());
    }
    let e = &v["error"];
    Err(text(&e["message"])
        .or_else(|| text(&e["code"]))
        .or_else(|| text(e))
        .unwrap_or_else(|| "refused".to_owned()))
}

/// Messages of every folder of a mailbox, as Dovecot counts them.
fn dovecot_messages(host: &dyn Host, address: &str) -> Option<u64> {
    let o = run_quiet(
        host,
        &[
            "doveadm", "-f", "flow", "mailbox", "status", "-u", address, "messages", "*",
        ],
    )
    .filter(|o| o.ok())?;
    Some(
        String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("messages=")?.parse::<u64>().ok())
            .sum(),
    )
}

/// The rows of one account.
struct Rows<'a> {
    account: &'a str,
    notices: Vec<&'a Notice>,
    out: Vec<Mapping>,
}

impl Rows<'_> {
    fn push(
        &mut self,
        kind: &str,
        subject: &str,
        source: Option<String>,
        xpanel: Option<String>,
        state: MappingState,
        note: Option<String>,
    ) {
        self.out.push(Mapping {
            account: self.account.to_owned(),
            kind: kind.to_owned(),
            subject: subject.to_owned(),
            source,
            xpanel,
            state,
            note,
        });
    }

    /// Not here: the import review's line about it when there is one.
    fn missing(&mut self, kind: &str, subject: &str, source: Option<String>, why: &str) {
        let needle = subject.to_ascii_lowercase();
        let review = self
            .notices
            .iter()
            .find(|n| n.message.to_ascii_lowercase().contains(&needle))
            .map(|n| format!("{}: {}", n.code, n.message));
        let note = review.unwrap_or_else(|| why.to_owned());
        self.push(
            kind,
            subject,
            source,
            None,
            MappingState::NotCarried,
            Some(note),
        );
    }

    /// Same when the values are equal, converted (with `how`) when both are there but differ.
    fn compare(
        &mut self,
        kind: &str,
        subject: &str,
        source: String,
        xpanel: String,
        how: impl FnOnce() -> String,
    ) {
        let (state, note) = if source == xpanel {
            (MappingState::Same, None)
        } else {
            (MappingState::Converted, Some(how()))
        };
        self.push(kind, subject, Some(source), Some(xpanel), state, note);
    }
}

fn map_account(a: &Account, here: &Held, server: &Server, notices: &[Notice]) -> Vec<Mapping> {
    let mut rows = Rows {
        account: &a.user,
        notices: notices
            .iter()
            .filter(|n| {
                n.subject
                    .as_deref()
                    .is_some_and(|s| s == a.user || Some(s) == a.xpanel_user.as_deref())
            })
            .collect(),
        out: Vec::new(),
    };
    let user = a.xpanel_user.clone().unwrap_or_else(|| a.user.clone());
    let Some(acc) = &here.account else {
        rows.missing(
            "account",
            &a.user,
            Some(a.user.clone()),
            "the account is not in xPanel",
        );
        map_items(&mut rows, a, here, server, &Value::Null, &Value::Null);
        return rows.out;
    };
    rows.compare("account", &a.user, a.user.clone(), user.clone(), || {
        format!("named {user} here by xPanel's rules")
    });
    let owner_id = text(&acc["ownerId"]);
    let owner = owner_id.as_ref().map_or_else(
        || "root".to_owned(),
        |id| {
            server
                .resellers
                .iter()
                .find(|r| text(&r["id"]).as_deref() == Some(id))
                .and_then(|r| text(&r["username"]))
                .unwrap_or_else(|| id.clone())
        },
    );
    let source_owner = a.owner.clone().unwrap_or_else(|| "root".to_owned());
    rows.compare(
        "owner",
        &a.user,
        source_owner.clone(),
        owner.clone(),
        || format!("owned by {owner} here, by {source_owner} at the source"),
    );
    let shell = text(&acc["shell"]).unwrap_or_else(|| "none".to_owned());
    rows.compare("shell", &a.user, a.shell.clone(), shell.clone(), || {
        format!("{shell} shell here, {} at the source", a.shell)
    });
    let plan = text(&acc["planId"])
        .and_then(|id| {
            server
                .plans
                .iter()
                .find(|p| text(&p["id"]).as_deref() == Some(id.as_str()))
        })
        .cloned()
        .unwrap_or(Value::Null);
    let features = text(&plan["featureListId"])
        .and_then(|id| {
            server
                .feature_lists
                .iter()
                .find(|f| text(&f["id"]).as_deref() == Some(id.as_str()))
        })
        .cloned()
        .unwrap_or(Value::Null);
    map_items(&mut rows, a, here, server, &plan, &features);
    rows.out
}

fn limit_text(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn unlimited(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "unlimited" | "-1"
    )
}

fn map_items(
    rows: &mut Rows<'_>,
    a: &Account,
    here: &Held,
    server: &Server,
    plan: &Value,
    features: &Value,
) {
    let home = xpanel_home(a);
    for l in &a.limits {
        let Some(name) = &l.xpanel_name else {
            rows.push(
                "limit",
                &l.source_name,
                Some(l.source_value.clone()),
                None,
                MappingState::NotCarried,
                Some(NO_LIMIT_HERE.to_owned()),
            );
            continue;
        };
        let value = [&plan["resources"][name], &plan["caps"][name], &plan[name]]
            .into_iter()
            .find_map(limit_text);
        let Some(value) = value else {
            rows.missing(
                "limit",
                &l.source_name,
                Some(l.source_value.clone()),
                &format!("the account's plan has no {name}"),
            );
            continue;
        };
        let same = l.source_value == value || (unlimited(&l.source_value) && unlimited(&value));
        let source = if same {
            value.clone()
        } else {
            l.source_value.clone()
        };
        rows.compare("limit", &l.source_name, source, value.clone(), || {
            format!("{} at the source is {value} as {name} here", l.source_value)
        });
    }
    let disabled: BTreeSet<String> = list(&features["disabled"]).filter_map(text).collect();
    for f in &a.features {
        let Some(name) = &f.xpanel_name else {
            rows.push(
                "feature",
                &f.source_name,
                Some(on_off(f.enabled)),
                None,
                MappingState::NotCarried,
                Some("xPanel has no such feature".to_owned()),
            );
            continue;
        };
        let on = here.account.is_some() && !disabled.contains(name);
        if on == f.enabled {
            rows.push(
                "feature",
                &f.source_name,
                Some(on_off(f.enabled)),
                Some(on_off(on)),
                MappingState::Same,
                None,
            );
        } else {
            let note = format!(
                "{name} is {} here and was {} at the source",
                on_off(on),
                on_off(f.enabled)
            );
            rows.push(
                "feature",
                &f.source_name,
                Some(on_off(f.enabled)),
                Some(on_off(on)),
                MappingState::NotCarried,
                Some(note),
            );
        }
    }
    let domain_name = |id: &str| {
        here.domains
            .iter()
            .find(|d| text(&d["id"]).as_deref() == Some(id))
            .and_then(|d| text(&d["name"]))
    };
    for d in &a.domains {
        let source = describe_domain(&d.kind, d.parent.as_deref(), d.doc_root.as_deref());
        let Some(x) = here
            .domains
            .iter()
            .find(|x| text(&x["name"]).is_some_and(|n| n.eq_ignore_ascii_case(&d.name)))
        else {
            rows.missing(
                "domain",
                &d.name,
                Some(source),
                "the domain is not in xPanel",
            );
            continue;
        };
        let kind = text(&x["kind"]).unwrap_or_default();
        let kind = if kind != "primary" && x["redirect"].is_object() {
            "redirect".to_owned()
        } else {
            kind
        };
        let parent = text(&x["parentId"]).and_then(|id| domain_name(&id));
        let root = text(&x["docRoot"]).map(|r| {
            if r.starts_with('/') {
                PathBuf::from(r)
            } else {
                home.join(r)
            }
        });
        let xpanel = describe_domain(&kind, parent.as_deref(), root.as_deref());
        rows.compare("domain", &d.name, source, xpanel, || {
            "kind, parent or document root differ: the document root follows the home".to_owned()
        });
    }
    let mailboxes: BTreeMap<String, &Value> = here
        .service_users
        .iter()
        .filter(|u| u["services"]["email"] == Value::Bool(true))
        .filter_map(|u| Some((text(&u["login"])?.to_ascii_lowercase(), u)))
        .collect();
    let responders: BTreeSet<String> = here
        .autoresponders
        .iter()
        .filter_map(|r| text(&r["address"]))
        .map(|a| a.to_ascii_lowercase())
        .collect();
    for m in &a.mailboxes {
        let source = m.messages.map(|n| format!("{n} messages"));
        let Some(u) = mailboxes.get(&m.address) else {
            rows.missing(
                "mailbox",
                &m.address,
                source,
                "the mailbox is not in xPanel",
            );
            continue;
        };
        let now = here.messages.get(&m.address).copied();
        match (m.messages, now) {
            (Some(was), Some(is)) if is < was => {
                rows.push(
                    "mailbox",
                    &m.address,
                    source,
                    Some(format!("{is} messages")),
                    MappingState::NotCarried,
                    Some(format!("{was} messages at the source, {is} here")),
                );
            }
            (_, Some(is)) => rows.push(
                "mailbox",
                &m.address,
                source,
                Some(format!("{is} messages")),
                MappingState::Same,
                None,
            ),
            (_, None) => rows.push(
                "mailbox",
                &m.address,
                source,
                None,
                MappingState::Same,
                Some("Dovecot did not count its messages".to_owned()),
            ),
        }
        let quota_src = m.quota_bytes.map_or_else(
            || "unlimited".to_owned(),
            |b| format!("{} MB", b.div_ceil(1 << 20)),
        );
        let quota_here = limit_text(&u["mailboxQuotaMb"])
            .map(|q| {
                if unlimited(&q) {
                    "unlimited".to_owned()
                } else {
                    format!("{q} MB")
                }
            })
            .unwrap_or_else(|| "unlimited".to_owned());
        rows.compare("quota", &m.address, quota_src, quota_here.clone(), || {
            format!("{quota_here} here")
        });
        if m.autoresponder {
            if responders.contains(&m.address) {
                rows.push(
                    "autoresponder",
                    &m.address,
                    Some("on".to_owned()),
                    Some("on".to_owned()),
                    MappingState::Same,
                    None,
                );
            } else {
                rows.missing(
                    "autoresponder",
                    &m.address,
                    Some("on".to_owned()),
                    "the autoresponder is not in xPanel",
                );
            }
        }
    }
    let account_id = here.account.as_ref().and_then(|acc| text(&acc["id"]));
    let forwarders: BTreeMap<String, BTreeSet<String>> = server
        .forwarders
        .iter()
        .filter(|f| account_id.is_some() && text(&f["accountId"]) == account_id)
        .filter_map(|f| {
            Some((
                text(&f["sourceAddress"])?.to_ascii_lowercase(),
                list(&f["destinations"])
                    .filter_map(text)
                    .map(|d| d.to_ascii_lowercase())
                    .collect(),
            ))
        })
        .collect();
    for f in &a.forwarders {
        let to: BTreeSet<String> = f.to.iter().map(|t| t.to_ascii_lowercase()).collect();
        let source = to.iter().cloned().collect::<Vec<_>>().join(", ");
        match forwarders.get(&f.address) {
            None => rows.missing(
                "forwarder",
                &f.address,
                Some(source),
                "the forwarder is not in xPanel",
            ),
            Some(dest) => {
                let xpanel = dest.iter().cloned().collect::<Vec<_>>().join(", ");
                rows.compare("forwarder", &f.address, source, xpanel, || {
                    "it forwards to other addresses here".to_owned()
                });
            }
        }
    }
    let databases: BTreeSet<String> = here
        .databases
        .iter()
        .filter_map(|d| text(&d["name"]))
        .collect();
    for d in &a.databases {
        let name = d.xpanel_name.clone().unwrap_or_else(|| d.name.clone());
        if databases.contains(&name) {
            rows.compare("database", &d.name, d.name.clone(), name.clone(), || {
                format!("renamed to {name} by xPanel's database names")
            });
        } else {
            rows.missing(
                "database",
                &d.name,
                Some(d.name.clone()),
                "the database is not in xPanel",
            );
        }
    }
    let users: BTreeSet<String> = here
        .database_users
        .iter()
        .filter_map(|u| text(&u["name"]))
        .collect();
    for u in &a.database_users {
        let name = u.xpanel_name.clone().unwrap_or_else(|| u.name.clone());
        let subject = format!("{}@{}", u.name, u.host);
        let plugin = server.plugins.get(&(name.clone(), u.host.clone()));
        match plugin {
            Some(plugin) if users.contains(&name) => {
                let source = format!("{}@{} {}", u.name, u.host, u.plugin);
                let xpanel = format!("{name}@{} {plugin}", u.host);
                rows.compare("database-user", &subject, source, xpanel, || {
                    format!("{name} with {plugin} here")
                });
            }
            Some(_) => rows.missing(
                "database-user",
                &subject,
                Some(u.plugin.clone()),
                "the user is on the database server but not in xPanel",
            ),
            None => rows.missing(
                "database-user",
                &subject,
                Some(u.plugin.clone()),
                "the user is not on the database server",
            ),
        }
        let held = here.grants.get(&(name.clone(), u.host.clone()));
        for g in &u.grants {
            let db = database_here(a, &g.database);
            let gsubject = format!("{subject} on {}", g.database);
            let source = privileges(&g.privileges);
            match held.and_then(|h| h.iter().find(|(on, _)| *on == db)) {
                None => rows.missing(
                    "grant",
                    &gsubject,
                    Some(source),
                    "the grant is not on the database server",
                ),
                Some((_, privs)) => {
                    let xpanel = privileges(privs);
                    rows.compare("grant", &gsubject, source, xpanel, || {
                        format!("other privileges on {db} here")
                    });
                }
            }
        }
    }
    let ftp: BTreeMap<String, String> = here
        .service_users
        .iter()
        .filter(|u| u["services"]["ftp"] == Value::Bool(true))
        .filter_map(|u| Some((text(&u["login"])?, text(&u["ftpDir"]).unwrap_or_default())))
        .collect();
    for f in &a.ftp_users {
        let rel = f
            .home
            .strip_prefix(&a.home)
            .unwrap_or(&f.home)
            .to_string_lossy()
            .trim_matches('/')
            .to_owned();
        match ftp.get(&f.name) {
            None => rows.missing("ftp", &f.name, Some(rel), "the FTP user is not in xPanel"),
            Some(dir) => rows.compare(
                "ftp",
                &f.name,
                rel,
                dir.trim_matches('/').to_owned(),
                || "its folder differs here".to_owned(),
            ),
        }
    }
    for job in &a.cron_jobs {
        let found = here.cron.iter().find(|j| {
            text(&j["schedule"])
                .zip(text(&j["command"]))
                .is_some_and(|(s, c)| format!("{s} {c}") == *job)
        });
        match found {
            None => rows.missing("cron", job, Some(job.clone()), "the job is not in xPanel"),
            Some(j) if j["enabled"] == Value::Bool(false) => rows.push(
                "cron",
                job,
                Some(job.clone()),
                Some(job.clone()),
                MappingState::Converted,
                Some("paused here until it is switched on (cron-paused)".to_owned()),
            ),
            Some(_) => rows.push(
                "cron",
                job,
                Some(job.clone()),
                Some(job.clone()),
                MappingState::Same,
                None,
            ),
        }
    }
    for z in &a.zones {
        let held = server.zones.iter().any(|x| {
            account_id.is_some()
                && text(&x["accountId"]) == account_id
                && text(&x["name"]).is_some_and(|n| n.trim_end_matches('.').eq_ignore_ascii_case(z))
        });
        if held {
            rows.push(
                "zone",
                z,
                Some(z.clone()),
                Some(z.clone()),
                MappingState::Same,
                None,
            );
        } else {
            rows.missing(
                "zone",
                z,
                Some(z.clone()),
                "the zone is not in xPanel for this account",
            );
        }
    }
    for c in &a.certificates {
        let found = here.certificates.iter().find(|x| {
            list(&x["names"])
                .filter_map(text)
                .any(|n| covers(&n.to_ascii_lowercase(), &c.domain))
        });
        let source = c.not_after.clone().unwrap_or_default();
        match found {
            None => rows.missing(
                "certificate",
                &c.domain,
                Some(source),
                "no certificate in xPanel covers the domain",
            ),
            Some(x) => {
                let until = text(&x["notAfter"]).unwrap_or_default();
                rows.compare("certificate", &c.domain, source, until.clone(), || {
                    format!("valid until {until} here")
                });
            }
        }
    }
}

/// Each backup archive and each mailbox's webmail contacts: the archive where it is now, and each
/// store's contacts (its `source` names the store, `<database>.<table>` for a database, which
/// the cleanup reads) against the vCards xPanel holds for the mailbox.
fn map_files(
    host: &dyn Host,
    a: &Account,
    here: &Held,
    panel: &str,
    contacts: &Contacts,
    notices: &[Notice],
) -> Vec<Mapping> {
    let mut rows = Rows {
        account: &a.user,
        notices: notices
            .iter()
            .filter(|n| n.subject.as_deref() == Some(a.user.as_str()))
            .collect(),
        out: Vec::new(),
    };
    for b in &a.backups {
        let source = b.display().to_string();
        match backup_here(host, a, panel, b) {
            None => rows.missing(
                "backup",
                &source,
                Some(source.clone()),
                "the archive is neither where it lay nor in the account's backups folder",
            ),
            Some(now) => {
                let xpanel = now.display().to_string();
                rows.compare("backup", &source, source.clone(), xpanel.clone(), || {
                    format!("renamed to {xpanel}")
                });
            }
        }
    }
    let principals = principals_of(&here.service_users);
    for m in &a.mailboxes {
        let Some(was) = contacts.total(&m.address) else {
            continue;
        };
        let is = principals.get(&m.address).and_then(|p| vcards(host, a, p));
        let stores = contacts
            .stores
            .get(&m.address.to_ascii_lowercase())
            .into_iter()
            .flatten();
        if is.is_none() && was > 0 {
            for (store, n) in stores {
                let subject = format!("{} in {store}", m.address);
                let source = Some(format!("{store}: {n} contacts"));
                rows.missing(
                    "webmail",
                    &subject,
                    source,
                    "xPanel holds no address book for it",
                );
            }
            continue;
        }
        let is = is.unwrap_or(0);
        let (state, note) = match is {
            is if is == was => (MappingState::Same, None),
            is if is < was => (
                MappingState::NotCarried,
                Some(format!(
                    "{} of {was} contacts are not in its address book",
                    was - is
                )),
            ),
            is => (
                MappingState::Converted,
                Some(format!(
                    "{is} contacts here: its address book held {} more",
                    is - was
                )),
            ),
        };
        for (store, n) in stores {
            rows.push(
                "webmail",
                &format!("{} in {store}", m.address),
                Some(format!("{store}: {n} contacts")),
                Some(format!("{is} contacts")),
                state,
                note.clone(),
            );
        }
    }
    rows.out
}

fn on_off(on: bool) -> String {
    if on { "on" } else { "off" }.to_owned()
}

fn describe_domain(kind: &str, parent: Option<&str>, root: Option<&Path>) -> String {
    format!(
        "{kind}, parent {}, root {}",
        parent.unwrap_or("-"),
        root.map_or_else(|| "-".to_owned(), |r| r.display().to_string())
    )
}

/// Privileges in one order, with `ALL` as `ALL PRIVILEGES`.
fn privileges(list: &[String]) -> String {
    let mut p: Vec<String> = list
        .iter()
        .map(|p| match p.trim().to_ascii_uppercase().as_str() {
            "ALL" => "ALL PRIVILEGES".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    p.sort();
    p.dedup();
    p.join(", ")
}

#[cfg(test)]
mod tests;
