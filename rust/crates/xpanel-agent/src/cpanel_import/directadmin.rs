//! DirectAdmin user backups (`user.<creator>.<user>.tar.gz`, `.tar.zst` or `.tar`). No top
//! folder: `backup/` holds `key=value` settings, per-domain folders and the SQL dumps,
//! `domains/` is `~/domains`, `imap/<domain>/<user>/Maildir` the mail (DirectAdmin 1.51 and
//! later; older backups keep it in `backup/<domain>/email/data/imap`), and
//! `backup/home.tar.gz` the rest of the home, with the account's own inbox in `Maildir`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Responder, Source, Walk, account_json, add_domain, add_responder, caps_of,
    crypt_hash, db_hosts, home_rel, join, key_values, name_account, note_features, note_limits,
    password_notices, php_of, remote_notice, under,
};
use super::{
    Kind, Planned, ReadResult, ReadState, build_databases, build_mail, build_mailboxes,
    build_zones, clip, invalid, is_domain, is_local_part,
};

type Record = BTreeMap<String, String>;

/// DirectAdmin limit keys and the plan count each one sets here.
const CAPS: &[(&str, &str)] = &[
    ("vdomains", "addonDomains"),
    ("domainptr", "aliasDomains"),
    ("nsubdomains", "subdomains"),
    ("nemails", "mailboxes"),
    ("mysql", "databases"),
    ("ftp", "ftpAccounts"),
    ("nemailml", "mailingLists"),
];

/// `backup/` files that hold nothing an xPanel account uses.
const IGNORED: &[&str] = &[
    "backup_options.list",
    "user.usage",
    "bandwidth.tally",
    "ticket.conf",
];

#[derive(Default)]
struct Da {
    user: Record,
    /// The mailbox folder `~/Maildir`, the account's own inbox, moves into.
    inbox: Option<String>,
    inbox_used: bool,
    domains: BTreeMap<String, Record>,
    subdomains: BTreeMap<String, Vec<String>>,
    /// The folder and PHP version a subdomain has of its own, by domain and label.
    sub_settings: BTreeMap<String, BTreeMap<String, Record>>,
    pointers: BTreeMap<String, Vec<(String, String)>>,
    passwd: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    catch_all: BTreeMap<String, String>,
    /// `autoresponder.conf`, `vacation.conf` and the files of `reply/` by domain and name.
    responders: BTreeMap<String, String>,
    vacations: BTreeMap<String, String>,
    replies: BTreeMap<(String, String), String>,
    /// The files of `majordomo/lists/` by domain and name: `<list>` holds the members and
    /// `<list>.config` the settings.
    lists: BTreeMap<(String, String), String>,
    quotas: BTreeMap<String, String>,
    ftp: BTreeMap<String, String>,
    confs: BTreeMap<String, String>,
    cron: Option<String>,
    certs: BTreeMap<String, String>,
    chains: BTreeMap<String, String>,
}

