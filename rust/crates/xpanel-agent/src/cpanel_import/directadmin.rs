//! DirectAdmin user backups (`user.<creator>.<user>.tar.gz`, `.tar.zst` or `.tar`). No top
//! folder: `backup/` holds `key=value` settings, per-domain folders and the SQL dumps,
//! `domains/` is `~/domains`, `imap/<domain>/<user>/Maildir` the mail (DirectAdmin 1.51 and
//! later; older backups keep it in `backup/<domain>/email/data/imap`), and
//! `backup/home.tar.gz` the rest of the home, with the account's own inbox in `Maildir`.
//!
//! The stream of an account and the in-place read bring the same records with the rest of the home
//! in `home/`, and in `backup/server/` what the server knows and the backup leaves out: the
//! account's `passwd` line, the configuration its web servers run, the PHP versions of
//! `options.conf`, the DKIM selector, the administrators (`admin.list`) and what its database users
//! are granted.

mod sites;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde_json::{Value, json};
use xpanel_core::Result;

use super::formats::{
    AccountFacts, Entry, Responder, Source, Walk, account_json, add_domain, add_responder,
    add_wildcard_name, caps_of, crypt_hash, db_hosts, home_rel, join, key_values, mail_hash,
    name_account, note_features, note_limits, password_notices, php_of, remote_notice,
    set_redirect, under, unpacked,
};
use super::mailing_lists::{self, List};
use super::web_config::{self, Site};
use super::{
    Held, Kind, Planned, ReadResult, ReadState, Services, build_databases, build_mail,
    build_mailboxes, build_zones, clip, granted_db_users, invalid, is_domain, is_local_part,
    mail_route, not_for_sites,
};
pub(super) use sites::read_first;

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
    /// Each domain, subdomain and pointer as the web server serves it.
    sites: BTreeMap<String, Site>,
    /// The document root of each domain and subdomain below the home, or its whole path outside.
    roots: BTreeMap<String, String>,
    /// Whether the configuration the web server runs came along.
    server_known: bool,
    /// The web server's password files below the home, and the text of each one met.
    password_files: BTreeSet<String>,
    passwords: BTreeMap<String, String>,
    /// The domains whose HTTPS side showed a `private_html` folder of its own; without the web
    /// server's configuration, those that have such a folder.
    private: BTreeSet<String>,
    /// `phpN_release` and `phpN_mode` of the server.
    options: Record,
    /// The account's PHP-FPM pool of each PHP version (`83`).
    pools: BTreeMap<String, String>,
    /// The errors whose page `<code>.shtml` the web server shows from the folder of each site;
    /// `None` when nothing says it.
    error_pages: Option<BTreeSet<u16>>,
    /// The PHP settings a domain has of its own.
    php_ini: BTreeMap<String, Record>,
    /// The mail filters of each domain, as `email.conf` lists them.
    filters: BTreeMap<String, Record>,
    dkim: BTreeMap<String, String>,
    /// The public half of each domain's key, as the TXT record that publishes it holds it.
    dkim_public: BTreeMap<String, String>,
    /// The selector the server signs under.
    selector: Option<String>,
    /// The names of the server's administrators, one on each line.
    admins: Option<String>,
    /// The addresses the account's domains answer at, then the server's others.
    addresses: Vec<String>,
    /// What the webmail holds, as the backup has it for each mail domain.
    webmail: Option<super::webmail::Webmail>,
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

/// Where the content at `path` of an archive goes in the new home.
fn place(inbox: Option<&str>, path: &str) -> Option<String> {
    if under(path, "domains").is_some() {
        return Some(path.to_owned());
    }
    let rest = under(path, "home").map(|rel| home_place(inbox, rel));
    rest.or_else(|| mail_rel(path))
}

/// One entry of the home outside `domains/` and `imap/`; `place` is where another one goes.
fn on_home(
    h: &mut Da,
    w: &mut Walk<'_>,
    rel: &str,
    e: &Entry,
    body: &mut dyn Read,
    place: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let inbox = h.inbox.clone();
    let folder = rel.rsplit('/').nth(1);
    if let Some(mailbox) = inbox.as_deref().and_then(mailbox_of)
        && is_sieve(&rel.split('/').collect::<Vec<_>>())
    {
        return w.sieve(mailbox, e, body);
    }
    if e.kind == Kind::File
        && under(rel, "Maildir").is_some()
        && matches!(folder, Some("cur" | "new"))
    {
        h.inbox_used = true;
    }
    if rel == ".spamassassin/user_prefs" && e.kind == Kind::File && e.size <= super::RESPONDER_CAP {
        let mut kept = Vec::new();
        body.read_to_end(&mut kept).map_err(super::unreadable)?;
        // What DirectAdmin writes for every account is no choice of this one.
        const USUAL: [&str; 2] = ["required_score 5.0", "report_safe 1"];
        let text = String::from_utf8_lossy(&kept);
        let lines = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "));
        let chosen: Vec<String> = lines.filter(|l| !USUAL.contains(&l.as_str())).collect();
        w.s.spam.read(&chosen.join("\n"));
        return w.home(rel, e, &mut std::io::Cursor::new(kept), place);
    }
    w.home(&home_place(inbox.as_deref(), rel), e, body, place)
}

/// The address of the mailbox whose folder is `mail/<domain>/<local>`.
fn mailbox_of(folder: &str) -> Option<String> {
    let (domain, local) = under(folder, "mail")?.split_once('/')?;
    Some(format!("{local}@{domain}"))
}

/// Whether a path below a mailbox's own home is one of Dovecot's files about its Sieve scripts.
fn is_sieve(rel: &[&str]) -> bool {
    match rel {
        [name] => name.starts_with(".dovecot."),
        ["sieve", name] => [".sieve", ".svbin"].iter().any(|end| name.ends_with(end)),
        _ => false,
    }
}

