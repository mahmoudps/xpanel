//! The checks that decide whether a run stands (section 18.3, phases 3 to 5): each site, mailbox
//! and database probed before the cutover and again after it, what only the new server can
//! answer (its portals, certificates, grants, zones, mail servers), and the mapping report of
//! every account, read from what xPanel holds after the cutover.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use xpanel_state::paths::{STATE_ROOT, account_cron};

use crate::error::{LifecycleError, Result};
use crate::inplace::model::{
    Account, Check, CheckState, CronJob, DatabaseUser, Domain, Host, Mapping, MappingState, Notice,
    Panel, Pass, Plan,
};
use crate::inplace::panels::stack;
use crate::inplace::panels::{
    db_client, list, moved, mysql_program, panel_name, run_quiet, sql, text, unhex, xpanel_home,
};
use crate::inplace::system::{
    JOURNAL_DIR, SHELL_FILES, START_SERVERS, START_SITES, last_line, run, unit_state,
    xpanel_php_units,
};
use crate::safe_path;
use crate::{account_calendars, account_database, tls};

/// How long a mailbox's Roundcube file may take to give the number of its contacts: half of what its reader has, so that
/// one which is counted can be read in time too.
const RCUBE_MAX_TIME: Duration = Duration::from_secs(5);

/// xPanel's own sign-in to its database server, as its installer writes it.
const XPANEL_DB_SIGN_IN: &str = "--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf";

/// A name no server hosts (RFC 2606).
const UNKNOWN_SITE: &str = "unknown.invalid";

/// How many inner pages of a site are asked besides its first page, and how many of the files that page is shown with.
const INNER_PAGES: usize = 4;
const INNER_FILES: usize = 2;

/// Words of a link that does something, or that differs for each visitor.
const ACTING_LINKS: [&str; 8] = [
    "logout", "delete", "remove", "cart", "action=", "do=", "nonce=", "token=",
];

/// Prints the status and the address of `$0`, a page of one of the server's sites, as the first of the server's
/// addresses in `$@` that answers gives it.
const ASK_STATUS: &str = r#"n=${0#*://}; n=${n%%[/?]*}
for a do
  s=$(curl -g -s -k -o /dev/null --connect-timeout 5 -m 20 -w "%{http_code}" --resolve "$n:80:$a" --resolve "$n:443:$a" "$0")
  [ "$s" = 000 ] || break
done
echo "$s $0""#;

pub(super) const XWHMAPI: &str = "/usr/local/bin/xwhmapi";
const XUAPI: &str = "/usr/local/bin/xuapi";

/// Each portal's public port, the port its API answers on at the loopback address, and its name.
const PORTALS: [&str; 3] = ["xPanel", "xWHM", "xMail"];