/// `<user>/Maildir/<rest>` below a mail folder of `domain` as `mail/<domain>/<user>/<rest>`.
fn maildir_rel(rest: &str, domain: &str) -> Option<String> {
    let (user, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let user = user.to_ascii_lowercase();
    if !super::is_local_part(&user) || !is_domain(domain) {
        return None;
    }
    let inner = if rest == "Maildir" {
        ""
    } else {
        rest.strip_prefix("Maildir/")?
    };
    Some(super::formats::join(
        &format!("mail/{domain}/{user}"),
        inner,
    ))
}

/// A mail store entry, in either of the places DirectAdmin keeps it.
fn mail_rel(path: &str) -> Option<String> {
    if let Some(rest) = under(path, "imap") {
        let (domain, rest) = rest.split_once('/')?;
        return maildir_rel(rest, &domain.to_ascii_lowercase());
    }
    let rest = under(path, "backup")?;
    let (domain, rest) = rest.split_once('/')?;
    maildir_rel(
        under(rest, "email/data/imap")?,
        &domain.to_ascii_lowercase(),
    )
}

/// Where a path of the home goes: the account's own inbox becomes a mailbox's folder, everything
/// else keeps its place.
fn home_place(inbox: Option<&str>, rel: &str) -> String {
    match (inbox, under(rel, "Maildir")) {
        (Some(folder), Some(rest)) => join(folder, rest),
        _ => rel.to_owned(),
    }
}

/// One entry of the home outside `domains/` and `imap/`.
fn on_home(
    h: &mut Da,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    inner: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let inbox = h.inbox.clone();
    let folder = rel.rsplit('/').nth(1);
    if e.kind == Kind::File
        && under(rel, "Maildir").is_some()
        && matches!(folder, Some("cur" | "new"))
    {
        h.inbox_used = true;
    }
    let place = |t: &str| inner(t).map(|t| home_place(inbox.as_deref(), &t));
    w.home(&home_place(inbox.as_deref(), rel), e, body, &place)
}

fn on_entry(h: &mut Da, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    let path = e.path.as_str();
    if under(path, "domains").is_some() {
        let same = |t: &str| under(t, "domains").map(|_| t.to_owned());
        return w.home(path, e, body, &same);
    }
    // The rest of the home as the in-place read walks it where it lies: what
    // `backup/home.tar.gz` holds in a backup.
    if let Some(rel) = under(path, "home") {
        let inner = |t: &str| under(t, "home").map(str::to_owned);
        return on_home(h, w, rel, e, body, &inner);
    }
    if let Some(rel) = mail_rel(path) {
        return w.home(&rel, e, body, &mail_rel);
    }
    if e.kind != Kind::File {
        return Ok(());
    }
    let seg: Vec<&str> = path.split('/').collect();
    match seg.as_slice() {
        ["backup", "user.conf"] => {
            if let Some(t) = w.text(body, super::META_CAP, path)? {
                h.user = key_values(&t);
            }
        }
        // A suspended account's hash is locked with a leading `!`; here the account arrives
        // suspended and the hash is kept.
        ["backup", ".shadow"] => {
            w.s.account_shadow = w
                .text(body, super::META_CAP, path)?
                .map(|t| t.trim().trim_start_matches('!').to_owned());
        }
        ["backup", "crontab.conf"] => h.cron = w.text(body, super::META_CAP, path)?,
        // What the backup could not read at the source, a path to a line.
        ["backup", "non_readable_files.list"] => {
            let text = w.text(body, super::META_CAP, path)?.unwrap_or_default();
            let left: Vec<String> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| clip(l.trim(), 100))
                .collect();
            if !left.is_empty() {
                let shown = left.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                w.s.warn(
                    "files-not-in-backup",
                    format!(
                        "the backup lacks {} files DirectAdmin could not read: {shown}",
                        left.len()
                    ),
                    Some(path),
                );
            }
        }
        ["backup", "home.tar.gz" | "home.tar.zst" | "home.tar"] => {
            w.nested(body, &mut |w, e, body| {
                let top = e.path.split('/').next().unwrap_or("");
                if matches!(top, "domains" | "imap") {
                    return Ok(());
                }
                let same = |t: &str| Some(t.to_owned());
                on_home(h, w, &e.path, e, body, &same)
            })?;
        }
        ["backup", name] if IGNORED.contains(name) => {}
        ["backup", name] => {
            if let Some(db) = name.strip_suffix(".sql") {
                return w.dump(db, path, body, false);
            }
            if let Some(db) = name.strip_suffix(".conf")
                && let Some(t) = w.text(body, super::GRANTS_CAP, path)?
            {
                h.confs.insert(db.to_owned(), t);
            }
        }
        ["backup", d, rest @ ..] => {
            let d = d.to_ascii_lowercase();
            if !is_domain(&d) {
                return Ok(());
            }
            let file = rest.join("/");
            let text = |w: &mut Walk<'_>, body: &mut dyn Read| w.text(body, super::META_CAP, path);
            match file.as_str() {
                "domain.conf" => {
                    if let Some(t) = text(w, body)? {
                        h.domains.insert(d, key_values(&t));
                    }
                }
                "subdomain.list" => {
                    if let Some(t) = text(w, body)? {
                        let labels = t
                            .lines()
                            .map(|l| l.trim().to_ascii_lowercase())
                            .filter(|l| !l.is_empty());
                        h.subdomains.insert(d, labels.collect());
                    }
                }
                "domain.subdomains.docroot.override" => {
                    if let Some(t) = text(w, body)? {
                        let list = key_values(&t).into_iter().map(|(label, settings)| {
                            (label.to_ascii_lowercase(), form_values(&settings))
                        });
                        h.sub_settings.insert(d, list.collect());
                    }
                }
                "domain.pointers" => {
                    if let Some(t) = text(w, body)? {
                        let list = t.lines().filter_map(|l| {
                            let (name, rest) = l.trim().split_once('=')?;
                            let kind = rest.strip_prefix("type=").unwrap_or("alias");
                            Some((name.to_ascii_lowercase(), kind.to_owned()))
                        });
                        h.pointers.insert(d, list.collect());
                    }
                }
                "email/passwd" => {
                    if let Some(t) = text(w, body)? {
                        h.passwd.insert(d, t);
                    }
                }
                "email/aliases" => {
                    if let Some(t) = text(w, body)? {
                        h.aliases.insert(d, t);
                    }
                }
                "email/quota" => {
                    if let Some(t) = text(w, body)? {
                        h.quotas.insert(d, t);
                    }
                }
                "email/email.conf" => {
                    if let Some(to) = text(w, body)?.and_then(|t| key_values(&t).remove("catchall"))
                        && !to.is_empty()
                    {
                        h.catch_all.insert(d, to);
                    }
                }
                "email/autoresponder.conf" => {
                    if let Some(t) = text(w, body)? {
                        h.responders.insert(d, t);
                    }
                }
                "email/vacation.conf" => {
                    if let Some(t) = text(w, body)? {
                        h.vacations.insert(d, t);
                    }
                }
                f if f.starts_with("email/reply/") => {
                    let name = f["email/reply/".len()..].to_ascii_lowercase();
                    if REPLY_FILES.iter().any(|end| name.ends_with(end))
                        && let Some(t) = w.text(body, super::RESPONDER_CAP, path)?
                    {
                        h.replies.insert((d, name), t);
                    }
                }
                f if f.starts_with("email/majordomo/lists/") => {
                    let name = f["email/majordomo/lists/".len()..].to_ascii_lowercase();
                    let list = name.strip_suffix(".config").unwrap_or(&name);
                    if super::is_local_part(list)
                        && let Some(t) = text(w, body)?
                    {
                        h.lists.insert((d, name), t);
                    }
                }
                "ftp.passwd" => {
                    if let Some(t) = text(w, body)? {
                        h.ftp.insert(d, t);
                    }
                }
                "domain.cert" => {
                    if let Some(p) = w.pem(body, path)? {
                        h.certs.insert(d, p);
                    }
                }
                "domain.cacert" => {
                    if let Some(p) = w.pem(body, path)? {
                        h.chains.insert(d, p);
                    }
                }
                "domain.key" => {
                    if let Some(p) = w.pem(body, path)? {
                        w.s.keys.insert(path.to_owned(), p);
                    }
                }
                // The domain's own zone and one for each of its pointers.
                f => {
                    if let Some(zone) = f.strip_suffix(".db").map(str::to_ascii_lowercase)
                        && is_domain(&zone)
                        && let Some(t) = text(w, body)?
                    {
                        w.s.zones.insert(zone, t);
                    }
                }
            }
        }
        [top, ..] => w.s.warn_once(
            &format!("top:{top}"),
            "unsupported-item",
            format!("{} is not imported", clip(top, 80)),
            Some(path),
        ),
        [] => {}
    }
    Ok(())
}

pub(super) fn read(
    src: Source<'_>,
    mut w: Walk<'_>,
    docs: &BTreeMap<String, String>,
    target: Option<&str>,
    now_iso: &str,
) -> Result<ReadResult> {
    w.leftover = leftover;
    let mut user = docs
        .get("backup/user.conf")
        .map(|t| key_values(t))
        .unwrap_or_default();
    let source = user
        .remove("username")
        .ok_or_else(|| invalid("the archive has no account name"))?;
    name_account(
        &mut w.s,
        "directadmin",
        &source,
        target,
        &format!("/home/{source}"),
    )?;
    let primary = user.remove("domain").map(|d| d.to_ascii_lowercase());
    let mut h = Da {
        inbox: primary
            .filter(|d| is_domain(d) && is_local_part(&source))
            .map(|d| format!("mail/{d}/{source}")),
        ..Da::default()
    };
    w.walk(src, &mut |w, e, body| on_entry(&mut h, w, e, body))?;
    finish(h, w, now_iso)
}

/// The files of `reply/` that make an answer: its text, headers, subject and pause.
pub(super) const REPLY_FILES: [&str; 4] = [".msg", ".headers", ".subject", ".once_time"];