fn on_entry(h: &mut Da, w: &mut Walk<'_>, e: &Entry, body: &mut dyn Read) -> Result<()> {
    let path = e.path.as_str();
    let inbox = h.inbox.clone();
    let place = |other: &str| place(inbox.as_deref(), other);
    if let Some(rel) = under(path, "domains") {
        if let Some((d, rest)) = rel.split_once('/')
            && e.kind == Kind::File
            && !h.server_known
            && under(rest, sites::PRIVATE).is_some()
        {
            h.private.insert(d.to_ascii_lowercase());
        }
        if e.kind == Kind::File && h.password_files.contains(path) {
            let mut kept = Vec::new();
            (&mut *body)
                .take(super::formats::HTACCESS_MAX)
                .read_to_end(&mut kept)
                .map_err(super::unreadable)?;
            let text = String::from_utf8_lossy(&kept).into_owned();
            h.passwords.insert(path.to_owned(), text);
            let mut whole = std::io::Cursor::new(kept).chain(&mut *body);
            return w.home(path, e, &mut whole, &place);
        }
        return w.home(path, e, body, &place);
    }
    if path == "domains" {
        return w.home(path, e, body, &place);
    }
    // The rest of the home as it lies at the source: what `backup/home.tar.gz` holds in a backup.
    if let Some(rel) = under(path, "home") {
        return on_home(h, w, rel, e, body, &place);
    }
    if let Some(rel) = mail_rel(path) {
        return w.home(&rel, e, body, &place);
    }
    let seg: Vec<&str> = path.split('/').collect();
    if let ["imap", d, local, rest @ ..] = seg.as_slice()
        && is_sieve(rest)
    {
        let mailbox = format!("{local}@{d}").to_ascii_lowercase();
        return w.sieve(mailbox, e, body);
    }
    if e.kind != Kind::File {
        return Ok(());
    }
    match seg.as_slice() {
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
                let place = |other: &str| Some(home_place(inbox.as_deref(), other));
                on_home(h, w, &e.path, e, body, &place)
            })?;
        }
        // `read` took it from the survey.
        ["backup", "user.conf"] => {}
        ["backup", name] if IGNORED.contains(name) => {}
        ["backup", name] => {
            let packed = [".gz", ".zst"].iter().find_map(|x| name.strip_suffix(x));
            if let Some(db) = packed.and_then(|n| n.strip_suffix(".sql")) {
                return w.dump(db, path, &mut unpacked(body)?, true);
            }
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
                "email/passwd" => {
                    if let Some(t) = text(w, body)? {
                        h.passwd.insert(d, t);
                    }
                }
                "email/data/roundcube.xml" => {
                    let webmail = h.webmail.get_or_insert_default();
                    w.s.holds(super::webmail::read_directadmin(webmail, body)?)?;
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
                    let mut set = key_values(&text(w, body)?.unwrap_or_default());
                    if let Some(to) = set.remove("catchall").filter(|to| !to.is_empty()) {
                        h.catch_all.insert(d.clone(), to);
                    }
                    h.filters.insert(d, set);
                }
                "email/dkim.private.key" => {
                    if let Some(p) = w
                        .pem(body, path)?
                        .filter(|p| p.contains("PRIVATE KEY-----"))
                    {
                        h.dkim.insert(d, p);
                    }
                }
                "email/dkim.public.key" => {
                    let pem = text(w, body)?.unwrap_or_default();
                    let key: String = pem.lines().filter(|l| !l.starts_with("---")).collect();
                    let key: String = key.split_whitespace().collect();
                    if !key.is_empty() {
                        h.dkim_public.insert(d, key);
                    }
                }
                "domain.ip_list" => {
                    let list = text(w, body)?.unwrap_or_default();
                    h.addresses.extend(list.lines().map(str::to_owned));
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
    let source = docs
        .get("backup/user.conf")
        .and_then(|t| key_values(t).remove("username"))
        .ok_or_else(|| invalid("the archive has no account name"))?;
    let home = sites::home_of(docs, &source);
    name_account(&mut w.s, "directadmin", &source, target, &home)?;
    let mut h = sites::read_docs(docs, &source, &home);
    h.inbox = h
        .user
        .get("domain")
        .map(|d| d.to_ascii_lowercase())
        .filter(|d| is_domain(d) && is_local_part(&source))
        .map(|d| format!("mail/{d}/{source}"));
    if let Some((_, shell)) = sites::login(docs) {
        w.s.shell = Some(clip(shell.trim(), 200));
    }
    sites::read_server(&mut w.s, docs);
    for root in h.roots.values() {
        w.hold_htaccess(root);
    }
    w.walk(src, &mut |w, e, body| on_entry(&mut h, w, e, body))?;
    let webmail = h.webmail.take();
    let mut read = finish(h, w, now_iso)?;
    if let Some(webmail) = webmail {
        read.plan[super::webmail::IN_PLAN] = json!(webmail);
    }
    Ok(read)
}

/// The files of `reply/` that make an answer: its text, headers, subject and pause.
const REPLY_FILES: [&str; 4] = [".msg", ".headers", ".subject", ".once_time"];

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
        let taken = |name: String| -> Vec<String> {
            // `address`, `address (Name)` or `Name <address>`.
            let one = |line: &str| {
                let named = line.split_once('<').and_then(|(_, a)| a.split_once('>'));
                let one = named.map_or(line, |(a, _)| a).split_whitespace().next();
                one.map(str::to_owned)
            };
            let lines = file(d, name).into_iter().flat_map(|t| t.lines());
            lines.filter_map(one).collect()
        };
        let joining = set("subscribe_policy");
        let described = List {
            members: taken(list.to_owned()),
            digest: taken(format!("{list}-digest")),
            prefix: !set("subject_prefix").is_empty(),
            posting: match (set("moderate"), set("restrict_post")) {
                ("yes", _) => "moderated",
                (_, "") => "open",
                _ => "members",
            },
            joins: joining.starts_with("open") || joining.starts_with("auto"),
            ..List::default()
        };
        mailing_lists::add(s, &format!("{list}@{d}"), described);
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
                Some(p) if not_for_sites(&p) => {}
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

/// A quota of Dovecot's in bytes: a number alone, or one with its unit (`50M`).
fn quota_bytes(text: &str) -> Option<u64> {
    let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match text[number.len()..].to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return None,
    };
    number.parse::<u64>().ok()?.checked_mul(unit)
}

/// The most conditions one filter of this server has.
const MAX_CONDITIONS: usize = 50;

/// The mail filters of each domain: DirectAdmin's Exim throws away a message one of them matches.
/// Each mailbox of the domain gets them as a filter of its own.
fn add_filters(s: &mut ReadState, h: &Da, mailboxes: &[Value]) {
    for (d, set) in &h.filters {
        let get = |key: &str| set.get(key).map_or("", String::as_str);
        if get("high_score_block") == "yes" {
            s.spam.left.push(format!(
                "{d}: high_score_block=yes high_score={}",
                get("high_score")
            ));
        }
        if !matches!(get("where"), "" | "inbox") {
            s.spam.left.push(format!("{d}: where={}", get("where")));
        }
        let mut conditions = Vec::new();
        for (_, filter) in set
            .iter()
            .filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))
        {
            let filter = form_values(filter);
            let value = filter.get("value").map_or("", |v| v.trim());
            let holds = |field: &str, value: &str| json!({ "field": field, "comparator": "contains", "value": value });
            match filter.get("type").map_or("", String::as_str) {
                _ if value.is_empty() => {}
                "domain" => conditions.push(holds("from", &format!("@{value}"))),
                "email" => conditions.push(holds("from", value)),
                "word" => conditions.extend([holds("subject", value), holds("body", value)]),
                "size" if value.parse::<u32>().is_ok() => {
                    let bytes = value.parse::<u64>().unwrap_or_default() * 1024;
                    conditions.push(json!({ "field": "size", "comparator": "over", "value": bytes.to_string() }));
                }
                other => s.warn(
                    "filters-not-imported",
                    format!(
                        "a mail filter of {d} of type {} is not imported; set it again as a filter",
                        clip(other, 40)
                    ),
                    None,
                ),
            }
        }
        if conditions.is_empty() {
            continue;
        }
        let end = format!("@{d}");
        let boxes: Vec<&str> = mailboxes
            .iter()
            .filter_map(|m| m["address"].as_str())
            .filter(|a| a.ends_with(&end))
            .collect();
        if boxes.is_empty() {
            s.warn(
                "filters-not-imported",
                format!("the mail filters of {d} have no mailbox here to act on; set them again when the domain gets one"),
                None,
            );
        }
        for mailbox in boxes {
            for (i, part) in conditions.chunks(MAX_CONDITIONS).enumerate() {
                let name = match i {
                    0 => "DirectAdmin filters".to_owned(),
                    i => format!("DirectAdmin filters {}", i + 1),
                };
                let rule = json!({
                    "name": name, "enabled": true, "matchAll": false,
                    "conditions": part, "actions": [{ "type": "discard" }],
                });
                s.mail_filters.push(
                    json!({ "mailbox": mailbox, "format": "sieve", "name": name, "rule": rule }),
                );
            }
        }
    }
}

/// The selector under which `zone` publishes the key whose public half is `public`.
fn published_selector(zones: &[Value], zone: &str, public: &str) -> Option<String> {
    let found = zones.iter().find(|z| z["zone"] == zone)?;
    found["records"]
        .as_array()?
        .iter()
        .filter(|r| r["type"] == "TXT")
        .find_map(|r| {
            // A long value is written as several quoted strings.
            let content = r["content"].as_str()?.replace(['"', ' '], "");
            let (selector, _) = r["name"].as_str()?.split_once("._domainkey")?;
            content.contains(public).then(|| selector.to_owned())
        })
}