/// The checks of one pass. Before the cutover: each site's answers over HTTP and HTTPS, the certificate it serves and how
/// many of its inner pages answer (which [`inner_pages_again`] asks later),
/// each mailbox's message count and each database's tables and rows, as the old panel serves them. After it, and after
/// `cleanup`: the same as xPanel serves them, and what only xPanel answers.
pub fn probe(host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
    let addresses = server_addresses(host);
    let client = match pass {
        Pass::Before | Pass::BeforeAgain => db_client(host, plan.detection.panel),
        Pass::After | Pass::Final => vec![mysql_program(host), XPANEL_DB_SIGN_IN.to_owned()],
    };
    let contacts = Contacts::read(host, plan, &client, pass)?;
    let panel = panel_name(plan.detection.panel);
    let mut out: Vec<Check> = contacts
        .unread
        .iter()
        .map(|(store, why)| {
            check(
                "webmail",
                store,
                CheckState::NotProbed,
                false,
                None,
                None,
                Some(why.clone()),
            )
        })
        .collect();
    // The certificate the old server answers a name it does not know with.
    let default = (pass == Pass::Before)
        .then(|| given_certificate(host, &addresses, UNKNOWN_SITE))
        .flatten();
    let mut inner: Vec<(&str, Vec<String>)> = Vec::new();
    for a in &plan.inventory.accounts {
        let principals = match pass {
            Pass::Before | Pass::BeforeAgain => BTreeMap::new(),
            Pass::After | Pass::Final => principals_of(&account_service_users(host, a)),
        };
        for d in (a.domains.iter()).filter(|d| !d.name.starts_with("*.") && !d.without_site) {
            let closed = matches!(pass, Pass::After | Pass::Final) && is_suspended(a, d);
            let mut links = Vec::new();
            let mut site = |kind: &str, scheme: &str, critical: bool| {
                let given = site_answer(host, &addresses, scheme, &d.name, pass == Pass::Before);
                let (answer, page) = given.unzip();
                if let Some((url, page)) = page.flatten() {
                    links = inner_links(&url, &page);
                }
                let mut c = answered(pass, kind, &d.name, critical, answer);
                if closed && let Some(answer) = &c.after {
                    let stays = answer.starts_with("503 ");
                    (c.state, c.detail) = if stays {
                        (
                            CheckState::Passed,
                            Some("suspended, as at the source".to_owned()),
                        )
                    } else {
                        let detail = "suspended at the source, and it serves here";
                        (CheckState::Failed, Some(detail.to_owned()))
                    };
                }
                c
            };
            out.push(site("site", "http", true));
            // A certificate that names the site, valid or expired, is one a visitor or a proxy
            // before it (Cloudflare in "Full" mode) reached the site with. The panel's default one
            // names the panel's own host, and no site was served with it.
            let given = (pass == Pass::Before)
                .then(|| given_certificate(host, &addresses, &d.name))
                .flatten()
                .filter(|given| {
                    default.as_deref().map(certificate_block) != Some(certificate_block(given))
                        || a.certificates.iter().any(|c| covers(&c.domain, &d.name))
                });
            let own = given
                .and_then(|pem| read_certificate(host, &pem))
                .is_some_and(|(names, _)| names.iter().any(|n| covers(n, &d.name)));
            out.push(site("https", "https", own));
            // An alias shows the pages of its site.
            if d.kind != "alias" && !is_suspended(a, d) && !links.is_empty() {
                inner.push((&d.name, links));
            }
        }
        for c in &a.certificates {
            let served = served_certificate(host, &addresses, &c.domain);
            // One that had expired or named another site served none: a change of it is named, not failed.
            let critical = served.as_ref().is_none_or(|(_, good)| *good);
            out.push(answered(
                pass,
                "certificate",
                &c.domain,
                critical,
                served.map(|(answer, _)| answer),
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
        let dav = match pass {
            Pass::Before | Pass::BeforeAgain => {
                let boxes = || a.mailboxes.iter().map(|m| m.address.to_ascii_lowercase());
                let events = boxes()
                    .filter_map(|m| contacts.entries.get(&m))
                    .sum::<u64>();
                Some((events, boxes().filter_map(|m| contacts.total(&m)).sum()))
            }
            Pass::After | Pass::Final => {
                dav_items(host, &xpanel_home(a).join(account_calendars::STORE))
            }
        };
        // Empty calendars are not carried: there is nothing to compare.
        if let Some((events, cards)) = dav.filter(|n| *n != (0, 0)) {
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
    out.extend(inner_pages(host, &addresses, &inner));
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
    for file in SHELL_FILES.iter().filter(|f| present(host, Path::new(f))) {
        out.push(answered(
            pass,
            "shell",
            file,
            false,
            finds_programs(host, file),
        ));
    }
    if matches!(pass, Pass::After | Pass::Final) {
        out.extend(after_checks(host, plan, &addresses, &client));
    }
    Ok(out)
}

/// Whether a shell that reads `file`, one every shell reads, finds the system's programs afterwards.
fn finds_programs(host: &dyn Host, file: &str) -> Option<String> {
    let found = run_quiet(host, &shell_question(file)).is_some_and(|o| o.ok());
    found.then(|| "finds the system's programs".to_owned())
}

/// Reads `file` in a clean shell of its own and runs a program.
fn shell_question(file: &str) -> Vec<&str> {
    let ask = ". \"$0\" >/dev/null 2>&1; ls / >/dev/null 2>&1";
    let clean = ["env", "-i", "HOME=/root", "PATH=/usr/bin:/bin", "PS1=$ "];
    let shell = ["bash", "--noprofile", "--norc", "-c", ask, file];
    [&["timeout", "-k", "2", "10"][..], &clean, &shell].concat()
}

/// What only the new server answers.
fn after_checks(
    host: &dyn Host,
    plan: &Plan,
    addresses: &[String],
    client: &[String],
) -> Vec<Check> {
    let mut out = Vec::new();
    let (named, points) = panel_points(host);
    for (point, name) in points.iter().zip(PORTALS) {
        out.push(portal(host, addresses, point, named, name));
    }
    out.push(login(host));
    // A site can answer its first page without PHP, by a static page before it.
    let php = xpanel_php_units(host);
    let servers = START_SERVERS.iter().chain(START_SITES).copied();
    for unit in servers.chain(php.iter().map(String::as_str)) {
        let Ok(is) = unit_state(host, unit) else {
            continue;
        };
        if is.loaded() && is.is_enabled() {
            let (state, detail) = if is.running() {
                (CheckState::Passed, None)
            } else {
                let detail = format!("{unit} is enabled and does not run");
                (CheckState::Failed, Some(detail))
            };
            out.push(check("service", unit, state, false, None, None, detail));
        }
    }
    let first = addresses
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let resolves = resolves_names(host, client);
    let mut seen = BTreeSet::new();
    for a in &plan.inventory.accounts {
        out.extend(writes(host, a, &php));
        for c in a
            .certificates
            .iter()
            .filter(|c| seen.insert(c.domain.clone()))
        {
            out.push(tls(host, addresses, &c.domain));
        }
        for u in &a.database_users {
            let name = u.xpanel_name.as_deref().unwrap_or(&u.name);
            let grants = show_grants(host, client, name, signs_in_from(u, resolves));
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
    none_found_is_critical(&mut out);
    let mut domains = BTreeSet::new();
    let open = plan.inventory.accounts.iter().filter(|a| !a.suspended);
    for m in open.flat_map(|a| &a.mailboxes) {
        if domains.insert(m.address.rsplit('@').next().unwrap_or_default()) {
            out.extend(receives(host, &m.address));
        }
    }
    let mailboxes = (plan.inventory.accounts.iter()).any(|a| !a.mailboxes.is_empty());
    // Sites send through it where no mailbox came over too.
    if mailboxes || host.path(Path::new("/etc/postfix/xpanel")).is_dir() {
        out.push(banner(
            host,
            "smtp",
            &first,
            &format!("smtp://{first}:25/"),
            "< 220",
        ));
    }
    if mailboxes {
        out.push(banner(
            host,
            "imap",
            &first,
            &format!("imaps://{first}:993/"),
            "< * OK",
        ));
        out.push(submission(host, &first));
    }
    out
}

/// Whether mail programs outside can send: both of their ports greet on the server's address. The
/// reason they do not is the one xPanel's own page gives.
fn submission(host: &dyn Host, address: &str) -> Check {
    let ports = ["smtp://{}:587/", "smtps://{}:465/"].map(|url| {
        let url = url.replace("{}", address);
        banner(host, "submission", address, &url, "< 220")
    });
    let [clear, tls] = ports;
    if clear.state == CheckState::Passed && tls.state == CheckState::Passed {
        return clear;
    }
    let mut closed = if tls.state == CheckState::Passed {
        clear
    } else {
        tls
    };
    let argv = [XWHMAPI, "GET", "/api/server/services/certificates"];
    if let Ok(view) = api(host, &argv)
        && let Some(why) = view["mailClosed"].as_str()
    {
        closed.detail = Some(why.to_owned());
    }
    closed
}

/// Writes 4 KiB into each folder it is given, reads them back and removes them.
const WRITE_AND_READ: &str = r#"text=$(printf %4096s x)
for dir; do
    file=$(mktemp "$dir/.xpanel-check.XXXXXX") || exit
    printf %s "$text" > "$file" && [ "$(cat "$file")" = "$text" ]
    code=$?
    rm -f "$file"
    [ $code -eq 0 ] || exit $code
done"#;

/// Whether the account can write into its home and into the folder its PHP keeps sessions and
/// uploads in, as its own user: on the server itself, and as each of its PHP pools sees the server.
/// A disk limit that is reached, a wrong owner and a folder that is closed to PHP all show here.
fn writes(host: &dyn Host, a: &Account, php: &[String]) -> Vec<Check> {
    let user = a.xpanel_user.as_deref().unwrap_or(&a.user);
    let home = xpanel_home(a).to_string_lossy().into_owned();
    let sessions = format!("{home}/tmp");
    let pool = format!("xpanel-php-fpm-{user}-");
    let own = php.iter().filter(|unit| {
        let version = unit.strip_prefix(&pool);
        version.is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
    });
    let pools = own.filter_map(|unit| {
        let show = ["systemctl", "show", "--property=MainPID", "--value", unit];
        let said = run_quiet(host, &show)?;
        let pid = String::from_utf8_lossy(&said.stdout).trim().to_owned();
        // One that does not run is named by its own check.
        (pid.parse::<u32>().ok()? > 0).then(|| (unit.clone(), Some(pid)))
    });
    std::iter::once((a.user.clone(), None))
        .chain(pools)
        .map(|(subject, pid)| {
            let mut argv = Vec::new();
            if let Some(pid) = &pid {
                argv.extend(["nsenter", "--mount", "--target", pid, "--"]);
            }
            argv.extend([
                "setpriv",
                "--reuid",
                user,
                "--regid",
                user,
                "--clear-groups",
            ]);
            argv.extend(["--", "sh", "-c", WRITE_AND_READ, "sh", &home, &sessions]);
            let failed = match run(host, &argv) {
                Ok(done) if done.ok() => None,
                Ok(done) => Some(last_line(&done.stderr)),
                Err(e) => Some(e.to_string()),
            };
            let state = match failed {
                None => CheckState::Passed,
                Some(_) => CheckState::Failed,
            };
            let detail =
                failed.map(|why| format!("{user} cannot write into {home} or {sessions}: {why}"));
            check("write", &subject, state, true, None, None, detail)
        })
        .collect()
}

/// One mailbox that Dovecot does not find can be a fault of its own. When it finds none, the
/// server has no mail to give.
fn none_found_is_critical(checks: &mut [Check]) {
    let users = || checks.iter().filter(|c| c.kind == "mail-user");
    if users().all(|c| c.state == CheckState::Failed) {
        for c in checks.iter_mut().filter(|c| c.kind == "mail-user") {
            c.critical = true;
        }
    }
}

/// Whether the source had the domain switched off: with its account, on its own, or as an alias of
/// a site that is.
fn is_suspended(a: &Account, d: &Domain) -> bool {
    let of_alias = |site: &Domain| d.kind == "alias" && d.parent.as_ref() == Some(&site.name);
    a.suspended || d.suspended || a.domains.iter().any(|s| s.suspended && of_alias(s))
}

/// The checks of a pass against the `before` pass, with every check only the new server answers.
/// An answer that differs is judged by `change`, a check not probed before is never passed, and a
/// check that gives no answer now fails. A certificate is critical where the one before was good: a
/// better one now says nothing of what the source served. After a rollback the same server answers
/// again, so every check counts. A suspended site keeps the verdict its answer gave it.
pub fn compare(pass: Pass, before: &[Check], now: Vec<Check>) -> Vec<Check> {
    let again = pass == Pass::BeforeAgain;
    let same =
        |a: &Check, b: &Check| a.kind == b.kind && a.subject.eq_ignore_ascii_case(&b.subject);
    let mut out: Vec<Check> = Vec::with_capacity(now.len());
    for mut c in now {
        if let Some(b) = before.iter().find(|b| same(b, &c)) {
            c.before = b.before.clone();
            let now = c.critical && c.kind != "certificate";
            c.critical = now || b.critical || again;
            if matches!(c.kind.as_str(), "site" | "https") && c.detail.is_some() {
                // A suspended site: its answer now decided it, not the one before.
            } else if b.state == CheckState::NotProbed {
                c.state = CheckState::NotProbed;
                c.detail
                    .get_or_insert_with(|| "not probed before the cutover".to_owned());
            } else if c.state == CheckState::Passed && c.before != c.after {
                let was = c.before.as_deref().unwrap_or("no answer");
                let is = c.after.as_deref().unwrap_or("no answer");
                let mut detail = format!("{was} before, {is} now");
                match change(&c.kind, was, is, again) {
                    Change::Differs if c.kind == "https" && !c.critical => {
                        detail.push_str(
                            ": no certificate names this domain until AutoSSL issues one",
                        );
                    }
                    Change::Differs => c.state = CheckState::Failed,
                    Change::Less => (c.state, c.critical) = (CheckState::Failed, false),
                    Change::Fine => {}
                }
                if let Some(own) = c.detail.take() {
                    detail.push_str(": ");
                    detail.push_str(&own);
                }
                c.detail = Some(detail);
            }
        }
        if c.state == CheckState::Failed && c.after.is_none() {
            c.detail
                .get_or_insert_with(|| "no answer after the cutover".to_owned());
        }
        out.push(c);
    }
    for b in before {
        if !out.iter().any(|c| same(c, b)) {
            out.push(Check {
                state: if b.state == CheckState::NotProbed {
                    CheckState::NotProbed
                } else {
                    CheckState::Failed
                },
                critical: b.critical || again,
                after: None,
                detail: Some("no answer after the cutover".to_owned()),
                ..b.clone()
            });
        }
    }
    out
}

/// Once a run has passed, AutoSSL renews a site's certificate and its owner may set another. Such a
/// one is as good when it names the site and is valid, which the site's `tls` check says.
pub fn accept_renewed(checks: &mut [Check]) {
    let good: Vec<String> = (checks.iter())
        .filter(|c| c.kind == "tls" && c.state == CheckState::Passed)
        .map(|c| c.subject.clone())
        .collect();
    for c in checks {
        if c.kind == "certificate" && c.state == CheckState::Failed && good.contains(&c.subject) {
            c.state = CheckState::Passed;
        }
    }
}

/// What an answer other than the one before the cutover means.
enum Change {
    Fine,
    /// Named as a warning: the site, mailbox or database is here.
    Less,
    Differs,
}

/// Visitors and senders write while the run goes on: a mailbox, a webmail store or a database with
/// more in it is as it was, and one with less is named, unless a table or all of its content is
/// gone. Of a site's inner pages one can be gone by itself, and most of them cannot. A site that
/// gives the same status after other redirects serves: one without a certificate goes to HTTPS
/// only once AutoSSL issued it. One the old web server failed to serve by itself is better off
/// here. HTTPS differs only where it is worse.
fn change(kind: &str, was: &str, is: &str, again: bool) -> Change {
    // Not 503, which a site that its owner closed for a while answers too.
    // Cloudflare answers 52x for a server it does not reach.
    const FAILED: [&str; 5] = ["421", "500", "502", "504", "52"];
    let serves = |answer: &str| answer.starts_with(['2', '3']);
    let status = |answer: &str| answer.split(' ').next().map(str::to_owned);
    let counts = |answer: &str| -> Vec<u64> {
        answer
            .split(", ")
            .filter_map(|part| part.split(' ').next()?.parse().ok())
            .collect()
    };
    match kind {
        "https" if !(serves(was) && !serves(is)) => Change::Fine,
        "site" if !again && status(was) == status(is) => Change::Less,
        "site" if !again && serves(is) && FAILED.iter().any(|s| was.starts_with(s)) => Change::Fine,
        "mailbox" | "webmail" | "database" => match (&counts(was)[..], &counts(is)[..]) {
            ([.., held], [.., 0]) if *held > 0 => Change::Differs,
            ([tables, _], [now, _]) if now < tables => Change::Differs,
            ([.., held], [.., now]) if now < held => Change::Less,
            ([.., _], [.., _]) => Change::Fine,
            _ => Change::Differs,
        },
        "pages" => match (&counts(was)[..], &counts(is)[..]) {
            ([held], [now]) if now >= held => Change::Fine,
            ([held], [now]) if *held < 2 || now * 2 >= *held => Change::Less,
            _ => Change::Differs,
        },
        // Every entry comes into a store of its own here, where a device may have added one since.
        "dav" if counts(was).len() == counts(is).len() => {
            let less = counts(was)
                .iter()
                .zip(counts(is))
                .any(|(was, is)| is < *was);
            if less { Change::Differs } else { Change::Fine }
        }
        _ => Change::Differs,
    }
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
pub(super) fn server_addresses(host: &dyn Host) -> Vec<String> {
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

/// The status of `<scheme>://<domain>/` and the redirects before it, asked on each of the server's
/// addresses in turn: some web servers listen on the server's own address only. With `page`, also
/// the address the answer came from and the page itself.
fn site_answer(
    host: &dyn Host,
    addresses: &[String],
    scheme: &str,
    domain: &str,
    page: bool,
) -> Option<(String, Option<(String, String)>)> {
    let (out, write) = if page {
        (
            "-",
            "\n%{url_effective}\n%{http_code} after %{num_redirects} redirects",
        )
    } else {
        ("/dev/null", "%{http_code} after %{num_redirects} redirects")
    };
    for address in addresses {
        let (http, https) = (
            format!("{domain}:80:{address}"),
            format!("{domain}:443:{address}"),
        );
        let url = format!("{scheme}://{domain}/");
        // The rate keeps a page without an end from filling the memory in the time it has.
        let argv = [
            "curl",
            "-g",
            "-s",
            "-k",
            "-L",
            "--limit-rate",
            "2M",
            "--max-redirs",
            "3",
            "-o",
            out,
            "--connect-timeout",
            "5",
            "-m",
            "20",
            "-w",
            write,
            "--resolve",
            &http,
            "--resolve",
            &https,
            &url,
        ];
        let said = run_quiet(host, &argv)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        let mut parts = said.rsplitn(3, '\n');
        let answer = parts.next().unwrap_or_default().to_owned();
        if !answer.is_empty() && !answer.starts_with("000") {
            let from = parts.next().map(str::to_owned);
            let page = from.map(|url| (url, parts.next().unwrap_or_default().to_owned()));
            return Some((answer, page));
        }
    }
    None
}

/// The inner pages that `page`, a site's first page at `base`, links to on the same name, and the files it is shown with:
/// a few of each, of different parts and kinds first. A link that does something is left out.
fn inner_links(base: &str, page: &str) -> Vec<String> {
    let Some((scheme, rest)) = base.split_once("://") else {
        return Vec::new();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (name, path) = rest.split_once('/').unwrap_or((rest, ""));
    let folder = path.rfind('/').map_or("", |end| &path[..=end]);
    let (mut pages, mut files) = (Vec::new(), Vec::new());
    for tag in page.split('<').skip(1) {
        let tag = tag.split('>').next().unwrap_or(tag);
        let lower = tag.to_ascii_lowercase();
        let (attribute, list, kinds) = match lower.split_ascii_whitespace().next() {
            Some("a") => ("href=", &mut pages, &["", "php", "html", "htm"][..]),
            Some("link") => ("href=", &mut files, &["css"][..]),
            Some("script" | "img") => (
                "src=",
                &mut files,
                &["js", "png", "jpg", "jpeg", "gif", "svg", "webp"][..],
            ),
            _ => continue,
        };
        // Not `data-src=`.
        let Some(value) = lower
            .match_indices(attribute)
            .find(|(i, _)| lower[..*i].ends_with(|c: char| c.is_ascii_whitespace()))
            .map(|(i, _)| &tag[i + attribute.len()..])
        else {
            continue;
        };
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
            _ => value.split_ascii_whitespace().next(),
        };
        let value = value.unwrap_or_default().trim();
        let value = value.replace("&amp;", "&").replace("&#038;", "&");
        let value = value.split('#').next().unwrap_or_default();
        let link = if let Some(rest) = value.strip_prefix("//") {
            format!("{scheme}://{rest}")
        } else if value.contains("://") {
            value.to_owned()
        } else if value.starts_with('/') {
            format!("{scheme}://{name}{value}")
        } else if value.starts_with('?') {
            format!("{scheme}://{name}/{path}{value}")
        } else if value.is_empty() || value.split('/').next().is_some_and(|f| f.contains(':')) {
            continue; // `mailto:`, `javascript:`, `data:`
        } else {
            format!("{scheme}://{name}/{folder}{value}")
        };
        let Some((of, at)) = link
            .strip_prefix("http://")
            .or(link.strip_prefix("https://"))
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        let file = at.split('?').next().unwrap_or(at).rsplit('/').next();
        let kind = file.and_then(|f| f.rsplit_once('.')).map_or("", |(_, k)| k);
        let acts = link.to_ascii_lowercase();
        if of != name
            || at.is_empty()
            || link == base
            || link.len() > 500
            || link.contains(|c: char| c.is_whitespace() || c.is_control())
            || !kinds.contains(&kind.to_ascii_lowercase().as_str())
            || ACTING_LINKS.iter().any(|word| acts.contains(word))
            || list.iter().any(|(_, known)| *known == link)
        {
            continue;
        }
        let part = at.split(['/', '?']).next().unwrap_or(at);
        let sort = if attribute == "href=" && kind != "css" {
            part
        } else {
            kind
        };
        list.push((sort.to_owned(), link));
    }
    let few = |list: Vec<(String, String)>, most: usize| {
        let mut seen = BTreeSet::new();
        let (first, more): (Vec<_>, Vec<_>) =
            (list.into_iter()).partition(|(sort, _)| seen.insert(sort.clone()));
        first
            .into_iter()
            .chain(more)
            .take(most)
            .map(|(_, link)| link)
    };
    few(pages, INNER_PAGES)
        .chain(few(files, INNER_FILES))
        .collect()
}

/// The status each of `urls` answers, four of them asked at once. One without an answer is missing.
fn statuses(host: &dyn Host, addresses: &[String], urls: &[&str]) -> BTreeMap<String, String> {
    if urls.is_empty() {
        return BTreeMap::new();
    }
    let mut argv = vec![
        "xargs", "-d", "\\n", "-P", "4", "-I", "{}", "sh", "-c", ASK_STATUS, "{}",
    ];
    argv.extend(addresses.iter().map(String::as_str));
    // xargs ends with an error when one of the pages gives none.
    let said = host.run(&argv, Some(urls.join("\n").as_bytes()));
    let said = said.map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&said)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(status, _)| *status != "000")
        .map(|(status, url)| (url.to_owned(), status.to_owned()))
        .collect()
}

/// Whether a page answers: with itself, or by leading to another, as one behind a sign-in does.
fn page_answers(status: &str) -> bool {
    status.starts_with(['2', '3'])
}

/// The inner pages of each site that answer before the cutover: their number, and in `detail` their addresses.
fn inner_pages(host: &dyn Host, addresses: &[String], sites: &[(&str, Vec<String>)]) -> Vec<Check> {
    let all: Vec<&str> = (sites.iter().flat_map(|(_, urls)| urls))
        .map(String::as_str)
        .collect();
    let said = statuses(host, addresses, &all);
    let answers = |url: &&String| said.get(*url).is_some_and(|status| page_answers(status));
    (sites.iter())
        .filter_map(|(site, urls)| {
            let served: Vec<&str> = urls.iter().filter(answers).map(String::as_str).collect();
            let (n, list) = (served.len(), served.join(" "));
            let mut c = answered(
                Pass::Before,
                "pages",
                site,
                true,
                Some(format!("{n} answer")),
            );
            c.detail = Some(list);
            (n > 0).then_some(c)
        })
        .collect()
}

/// Asks the inner pages that answered before the cutover again: how many do now, and in `detail` those that do not.
pub fn inner_pages_again(host: &dyn Host, pass: Pass, before: &[Check]) -> Vec<Check> {
    let sites: Vec<(&str, Vec<&str>)> = (before.iter())
        .filter(|c| c.kind == "pages")
        .filter_map(|c| {
            Some((
                c.subject.as_str(),
                c.detail.as_deref()?.split(' ').collect(),
            ))
        })
        .collect();
    let all: Vec<&str> = sites.iter().flat_map(|(_, urls)| urls).copied().collect();
    let said = statuses(host, &server_addresses(host), &all);
    (sites.iter())
        .map(|(site, urls)| {
            let lost: Vec<String> = (urls.iter())
                .map(|url| (url, said.get(*url).map_or("no answer", String::as_str)))
                .filter(|(_, status)| !page_answers(status))
                .map(|(url, status)| format!("{url} {status}"))
                .collect();
            let n = urls.len() - lost.len();
            let mut c = answered(pass, "pages", site, true, Some(format!("{n} answer")));
            c.detail = (!lost.is_empty()).then(|| lost.join(", "));
            c
        })
        .collect()
}

/// Message files of a Maildir: those in `cur` and `new`, its own and those of its folders
/// (`.Sent`, `.Archive.2025`). cPanel's default inbox holds the other mailboxes' domain folders
/// beside them, which are not its own. Links are not followed; None when the folder is not there.
pub(crate) fn count_messages(dir: &Path) -> Option<u64> {
    let below = |dir: &Path, folders: bool| -> Vec<(String, PathBuf)> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries
            .filter(|e| {
                e.file_type()
                    .is_ok_and(|t| t.is_dir() == folders && !t.is_symlink())
            })
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect()
    };
    let messages = |dir: &Path| {
        ["cur", "new"]
            .map(|f| below(&dir.join(f), false).len() as u64)
            .iter()
            .sum::<u64>()
    };
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let folders = below(dir, true);
    let own = folders.iter().filter(|(name, _)| name.starts_with('.'));
    Some(messages(dir) + own.map(|(_, path)| messages(path)).sum::<u64>())
}

fn present(host: &dyn Host, path: &Path) -> bool {
    std::fs::symlink_metadata(host.path(path)).is_ok()
}

/// The contacts each mailbox holds at the source, store by store: Roundcube's databases
/// (`<database>.contacts`), Plesk's Horde and HestiaCP's SnappyMail ([`own_store`]), CyberPanel's
/// `cyberpanel.wm_contacts`, a cPanel mailbox's own `~/etc/<d>/<l>.rcube.db` and its address books
/// in cPanel's calendar server, `~/.caldav`.
/// The panel's databases stay until `cleanup`, so after the cutover these are still the source.
#[derive(Debug, Default)]
struct Contacts {
    stores: BTreeMap<String, Vec<(String, u64)>>,
    /// The events, tasks and journal entries that cPanel's calendar server keeps for a mailbox.
    entries: BTreeMap<String, u64>,
    /// Stores whose contacts cannot be counted through a fault of their own, with the reason. They are named and do
    /// not fail a run: a customer can damage the file of a mailbox or plant one.
    unread: Vec<(String, String)>,
}

impl Contacts {
    /// Fails where this server is the reason that a mailbox's file gives no number. A return goes to its end all the
    /// same: there the missing answer fails the mailbox's check.
    fn read(host: &dyn Host, plan: &Plan, client: &[String], pass: Pass) -> Result<Self> {
        let mut c = Self::default();
        let mut add = |address: String, store: String, n: u64| {
            c.stores
                .entry(address.to_ascii_lowercase())
                .or_default()
                .push((store, n));
        };
        // The old panel's name of the server: the conversion gives the server another one.
        let accounts = &plan.inventory.accounts;
        let mut names = server_addresses(host);
        names.extend(plan.server.hostname.clone());
        names.extend(
            accounts
                .iter()
                .flat_map(|a| a.domains.iter().map(|d| d.name.clone())),
        );
        for db in stack::WEBMAIL_DATABASES {
            let statement = format!(
                "SELECT HEX(u.username), COUNT(c.contact_id), HEX(u.mail_host) FROM `{db}`.users u LEFT JOIN `{db}`.contacts c ON c.user_id = u.user_id AND c.del = 0 GROUP BY u.user_id, u.username, u.mail_host"
            );
            let rows = sql(host, client, &statement);
            if rows.is_none() && has_table(host, client, db, "contacts") {
                let why = "the database gives no number of its contacts".to_owned();
                c.unread.push((format!("{db}.contacts"), why));
            }
            for r in rows.unwrap_or_default() {
                let user = r.first().and_then(|h| unhex(h));
                let n = r.get(1).and_then(|n| n.parse::<u64>().ok());
                let at = r.get(2).and_then(|h| unhex(h)).unwrap_or_default();
                if !own_mail_host(&at, &names) {
                    continue;
                }
                if let (Some(user), Some(n)) = (user, n) {
                    add(user, format!("{db}.contacts"), n);
                }
            }
        }
        if let Some((db, table, statement)) = own_store(plan.detection.panel) {
            let store = format!("{db}.{table}");
            let rows = sql(host, client, statement);
            if rows.is_none() && has_table(host, client, db, table) {
                let why = "the database gives no number of its contacts".to_owned();
                c.unread.push((store.clone(), why));
            }
            for r in rows.unwrap_or_default() {
                let user = r.first().and_then(|h| unhex(h));
                let n = r.get(1).and_then(|n| n.parse::<u64>().ok());
                if let (Some(user), Some(n)) = (user, n) {
                    add(user, store.clone(), n);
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
                let own = m.own_inbox.then(|| a.user.clone());
                let own_file = own.as_ref().map(|login| format!("{login}.rcube.db"));
                let files = std::iter::once(format!("{domain}/{local}.rcube.db")).chain(own_file);
                for file in files.map(|file| Path::new("etc").join(file)) {
                    match rcube_contacts(host, &home, &file) {
                        Ok(n) => add(m.address.clone(), home.join(file).display().to_string(), n),
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        Err(e) if e.kind() == ErrorKind::InvalidData => {
                            let why = "the webmail file is damaged, too large, in use or no plain file: its contacts are not counted";
                            let store = format!("{} in {}", m.address, file.display());
                            c.unread.push((store, why.to_owned()));
                        }
                        Err(_) if pass == Pass::BeforeAgain => {}
                        Err(e) => {
                            let what = format!("count the contacts of {}", m.address);
                            return Err(LifecycleError::io(what, e));
                        }
                    }
                }
                let users: Vec<String> = std::iter::once(m.address.clone()).chain(own).collect();
                let real = host.path(&home);
                let held = std::fs::symlink_metadata(&real)
                    .and_then(|home| account_calendars::count(&real, &users, home.uid()));
                let held = match held {
                    Ok(held) => held,
                    Err(e) if e.kind() == ErrorKind::NotFound => Default::default(),
                    Err(_) if pass == Pass::BeforeAgain => Default::default(),
                    Err(e) => {
                        let what = format!("count the calendar entries of {}", m.address);
                        return Err(LifecycleError::io(what, e));
                    }
                };
                let store = Path::new(".caldav").join(&m.address);
                // Each cPanel mailbox gets its calendar and address book with its first visit: an empty one has
                // nothing to compare.
                if held.cards > 0 {
                    add(
                        m.address.clone(),
                        home.join(&store).display().to_string(),
                        held.cards,
                    );
                }
                if held.entries > 0 {
                    c.entries
                        .insert(m.address.to_ascii_lowercase(), held.entries);
                }
                if held.unread > 0 {
                    let store = format!("{} in {}", m.address, store.display());
                    let why = format!(
                        "{} files or entries of the calendar server are damaged, too large or no plain file: they are not counted",
                        held.unread
                    );
                    c.unread.push((store, why));
                }
            }
        }
        Ok(c)
    }

    /// Every contact of the mailbox at the source; None when no store names it.
    fn total(&self, address: &str) -> Option<u64> {
        self.stores
            .get(&address.to_ascii_lowercase())
            .map(|s| s.iter().map(|(_, n)| n).sum())
    }
}

/// The database and table of the second webmail that `panel` installs beside Roundcube, and the statement for the
/// contacts of each of its users. A row of Horde's names an address book, or its user in an old one.
fn own_store(panel: Panel) -> Option<(&'static str, &'static str, &'static str)> {
    match panel {
        Panel::Plesk => Some((
            "horde",
            "turba_objects",
            "SELECT HEX(COALESCE(s.share_owner, o.owner_id)), COUNT(*) FROM horde.turba_objects o LEFT JOIN (SELECT share_name, MAX(share_owner) AS share_owner FROM horde.turba_sharesng GROUP BY share_name) s ON s.share_name = o.owner_id WHERE COALESCE(o.object_type, '') <> 'Group' GROUP BY 1",
        )),
        Panel::Hestia => Some((
            "snappymail",
            "rainloop_ab_contacts",
            "SELECT HEX(u.rl_email), COUNT(c.id_contact) FROM snappymail.rainloop_users u LEFT JOIN snappymail.rainloop_ab_contacts c ON c.id_user = u.id_user AND c.deleted = 0 GROUP BY u.id_user, u.rl_email",
        )),
        _ => None,
    }
}

/// Whether the mail server a Roundcube user signed in to is this one, by its own `names` and those of its sites. A
/// user of another server has no mailbox here that could hold the contacts.
fn own_mail_host(at: &str, names: &[String]) -> bool {
    let at = at.to_ascii_lowercase();
    let at = at.rsplit_once("://").map_or(at.as_str(), |(_, host)| host);
    let bare = at.split(':').next().unwrap_or_default();
    matches!(
        bare,
        "" | "localhost" | "localhost.localdomain" | "127.0.0.1" | "["
    ) || names.iter().any(|n| {
        let n = n.to_ascii_lowercase();
        bare == n
            || at == n
            || bare
                .strip_suffix(&n)
                .is_some_and(|below| below.ends_with('.'))
    })
}

/// Whether the database server has this table, whose rows it gave no answer about.
fn has_table(host: &dyn Host, client: &[String], database: &str, table: &str) -> bool {
    let statement = format!(
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = '{database}' AND TABLE_NAME = '{table}'"
    );
    sql(host, client, &statement)
        .and_then(|r| r.first()?.first()?.parse::<u64>().ok())
        .is_some_and(|n| n > 0)
}

/// Contacts in CyberPanel's webmail table by mailbox. Its mailbox column is the one text column
/// whose every value is a mailbox of the plan; an error says why the rows cannot be counted.
fn cyberpanel_contacts(
    host: &dyn Host,
    client: &[String],
    addresses: &BTreeSet<String>,
) -> std::result::Result<BTreeMap<String, u64>, String> {
    let rows = match sql(host, client, "SELECT COUNT(*) FROM cyberpanel.wm_contacts")
        .and_then(|r| r.first()?.first()?.parse::<u64>().ok())
    {
        None if has_table(host, client, "cyberpanel", "wm_contacts") => {
            return Err("the table gives no number of its contacts".to_owned());
        }
        None | Some(0) => return Ok(BTreeMap::new()),
        Some(rows) => rows,
    };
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

/// The contacts in the Roundcube file `file` below a cPanel account's home. The kind of an error says whose fault it
/// is, as [`account_database::open`] has it.
fn rcube_contacts(host: &dyn Host, home: &Path, file: &Path) -> std::io::Result<u64> {
    let home = host.path(home);
    let uid = std::fs::symlink_metadata(&home)?.uid();
    let private = host.path(Path::new(JOURNAL_DIR));
    let db = account_database::open(&home, file, uid, &private, RCUBE_MAX_TIME)?;
    account_database::webmail_contacts(&db)
}

/// Events (`.ics`) and cards (`.vcf`) in the calendar and contact store here, links not followed; None when the folder
/// is not there.
fn dav_items(host: &dyn Host, dir: &Path) -> Option<(u64, u64)> {
    fn walk(dir: &Path, depth: usize, n: &mut (u64, u64)) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name();
            let name = name.to_string_lossy();
            if !account_calendars::is_entry(&name) {
                continue;
            }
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
            .join(account_calendars::STORE)
            .join(principal),
    );
    let mut n = None;
    for book in safe_path::names(&root).ok()? {
        let book = root.join(book);
        let props = safe_path::read(&book.join(".Radicale.props"), 64 << 10).unwrap_or_default();
        if !String::from_utf8_lossy(&props).contains("VADDRESSBOOK") {
            continue;
        }
        let cards = safe_path::names(&book).unwrap_or_default();
        let cards = (cards.iter().map(|c| c.to_string_lossy()))
            .filter(|c| account_calendars::is_entry(c) && c.ends_with(".vcf"));
        *n.get_or_insert(0) += cards.count() as u64;
    }
    n
}

/// Where a backup archive is after the cutover: where it lay, in the account's
/// `backups/<panel>/`, or at its place in the renamed home.
fn backup_here(host: &dyn Host, a: &Account, panel: &str, archive: &Path) -> Option<PathBuf> {
    let home = xpanel_home(a);
    let name = archive.file_name()?;
    let moved = archive.starts_with(&a.home).then(|| moved(a, archive));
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

/// The settings a login with a password, a scheduled job and `sudo` read, and where their
/// modules lie.
const LOGIN_SETTINGS: [&str; 11] = [
    "sshd",
    "login",
    "su",
    "sudo",
    "crond",
    "cron",
    "system-auth",
    "password-auth",
    "common-auth",
    "common-account",
    "common-session",
];
const LOGIN_MODULES: [&str; 4] = [
    "/usr/lib64/security",
    "/usr/lib/x86_64-linux-gnu/security",
    "/usr/lib/aarch64-linux-gnu/security",
    "/usr/lib/security",
];

/// Whether every module a login needs is installed. One that went with the old panel's packages
/// refuses every login that names it: the server's owner would be locked out.
fn login(host: &dyn Host) -> Check {
    let mut missing = Vec::new();
    for name in LOGIN_SETTINGS {
        let file = Path::new("/etc/pam.d").join(name);
        let text = std::fs::read_to_string(host.path(&file)).unwrap_or_default();
        for line in text.lines() {
            // `auth required pam_unix.so`; a first `-` lets the module be missing.
            let mut words = line.split_whitespace();
            let kind = words.next().unwrap_or("#");
            if kind.starts_with(['-', '#'])
                || !matches!(words.next(), Some("required" | "requisite"))
            {
                continue;
            }
            let Some(module) = words.next() else { continue };
            if !LOGIN_MODULES
                .iter()
                .any(|dir| present(host, &Path::new(dir).join(module)))
            {
                missing.push(format!("{module} of {}", file.display()));
            }
        }
    }
    let (state, detail) = if missing.is_empty() {
        (CheckState::Passed, None)
    } else {
        let detail = format!("logins are refused without {}", missing.join(", "));
        (CheckState::Failed, Some(detail))
    };
    check("login", "/etc/pam.d", state, true, None, None, detail)
}

/// The three panels at the name and the ports they were given with their certificate, and whether
/// they have a name yet.
fn panel_points(host: &dyn Host) -> (bool, Vec<tls::ManagementProfile>) {
    let saved = |file: &str| -> Option<Value> {
        serde_json::from_slice(&std::fs::read(host.path(Path::new(file))).ok()?).ok()
    };
    let config = saved(tls::PATH_CONFIG).and_then(|v| tls::validate_management_tls_config(&v).ok());
    let access = saved(tls::PATH_ACCESS).and_then(|v| tls::validate_management_access(&v).ok());
    let main = config.map(|c| c.hostname);
    let points = tls::profiles_of(
        main.as_deref().unwrap_or_default(),
        access.unwrap_or_default(),
    );
    (main.is_some(), points)
}

/// Whether a portal answers. Its API must answer on the server itself; its public port must not
/// answer wrongly, and is named when nothing answers there: NGINX opens it once the management
/// certificate is set. It is asked by the panel's own name: any other, and the address, is led there.
fn portal(
    host: &dyn Host,
    addresses: &[String],
    point: &tls::ManagementProfile,
    named: bool,
    name: &str,
) -> Check {
    let (port, backend) = (point.port, point.backend);
    let result = |ok: bool, code: Option<String>, detail: Option<String>| {
        let state = if ok {
            CheckState::Passed
        } else {
            CheckState::Failed
        };
        let subject = format!("{name} on {port}");
        check("portal", &subject, state, true, None, code, detail)
    };
    let local = format!("http://127.0.0.1:{backend}/api/health");
    let local_code = match health(host, &local, None) {
        Some((code, true)) => code,
        Some((code, false)) => {
            let detail = format!("{local} answered {code}");
            return result(false, Some(code), Some(detail));
        }
        None => return result(false, None, Some(format!("{local} did not answer"))),
    };
    for address in addresses {
        let at = if named { &point.host } else { address };
        let url = format!("https://{at}:{port}/api/health");
        let resolve = named.then(|| format!("{at}:{port}:{address}"));
        match health(host, &url, resolve.as_deref()) {
            Some((code, true)) => return result(true, Some(code), None),
            Some((code, false)) => {
                let detail = format!("{url} answered {code}");
                return result(false, Some(code), Some(detail));
            }
            None => {}
        }
    }
    let detail = format!(
        "{name} answers on the server itself; its public port {port} opens once the management certificate is set (xpanel-ctl tls apply)"
    );
    result(true, Some(local_code), Some(detail))
}

/// The status `url` answers with, its name found at `resolve` (`name:port:address`), and whether it is the API's own
/// `ok`; None without an answer. An API that starts quarantined says `ok` too, but it refuses every other request.
fn health(host: &dyn Host, url: &str, resolve: Option<&str>) -> Option<(String, bool)> {
    let mut argv = vec!["curl", "-s", "-k", "-m", "10", "-o", "-"];
    argv.extend(["-w", "\n%{http_code}"]);
    argv.extend(resolve.into_iter().flat_map(|r| ["--resolve", r]));
    argv.push(url);
    let o = run_quiet(host, &argv)?;
    let text = String::from_utf8_lossy(&o.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    let code = code.trim();
    let answered = !code.is_empty() && code != "000";
    answered.then(|| {
        let body = body.replace(' ', "");
        if body.contains("\"lifecycle\":\"quarantined\"") {
            return (format!("{code}, quarantined"), false);
        }
        let ok = code == "200" && body.contains("\"ok\":true");
        (code.to_owned(), ok)
    })
}

/// The certificate the server gives for `domain`: its names must cover the domain, and it must
/// not have expired.
fn tls(host: &dyn Host, addresses: &[String], domain: &str) -> Check {
    let shown =
        given_certificate(host, addresses, domain).and_then(|pem| read_certificate(host, &pem));
    let Some((names, until)) = shown else {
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
    let covered = names.iter().any(|n| covers(n, domain));
    let until = until.as_deref();
    let valid = until.and_then(not_after).is_some_and(|end| end > now());
    let after = until.map(|u| format!("{} until {u}", names.join(" ")));
    let detail = match (covered, valid) {
        (true, true) => None,
        (false, _) => Some(format!(
            "its names ({}) do not cover {domain}",
            names.join(", ")
        )),
        (true, false) => Some("it has expired: renew it with AutoSSL".to_owned()),
    };
    let state = if detail.is_none() {
        CheckState::Passed
    } else {
        CheckState::Failed
    };
    check("tls", domain, state, false, None, after, detail)
}

/// The names a certificate covers, in lower case, and its end date.
pub(super) fn read_certificate(
    host: &dyn Host,
    pem: &[u8],
) -> Option<(Vec<String>, Option<String>)> {
    let argv = [
        "openssl",
        "x509",
        "-noout",
        "-ext",
        "subjectAltName",
        "-enddate",
    ];
    let read = host.run(&argv, Some(pem)).ok().filter(|o| o.ok())?;
    let shown = String::from_utf8_lossy(&read.stdout);
    let until = shown.lines().find_map(|l| l.strip_prefix("notAfter="));
    Some((dns_names(&shown), until.map(str::to_owned)))
}

/// The host names in what `openssl x509 -ext subjectAltName` printed, in lower case.
fn dns_names(shown: &str) -> Vec<String> {
    shown
        .lines()
        .flat_map(|l| l.split(','))
        .filter_map(|n| n.trim().strip_prefix("DNS:"))
        .map(|n| n.trim().to_ascii_lowercase())
        .collect()
}

/// The certificate in what `openssl s_client` printed, without what differs in each connection.
fn certificate_block(given: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(given);
    let start = text.find("-----BEGIN CERTIFICATE-----")?;
    let block = &text[start..];
    let end = block.find("-----END CERTIFICATE-----")?;
    Some(block[..end].to_owned())
}

/// What `openssl s_client` was given for `domain` on the first of the server's addresses that
/// gives a certificate: some web servers listen on the server's own address only.
fn given_certificate(host: &dyn Host, addresses: &[String], domain: &str) -> Option<Vec<u8>> {
    addresses.iter().find_map(|address| {
        let connect = format!("{address}:443");
        host.run(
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
        .filter(|o| String::from_utf8_lossy(&o.stdout).contains("-----BEGIN CERTIFICATE-----"))
        .map(|o| o.stdout)
    })
}

/// The domains of the accounts' certificates for which this server gives one that browsers refuse.
pub(super) fn refused_certificates(host: &dyn Host, accounts: &[Account]) -> Vec<String> {
    let addresses = server_addresses(host);
    accounts
        .iter()
        .flat_map(|a| &a.certificates)
        .filter(|c| served_certificate(host, &addresses, &c.domain).is_some_and(|(_, good)| !good))
        .map(|c| c.domain.clone())
        .collect()
}

/// The certificate the server gives for `domain`: its SHA-256 fingerprint and end date, and
/// whether it was good then: it had not expired and names the domain (OpenLiteSpeed gives another
/// site's where it did not load the site's own). One of an authority this server does not know counts
/// as good: a proxy in front of the site may ask for exactly that one.
fn served_certificate(
    host: &dyn Host,
    addresses: &[String],
    domain: &str,
) -> Option<(String, bool)> {
    let pem = given_certificate(host, addresses, domain)?;
    let read = host
        .run(
            &[
                "openssl",
                "x509",
                "-noout",
                "-fingerprint",
                "-sha256",
                "-enddate",
                "-ext",
                "subjectAltName",
            ],
            Some(&pem),
        )
        .ok()
        .filter(|o| o.ok())?;
    let shown = String::from_utf8_lossy(&read.stdout).into_owned();
    let fingerprint = shown.lines().find_map(|l| {
        l.split_once("Fingerprint=")
            .map(|(_, f)| f.trim().to_owned())
    })?;
    let until = shown.lines().find_map(|l| l.strip_prefix("notAfter="))?;
    let good = not_after(until).is_some_and(|end| end > now())
        && dns_names(&shown).iter().any(|n| covers(n, domain));
    Some((format!("sha256 {fingerprint} until {until}"), good))
}

/// Whether a certificate name covers a host name: the same, or a wildcard of its parent.
pub(crate) fn covers(name: &str, domain: &str) -> bool {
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

/// Whether the mail server takes mail for an address, asked with `VRFY`, which it answers as it does
/// a recipient; nothing is sent. None where the server does not answer that question (502).
fn receives(host: &dyn Host, address: &str) -> Option<Check> {
    let url = "smtp://127.0.0.1:25/";
    let argv = ["curl", "-sS", "-m", "20", "--mail-rcpt", address, url];
    let said = match run_quiet(host, &argv) {
        Some(o) if o.ok() => None,
        Some(o) => Some(last_line(&o.stderr)),
        None => Some("curl did not run".to_owned()),
    };
    if said.as_ref().is_some_and(|s| s.ends_with(" 502")) {
        return None;
    }
    let state = if said.is_none() {
        CheckState::Passed
    } else {
        CheckState::Failed
    };
    let detail = said.map(|s| format!("the mail server does not take mail for it: {s}"));
    let kind = "mail-accepted";
    Some(check(kind, address, state, true, None, None, detail))
}

/// Whether the database server looks up the name of an address that connects.
fn resolves_names(host: &dyn Host, client: &[String]) -> bool {
    sql(host, client, "SELECT @@skip_name_resolve").is_some_and(|rows| {
        rows.first()
            .and_then(|r| r.first())
            .is_some_and(|v| v == "0")
    })
}

/// The host a database user signs in from here. xPanel keeps its users at `localhost`, which is
/// also what a server that looks names up calls a connection from 127.0.0.1.
fn host_here(source: &str, resolves: bool) -> &str {
    if resolves && source == "127.0.0.1" {
        "localhost"
    } else {
        source
    }
}

/// The host `u` signs in from here.
fn signs_in_from(u: &DatabaseUser, resolves: bool) -> &str {
    host_here(u.xpanel_host.as_deref().unwrap_or(&u.host), resolves)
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

/// `GRANT SELECT, INSERT ON `bob\_wp`.* TO ...` as (`bob_wp`, [SELECT, INSERT]); None for a right
/// on a single table.
fn parse_grant(line: &str) -> Option<(String, Vec<String>)> {
    let rest = line.strip_prefix("GRANT ")?;
    let (privs, rest) = rest.split_once(" ON ")?;
    let (target, _) = rest.split_once(" TO ")?;
    let db = target.strip_suffix(".*")?;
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

/// Kinds whose `not-carried` fails the verification: what the account is, and its customers'
/// data.
const CRITICAL_KINDS: [&str; 10] = [
    "account",
    "domain",
    "mailbox",
    "database",
    "database-user",
    "grant",
    "webmail",
    "dav",
    "mailing-list",
    "backup",
];

/// Whether a row fails the verification: an account, domain, mailbox, database, database user,
/// grant, webmail data, calendar or contact store, mailing list or backup that is not carried.
/// Every other kind is a warning: the sites, mail and data are here, and the item is set again.
pub fn is_critical(row: &Mapping) -> bool {
    row.state == MappingState::NotCarried && CRITICAL_KINDS.contains(&row.kind.as_str())
}

/// For every account, each item as the source had it and as xPanel holds it now: read from
/// xPanel's saved state through `xwhmapi` (and `xuapi` for the account's own schedule) and from
/// the database and mail servers, never from the plan alone.
pub fn mapping(host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
    let server = Server::read(host);
    let contacts = Contacts::read(host, plan, &server.client, Pass::After)?;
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
    resolves: bool,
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
            resolves: resolves_names(host, &client),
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
                &[
                    XWHMAPI,
                    "GET",
                    &format!("/api/accounts/{user}/certificates"),
                ],
            )
            .map(|d| list(&d["certificates"]).cloned().collect())
            .unwrap_or_default(),
            // From the saved list: a closed account, or one whose plan has no tasks, may not ask.
            cron: std::fs::read(host.path(&Path::new(STATE_ROOT).join(account_cron(user))))
                .ok()
                .and_then(|saved| serde_json::from_slice(&saved).ok())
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
            let at = signs_in_from(u, server.resolves);
            if let Some(g) = show_grants(host, &server.client, &name, at) {
                held.grants.insert((name, at.to_owned()), g);
            }
        }
        held
    }
}

/// A job of xPanel's API as the plan holds a task.
fn cron_line(job: &Value) -> Option<String> {
    Some(format!(
        "{} {}",
        text(&job["schedule"])?,
        text(&job["command"])?
    ))
}

/// Switches on the tasks that ran under the old panel, which the import left paused: how many, and
/// what xPanel refused. The old schedule is gone by now, so none of them runs twice.
pub fn resume_tasks(host: &dyn Host, plan: &Plan) -> Result<(usize, Vec<String>)> {
    let (mut resumed, mut refused) = (0, Vec::new());
    for a in plan.inventory.accounts.iter().filter(|a| !a.suspended) {
        let ran: Vec<&str> = (a.cron_jobs.iter())
            .filter(|j| j.held.is_none())
            .map(|j| j.line.as_str())
            .collect();
        if ran.is_empty() {
            continue;
        }
        let user = a.xpanel_user.as_deref().unwrap_or(&a.user);
        let who = format!("--user={user}");
        let jobs = match api(host, &[XUAPI, &who, "GET", "/api/account/cron"]) {
            Ok(data) => list(&data["jobs"]).cloned().collect::<Vec<_>>(),
            Err(why) => {
                refused.push(format!("{user}: {why}"));
                continue;
            }
        };
        for job in jobs.iter().filter(|j| j["enabled"] == Value::Bool(false)) {
            let (Some(line), Some(id)) = (cron_line(job), text(&job["id"])) else {
                continue;
            };
            if !ran.contains(&line.as_str()) {
                continue;
            }
            let route = format!("/api/account/cron/{id}");
            match api(
                host,
                &[XUAPI, "--no-wait", &who, "PATCH", &route, "enabled:=true"],
            ) {
                Ok(_) => resumed += 1,
                Err(why) => refused.push(format!("{user}: {line}: {why}")),
            }
        }
    }
    if resumed > 0 {
        let out = run(host, &[XWHMAPI, "POST", "/api/server/reconcile"])?;
        if !out.ok() {
            refused.push(format!("the reconcile: {}", last_line(&out.stderr)));
        }
    }
    Ok((resumed, refused))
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

/// Whether `text` names `subject` itself: not an address at it, nor a longer name that holds it.
fn names(text: &str, subject: &str) -> bool {
    let (text, subject) = (text.to_ascii_lowercase(), subject.to_ascii_lowercase());
    let part = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '@');
    text.match_indices(&subject).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + subject.len()..]);
        let mut next = after.chars();
        let longer = match next.next() {
            Some('.') => next.next().is_some_and(part),
            Some(c) => part(c),
            None => false,
        };
        !longer && !before.ends_with(|c: char| part(c) || c == '.')
    })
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

    /// Not here: the import review's line that names it when there is one, one about its kind
    /// before any other.
    fn missing(&mut self, kind: &str, subject: &str, source: Option<String>, why: &str) {
        let word = if kind == "certificate" { "cert" } else { kind };
        let review = self
            .notices
            .iter()
            .filter(|n| names(&n.message, subject))
            .min_by_key(|n| !n.code.contains(word))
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
                Some("xPanel has no limit of this kind".to_owned()),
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
        let source = describe_domain(
            &d.kind,
            d.parent.as_deref(),
            d.doc_root.as_deref(),
            d.wildcard_doc_root.as_deref(),
        );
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
        let folder = |field: &str| {
            text(&x[field]).map(|r| {
                if r.starts_with('/') {
                    PathBuf::from(r)
                } else {
                    home.join(r)
                }
            })
        };
        let xpanel = describe_domain(
            &kind,
            parent.as_deref(),
            folder("docRoot").as_deref(),
            folder("wildcardDocRoot").as_deref(),
        );
        rows.compare("domain", &d.name, source, xpanel, || {
            "kind, parent or document root differ: the document root follows the home".to_owned()
        });
        if let Some(was) = &d.php {
            let now = text(&x["php"]["version"]).unwrap_or_default();
            rows.compare("php", &d.name, was.clone(), now.clone(), || {
                format!("PHP {was} is not installed here; the site runs on PHP {now}")
            });
        }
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
        let at = signs_in_from(u, server.resolves).to_owned();
        let plugin = server.plugins.get(&(name.clone(), at.clone()));
        match plugin {
            Some(plugin) if users.contains(&name) => {
                let source = format!("{}@{} {}", u.name, u.host, u.plugin);
                let xpanel = format!("{name}@{at} {plugin}");
                rows.compare("database-user", &subject, source, xpanel, || {
                    format!("{name}@{at} with {plugin} here")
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
        let held = here.grants.get(&(name.clone(), at));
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
        .flat_map(|u| {
            let dir = text(&u["ftpDir"]).unwrap_or_default();
            let names = [text(&u["login"]), text(&u["ftpLogin"])];
            names.into_iter().flatten().map(move |n| (n, dir.clone()))
        })
        .collect();
    for f in &a.ftp_users {
        let folder = moved(a, &f.home);
        let rel = folder
            .strip_prefix(&home)
            .unwrap_or(&folder)
            .to_string_lossy()
            .trim_matches('/')
            .to_owned();
        // A login keeps the name it had, or has the one the plan gave it.
        let name = (f.xpanel_name.as_ref())
            .filter(|_| !ftp.contains_key(&f.name))
            .unwrap_or(&f.name);
        let source = format!("{} ~/{rel}", f.name);
        match ftp.get(name) {
            None => rows.missing(
                "ftp",
                &f.name,
                Some(source),
                "the FTP user is not in xPanel",
            ),
            Some(dir) => {
                let dir = dir.trim_matches('/');
                rows.compare("ftp", &f.name, source, format!("{name} ~/{dir}"), || {
                    let login = (*name != f.name).then(|| format!("it signs in as {name} here"));
                    let folder = (dir != rel).then(|| "its folder differs here".to_owned());
                    let said: Vec<String> = login.into_iter().chain(folder).collect();
                    said.join("; ")
                });
            }
        }
    }
    for CronJob { line: job, held } in &a.cron_jobs {
        let found = here.cron.iter().find(|j| cron_line(j) == Some(job.clone()));
        match found {
            None => rows.missing("cron", job, Some(job.clone()), "the job is not in xPanel"),
            Some(j) if j["enabled"] == Value::Bool(false) => rows.push(
                "cron",
                job,
                Some(job.clone()),
                Some(job.clone()),
                MappingState::Converted,
                Some(format!(
                    "paused here until it is switched on ({})",
                    held.as_deref().unwrap_or("cron-paused")
                )),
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

fn describe_domain(
    kind: &str,
    parent: Option<&str>,
    root: Option<&Path>,
    wildcard_root: Option<&Path>,
) -> String {
    format!(
        "{kind}, parent {}, root {}{}",
        parent.unwrap_or("-"),
        root.map_or_else(|| "-".to_owned(), |r| r.display().to_string()),
        wildcard_root.map_or_else(String::new, |r| format!(", wildcard root {}", r.display()))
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