/// `name=value&name=value`, each part percent-encoded.
fn form_values(text: &str) -> Record {
    url::form_urlencoded::parse(text.trim().as_bytes())
        .into_owned()
        .collect()
}

/// A pause of DirectAdmin's (`1d`, `12h`, `30m`, `7200s`) in whole hours, rounded up.
fn reply_hours(text: &str) -> Option<i64> {
    let t = text.trim();
    let number = t.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let seconds = match &t[number.len()..] {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    let total = number.parse::<u32>().ok()?;
    Some((i64::from(total) * seconds + 3599) / 3600)
}

/// When a vacation starts or ends (`at` is `start` or `end`), in seconds of the Unix epoch: its
/// UTC time, or in the records of an older DirectAdmin its day and the part of it.
fn vacation_time(v: &Record, at: &str) -> Option<i64> {
    let get = |name: &str| v.get(&format!("{at}{name}")).map(String::as_str);
    if let Some(date) = get("date") {
        let format = &time::format_description::well_known::Rfc3339;
        return Some(
            time::OffsetDateTime::parse(date, format)
                .ok()?
                .unix_timestamp(),
        );
    }
    let hour = match get("time") {
        Some("afternoon") => 12,
        Some("evening") => 18,
        _ => 6,
    };
    let month = time::Month::try_from(get("month")?.parse::<u8>().ok()?).ok()?;
    let day = get("day")?.parse().ok()?;
    let date = time::Date::from_calendar_date(get("year")?.parse().ok()?, month, day).ok()?;
    Some(
        date.with_hms(hour, 0, 0)
            .ok()?
            .assume_utc()
            .unix_timestamp(),
    )
}

/// The mailing lists of the account's domains with their members. A list `<name>` has a second
/// one, `<name>-digest`, for the members who get a digest: lists here have none.
fn add_lists(s: &mut ReadState, own: &BTreeSet<String>, h: &Da) {
    let file = |d: &str, name: String| h.lists.get(&(d.to_owned(), name));
    for ((d, name), config) in &h.lists {
        let Some(list) = name.strip_suffix(".config") else {
            continue;
        };
        let base = list.strip_suffix("-digest");
        if !own.contains(d) || base.is_some_and(|b| file(d, format!("{b}.config")).is_some()) {
            continue;
        }
        let set = |key: &str| {
            config
                .lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map_or("", |(_, v)| v.trim())
        };
        let address = format!("{list}@{d}");
        let shown = clip(&address, 100);
        let mut members: Vec<String> = Vec::new();
        let mut taken = |name: String| {
            let before = members.len();
            for line in file(d, name).into_iter().flat_map(|t| t.lines()) {
                // `address`, `address (Name)` or `Name <address>`.
                let named = line.split_once('<').and_then(|(_, a)| a.split_once('>'));
                let one = named.map_or(line, |(a, _)| a).split_whitespace().next();
                let Some(one) = one.map(str::to_ascii_lowercase) else {
                    continue;
                };
                if !super::is_address(&one) {
                    s.warn(
                        "mailing-list-changed",
                        format!(
                            "{} of mailing list {shown} is no address and is not a member here",
                            clip(&one, 100)
                        ),
                        None,
                    );
                } else if !members.contains(&one) {
                    members.push(one);
                }
            }
            members.len() - before
        };
        taken(list.to_owned());
        let digest = taken(format!("{list}-digest"));
        if digest > 0 {
            s.warn(
                "mailing-list-changed",
                format!("{digest} members of mailing list {shown} got a digest at the source; here they get each message"),
                None,
            );
        }
        if !set("subject_prefix").is_empty() {
            s.warn(
                "mailing-list-changed",
                format!("mailing list {shown} put a prefix before each subject at the source; lists here add none"),
                None,
            );
        }
        let moderation = match (set("moderate"), set("restrict_post")) {
            ("yes", _) => "moderated",
            (_, "") => "open",
            _ => "members",
        };
        let joining = set("subscribe_policy");
        let open = joining.starts_with("open") || joining.starts_with("auto");
        s.mailing_lists.push(json!({
            "address": address,
            "members": members,
            "moderation": moderation,
            "selfSubscription": if open { "open" } else { "closed" },
        }));
    }
}

/// The autoresponders (`<name>:<address that gets a copy>`) and vacation messages
/// (`<name>:<dates>`) of the account's domains. DirectAdmin's own backup holds a vacation's text
/// without its subject, headers and pause.
fn add_replies(s: &mut ReadState, own: &BTreeSet<String>, h: &Da) {
    let all = [(&h.responders, false), (&h.vacations, true)];
    for (d, text, vacation) in all
        .into_iter()
        .flat_map(|(files, v)| files.iter().map(move |(d, t)| (d, t, v)))
    {
        for (name, rest) in text.lines().filter_map(|l| l.split_once(':')) {
            let local = name.trim().to_ascii_lowercase();
            let address = format!("{local}@{d}");
            let shown = clip(&address, 100);
            let file = |end: &str| h.replies.get(&(d.clone(), format!("{local}{end}")));
            let Some(body) = file(".msg") else {
                s.warn(
                    "autoresponder-not-imported",
                    format!("the autoresponder of {shown} has no message this import can read and is not imported; set it again"),
                    None,
                );
                continue;
            };
            // DirectAdmin puts this before the subject of the message it answers.
            let subject = match file(".subject").map_or("", |t| t.trim()) {
                "" | "Re" => "Automatic reply",
                own => own,
            };
            s.warn(
                "autoresponder-subject-changed",
                format!("the autoresponder of {shown} answered with the subject of each message; here its subject is \"{subject}\""),
                None,
            );
            let dates = if vacation {
                form_values(rest)
            } else {
                Record::new()
            };
            if !vacation && !rest.trim().is_empty() {
                s.warn(
                    "autoresponder-copy-not-kept",
                    format!(
                        "the autoresponder of {shown} sent a copy of each reply to {}; no copy is sent here",
                        clip(rest.trim(), 100)
                    ),
                    None,
                );
            }
            add_responder(
                s,
                own,
                Responder {
                    address: &address,
                    enabled: true,
                    subject,
                    body,
                    html: match file(".headers") {
                        Some(t) => t.to_ascii_lowercase().contains("text/html"),
                        None => body.contains("</"),
                    },
                    start: vacation_time(&dates, "start"),
                    end: vacation_time(&dates, "end"),
                    // Without a file of its own DirectAdmin's Exim waits two days.
                    interval_hours: file(".once_time").map_or(Some(48), |t| reply_hours(t)),
                },
            );
        }
    }
}

/// `create_tmp_table_priv` -> `CREATE TEMPORARY TABLES`, `lock_tables_priv` -> `LOCK TABLES`.
fn privilege_of(key: &str) -> Option<String> {
    let name = key.strip_suffix("_priv")?;
    Some(match name {
        "create_tmp_table" => "CREATE TEMPORARY TABLES".to_owned(),
        n => n.replace('_', " ").to_ascii_uppercase(),
    })
}

/// A user of a database: its name, privileges and password hash.
type ConfUser = (String, Vec<String>, Option<String>);

/// A database's users from `backup/<db>.conf`: `accesshosts=<n>=<host>` lines and
/// `<user>=<url-encoded privileges and passwd>` lines.
fn db_conf(s: &mut super::ReadState, text: &str) -> (Vec<String>, Vec<ConfUser>) {
    let mut hosts = Vec::new();
    let mut users = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if key == "accesshosts" {
            if let Some((_, host)) = value.split_once('=') {
                hosts.push(host.trim().to_owned());
            }
            continue;
        }
        if key == "db_collation" || !value.contains("_priv=") {
            continue;
        }
        let mut privileges = Vec::new();
        let mut hash = None;
        for (k, v) in url::form_urlencoded::parse(value.as_bytes()) {
            if k == "passwd" {
                hash = Some(v.into_owned());
                continue;
            }
            if v != "Y" {
                continue;
            }
            match privilege_of(&k) {
                // MariaDB's newer ones, which DirectAdmin gives every user of a database.
                Some(p) if matches!(p.as_str(), "DELETE HISTORY" | "SHOW CREATE ROUTINE") => {}
                Some(p) if p == "GRANT" => s.warn(
                    "grant-dropped",
                    format!("GRANT OPTION for {} is not imported", clip(key, 80)),
                    None,
                ),
                Some(p) => {
                    match xpanel_os::db::normalize_privileges(Some(std::slice::from_ref(&p))) {
                        Ok(list) => privileges.extend(list.into_iter().map(str::to_owned)),
                        Err(_) => s.warn(
                            "grant-dropped",
                            format!(
                                "privilege {} for {} is not allowed",
                                clip(&p, 60),
                                clip(key, 80)
                            ),
                            None,
                        ),
                    }
                }
                None => {}
            }
        }
        users.push((key.to_owned(), privileges, hash));
    }
    (hosts, users)
}