fn finish(mut h: Da, mut w: Walk<'_>, now_iso: &str) -> Result<ReadResult> {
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
    // PATH: all a backup from elsewhere says of the versions behind its `php1_select`.
    let first_php = h
        .cron
        .as_deref()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("PATH=")))
        .and_then(|p| p.split(':').find(|dir| dir.starts_with("/usr/local/php")))
        .and_then(php_of);
    let options = &h.options;
    let version_of = |s: &mut ReadState, site: &str, settings: Option<&Record>| {
        let slot = settings
            .and_then(|c| c.get("php1_select"))
            .map_or("1", String::as_str);
        if !options.is_empty() {
            return sites::release(options, slot);
        }
        if slot == "1" {
            return first_php.clone();
        }
        s.warn(
            "php-version-unknown",
            format!(
                "{site} ran on the PHP version number {} of the source's own list, which the backup does not name; it runs on the default version here",
                clip(slot, 10)
            ),
            None,
        );
        None
    };
    let mut php = BTreeMap::new();
    for d in &names {
        php.insert(d.clone(), version_of(s, d, h.domains.get(d)));
    }
    s.suspended = h.user.get("suspended").is_some_and(|v| v == "yes");
    let old_home = s.old_homes.first().cloned().unwrap_or_default();
    let root_of = |name: &str| h.roots.get(name).cloned();
    let site_root = |d: &str| root_of(d).unwrap_or_else(|| format!("domains/{d}/public_html"));
    let sent = |name: &str| h.sites.get(name).is_some_and(|site| site.force_https);
    for d in &names {
        let kind = if *d == primary { "primary" } else { "addon" };
        add_domain(
            s,
            &mut domains,
            d,
            kind,
            None,
            &site_root(d),
            php[d].clone(),
        );
        let conf = h.domains.get(d);
        if let Some(planned) = domains.iter_mut().find(|p| p.name == *d) {
            let on = |key: &str| conf.and_then(|c| c.get(key)).is_some_and(|v| v == "yes");
            planned.force_https = on("force_ssl") || sent(d);
            // Suspending an account switches each of its sites off as well: here the account's
            // own suspension holds them.
            planned.suspended = on("suspended") && !s.suspended;
        }
    }
    for d in &names {
        for label in h.subdomains.get(d).into_iter().flatten() {
            let site = format!("{label}.{d}");
            let settings = h.sub_settings.get(d).and_then(|all| all.get(label));
            let root = root_of(&site).unwrap_or_else(|| format!("domains/{d}/public_html/{label}"));
            let version = match settings {
                Some(own) if own.contains_key("php1_select") => version_of(s, &site, settings),
                _ => php[d].clone(),
            };
            add_domain(s, &mut domains, &site, "subdomain", Some(d), &root, version);
            if let Some(planned) = domains.iter_mut().find(|p| p.name == site) {
                planned.force_https = sent(&site);
            }
        }
        for (pointer, kind) in h.pointers.get(d).into_iter().flatten() {
            let version = php[d].clone();
            add_domain(
                s,
                &mut domains,
                pointer,
                "alias",
                Some(d),
                &site_root(d),
                version,
            );
            if kind != "alias" && domains.iter().any(|p| p.name == *pointer) {
                // The server's configuration names the address of each port, else it is
                // DirectAdmin's usual one, which keeps the visitor's http or https.
                let lines = h.sites.get(pointer).map(Site::rewrites).unwrap_or_default();
                let sent: Vec<&str> = lines
                    .iter()
                    .filter_map(|l| l.strip_prefix("RewriteRule ^/?(.*)$ "))
                    .filter_map(|to| to.strip_suffix("/$1 [R=301,L]"))
                    .map(|to| to.trim_end_matches('/'))
                    .collect();
                let to = one_address(&sent).unwrap_or_else(|| format!("//www.{d}"));
                set_redirect(s, &mut domains, pointer, &to, "301", true);
            }
        }
    }
    // The names an administrator added to a site beside the ones DirectAdmin gives it.
    let served = domains.iter().filter(|p| p.kind != "alias");
    let served: Vec<_> = served
        .map(|p| (p.name.clone(), p.doc_root.clone(), p.php_version.clone()))
        .collect();
    for (d, root, version) in &served {
        let added = h.sites.get(d).map_or(&[][..], |site| &site.names);
        for name in added.iter().map(|n| n.to_ascii_lowercase()) {
            let plain = name.strip_prefix("www.").unwrap_or(&name);
            if let Some(base) = name.strip_prefix("*.") {
                add_wildcard_name(s, &mut domains, base, d);
            } else if is_domain(plain) && !domains.iter().any(|p| p.name == plain) {
                let version = version.clone();
                add_domain(s, &mut domains, plain, "alias", Some(d), root, version);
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
            ("CPUQuota", Some("cpuPercent")),
            ("MemoryHigh", Some("memoryMb")),
            ("TasksMax", Some("maxProcesses")),
            ("IOReadBandwidthMax", None),
            ("IOWriteBandwidthMax", None),
            ("IOReadIOPSMax", None),
            ("IOWriteIOPSMax", None),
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
    // `ssh=ON` is a login shell and OFF is `/bin/false`; DirectAdmin's own backup names no shell.
    let allowed = || {
        let on = u.get("ssh")?.eq_ignore_ascii_case("ON");
        Some(if on { "/bin/bash" } else { "/bin/false" }.to_owned())
    };
    s.shell = s.shell.take().or_else(allowed);
    // An administrator there is root here, not a reseller; every DirectAdmin has the first one.
    let admins = h.admins.as_deref().unwrap_or("admin");
    s.source_owner = u
        .get("creator")
        .map(|c| c.trim())
        .filter(|c| !admins.lines().any(|a| a.trim() == *c))
        .map(|c| clip(c, 64));
    let mut account = account_json(
        s,
        &primary,
        AccountFacts {
            contact: u.get("email").cloned(),
            plan: u.get("package").cloned(),
            ips: u
                .get("ip")
                .into_iter()
                .chain(&h.addresses)
                .cloned()
                .collect(),
            disk_quota_mb: super::limit_of(u.get("quota").map(String::as_str)),
            bandwidth_mb: super::limit_of(u.get("bandwidth").map(String::as_str)),
            caps: caps_of(u, CAPS),
        },
    );
    let slice = |key: &str| u.get(key).map(String::as_str);
    account["resources"] =
        super::formats::slice_limits(slice("CPUQuota"), slice("MemoryHigh"), slice("TasksMax"));

    let (databases, db_map) = build_databases(s);
    let mut remote = super::formats::RemoteHosts::new();
    // Every account granted one of them as the server has it, or as a backup says.
    let mut db_users = if s.grants.is_some() {
        granted_db_users(s, &db_map, &mut remote)
    } else {
        Vec::new()
    };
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
    let remote = remote_notice(s, &remote, &db_users);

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
        s.note_inbox_sign_in(&inbox);
        s.mail_passwd
            .entry(primary.clone())
            .or_default()
            .push(source.clone());
        if let Some(hash) = s.account_shadow.as_deref().and_then(mail_hash) {
            s.mail_shadow
                .entry(primary.clone())
                .or_default()
                .insert(source.clone(), hash);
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
            // Newer servers list the account itself in every domain, with its own inbox.
            if local == source && line.split(':').nth(5) == Some(old_home.as_str()) {
                continue;
            }
            s.mail_passwd
                .entry(d.clone())
                .or_default()
                .push(local.clone());
            if let Some(hash) = f.next().and_then(mail_hash) {
                s.mail_shadow
                    .entry(d.clone())
                    .or_default()
                    .insert(local.clone(), hash);
            }
            let limit = |x: &str| quota_bytes(x.strip_prefix("bytes=")?.split(' ').next()?);
            if let Some(bytes) = f.find_map(limit) {
                quota.entry(local).or_insert(bytes);
            }
        }
        s.mail_quota.insert(d.clone(), quota);
    }
    let mut mailboxes = build_mailboxes(s, &own);

    // `<login>@<domain>=passwd=<crypt>&path=<folder>&…`; a login without a domain is the
    // account itself, which each of its domains can name.
    let mut ftp_accounts = Vec::new();
    let mut account_login = None;
    for text in h.ftp.values() {
        for line in text.lines() {
            let Some((login, rest)) = line.trim().split_once('=') else {
                continue;
            };
            let fields: BTreeMap<String, String> = url::form_urlencoded::parse(rest.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let rel = fields.get("path").and_then(|p| home_rel(p, &old_home));
            if login == source {
                account_login = Some((rel, fields.get("passwd").cloned().unwrap_or_default()));
                continue;
            }
            let login = login.to_ascii_lowercase();
            if !login.contains('@') {
                continue;
            }
            let hash = fields.get("passwd").and_then(|h| crypt_hash(h));
            super::add_ftp(
                s,
                &own,
                &mut mailboxes,
                &mut ftp_accounts,
                super::FtpLogin {
                    login: &login,
                    source: &login,
                },
                rel,
                hash,
            );
        }
    }
    if let Some((rel, password)) = account_login {
        let to = &mut ftp_accounts;
        super::add_own_ftp(s, &own, &mut mailboxes, to, &primary, rel, &password);
    }
    password_notices(s, &db_users, &mailboxes, &ftp_accounts);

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
    // DirectAdmin takes the mail of every name that points to a domain for that domain's own
    // mailboxes, whether its site is the domain's or a redirect to it.
    let local = |d: &String| h.domains.get(d).and_then(|c| c.get("local_domain"));
    let mut routes = serde_json::Map::new();
    for d in &names {
        let pointers = h.pointers.get(d).into_iter().flatten().map(|(p, _)| p);
        let elsewhere = local(d).is_some_and(|v| v == "0");
        if local(d).is_some() {
            let route = json!(if elsewhere { "remote" } else { "local" });
            let names = std::iter::once(d).chain(pointers.clone());
            routes.extend(names.map(|n| (n.clone(), route.clone())));
        }
        if elsewhere {
            continue;
        }
        if s.mail_passwd.contains_key(d) || s.valiases.get(d).is_some_and(|t| t.contains('@')) {
            for p in pointers.filter(|p| own.contains(*p)) {
                s.domain_forwards.insert(p.clone(), d.clone());
            }
        }
    }
    let mail = build_mail(s, &own);
    add_replies(s, &own, &h);
    add_lists(s, &own, &h);
    add_filters(s, &h, &mailboxes);

    // DirectAdmin signs the mail of a pointer with the domain's own key.
    let panels_selector = h.selector.clone().unwrap_or_else(|| "x".to_owned());
    for (d, pem) in &h.dkim {
        let published = |zone: &str| published_selector(&zones, zone, h.dkim_public.get(d)?);
        for (p, _) in h.pointers.get(d).into_iter().flatten() {
            if let Some(selector) = published(p) {
                s.dkim.insert(p.clone(), (selector, pem.clone()));
            }
        }
        let selector = published(d).unwrap_or_else(|| panels_selector.clone());
        s.dkim.insert(d.clone(), (selector, pem.clone()));
    }
    for (d, cert) in std::mem::take(&mut h.certs) {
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
    for d in domains.iter().filter(|d| h.private.contains(&d.name)) {
        w.s.warn(
            "web-config-not-imported",
            format!(
                "{} showed the files of private_html over HTTPS at the source; here HTTP and HTTPS both show {}, so move there what the site needs of that folder",
                d.name, d.doc_root
            ),
            None,
        );
    }
    let defaults = |c: &&Record| c.get("defaultdomain").is_some_and(|v| v == "yes");
    let default_domain = h
        .domains
        .iter()
        .find(|(_, c)| defaults(c))
        .map_or(&primary, |(d, _)| d);
    // PHP-FPM runs an account's sites in one pool, whose settings are the default domain's.
    let pooled = h.options.get("php1_mode").is_none_or(|m| m == "php-fpm");
    let mut php_ini = BTreeMap::new();
    let places = web_config::places(&domains);
    for d in domains.iter().filter(|d| d.kind != "alias") {
        let named = d.parent.as_ref().filter(|_| d.kind == "subdomain");
        let named = named.unwrap_or(&d.name);
        let own = h.php_ini.get(named);
        let shared = h.php_ini.get(default_domain).filter(|_| pooled);
        let version = d.php_version.as_deref().unwrap_or_default();
        let pool = h.pools.get(&version.replace('.', "")).filter(|_| pooled);
        // The pool's file has the text an administrator added to it too.
        let mut values = own.or(shared).cloned().unwrap_or_default();
        for (name, value) in pool.iter().flat_map(|text| sites::pool_settings(text)) {
            if own.is_none() || named == default_domain || !values.contains_key(name) {
                values.insert(name.to_owned(), value.to_owned());
            }
        }
        if !values.is_empty() {
            php_ini.insert(d.name.clone(), values);
        }
        if d.redirect.is_some() {
            continue;
        }
        if let Some(mut site) = h.sites.remove(&d.name) {
            let set = php_ini.get(&d.name);
            site.php_values
                .retain(|(name, _)| set.is_none_or(|s| !s.contains_key(name)));
            for line in pool.iter().flat_map(|text| text.lines()) {
                let (name, value) = line.split_once('=').unwrap_or_default();
                site.php_pool.set(name.trim(), value.trim());
            }
            web_config::carry(&mut w, &d.name, &d.doc_root, &site, &places, &|file| {
                h.passwords.get(&home_rel(file, &old_home)?).cloned()
            })?;
        }
    }
    w.own_php(&domains, |name| php_ini.get(name));
    // DirectAdmin's own configuration of Apache names the page of 404 alone.
    let shown = h.error_pages.unwrap_or_else(|| [404].into());
    let mut error_pages = Vec::new();
    for d in domains
        .iter()
        .filter(|d| d.kind != "alias" && d.redirect.is_none())
    {
        let page = |code: &u16| (*code, format!("/{code}.shtml"));
        let mut pages: Vec<(u16, String)> = shown.iter().map(page).collect();
        pages.retain(|(_, page)| w.below(&d.doc_root).any(|rel| rel == &page[1..]));
        // An account converted where it lies has no later step that sets its Error Pages.
        if w.s.recorder.is_some() {
            w.error_pages(&d.doc_root, "", pages);
        } else if !pages.is_empty() {
            let codes: Vec<u16> = pages.iter().map(|(code, _)| *code).collect();
            error_pages.push(json!({ "domain": d.name, "codes": codes }));
        }
    }
    w.release_htaccess()?;
    let open: Vec<&str> = h
        .domains
        .iter()
        .filter(|(_, c)| {
            c.get("open_basedir")
                .is_some_and(|v| v.eq_ignore_ascii_case("OFF"))
        })
        .map(|(d, _)| d.as_str())
        .collect();
    if !open.is_empty() {
        w.s.warn(
            "php-settings-not-carried",
            format!(
                "PHP of {} could read files outside the account at the source (open_basedir was off); here it stays in the account's own folders",
                clip(&open.join(", "), 400)
            ),
            None,
        );
    }
    w.dns_leftovers(
        &zones,
        &[(
            "localhost",
            &["A", "AAAA"],
            "DirectAdmin adds localhost to every zone; it points at the visitor's own computer",
        )],
    );
    // A domain whose key came along keeps signing under the selector its zone publishes.
    let unsigned: Vec<&Value> = zones
        .iter()
        .filter(|z| {
            let zone = z["zone"].as_str().unwrap_or_default();
            !w.s.dkim.contains_key(zone)
        })
        .collect();
    let record = format!("{panels_selector}._domainkey");
    w.dns_leftovers(
        unsigned,
        &[(record.as_str(), &["TXT"], super::formats::OLD_DKIM)],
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
        services: Services {
            web: Held::Read,
            php: Held::Read,
            databases: Held::Read,
            mail: Held::Read,
            dns: Held::Read,
            ftp: Held::Read,
            cron: Held::Read,
            certificates: Held::Read,
            limits: Held::Read,
        },
    };
    let mut read = w.finish(planned, now_iso)?;
    read.plan["errorPages"] = json!(error_pages);
    for d in read.plan["domains"].as_array_mut().into_iter().flatten() {
        let values = d["name"].as_str().and_then(|n| php_ini.get(n));
        super::own_php_ini(d, values.into_iter().flatten());
    }
    read.plan["mailChoices"] = Value::Object(routes);
    mail_route::settle(&mut read, &Value::Null);
    Ok(read)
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

/// The one address of a pointer that is sent on at both ports: without `http:` and `https:` where
/// it keeps the visitor's, otherwise the first.
fn one_address(sent: &[&str]) -> Option<String> {
    let (first, more) = sent.split_first()?;
    let kept = first
        .strip_prefix("http:")
        .filter(|to| matches!(more, [other] if other.strip_prefix("https:") == Some(to)));
    Some(kept.unwrap_or(first).to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::formats::tests::{
        Item, codes, gz, plan_of, reads_in_any_order, staged, tar_of, zst,
    };

    #[test]
    fn a_pointer_keeps_the_address_its_lines_name() {
        for (sent, to) in [
            (
                &["http://a.example", "https://a.example"][..],
                "//a.example",
            ),
            (
                &["http://a.example", "https://b.example"],
                "http://a.example",
            ),
            // An archive can hold any text.
            (&["éhttp:", "éhttps:"], "éhttp:"),
        ] {
            assert_eq!(super::one_address(sent).as_deref(), Some(to));
        }
        assert_eq!(super::one_address(&[]), None);
    }

    #[test]
    fn reads_a_directadmin_backup_into_a_plan() {
        let hash = format!("$6$salt${}", "d".repeat(86));
        let passwd = format!(
            "fred:{hash}:500:12::/home/fred:/bin/false:userdb_quota_rule=*:bytes=0M userdb_quota_storage_size=0M\ninfo:{hash}:500:12::/home/fred/imap/fred.example/info:/bin/false\nold:$1$abc$def:500:12::/home/fred/imap/fred.example/old:/bin/false:userdb_quota_rule=*:bytes=52428800\n"
        );
        // The owner's own login, one login into a folder of the site, one with an old hash and
        // one whose folder is not the account's.
        let ftp = format!(
            "fred=passwd=!{hash}&path=/home/fred&type=system\ndeploy@fred.example=passwd={hash}&path=/home/fred/domains/fred.example/public_html/dev&type=custom\nold@fred.example=passwd=$1$abc$def&path=/home/fred/domains/fred.example/public_html&type=user\nout@fred.example=passwd={hash}&path=/etc&type=custom\n"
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
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\nemail=fred@fred.example\npackage=bronze\nquota=1000\nbandwidth=unlimited\nip=192.0.2.20\nnemails=20\nmysql=3\nCPUQuota=150%\nMemoryHigh=2G\nTasksMax=\nIOReadBandwidthMax=5M\nsuspended=yes\ncreator=admin\n"),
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
        // An empty limit is none there; this account gets the one of this server.
        assert_eq!(
            acc["resources"],
            json!({ "cpuPercent": 150, "memoryMb": 2048 })
        );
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
        assert!(acc["owner"].is_null(), "an administrator is root here");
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
        let moved = d.iter().find(|x| x["name"] == "fred.org").unwrap();
        assert_eq!(moved["kind"], "alias");
        assert_eq!(moved["redirect"]["to"], "//www.fred.example", "{moved}");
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
        let mut boxes: Vec<&str> = m.iter().filter_map(|x| x["address"].as_str()).collect();
        boxes.sort();
        assert_eq!(
            boxes,
            ["fred@fred.example", "info@fred.example", "old@fred.example"],
            "the account's own line names the inbox it has already"
        );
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
        assert!(ftp[0]["ftpLogin"].is_null());
        // The account's own login is on its inbox, which has the same password: its own name, the
        // password without the lock of the suspension and the whole home.
        let main = m.iter().find(|x| x["ftpLogin"] == "fred").unwrap();
        assert_eq!(
            [&main["address"], &main["ftpDir"]],
            ["fred@fred.example", ""]
        );
        assert_eq!(main["authString"], format!("{{SHA512-CRYPT}}{hash}"));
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
        assert!(
            plan["warnings"]
                .to_string()
                .contains("set a new one for each: old@fred.example")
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
                { "domain": "fred.net", "defaultAddress": { "kind": "reject" }, "forwarders": [],
                  "forwardDomain": "fred.example" },
                { "domain": "fred.org", "defaultAddress": { "kind": "reject" }, "forwarders": [],
                  "forwardDomain": "fred.example" },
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
            "ftp-account-skipped",
            "forwarder-unsafe",
            "grant-dropped",
            "remote-mysql-hosts-imported",
            "cron-variable-skipped",
            "php-version-unknown",
            "mailbox-password-not-kept",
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
                "backup/fred.example/email/passwd",
                b"fred:$6$salt$hash:500:12::/home/fred:/bin/false\n",
            ),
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
    fn an_md5_crypt_password_goes_on_opening_the_mail_and_not_the_account() {
        let hash = "$1$abcdefgh$0123456789012345678901";
        let passwd = format!("info:{hash}:500:12::/home/fred/imap/fred.example/info:/bin/false\n");
        let home = gz(&tar_of(&[Item::File("Maildir/new/1", b"Subject: cron\n")]));
        let archive = gz(&tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\n"),
            Item::File("backup/.shadow", hash.as_bytes()),
            Item::File("backup/fred.example/domain.conf", b"domain=fred.example\n"),
            Item::File("backup/fred.example/email/passwd", passwd.as_bytes()),
            Item::File("backup/home.tar.gz", &home),
        ]));
        let plan = plan_of(&archive).unwrap().plan;
        let boxes = plan["mailboxes"].as_array().unwrap();
        assert_eq!(boxes.len(), 2, "the account's own inbox and one mailbox");
        for mailbox in boxes {
            assert_eq!(mailbox["authString"], format!("{{MD5-CRYPT}}{hash}"));
        }
        assert_eq!(plan["account"]["passwordResetRequired"], true);
        assert!(codes(&plan).contains(&"mailbox-password-weak".to_owned()));
    }

    /// The configuration DirectAdmin writes for the web server, in the shape of its templates.
    fn vhost(names: &str, root: &str, https: bool, own: &str) -> String {
        let (port, tls) = match https {
            true => (
                443,
                "SSLEngine on\nSSLCertificateFile /x.cert\nSSLCertificateKeyFile /x.key\n",
            ),
            false => (80, ""),
        };
        format!(
            "<VirtualHost 192.0.2.20:{port} >\n{own}{tls}ServerName www.{0}\nServerAlias www.{0} {0}\nDocumentRoot \"{root}\"\nScriptAlias /cgi-bin/ {root}/cgi-bin/\nSuexecUserGroup fred fred\n<Directory \"{root}\">\n<FilesMatch \"\\.(php|inc|phtml)$\">\n<If \"-f %{{REQUEST_FILENAME}}\">\nAddHandler \"proxy:unix:/usr/local/php83/sockets/fred.sock|fcgi://localhost\" .inc .php .phtml\n</If>\n</FilesMatch>\n</Directory>\nProxyPassMatch \"^/\\.well-known/autoconfig/mail/config-v1\\.1\\.xml$\" \"unix:/usr/local/directadmin/shared/internal.sock|http://localhost\"\n</VirtualHost>\n",
            names
        )
    }

    /// The records behind a backup say what the server really does: they win over the usual places.
    #[test]
    fn the_servers_own_records_say_where_everything_is() {
        let home = "/home2/fred";
        let app = format!("{home}/domains/fred.example/app/public");
        let own =
            "Header set X-Shop \"yes\"\nRewriteEngine On\nRewriteRule ^/old$ /new [R=302,L]\n";
        let mut httpd = String::new();
        for https in [false, true] {
            httpd += &vhost("fred.example", &app, https, own);
            let root = match https {
                true => format!("{home}/domains/shop.example/private_html"),
                false => format!("{home}/domains/shop.example/public_html"),
            };
            httpd += &vhost("shop.example", &root, https, "");
            let any = format!("{home}/domains/shop.example/public_html/any");
            httpd += &vhost(
                "any.shop.example",
                &any,
                https,
                "ServerAlias *.shop.example\n",
            );
        }
        for (port, name, to) in [
            (80, "fred.org", "http://www.fred.example/new/"),
            (443, "fred.org", "https://www.fred.example/new/"),
            (80, "fred.info", "http://www.fred.example/"),
            (443, "fred.info", "https://shop.example/"),
        ] {
            httpd += &format!(
                "<VirtualHost 192.0.2.20:{port} >\nServerName {name}\nServerAlias www.{name}\nRedirect 301 / {to}\n</VirtualHost>\n"
            );
        }
        let filters = b"catchall=:fail:\n1=type=domain&value=spam.example\n2=type=word&value=casino\n3=type=size&value=2048\n4=type=email&value=bad%40other.example\nhigh_score=15\nhigh_score_block=yes\nwhere=userspamfolder\n";
        let key = b"-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----\n";
        let zone = |name: &str| {
            format!(
                "$TTL 300\n@ IN SOA ns1.{name}. root.{name}. 1 7200 3600 1209600 3600\n@ IN NS ns1.{name}.\n@ IN A 192.0.2.20\nmine._domainkey IN TXT \"v=DKIM1; k=rsa; p=MIIBAAAA\" \"BBBBCCCC\"\ngoogle._domainkey IN TXT \"v=DKIM1; k=rsa; p=OTHER\"\n"
            )
        };
        let (zone_one, zone_two) = (zone("fred.example"), zone("fred.net"));
        let script = b"require \"fileinto\";\nif header :contains \"subject\" \"news\" { fileinto \"News\"; }\n";
        let dump = gz(b"CREATE TABLE t (id int);\n");
        let archive = tar_of(&[
            Item::File(
                "backup/server/passwd",
                b"fred:x:1001:1001::/home2/fred:/bin/false\n",
            ),
            Item::File("backup/server/httpd.conf", httpd.as_bytes()),
            Item::File(
                "backup/server/options.conf",
                b"php1_release=8.3\nphp1_mode=php-fpm\nphp2_release=8.1\nphp3_release=no\n",
            ),
            Item::File(
                "backup/server/php-fpm81.conf",
                b"[fred]\npm = ondemand\npm.max_children = 25\nrequest_terminate_timeout = 300s\n\
                php_admin_value[sendmail_path] = /usr/sbin/sendmail -t -i -f fred@fred.example\n\
                php_value[session.save_path] = /home2/fred/tmp\n\
                php_admin_value[open_basedir] = /home2/fred/:/tmp/:/usr/local/lib/php/\n\
                php_admin_value[mail.log] = /home2/fred/.php/php-mail.log\n\
                php_admin_value[memory_limit] = 512M\nphp_admin_value[memory_limit] = 768M\n\
                php_flag[short_open_tag] = On\n",
            ),
            Item::File(
                "backup/server/php-fpm83.conf",
                b"[fred]\nphp_admin_value[memory_limit] = 512M\nphp_admin_value[max_input_vars] = 5000\n",
            ),
            Item::File("backup/server/addresses", b"192.0.2.20\n172.31.0.5\n"),
            Item::File("backup/server/error-pages", b"404\n"),
            Item::File("backup/server/dkim_selector", b"x\n"),
            Item::File("backup/server/admin.list", b"admin\nboss\n"),
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\nip=192.0.2.20\nssh=OFF\ncreator=boss\n"),
            Item::File("backup/fred.example/domain.conf", b"domain=fred.example\ndefaultdomain=yes\nopen_basedir=OFF\nphp1_select=2\nlocal_domain=1\n"),
            Item::File("backup/fred.example/domain.php.ini", b"memory_limit=\"512M\"\nupload_max_filesize=64M\n"),
            Item::File("backup/fred.example/domain.pointers", b"fred.net=type=alias\nfred.org=type=pointer\nfred.info=type=pointer\n"),
            Item::File("backup/fred.example/domain.ip_list", b"192.0.2.20\n192.0.2.21\n"),
            Item::File("backup/fred.example/email/passwd", b"info:$1$a$b:500:12::/home2/fred/imap/fred.example/info:/bin/false:userdb_quota_rule=*:bytes=50M\n"),
            Item::File("backup/fred.example/email/email.conf", filters),
            Item::File("backup/fred.example/email/dkim.private.key", key),
            Item::File("backup/fred.example/email/dkim.public.key", b"-----BEGIN PUBLIC KEY-----\nMIIBAAAA\nBBBBCCCC\n-----END PUBLIC KEY-----\n"),
            Item::File("backup/fred.example/fred.example.db", zone_one.as_bytes()),
            Item::File("backup/fred.example/fred.net.db", zone_two.as_bytes()),
            Item::File("backup/shop.example/domain.conf", b"domain=shop.example\nphp1_select=9\nlocal_domain=0\n"),
            Item::File("backup/shop.example/domain.pointers", b"shop.net=type=alias\n"),
            Item::File("backup/shop.example/domain.php.ini", b"memory_limit=64M\n"),
            Item::File("backup/shop.example/subdomain.list", b"any\n"),
            Item::File("backup/shop.example/email/aliases", b"sales: boss@other.example\n"),
            Item::File("backup/fred_wp.sql.gz", &dump),
            Item::File("backup/crontab.conf", b"1=5 * * * * /usr/bin/php /home2/fred/run.php\n"),
            Item::File("domains/fred.example/app/public/index.php", b"<?php"),
            Item::File("domains/fred.example/app/public/.htaccess", b"Options -Indexes\n"),
            Item::File("domains/shop.example/public_html/index.php", b"<?php"),
            Item::File("domains/shop.example/public_html/404.shtml", b"lost"),
            Item::File("domains/shop.example/public_html/500.shtml", b"broken"),
            Item::File("domains/shop.example/private_html/index.php", b"<?php"),
            Item::File("imap/fred.example/info/sieve/rules.sieve", script),
            Item::Symlink("imap/fred.example/info/.dovecot.sieve", "sieve/rules.sieve"),
        ]);
        reads_in_any_order(&gz(&archive), &["domains", "imap"]);
        for packed in [gz(&archive), zst(&archive)] {
            let (read, files) = staged(&packed);
            let plan = &read.plan;
            let site = |name: &str| {
                let all = plan["domains"].as_array().unwrap();
                all.iter().find(|d| d["name"] == name).unwrap().clone()
            };
            assert!(plan["account"]["owner"].is_null());
            let main = site("fred.example");
            let root = "domains/fred.example/app/public";
            assert_eq!(main["docRoot"], root);
            assert_eq!(main["phpVersion"], "8.1");
            assert_eq!(main["phpWorkers"], 25);
            // What the pool runs with wins: an administrator's own text stands at its end.
            assert_eq!(
                main["phpIni"],
                json!({ "memory_limit": "768M", "short_open_tag": "On", "upload_max_filesize": "64M" })
            );
            let shop = site("shop.example");
            assert_eq!(shop["docRoot"], "domains/shop.example/public_html");
            assert_eq!(
                shop["phpVersion"], "8.3",
                "a place that is off runs the first"
            );
            assert_eq!(
                shop["phpIni"],
                json!({ "max_input_vars": "5000", "memory_limit": "64M" }),
                "its own setting, then those of its version's pool"
            );
            assert_eq!(
                plan["errorPages"],
                json!([{ "domain": "shop.example", "codes": [404] }]),
                "the server shows a page of the site for this error alone"
            );
            assert_eq!(shop["wildcard"], true);
            let any = "domains/shop.example/public_html/any";
            assert_eq!(shop["wildcardDocRoot"], any);
            assert_eq!(site("any.shop.example")["docRoot"], any);
            assert_eq!(site("fred.net")["redirect"], json!(null));
            let sent = |name: &str| site(name)["redirect"]["to"].clone();
            assert_eq!(sent("fred.org"), "//www.fred.example/new");
            assert_eq!(sent("fred.info"), "http://www.fred.example");
            assert_eq!(
                plan["account"]["sourceIps"],
                json!(["192.0.2.20", "172.31.0.5", "192.0.2.21"])
            );
            assert_eq!(plan["mailboxes"][0]["quotaMb"], 50);
            assert_eq!(
                plan["mailRoutes"],
                json!([
                    { "domain": "shop.example", "mode": "remote" },
                    { "domain": "shop.net", "mode": "remote" },
                ])
            );
            let forwarded = |name: &str| {
                let all = plan["mail"].as_array().unwrap();
                let row = all.iter().find(|m| m["domain"] == name);
                row.map(|m| m["forwardDomain"].clone())
            };
            assert_eq!(forwarded("fred.net"), Some(json!("fred.example")));
            assert_eq!(forwarded("fred.org"), Some(json!("fred.example")));
            assert_eq!(forwarded("shop.net"), None);
            assert_eq!(plan["databases"][0]["sourceName"], "fred_wp");
            let cron = plan["cronJobs"][0].to_string();
            assert!(!cron.contains("/home2/"), "{cron}");

            // The key signs under the selector whose record holds it, never under a name alone.
            let selectors: Vec<(&str, &str)> = read
                .dkim
                .iter()
                .map(|(zone, (selector, _))| (zone.as_str(), selector.as_str()))
                .collect();
            assert_eq!(selectors, [("fred.example", "mine"), ("fred.net", "mine")]);
            assert!(!plan["cleanup"].to_string().contains("_domainkey"));

            let filters = plan["mailFilters"].as_array().unwrap();
            let named: Vec<&str> = filters.iter().filter_map(|f| f["name"].as_str()).collect();
            assert!(named.contains(&"DirectAdmin filters"), "{filters:?}");
            assert!(filters.len() > 1, "the Sieve script came too: {filters:?}");
            let own = filters
                .iter()
                .find(|f| f["name"] == "DirectAdmin filters")
                .unwrap();
            assert_eq!(own["mailbox"], "info@fred.example");
            assert_eq!(own["rule"]["matchAll"], false);
            assert_eq!(own["rule"]["actions"], json!([{ "type": "discard" }]));
            assert_eq!(
                own["rule"]["conditions"],
                json!([
                    { "field": "from", "comparator": "contains", "value": "@spam.example" },
                    { "field": "subject", "comparator": "contains", "value": "casino" },
                    { "field": "body", "comparator": "contains", "value": "casino" },
                    { "field": "size", "comparator": "over", "value": "2097152" },
                    { "field": "from", "comparator": "contains", "value": "bad@other.example" },
                ])
            );

            let text = String::from_utf8(files[&format!("{root}/.htaccess")].clone()).unwrap();
            assert!(text.contains("Header set X-Shop"), "{text}");
            assert!(text.ends_with("Options -Indexes\n"), "{text}");
            let said = |code: &str, part: &str| {
                let all = plan["warnings"].as_array().unwrap();
                all.iter()
                    .any(|w| w["code"] == code && w["message"].as_str().unwrap().contains(part))
            };
            for (code, part) in [
                (
                    "web-config-not-imported",
                    "shop.example showed the files of private_html",
                ),
                ("php-settings-not-carried", "PHP of fred.example could read"),
                ("spam-not-carried", "high_score_block=yes high_score=15"),
            ] {
                assert!(said(code, part), "{code} {part}: {}", plan["warnings"]);
            }
            assert!(
                !said("web-config-not-imported", "fred.example had rules"),
                "{}",
                plan["warnings"]
            );
        }
    }

    /// An archive without those records still has the text an administrator added to a domain.
    #[test]
    fn a_domains_own_text_moves_its_document_root_and_what_it_cannot_say_is_named() {
        let custom = b"|?DOCROOT=`HOME`/domains/`DOMAIN`/web|\n|*if SUB=\"\"|\nDirectoryIndex start.php\n|*endif|\nHeader set X-Site \"|DOMAIN|\"\nInclude /x/|UNKNOWN|.conf\n";
        let archive = tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\n"),
            Item::File(
                "backup/fred.example/domain.conf",
                b"domain=fred.example\nlocal_domain=1\n",
            ),
            Item::File("backup/fred.example/subdomain.list", b"blog\n"),
            Item::File("backup/fred.example/domain.cust_httpd", custom),
            Item::File(
                "backup/fred.example/domain.cust_openlitespeed.CUSTOM.5.pre",
                b"RewriteRule ^/was$ /is [R=302,L]\n",
            ),
            Item::File(
                "backup/fred.example/ftp.passwd",
                b"fred=passwd=x&path=/srv/fred&type=system\n",
            ),
            Item::File("domains/fred.example/web/index.php", b"<?php"),
            Item::File("domains/fred.example/private_html/index.php", b"<?php"),
        ]);
        let (read, files) = staged(&archive);
        let d = read.plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "domains/fred.example/web");
        assert_eq!(d[1]["name"], "blog.fred.example");
        assert_eq!(d[1]["docRoot"], "domains/fred.example/web");
        let text = String::from_utf8(files["domains/fred.example/web/.htaccess"].clone()).unwrap();
        assert!(text.contains("Header set X-Site fred.example"), "{text}");
        assert!(!text.contains("start.php"), "{text}");
        assert!(text.contains("/is [R=302,L]"), "{text}");
        let left = read.plan["warnings"].to_string();
        for part in ["|*if SUB=", "|UNKNOWN|", "private_html"] {
            assert!(left.contains(part), "{part} in {left}");
        }
    }

    /// nginx alone: the protected folder keeps its users, whose file lies in the home.
    #[test]
    fn a_folder_nginx_protects_keeps_its_password_from_the_file_in_the_home() {
        let nginx = b"server { listen 192.0.2.20:80; server_name fred.example www.fred.example;\nroot /home/fred/domains/fred.example/public_html;\nindex index.php index.html;\nlocation / { access_log off;\n}\nlocation ~ \\.php$ { fastcgi_pass unix:/usr/local/php83/sockets/fred.sock; }\nlocation \"/staff/\" { auth_basic \"Staff\"; auth_basic_user_file \"/home/fred/domains/fred.example/.htpasswd/public_html/staff/.htpasswd\"; }\ninclude /etc/nginx/webapps.conf;\nlocation /nginx_static_files/ { alias /home/fred/domains/fred.example/public_html/; internal; }\n}\n";
        let hash = "abJnggxhB/yWI";
        let users = format!("ann:{hash}\n");
        let archive = tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\n"),
            Item::File("backup/server/nginx.conf", nginx),
            Item::File(
                "backup/fred.example/domain.conf",
                b"domain=fred.example\nlocal_domain=1\n",
            ),
            Item::File("domains/fred.example/public_html/staff/index.php", b"<?php"),
            Item::File(
                "domains/fred.example/.htpasswd/public_html/staff/.htpasswd",
                users.as_bytes(),
            ),
        ]);
        let (read, files) = staged(&archive);
        let staff = "domains/fred.example/public_html/staff";
        let text = String::from_utf8(files[&format!("{staff}/.htaccess")].clone()).unwrap();
        assert!(text.contains("AuthName \"Staff\""), "{text}");
        assert_eq!(
            files[&format!(".htpasswds/{staff}/passwd")],
            users.as_bytes()
        );
        let c = codes(&read.plan);
        assert!(
            !c.contains(&"web-config-not-imported".to_owned()),
            "{}",
            read.plan["warnings"]
        );
    }

    /// OpenLiteSpeed: a block for each host and port, its rules on lines of their own, and a
    /// folder that asks for a password.
    #[test]
    fn each_openlitespeed_host_gives_its_own_site() {
        let host = |name: &str, port: u16, root: &str, own: &str, more: &str| {
            format!(
                "virtualHost {name}-{port} {{\n  vhRoot  /home/fred\n  docRoot  /home/fred/domains/{name}/{root}\n  vhDomain  {name}\n  vhAliases  www.{name}\n  extProcessor php-fpm80-fred {{\n    type fcgi\n    address uds://usr/local/php83/sockets/fred.sock\n  }}\n  rewrite  {{\n    enable  1\n    autoLoadHtaccess  1\n{own}    # Mail auto configuration (Thunderbird)\n    RewriteCond %{{HTTPS}} on\n    RewriteRule ^/\\.well-known/autoconfig/mail/config-v1\\.1\\.xml$ http://dainternal/$0 [P,L]\n  }}\n{more}  module cache {{\n    storagePath $VH_ROOT/lscache\n  }}\n  include /etc/openlitespeed/httpd-alias.conf\n}}\n"
            )
        };
        let rule = "    RewriteCond %{REQUEST_URI} ^/old\n    RewriteRule ^/old$ /new [R=302,L]\n";
        let staff = "  context /staff/ {\n    authName Staff\n    realm /staff/\n  }\n  realm /staff/ {\n    userDB {\n      location /home/fred/domains/fred.example/.htpasswd/app/staff/.htpasswd\n    }\n  }\n";
        let text = [
            host("fred.example", 80, "app", rule, staff),
            host("fred.example", 443, "app", rule, staff),
            host("shop.example", 80, "public_html", "", ""),
        ]
        .concat();
        let users = b"ann:abJnggxhB/yWI\n";
        let archive = tar_of(&[
            Item::File("backup/user.conf", b"username=fred\ndomain=fred.example\n"),
            Item::File("backup/server/openlitespeed.conf", text.as_bytes()),
            Item::File("backup/fred.example/domain.conf", b"local_domain=1\n"),
            Item::File("backup/shop.example/domain.conf", b"local_domain=1\n"),
            Item::File("domains/fred.example/app/staff/index.php", b"<?php"),
            Item::File("domains/fred.example/.htpasswd/app/staff/.htpasswd", users),
            Item::File("domains/shop.example/public_html/index.php", b"<?php"),
        ]);
        let (read, files) = staged(&archive);
        let d = read.plan["domains"].as_array().unwrap();
        assert_eq!(d[0]["docRoot"], "domains/fred.example/app");
        assert_eq!(d[1]["docRoot"], "domains/shop.example/public_html");
        let text = String::from_utf8(files["domains/fred.example/app/.htaccess"].clone()).unwrap();
        assert_eq!(text.matches("/new [R=302,L]").count(), 1, "{text}");
        assert!(text.contains("RewriteCond %{REQUEST_URI} ^/old"), "{text}");
        assert!(!text.contains("dainternal"), "{text}");
        assert_eq!(
            files[".htpasswds/domains/fred.example/app/staff/passwd"],
            users
        );
        assert!(!files.contains_key("domains/shop.example/public_html/.htaccess"));
        assert!(
            !codes(&read.plan).contains(&"web-config-not-imported".to_owned()),
            "{}",
            read.plan["warnings"]
        );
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

    /// The stream script itself over the files of a server, read as the import reads its output.
    #[test]
    fn a_stream_brings_the_account_as_it_lies_at_the_source_and_a_sync_the_files_it_names() {
        use crate::cpanel_fetch::export::tests::directadmin_stream;
        let server = crate::test_dir::TestDir::new("xpanel-directadmin-server");
        let work = crate::test_dir::TestDir::new("xpanel-directadmin-stream");
        let file = |path: &str, text: &str| {
            let at = server.join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        let da = "usr/local/directadmin";
        let users = format!("{da}/data/users/kim");
        let native = format!("*{}", "B".repeat(40));
        let vhost = "<VirtualHost 192.0.2.20:80 >\nServerName www.kim.example\nServerAlias www.kim.example kim.example\nDocumentRoot \"/srv/kim/domains/kim.example/app\"\n</VirtualHost>\n";
        for (path, text) in [
            ("etc/passwd", "kim:x:1010:1010::/srv/kim:/bin/bash\n"),
            ("etc/shadow", "kim:$6$salt$hash:20000:0:99999:7:::\n"),
            (
                "etc/proftpd.passwd",
                "dev@kim.example:$6$salt$a+b&c:1010:1010:custom:/srv/kim/domains/kim.example/app/dev:/bin/false\ndev@notkim.example:x:1011:1011:custom:/srv/sam:/bin/false\n",
            ),
            ("etc/virtual/domains", "kim.example\n"),
            (
                "etc/virtual/kim.example/passwd",
                "info:$6$salt$hash:1010:12::/srv/kim/imap/kim.example/info:/bin/false\n",
            ),
            (
                "etc/virtual/kim.example/aliases",
                "sales: info@kim.example\n",
            ),
            (
                "var/named/kim.example.db",
                "$TTL 300\n@ IN SOA ns1.kim.example. root.kim.example. 1 7200 3600 1209600 3600\n@ IN NS ns1.kim.example.\n@ IN A 192.0.2.20\n",
            ),
            (
                &format!("{da}/conf/mysql.conf"),
                "user=da_admin\npasswd=pass'word\nhost=localhost\n",
            ),
            (
                &format!("{da}/custombuild/options.conf"),
                "php1_release=8.3\nphp1_mode=php-fpm\nmysql_pass=hidden\n",
            ),
            (&format!("{da}/data/admin/admin.list"), "admin\nboss\n"),
            (&format!("{da}/data/admin/ip.list"), "198.51.100.7\n"),
            (
                "etc/httpd/conf/extra/httpd-multilang-errordoc.conf",
                "#ErrorDocument 500 /500.shtml\n  ErrorDocument 404 /404.shtml\nErrorDocument 403 /error/no.html\n",
            ),
            (
                &format!("{users}/user.conf"),
                "username=kim\ndomain=kim.example\ncreator=boss\n",
            ),
            (&format!("{users}/domains.list"), "kim.example"),
            (&format!("{users}/httpd.conf"), vhost),
            (
                &format!("{users}/domains/kim.example.conf"),
                "domain=kim.example\n",
            ),
            ("srv/kim/.bashrc", "x"),
            (
                "srv/kim/.spamassassin/user_prefs",
                "required_score 4\n\nreport_safe     1\nwhitelist_from friend@example.net\n#SAFE AREA start\n",
            ),
            ("srv/kim/domains/kim.example/app/index.php", "<?php echo 1;"),
            ("srv/kim/domains/kim.example/app/403.shtml", "no"),
            ("srv/kim/domains/kim.example/app/404.shtml", "lost"),
            ("srv/kim/pictures/photo.jpg", "photo"),
            (
                "srv/kim/imap/kim.example/info/Maildir/cur/1",
                "Subject: hi\n",
            ),
            ("srv/kim/Maildir/cur/2", "Subject: cron\n"),
            ("srv/kim/backups/backup-Dec-01-2026-1.tar.gz", "packed"),
            ("srv/kim/backups/notes.txt", "mine"),
            ("srv/kim/user_backups/user.kim.sam.tar.zst", "packed"),
        ] {
            file(path, text);
        }
        // One file under two names, in the two folders the archive has apart.
        std::fs::hard_link(
            server.join("srv/kim/pictures/photo.jpg"),
            server.join("srv/kim/domains/kim.example/app/photo.jpg"),
        )
        .unwrap();
        let answers = [
            ("LEFT(SCHEMA_NAME", "kim_wp\nkim_a`b\n".to_owned()),
            (
                "SELECT DISTINCT CONCAT('SHOW GRANTS",
                "SHOW GRANTS FOR 'shopper'@'localhost';\n".to_owned(),
            ),
            (
                "SHOW GRANTS FOR 'shopper'",
                "GRANT SELECT, DELETE HISTORY ON `kim\\_wp`.* TO `shopper`@`localhost`\n"
                    .to_owned(),
            ),
            // An old server keeps the usual password in a column of its own.
            ("SELECT Password FROM mysql.user", String::new()),
            (
                "COALESCE(NULLIF(u.authentication_string, ''), u.Password)",
                format!("shopper\tlocalhost\tmysql_native_password\t{native}\n"),
            ),
            (
                "SELECT DISTINCT REPLACE(Db",
                "kim_wp\nshared\nkim\\_%\n".to_owned(),
            ),
        ];
        let run = |name: &str, part: &str| {
            let dir = work.join(name);
            let ran = directadmin_stream(&server, &answers, ["kim", dir.to_str().unwrap(), part]);
            let said = std::fs::read_to_string(dir.join("log")).unwrap();
            assert!(ran.status.success(), "{said}");
            ran.stdout
        };
        let whole = run("whole", "whole");
        let (read, files) = staged(&whole);
        let plan = &read.plan;
        assert_eq!(plan["format"], "directadmin");
        assert_eq!(plan["account"]["owner"], json!(null));
        assert_eq!(plan["domains"][0]["docRoot"], "domains/kim.example/app");
        assert_eq!(plan["domains"][0]["phpVersion"], "8.3");
        assert_eq!(plan["dnsZones"][0]["zone"], "kim.example");
        assert_eq!(
            plan["account"]["sourceIps"],
            json!(["198.51.100.7", "192.0.2.20", "172.31.0.5"])
        );
        assert_eq!(
            plan["errorPages"],
            json!([{ "domain": "kim.example", "codes": [404] }])
        );
        let boxes = plan["mailboxes"].as_array().unwrap();
        assert!(boxes.iter().any(|m| m["address"] == "kim@kim.example"));
        assert_eq!(plan["mail"][0]["forwarders"][0]["local"], "sales");
        assert_eq!(plan["ftpAccounts"].as_array().unwrap().len(), 1);
        assert_eq!(
            plan["ftpAccounts"][0]["ftpDir"],
            "domains/kim.example/app/dev"
        );
        // A user of any name comes with what it is granted there and its password.
        assert_eq!(plan["databases"][0]["sourceName"], "kim_wp");
        let user = &plan["dbUsers"][0];
        assert_eq!(user["sourceName"], "shopper");
        assert_eq!(user["authString"], native);
        assert_eq!(user["grants"][0]["privileges"], json!(["SELECT"]));
        assert_eq!(
            files
                .keys()
                .map(String::as_str)
                .filter(|name| !name.ends_with('/'))
                .collect::<Vec<_>>(),
            [
                ".bashrc",
                ".spamassassin/user_prefs",
                "backups/notes.txt",
                "domains/kim.example/app/403.shtml",
                "domains/kim.example/app/404.shtml",
                "domains/kim.example/app/index.php",
                "domains/kim.example/app/photo.jpg",
                "mail/kim.example/info/cur/1",
                "mail/kim.example/kim/cur/2",
                "pictures/photo.jpg",
            ]
        );
        assert!(files.contains_key("domains/"), "with the mode it had");
        assert_eq!(plan["spam"], json!({ "allowlist": ["friend@example.net"] }));
        let said = plan["warnings"].to_string();
        for part in [
            "whose names are not the account's; move each one that belongs to its sites by hand: shared\"",
            "do not become files of the account: backups (1 MB), user_backups (1 MB)",
            "so choose them in Spam Filters: required_score 4\"",
            "kim_a`b",
        ] {
            assert!(said.contains(part), "{part} in {said}");
        }
        for code in ["grant-dropped", "hardlink-skipped", "unsupported-item"] {
            assert!(!said.contains(code), "{said}");
        }
        reads_in_any_order(&whole, &["home", "domains", "imap"]);

        // The list a sync chooses from, and the files it then names.
        let held = |archive: &[u8]| {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
            let mut out = std::collections::BTreeMap::new();
            for entry in tar.entries().unwrap() {
                let mut entry = entry.unwrap();
                let name = entry.path().unwrap().to_string_lossy().into_owned();
                let mut text = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut text).unwrap();
                out.insert(name, String::from_utf8_lossy(&text).into_owned());
            }
            out
        };
        let list = held(&run("list", "list"));
        assert!(!list.contains_key("./backup/kim_wp.sql.gz"));
        let root = server.to_str().unwrap().trim_start_matches('/');
        let names = &list["./listing"];
        for (here, there) in [
            ("home/.bashrc", ".bashrc"),
            (
                "domains/kim.example/app/index.php",
                "domains/kim.example/app/index.php",
            ),
            (
                "imap/kim.example/info/Maildir/cur/1",
                "imap/kim.example/info/Maildir/cur/1",
            ),
        ] {
            let line = format!("\"{here}//{root}/srv/kim/{there}\"");
            assert!(names.contains(&line), "{line} in {names}");
        }
        assert!(!names.contains("backup-Dec"), "{names}");
        std::fs::create_dir(work.join("named")).unwrap();
        std::fs::write(
            work.join("named/names"),
            format!("{root}/srv/kim/domains/kim.example/app/index.php\0"),
        )
        .unwrap();
        let named = held(&run("named", "named"));
        assert!(named.contains_key("./backup/kim_wp.sql.gz"));
        let content = named.keys().filter(|name| !name.starts_with("./"));
        assert_eq!(
            content.collect::<Vec<_>>(),
            ["domains/kim.example/app/index.php"]
        );

        // The mail of the whole server on another disk, with links in the home.
        file(
            &format!("{da}/conf/directadmin.conf"),
            "mail_partition=/mail\n",
        );
        std::fs::create_dir_all(server.join("mail/kim")).unwrap();
        for folder in ["imap", "Maildir"] {
            let (old, new) = (format!("srv/kim/{folder}"), format!("mail/kim/{folder}"));
            std::fs::rename(server.join(&old), server.join(&new)).unwrap();
            std::os::unix::fs::symlink(format!("/{new}"), server.join(&old)).unwrap();
        }
        assert_eq!(staged(&run("apart", "whole")).1, files);
    }
}