fn finish(h: Da, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
    let s = &mut w.s;
    let source = s.source_user.clone();
    let primary = h
        .user
        .get("domain")
        .map(|d| d.to_ascii_lowercase())
        .or_else(|| {
            h.domains
                .iter()
                .find(|(_, c)| c.get("defaultdomain").is_some_and(|v| v == "yes"))
                .map(|(d, _)| d.clone())
        })
        .or_else(|| h.domains.keys().next().cloned())
        .filter(|d| is_domain(d))
        .ok_or_else(|| invalid("the archive has no valid main domain"))?;
    let mut domains = Vec::new();
    let mut names: Vec<String> = h.domains.keys().cloned().collect();
    if !names.contains(&primary) {
        names.push(primary.clone());
    }
    names.sort_by_key(|d| (*d != primary, d.clone()));
    // DirectAdmin writes the folder of the account's first PHP version into the crontab's
    // PATH; the second version is named only in the server's own settings.
    let first_php = h
        .cron
        .as_deref()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("PATH=")))
        .and_then(|p| p.split(':').find(|dir| dir.starts_with("/usr/local/php")))
        .and_then(php_of);
    let version_of = |s: &mut ReadState, site: &str, settings: Option<&Record>| match settings
        .and_then(|c| c.get("php1_select"))
        .map(String::as_str)
    {
        None | Some("1") => first_php.clone(),
        Some(_) => {
            s.warn(
                    "php-version-unknown",
                    format!(
                        "{site} ran on the second PHP version of the source, which the backup does not name; it runs on the default version here"
                    ),
                    None,
                );
            None
        }
    };
    let mut php = BTreeMap::new();
    for d in &names {
        php.insert(d.clone(), version_of(s, d, h.domains.get(d)));
    }
    s.suspended = h.user.get("suspended").is_some_and(|v| v == "yes");
    let old_home = format!("/home/{source}");
    for d in &names {
        let kind = if *d == primary { "primary" } else { "addon" };
        add_domain(
            s,
            &mut domains,
            d,
            kind,
            None,
            &format!("domains/{d}/public_html"),
            php[d].clone(),
        );
        let conf = h.domains.get(d);
        if let Some(planned) = domains.iter_mut().find(|p| p.name == *d) {
            let on = |key: &str| conf.and_then(|c| c.get(key)).is_some_and(|v| v == "yes");
            planned.force_https = on("force_ssl");
            // Suspending an account switches each of its sites off as well: here the account's
            // own suspension holds them.
            planned.suspended = on("suspended") && !s.suspended;
        }
    }
    for d in &names {
        for label in h.subdomains.get(d).into_iter().flatten() {
            let site = format!("{label}.{d}");
            let settings = h.sub_settings.get(d).and_then(|all| all.get(label));
            // Its own folder is written from the home: `/domains/<name>/public_html`.
            let root = settings
                .and_then(|c| c.get("public_html"))
                .and_then(|p| {
                    home_rel(
                        &format!("{old_home}/{}", p.trim_start_matches('/')),
                        &old_home,
                    )
                })
                .filter(|rel| !rel.is_empty())
                .unwrap_or_else(|| format!("domains/{d}/public_html/{label}"));
            let version = match settings {
                Some(own) if own.contains_key("php1_select") => version_of(s, &site, settings),
                _ => php[d].clone(),
            };
            add_domain(s, &mut domains, &site, "subdomain", Some(d), &root, version);
        }
        for (pointer, kind) in h.pointers.get(d).into_iter().flatten() {
            if kind == "alias" {
                let root = format!("domains/{d}/public_html");
                add_domain(
                    s,
                    &mut domains,
                    pointer,
                    "alias",
                    Some(d),
                    &root,
                    php[d].clone(),
                );
            } else {
                s.warn(
                    "pointer-not-imported",
                    format!(
                        "{} redirects to {d} at the source; add it as a redirect here",
                        clip(pointer, 100)
                    ),
                    None,
                );
            }
        }
    }
    let own: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    let u = &h.user;
    note_limits(
        s,
        u,
        &[
            ("package", None),
            ("quota", Some("diskMb")),
            ("bandwidth", Some("bandwidthMbMonth")),
            ("vdomains", Some("addonDomains")),
            ("domainptr", Some("aliasDomains")),
            ("nsubdomains", Some("subdomains")),
            ("nemails", Some("mailboxes")),
            ("nemailf", None),
            ("nemailr", None),
            ("nemailml", Some("mailingLists")),
            ("mysql", Some("databases")),
            ("ftp", Some("ftpAccounts")),
            ("inode", None),
        ],
    );
    note_features(
        s,
        u,
        &[
            ("cgi", None),
            ("php", None),
            ("spam", Some("spam-filters")),
            ("ssl", Some("ssl-install")),
            ("ssl", Some("ssl-certificates")),
            ("ssl", Some("ssl-csrs")),
            ("ssl", Some("ssl-private-keys")),
            ("cron", Some("cron-jobs")),
            ("dnscontrol", Some("zone-editor")),
            ("dnscontrol", Some("dns-zone-manager")),
            ("git", Some("git-version-control")),
            ("clamav", Some("virus-scanner")),
            ("login_keys", Some("api-tokens")),
            ("sysinfo", None),
            ("catchall", None),
        ],
        |v| v.eq_ignore_ascii_case("ON"),
    );
    // `ssh=ON` is a login shell and OFF is `/bin/false`; the backup names no shell.
    s.shell = u.get("ssh").map(|v| {
        if v.eq_ignore_ascii_case("ON") {
            "/bin/bash"
        } else {
            "/bin/false"
        }
        .to_owned()
    });
    s.source_owner = u.get("creator").map(|c| clip(c.trim(), 64));
    let account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: u.get("email").cloned(),
            plan: u.get("package").cloned(),
            ip: u.get("ip").cloned(),
            disk_quota_mb: super::limit_of(u.get("quota").map(String::as_str)),
            bandwidth_mb: super::limit_of(u.get("bandwidth").map(String::as_str)),
            caps: caps_of(u, CAPS),
        },
    );

    let (databases, db_map) = build_databases(s);
    let mut remote = super::formats::RemoteHosts::new();
    let mut grouped: BTreeMap<String, (Vec<String>, Option<String>, super::formats::DbGrants)> =
        BTreeMap::new();
    for (db, text) in &h.confs {
        let Some(mapped) = db_map.get(db) else {
            continue;
        };
        let (hosts, users) = db_conf(s, text);
        for (user, privileges, hash) in users {
            if privileges.is_empty() {
                continue;
            }
            let entry = grouped.entry(user).or_default();
            entry.0.extend(hosts.iter().cloned());
            entry.1 = entry.1.take().or(hash);
            entry.2.push((mapped.clone(), privileges));
        }
    }
    let mut db_users = Vec::new();
    for (user, (hosts, hash, grants)) in grouped {
        let raw = if hosts.is_empty() {
            vec!["localhost".to_owned()]
        } else {
            hosts
        };
        let hosts = db_hosts(s, &user, &raw, &mut remote);
        if hosts.is_empty() {
            continue;
        }
        if let Some(u) = super::formats::db_user(s, &user, &hosts, grants, hash.as_deref()) {
            db_users.push(u);
        }
    }
    let remote = remote_notice(s, &remote);

    if account["passwordResetRequired"] == true {
        s.warn(
            "password-not-kept",
            "the account password is not imported; a reset is required",
            None,
        );
    }

    let zones = build_zones(s, &own);

    // The account's own inbox, which it signs in to with its own password. One that never got a
    // message is no mailbox here.
    let inbox = format!("{source}@{primary}");
    if h.inbox_used {
        s.mail_passwd
            .entry(primary.clone())
            .or_default()
            .push(source.clone());
        if let Some(hash) = account["authString"].as_str() {
            s.mail_shadow
                .entry(primary.clone())
                .or_default()
                .insert(source.clone(), hash.to_owned());
        }
    } else {
        s.maildirs.remove(&inbox);
    }
    for (d, text) in &h.passwd {
        // `email/quota` is what Exim enforces, in bytes; newer servers also write the
        // limit into `passwd` as Dovecot's `userdb_quota_rule=*:bytes=<n>`.
        let mut quota = h
            .quotas
            .get(d)
            .map(|q| super::parse_mail_quota(q))
            .unwrap_or_default();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut f = line.split(':');
            let local = f.next().unwrap_or_default().trim().to_ascii_lowercase();
            s.mail_passwd
                .entry(d.clone())
                .or_default()
                .push(local.clone());
            if let Some(hash) = f.next().and_then(crypt_hash) {
                s.mail_shadow
                    .entry(d.clone())
                    .or_default()
                    .insert(local.clone(), hash);
            }
            if let Some(bytes) = f.find_map(|x| x.strip_prefix("bytes=")?.parse::<u64>().ok()) {
                quota.entry(local).or_insert(bytes);
            }
        }
        s.mail_quota.insert(d.clone(), quota);
    }
    let mut mailboxes = build_mailboxes(s, &own);

    // `<login>@<domain>=passwd=<crypt>&path=<folder>&…`; a login without a domain is the
    // account itself.
    let mut ftp_accounts = Vec::new();
    for text in h.ftp.values() {
        for line in text.lines() {
            let Some((login, rest)) = line.trim().split_once('=') else {
                continue;
            };
            let login = login.to_ascii_lowercase();
            if !login.contains('@') {
                continue;
            }
            let fields: BTreeMap<String, String> = url::form_urlencoded::parse(rest.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let rel = fields.get("path").and_then(|p| home_rel(p, &old_home));
            let hash = fields.get("passwd").and_then(|h| crypt_hash(h));
            super::add_ftp(
                s,
                &own,
                &mut mailboxes,
                &mut ftp_accounts,
                &login,
                rel,
                hash,
            );
        }
    }
    let logins: Vec<&Value> = mailboxes.iter().chain(&ftp_accounts).collect();
    password_notices(s, &db_users, &logins);

    // DirectAdmin's aliases are cPanel's valiases without the domain on the left. Each domain has
    // `<account>: <account>`, which delivers to the account's own inbox. A backup names the
    // address for everyone else in `email.conf`, a server in the `*` alias.
    let with_aliases: BTreeSet<&String> = h.aliases.keys().chain(h.catch_all.keys()).collect();
    for d in with_aliases {
        let mut lines = Vec::new();
        for l in h.aliases.get(d).map_or("", String::as_str).lines() {
            match l.split_once(':') {
                Some((name, to)) if name.trim() == source && to.trim() == source => {
                    if h.inbox_used && *d != primary {
                        lines.push(format!("{source}@{d}: {inbox}"));
                    }
                }
                Some((name, to)) if !name.contains('@') && name.trim() != "*" => {
                    lines.push(format!("{}@{d}:{to}", name.trim()));
                }
                _ => lines.push(l.to_owned()),
            }
        }
        if let Some(to) = h.catch_all.get(d) {
            lines.push(format!("*: {to}"));
        }
        s.valiases.insert(d.clone(), lines.join("\n"));
    }
    let mail = build_mail(s, &own);
    add_replies(s, &own, &h);
    add_lists(s, &own, &h);

    for (d, cert) in h.certs {
        let pem = match h.chains.get(&d) {
            Some(ca) => format!("{}\n{ca}", cert.trim_end()),
            None => cert,
        };
        s.certs.insert(format!("backup/{d}/domain.cert"), pem);
    }
    if let Some(text) = &h.cron {
        // `<id>=<schedule> <command>` lines; other `NAME=value` lines are variables.
        let lines: Vec<&str> = text
            .lines()
            .map(|l| match l.split_once('=') {
                Some((id, rest)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
                    rest
                }
                _ => l,
            })
            .collect();
        // The variables DirectAdmin writes into every crontab say nothing without a task.
        if lines.iter().any(|l| {
            l.trim_start()
                .starts_with(|c: char| c.is_ascii_digit() || matches!(c, '*' | '@'))
        }) {
            s.cron = Some(lines.join("\n"));
        }
    }
    w.dns_leftovers(
        &zones,
        &[
            (
                "localhost",
                &["A", "AAAA"],
                "DirectAdmin adds localhost to every zone; it points at the visitor's own computer",
            ),
            ("x._domainkey", &["TXT"], super::formats::OLD_DKIM),
        ],
    );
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
    };
    w.finish(planned, now_iso)
}

/// DirectAdmin's own items in the home.
fn leftover(rel: &str, e: &Entry) -> Option<(String, &'static str)> {
    match rel.split('/').collect::<Vec<_>>().as_slice() {
        ["domains", d, "stats", ..] => Some((
            format!("domains/{d}/stats"),
            "DirectAdmin's Webalizer statistics; this server makes its own",
        )),
        ["domains", _, "private_html"]
            if e.kind == Kind::Symlink
                && matches!(e.link.as_deref(), Some("./public_html" | "public_html")) =>
        {
            Some((
                rel.to_owned(),
                "DirectAdmin's link for its separate HTTPS folder; sites here serve HTTPS from public_html",
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{Item, codes, gz, plan_of, tar_of};

    #[test]
    fn reads_a_directadmin_backup_into_a_plan() {
        let hash = format!("$6$salt${}", "d".repeat(86));
        let passwd = format!(
            "info:{hash}:500:12::/home/fred/imap/fred.example/info:/bin/false\nold:$1$abc$def:500:12::/home/fred/imap/fred.example/old:/bin/false:userdb_quota_rule=*:bytes=52428800\n"
        );
        // The owner's own login, one login into a folder of the site, one with an old hash and
        // one whose folder is not the account's.
        let ftp = format!(
            "fred=passwd={hash}&path=/home/fred&type=system\ndeploy@fred.example=passwd={hash}&path=/home/fred/domains/fred.example/public_html/dev&type=custom\nold@fred.example=passwd=$1$abc$def&path=/home/fred/domains/fred.example/public_html&type=user\nout@fred.example=passwd={hash}&path=/etc&type=custom\n"
        );
        let home = gz(&tar_of(&[
            Item::File(".bashrc", b"x"),
            Item::File("domains/x", b"no"),
            Item::File("Maildir/new/3", b"Subject: cron\n"),
            Item::File("Maildir/subscriptions", b"INBOX.spam\n"),
        ]));
        let own_folder = b"shop=php1%5Fselect=2&public%5Fhtml=%2Fdomains%2Fshop%2Efred%2Eexample%2Fpublic%5Fhtml\n";
        let vacation = b"old:enddate=2027-01-05T18%3A00%3A00Z&startdate=2026-12-20T06%3A00%3A00Z&startday=20\n";
        let account_hash = format!("!{hash}\n");
        let zone = b"$TTL 14400\n@ IN SOA ns1.fred.example. root.fred.example. 1 7200 3600 1209600 3600\n@ IN NS ns1.fred.example.\n@ IN A 192.0.2.20\nlocalhost IN A 127.0.0.1\nx._domainkey IN TXT \"v=DKIM1; k=rsa; p=MIIB\"\n";
        let archive = gz(&tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\nemail=fred@fred.example\npackage=bronze\nquota=1000\nbandwidth=unlimited\nip=192.0.2.20\nnemails=20\nmysql=3\nsuspended=yes\n"),
            Item::File("backup/.shadow", account_hash.as_bytes()),
            Item::File("backup/fred.example/domain.conf", b"domain=fred.example\ndefaultdomain=yes\nsuspended=yes\n"),
            Item::File("backup/fred.example/subdomain.list", b"blog\nshop\n"),
            Item::File("backup/fred.example/domain.subdomains.docroot.override", own_folder),
            Item::File("backup/fred.example/fred.net.db", b"$TTL 300\n@ IN SOA ns1.fred.net. root.fred.net. 1 7200 3600 1209600 3600\n@ IN NS ns1.fred.net.\n@ IN A 192.0.2.21\n"),
            Item::File("backup/fred.example/email/email.conf", b"catchall=info@fred.example\nwhere=inbox\n"),
            Item::File("backup/fred.example/email/autoresponder.conf", b"info:boss@other.example\n"),
            Item::File("backup/fred.example/email/vacation.conf", vacation),
            Item::File("backup/fred.example/email/reply/info.msg", b"Thank you."),
            Item::File("backup/fred.example/email/reply/info.headers", b"Content-Type: text/plain; charset=UTF-8\n"),
            Item::File("backup/fred.example/email/reply/info.subject", b"Got it"),
            Item::File("backup/fred.example/email/reply/info.once_time", b"90m"),
            Item::File("backup/fred.example/email/reply/old.msg", b"<p>Away</p>"),
            Item::File("backup/fred.example/email/majordomo/lists/news", b"ann@other.example\nBob <BOB@other.example>\nann@other.example (Ann)\nno address\n"),
            Item::File("backup/fred.example/email/majordomo/lists/news.config", b"# the list\nmoderate            =   no\nrestrict_post       =   news\nsubject_prefix      =   [news]\nsubscribe_policy    =   open+confirm\n"),
            Item::File("backup/fred.example/email/majordomo/lists/news.info", b"A mailing list named news\n"),
            Item::File("backup/fred.example/email/majordomo/lists/news-digest", b"carl@other.example\nann@other.example\n"),
            Item::File("backup/fred.example/email/majordomo/lists/news-digest.config", b"moderate = no\n"),
            Item::File("backup/fred.example/email/majordomo/lists/staff.config", b"moderate = yes\nrestrict_post =\nsubscribe_policy = closed\n"),
            Item::File("backup/non_readable_files.list", b"/home/fred/domains/fred.example/public_html/closed.php\n\n"),
            Item::File("backup/fred.example/domain.pointers", b"fred.net=type=alias\nfred.org=type=pointer\n"),
            Item::File("backup/fred.example/email/passwd", passwd.as_bytes()),
            Item::File("backup/fred.example/email/aliases", b"fred: fred\nsales: info@fred.example,boss@other.example\nrun: \"|/bin/sh\"\n"),
            Item::File("backup/fred.example/ftp.passwd", ftp.as_bytes()),
            Item::File("backup/fred.example/email/quota", b"info:104857600\n"),
            Item::File("backup/fred.example/fred.example.db", zone),
            Item::File("backup/shop.example/email/aliases", b"fred: fred\n"),
            Item::File("backup/shop.example/domain.conf", b"domain=shop.example\nphp1_select=2\nforce_ssl=yes\n"),
            Item::File("backup/fred_wp.sql", b"CREATE TABLE t (id int);\n"),
            Item::File("backup/fred_wp.conf", b"accesshosts=0=localhost\naccesshosts=1=192.0.2.99\nfred_wpu=alter_priv=Y&create_tmp_table_priv=Y&grant_priv=Y&passwd=%2A2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19&select_priv=Y&update_priv=N\ndb_collation=utf8mb4_general_ci&SCHEMA_NAME=fred_wp\n"),
            Item::File("backup/crontab.conf", b"MAILTO=fred@fred.example\nPATH=/usr/local/php82/bin:/usr/bin:/bin\n1=*/10 * * * * /usr/bin/php /home/fred/domains/fred.example/public_html/cron.php\n"),
            Item::File("backup/home.tar.gz", &home),
            Item::File("domains/fred.example/public_html/index.php", b"<?php echo 1;"),
            Item::Symlink("domains/fred.example/private_html", "./public_html"),
            Item::File("domains/fred.example/stats/index.html", b"x"),
            Item::File("domains/fred.example/stats/usage.png", b"x"),
            Item::File("imap/fred.example/info/Maildir/cur/1", b"Subject: hi\n"),
            Item::File("backup/fred.example/email/data/imap/old/Maildir/new/2", b"Subject: old\n"),
        ]));
        let read = plan_of(&archive).unwrap();
        let plan = &read.plan;
        assert_eq!(plan["format"], "directadmin");
        let acc = &plan["account"];
        assert_eq!(acc["primaryDomain"], "fred.example");
        assert_eq!(acc["sourcePlan"], "bronze");
        assert_eq!(acc["diskQuotaMb"], 1000);
        assert_eq!(acc["bandwidthMbMonth"], "unlimited");
        assert_eq!(acc["caps"]["databases"], 3);
        let d = plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "domains/fred.example/public_html");
        assert_eq!(d[0]["phpVersion"], "8.2");
        let shop = d.iter().find(|x| x["name"] == "shop.example").unwrap();
        assert_eq!(shop["phpVersion"], serde_json::Value::Null);
        assert_eq!(shop["forceHttps"], true);
        assert_eq!(d[0]["forceHttps"], false);
        let blog = d.iter().find(|x| x["name"] == "blog.fred.example").unwrap();
        assert_eq!(blog["docRoot"], "domains/fred.example/public_html/blog");
        assert_eq!(blog["phpVersion"], "8.2");
        let own = d.iter().find(|x| x["name"] == "shop.fred.example").unwrap();
        assert_eq!(own["docRoot"], "domains/shop.fred.example/public_html");
        assert_eq!(own["phpVersion"], serde_json::Value::Null);
        assert_eq!(acc["suspended"], true);
        assert_eq!(
            d[0]["suspended"], false,
            "the account's own suspension holds its sites"
        );
        assert_eq!(
            (acc["authString"].as_str(), &acc["passwordResetRequired"]),
            (
                Some(format!("{{SHA512-CRYPT}}{hash}").as_str()),
                &serde_json::json!(false)
            )
        );
        assert!(
            d.iter()
                .any(|x| x["name"] == "fred.net" && x["kind"] == "alias")
        );
        assert!(
            d.iter()
                .any(|x| x["name"] == "shop.example" && x["kind"] == "addon")
        );
        let u = &plan["dbUsers"][0];
        assert_eq!(u["name"], "fred_wpu");
        assert_eq!(u["authString"], "*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19");
        assert_eq!(u["hosts"].as_array().unwrap().len(), 2);
        let privs = u["grants"][0]["privileges"].as_array().unwrap();
        assert!(privs.iter().any(|p| p == "CREATE TEMPORARY TABLES"));
        assert!(!privs.iter().any(|p| p == "UPDATE"));
        let m = plan["mailboxes"].as_array().unwrap();
        let info = m
            .iter()
            .find(|x| x["address"] == "info@fred.example")
            .unwrap();
        assert_eq!(info["quotaMb"], 100);
        let old = m
            .iter()
            .find(|x| x["address"] == "old@fred.example")
            .unwrap();
        assert_eq!(old["quotaMb"], 50, "the limit Dovecot reads in passwd");
        let ftp = plan["ftpAccounts"].as_array().unwrap();
        assert_eq!(ftp.len(), 1, "{ftp:?}");
        assert_eq!(ftp[0]["login"], "deploy@fred.example");
        assert_eq!(ftp[0]["ftpDir"], "domains/fred.example/public_html/dev");
        assert_eq!(ftp[0]["passwordResetRequired"], false);
        assert_eq!(
            old["ftpDir"],
            serde_json::Value::Null,
            "a mailbox whose FTP twin has another password stays mail only"
        );
        assert_eq!(
            (
                info["hasMaildir"].as_bool(),
                info["passwordResetRequired"].as_bool()
            ),
            (Some(true), Some(false))
        );
        let old = m
            .iter()
            .find(|x| x["address"] == "old@fred.example")
            .unwrap();
        assert_eq!(
            (
                old["hasMaildir"].as_bool(),
                old["passwordResetRequired"].as_bool()
            ),
            (Some(true), Some(true))
        );
        let inbox = m
            .iter()
            .find(|x| x["address"] == "fred@fred.example")
            .unwrap();
        assert_eq!(
            (&inbox["hasMaildir"], inbox["authString"].as_str()),
            (&serde_json::json!(true), acc["authString"].as_str()),
            "the account's own inbox holds a message"
        );
        assert_eq!(
            plan["mail"],
            serde_json::json!([
                { "domain": "fred.example",
                  "defaultAddress": { "kind": "forward", "to": ["info@fred.example"] },
                  "forwarders": [{ "local": "sales", "to": ["info@fred.example", "boss@other.example"] }] },
                { "domain": "shop.example", "defaultAddress": { "kind": "reject" },
                  "forwarders": [{ "local": "fred", "to": ["fred@fred.example"] }] },
            ])
        );
        assert_eq!(
            plan["autoresponders"],
            serde_json::json!([
                { "address": "info@fred.example", "enabled": true, "subject": "Got it",
                  "body": "Thank you.", "htmlBody": "", "startDate": null, "endDate": null,
                  "replyIntervalHours": 2 },
                { "address": "old@fred.example", "enabled": true, "subject": "Automatic reply",
                  "body": "", "htmlBody": "<p>Away</p>", "startDate": "2026-12-20T06:00:00.000Z",
                  "endDate": "2027-01-05T18:00:00.000Z", "replyIntervalHours": 48 },
            ])
        );
        assert_eq!(plan["cronJobs"].as_array().unwrap().len(), 1);
        let zones: Vec<&str> = plan["dnsZones"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|z| z["zone"].as_str())
            .collect();
        assert_eq!(zones, ["fred.example", "fred.net"]);
        let cleanup: Vec<(String, String)> = plan["cleanup"]
            .as_array()
            .unwrap()
            .iter()
            .inspect(|c| assert_eq!(c["selected"], true))
            .map(|c| {
                (
                    c["kind"].as_str().unwrap().to_owned(),
                    c["target"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            cleanup,
            [
                (
                    "file".to_owned(),
                    "domains/fred.example/private_html".to_owned()
                ),
                ("file".to_owned(), "domains/fred.example/stats".to_owned()),
                (
                    "dns-record".to_owned(),
                    "localhost.fred.example A".to_owned()
                ),
                (
                    "dns-record".to_owned(),
                    "x._domainkey.fred.example TXT".to_owned()
                )
            ]
        );
        assert_eq!(plan["home"]["files"], 8);
        let c = codes(plan);
        for code in [
            "pointer-not-imported",
            "ftp-account-skipped",
            "forwarder-unsafe",
            "grant-dropped",
            "remote-mysql-hosts",
            "cron-variable-skipped",
            "php-version-unknown",
            "password-not-kept",
            "autoresponder-subject-changed",
            "autoresponder-copy-not-kept",
            "mailing-list-changed",
            "files-not-in-backup",
        ] {
            assert!(c.contains(&code.to_owned()), "{code} in {c:?}");
        }
        assert_eq!(
            plan["mailingLists"],
            serde_json::json!([
                { "address": "news@fred.example", "moderation": "members", "selfSubscription": "open",
                  "members": ["ann@other.example", "bob@other.example", "carl@other.example"] },
                { "address": "staff@fred.example", "moderation": "moderated",
                  "selfSubscription": "closed", "members": [] },
            ])
        );
        let said = |text: &str| {
            let all = plan["warnings"].as_array().unwrap();
            all.iter().any(|w| w["message"].as_str().unwrap() == text)
        };
        for text in [
            "no of mailing list news@fred.example is no address and is not a member here",
            "1 members of mailing list news@fred.example got a digest at the source; here they get each message",
            "mailing list news@fred.example put a prefix before each subject at the source; lists here add none",
            "the backup lacks 1 files DirectAdmin could not read: /home/fred/domains/fred.example/public_html/closed.php",
        ] {
            assert!(said(text), "{text}");
        }
    }

    #[test]
    fn an_account_without_a_message_or_a_task_has_no_inbox_and_no_notice_for_them() {
        let home = gz(&tar_of(&[Item::File("Maildir/subscriptions", b"INBOX\n")]));
        let archive = gz(&tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\n"),
            Item::File(
                "backup/fred.example/domain.conf",
                b"domain=fred.example\nsuspended=yes\n",
            ),
            Item::File("backup/fred.example/email/aliases", b"fred: fred\n"),
            Item::File(
                "backup/crontab.conf",
                b"MAILTO=\nPATH=/usr/local/php83/bin:/bin\n",
            ),
            Item::File("backup/home.tar.gz", &home),
        ]));
        let plan = plan_of(&archive).unwrap().plan;
        assert_eq!(plan["mailboxes"], serde_json::json!([]));
        assert_eq!(plan["mail"], serde_json::json!([]));
        assert_eq!(plan["account"]["suspended"], false);
        assert_eq!(plan["domains"][0]["suspended"], true);
        let c = codes(&plan);
        for code in [
            "cron-variable-skipped",
            "forwarder-skipped",
            "maildir-orphan",
        ] {
            assert!(!c.contains(&code.to_owned()), "{code} in {c:?}");
        }
    }

    #[test]
    fn a_vacation_of_an_older_directadmin_starts_and_ends_on_its_days() {
        let v = super::form_values(
            "starttime=morning&startday=20&startmonth=12&startyear=2026&endtime=evening&endday=5&endmonth=1&endyear=2027",
        );
        assert_eq!(super::vacation_time(&v, "start"), Some(1_797_746_400));
        assert_eq!(super::vacation_time(&v, "end"), Some(1_799_172_000));
        assert_eq!(super::vacation_time(&Default::default(), "end"), None);
        assert_eq!(super::reply_hours("7200s"), Some(2));
        assert_eq!(super::reply_hours("1d"), Some(24));
        assert_eq!(super::reply_hours("x"), None);
    }
}
