//! The address books and sender names of the old panel's webmail: what its server says of them, where they wait until
//! the mailboxes are here, and how they come into each one. A move keeps them in a root-only file beside the import;
//! a conversion reads them where they lie when the mailbox gets them; a cPanel mailbox has them in a file of its own in
//! the home. A plan holds only counts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::account_database::{
    WEBMAIL_CONTACTS, WEBMAIL_GROUPS, WEBMAIL_IDENTITIES, WEBMAIL_MEMBERS, WEBMAIL_NUMBERS,
};
use xpanel_lifecycle::{account_calendars, account_database, safe_path};

use self::cards::Field;
use super::{ReadResult, beside, is_domain, listed};
use crate::error::xpanel_err;
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::mail_calendar::{DEFAULT_CALENDAR, Session, plain_entry};
use crate::mail_contacts::{Book, parse_card};
use crate::mail_ops::{self, ResolvedMailbox};
use crate::state_store::{FileDesiredStateStore, atomic_write_root_only, read_json_if_exists};

mod cards;
mod horde;

/// The longest answer of the script that is read: 24 MiB of address books in hexadecimal, and the rest.
pub(crate) const MAX_ANSWER: usize = 64 << 20;
/// How many contacts one call brings into a mailbox, and how long it may take before the next call goes on.
const PAGE: usize = 100;
const PAGE_TIME: Duration = Duration::from_secs(10);
/// How many bytes of cPanel's calendar files one call reads before the next call goes on.
const PAGE_BYTES: usize = 8 << 20;
/// Where the numbers of the contacts of SnappyMail and of Horde begin, as `webmail.sh` has them: after those of a
/// mailbox's two webmail files on cPanel, or of the one other webmail elsewhere. Horde's are below 2^52, see
/// [`horde::number`].
const SNAPPYMAIL: u64 = 2 * WEBMAIL_NUMBERS;
const HORDE: u64 = 3 * WEBMAIL_NUMBERS;
/// Where the numbers of cPanel's calendar files begin.
const CALENDARS: u64 = 1 << 56;
/// The largest vCard that comes whole; of a larger one the name, the addresses and the groups come.
const CARD_BYTES: usize = 256 << 10;
/// The largest `roundcube.xml` of a DirectAdmin backup that is read.
const XML_BYTES: u64 = 24 << 20;
/// Where a DirectAdmin backup's address books wait in a plan until [`settle`] takes them out.
pub(super) const IN_PLAN: &str = "webmailData";

/// What the webmails of a server hold for one account.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Webmail {
    /// The webmails that could be asked.
    stores: BTreeSet<String>,
    users: Vec<User>,
    /// What was not read, with a detail that names no person.
    left: Vec<(String, String)>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct User {
    /// The webmail its contact numbers belong to.
    store: String,
    /// The mailbox, or the account's own login.
    login: String,
    contacts: u64,
    groups: u64,
    identities: u64,
    settings: bool,
    /// Whether its rows came, which they do not where they are more than a move takes along.
    whole: bool,
    cards: Vec<Card>,
    names: Vec<(u64, String)>,
    senders: Vec<Sender>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Card {
    id: u64,
    name: String,
    /// One or more, with commas between them.
    email: String,
    first: String,
    last: String,
    vcard: String,
    /// The vCard is larger than [`CARD_BYTES`] and was left out.
    large: bool,
    groups: Vec<u64>,
    /// What an import remembers it by, and the groups that only its vCard names.
    #[serde(skip)]
    key: String,
    #[serde(skip)]
    categories: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Sender {
    id: u64,
    standard: bool,
    name: String,
    organization: String,
    email: String,
    reply_to: String,
    bcc: String,
    html: bool,
    signature: String,
    /// What an import remembers it by.
    #[serde(skip)]
    key: String,
}

impl Webmail {
    /// Whether a webmail that can be asked did not give all this time. What the review names comes with a sync and with
    /// a page too, which have no review.
    fn failed(&self) -> bool {
        let mut left = self.left.iter().map(|(what, _)| what.as_str());
        left.any(|what| matches!(what, "answer" | "database"))
    }
}

/// The script that reads the webmail of a panel, for the account's `domains` or those the panel's records name.
pub(crate) fn script(domains: Option<&[String]>) -> String {
    let set = domains.map(|d| format!("domains='{}'\n", d.join(" ")));
    set.unwrap_or_default()
        + &include_str!("webmail.sh")
            .replace("@TRUSTED@", include_str!("../cpanel_fetch/trusted.sh"))
            .replace("@CYBERPANEL@", include_str!("webmail.py"))
            .replace("@SNAPPYMAIL@", include_str!("snappymail.py"))
}

/// The answer of [`script`]; None where it did not come to its end or a row is damaged.
pub(crate) fn parse(said: &str) -> Option<Webmail> {
    let text = |hexed: &str| {
        let bytes = hex::decode(hexed).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut out = Webmail::default();
    // Each webmail has numbers of its own.
    let mut store = "";
    let mut users: Vec<(&str, User)> = Vec::new();
    let mut members: BTreeMap<(&str, u64), Vec<u64>> = BTreeMap::new();
    let mut fields: BTreeMap<(usize, u64), Vec<Field>> = BTreeMap::new();
    if said.lines().next_back() != Some("read") {
        return None;
    }
    for line in said.lines() {
        let of = |users: &[(&str, User)], id: &str| {
            (users.iter()).position(|(known, user)| *known == id && user.store == store)
        };
        match line.split('\t').collect::<Vec<_>>()[..] {
            ["read"] => {}
            ["store", name] => {
                out.stores.insert(name.to_owned());
                store = name;
            }
            ["left", what, detail] => out.left.push((what.to_owned(), super::clip(detail, 200))),
            [
                "user",
                id,
                login,
                contacts,
                groups,
                identities,
                settings,
                whole,
            ] => users.push((
                id,
                User {
                    store: store.to_owned(),
                    login: text(login)?.trim().to_lowercase(),
                    contacts: contacts.parse().ok()?,
                    groups: groups.parse().ok()?,
                    identities: identities.parse().ok()?,
                    settings: settings == "1",
                    whole: whole == "1",
                    ..User::default()
                },
            )),
            ["group", user, id, name] => {
                let at = of(&users, user)?;
                users[at].1.names.push((id.parse().ok()?, text(name)?));
            }
            ["member", group, contact] => members
                .entry((store, contact.parse().ok()?))
                .or_default()
                .push(group.parse().ok()?),
            ["members", group, list] => {
                for contact in horde::members(&hex::decode(list).ok()?) {
                    let of = members.entry((store, contact)).or_default();
                    of.push(group.parse().ok()?);
                }
            }
            ["field", user, contact, name, kinds, value] => {
                let own = (of(&users, user)?, contact.parse().ok()?);
                fields.entry(own).or_default().push(Field {
                    name: name.to_owned(),
                    kinds: text(kinds)?,
                    value: text(value)?,
                });
            }
            ["contact", user, id, name, email, first, last, vcard, large] => {
                let at = of(&users, user)?;
                users[at].1.cards.push(Card {
                    id: id.parse().ok()?,
                    name: text(name)?,
                    email: text(email)?,
                    first: text(first)?,
                    last: text(last)?,
                    vcard: text(vcard)?,
                    large: large == "1",
                    ..Card::default()
                });
            }
            [
                "identity",
                user,
                id,
                standard,
                name,
                organization,
                email,
                reply_to,
                bcc,
                html,
                signature,
            ] => {
                let at = of(&users, user)?;
                users[at].1.senders.push(Sender {
                    id: id.parse().ok()?,
                    standard: standard == "1",
                    name: text(name)?,
                    organization: text(organization)?,
                    email: text(email)?,
                    reply_to: text(reply_to)?,
                    bcc: text(bcc)?,
                    html: html == "1",
                    signature: text(signature)?,
                    ..Sender::default()
                });
            }
            _ => return None,
        }
    }
    out.users = users.into_iter().map(|(_, user)| user).collect();
    for (at, user) in out.users.iter_mut().enumerate() {
        for card in &mut user.cards {
            card.groups = (members.remove(&(user.store.as_str(), card.id))).unwrap_or_default();
            if let Some(fields) = fields.remove(&(at, card.id)) {
                card.vcard = cards::vcard(&user.store, &fields);
            }
        }
    }
    Some(out)
}

/// [`parse`], where a server that did not answer to the end is named as one whose webmail was not read.
fn heard(said: Result<CommandResult>) -> Webmail {
    said.ok()
        .filter(|said| said.ok)
        .and_then(|said| parse(&said.stdout))
        .unwrap_or_else(|| Webmail {
            left: vec![("answer".to_owned(), String::new())],
            ..Webmail::default()
        })
}

/// Keeps what the source of import `id` `said` of its webmail for [`kept`]. What it could not say is named by the
/// review; the account comes without it.
pub(crate) fn keep(state_root: &Path, id: &str, said: Result<CommandResult>) -> Result<()> {
    beside::keep(state_root, id, beside::WEBMAIL, &json!(heard(said)))
}

/// The webmail that waits beside import `id`; None for one whose source was not asked.
fn kept(state_root: &Path, id: &str) -> Result<Option<Webmail>> {
    let unread = "the contacts of the old webmail could not be read here; fetch the account again to have them";
    let kept = beside::kept(state_root, id, beside::WEBMAIL, unread)?;
    kept.map(|v| {
        serde_json::from_value(v).map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, unread))
    })
    .transpose()
}

/// The `roundcube.xml` that DirectAdmin's own backup puts beside each mail domain: one tag a line, each value
/// urlencoded. It numbers nothing, so a contact goes by its place in all of them. Every domain's file lists the
/// account's own login again, which counts once.
pub(super) fn add_directadmin(out: &mut Webmail, xml: &str) {
    out.stores.insert("directadmin".to_owned());
    let sum = |out: &Webmail, of: fn(&User) -> u64| out.users.iter().map(of).sum::<u64>();
    let mut path: Vec<&str> = Vec::new();
    let (mut user, mut card, mut sender) = (User::default(), Card::default(), Sender::default());
    for line in xml.lines().map(str::trim) {
        let Some((tag, rest)) = line
            .strip_prefix('<')
            .and_then(|l| l.split_once('>'))
            .filter(|(tag, _)| !tag.is_empty())
        else {
            continue;
        };
        if let Some(closed) = tag.strip_prefix('/') {
            path.pop();
            match (closed, path.last()) {
                ("CONTACT", _) => {
                    card.id = 1 + user.cards.len() as u64 + sum(out, |u| u.contacts);
                    card.large = card.vcard.len() > CARD_BYTES;
                    if card.large {
                        card.vcard.clear();
                    }
                    user.cards.push(std::mem::take(&mut card));
                }
                ("INDENTITY", _) => {
                    sender.id = 1 + user.senders.len() as u64 + sum(out, |u| u.identities);
                    user.senders.push(std::mem::take(&mut sender));
                }
                ("EMAIL", Some(&"ROUNDCUBE")) => {
                    let mut done = std::mem::take(&mut user);
                    done.contacts = done.cards.len() as u64;
                    done.groups = done.names.len() as u64;
                    done.identities = done.senders.len() as u64;
                    done.whole = true;
                    "directadmin".clone_into(&mut done.store);
                    if !done.login.is_empty() && out.users.iter().all(|u| u.login != done.login) {
                        out.users.push(done);
                    }
                }
                _ => {}
            }
            continue;
        }
        let Some(raw) = rest.strip_suffix(&format!("</{tag}>")) else {
            path.push(tag);
            continue;
        };
        // `urlencode` writes a space as `+`, and form values are decoded by the same rule.
        let coded = format!("v={}", raw.replace('&', "%26").replace(';', "%3B"));
        let value = url::form_urlencoded::parse(coded.as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        match (path.last().copied().unwrap_or_default(), tag) {
            ("EMAIL", "USERNAME") => user.login = value.trim().to_lowercase(),
            ("EMAIL", "PREFERENCES") => user.settings = value.len() > 6,
            ("CONTACT", "NAME") => card.name = value,
            ("CONTACT", "EMAIL") => card.email = value,
            ("CONTACT", "FIRSTNAME") => card.first = value,
            ("CONTACT", "SURNAME") => card.last = value,
            ("CONTACT", "VCARD") => card.vcard = value,
            ("GROUP", "NAME") => {
                let known = user.names.iter().find(|(_, name)| *name == value);
                let id = known.map(|(id, _)| *id).unwrap_or_else(|| {
                    let id = 1 + user.names.len() as u64 + sum(out, |u| u.groups);
                    user.names.push((id, value));
                    id
                });
                card.groups.push(id);
            }
            ("INDENTITY", "STANDARD") => sender.standard = value == "1",
            ("INDENTITY", "NAME") => sender.name = value,
            ("INDENTITY", "ORGANIZATION") => sender.organization = value,
            ("INDENTITY", "EMAIL") => sender.email = value,
            ("INDENTITY", "REPLY-TO") => sender.reply_to = value,
            ("INDENTITY", "BCC") => sender.bcc = value,
            ("INDENTITY", "SIGNATURE") => sender.signature = value,
            ("INDENTITY", "HTML_SIGNATURE") => sender.html = value == "1",
            _ => {}
        }
    }
}

/// Reads one `roundcube.xml` of a backup into `out`, and gives its size.
pub(super) fn read_directadmin(out: &mut Webmail, body: &mut dyn std::io::Read) -> Result<usize> {
    let Some(xml) = super::read_capped(&mut &mut *body, XML_BYTES)? else {
        out.left.push(("size".to_owned(), String::new()));
        return Ok(0);
    };
    add_directadmin(out, &String::from_utf8_lossy(&xml));
    Ok(xml.len())
}

/// Puts what the webmail of import `id` holds into its plan as counts, and names what does not come. What the source
/// said is kept beside the import already; a DirectAdmin backup's own copy is kept here.
pub(super) fn settle(read: &mut ReadResult, state_root: &Path, id: &str) -> Result<()> {
    let packed = read
        .plan
        .as_object_mut()
        .and_then(|plan| plan.remove(IN_PLAN));
    // What the server itself said is newer than its backup, which holds Roundcube's alone, where it could say it.
    let found = match (kept(state_root, id)?, packed) {
        (Some(said), Some(_)) if said.stores.contains("roundcube") => Some(said),
        (said, Some(packed)) => {
            let mut all: Webmail = serde_json::from_value(packed).unwrap_or_default();
            if let Some(said) = said {
                all.stores.extend(said.stores);
                all.users.extend(said.users);
                let other = said.left.into_iter().filter(|(_, of)| of == "SnappyMail");
                all.left.extend(other);
            }
            beside::keep(state_root, id, beside::WEBMAIL, &json!(all))?;
            Some(all)
        }
        (said, None) => said,
    };
    name_calendars(read);
    if matches!(
        read.plan["format"].as_str(),
        Some("cpmove" | "backup" | "account")
    ) {
        name(read, &found.unwrap_or_default());
        read.plan["webmailFrom"] = from(read, "home");
    } else if let Some(found) = found {
        name(read, &found);
        read.plan["webmailFrom"] = from(read, "kept");
    } else if matches!(
        read.plan["format"].as_str(),
        Some("directadmin" | "hestia" | "plesk" | "cyberpanel")
    ) && !mail_domains(&read.plan).is_empty()
    {
        read.note(
            "review",
            "webmail-contacts-not-imported",
            "a backup file does not hold the contacts of the old webmail; fetch the account from the server itself to bring them, or each user exports them there and imports them here",
        );
    }
    Ok(())
}

/// Where the webmail data of a plan's mailboxes are, for [`carry`].
fn from(read: &ReadResult, kind: &str) -> Value {
    json!({ "kind": kind, "login": read.plan["sourceUsername"], "inbox": main_inbox(&read.plan) })
}

fn main_inbox(plan: &Value) -> Option<&str> {
    let boxes = plan["mailboxes"].as_array()?;
    boxes.iter().find(|m| m["mainInbox"] == true)?["address"].as_str()
}

/// Puts the count of a server that is converted where it stands into the plan. The rows themselves are read when each
/// mailbox gets them: until the server stops, its users go on writing them.
pub(super) fn settle_live(read: &mut ReadResult, panel: &str, account: &str, said: &str) {
    name_calendars(read);
    name(
        read,
        &heard(Ok(CommandResult {
            ok: true,
            code: 0,
            stdout: said.to_owned(),
            stderr: String::new(),
        })),
    );
    // cPanel keeps a mailbox's own in the home, which stays.
    let mut place = from(read, if panel == "cpanel" { "home" } else { "server" });
    place["panel"] = json!(panel);
    place["account"] = json!(account);
    place["domains"] = json!(mail_domains(&read.plan));
    read.plan["webmailFrom"] = place;
}

/// The domains of the plan's mailboxes.
pub(super) fn mail_domains(plan: &Value) -> Vec<String> {
    let addresses = plan["mailboxes"].as_array().into_iter().flatten();
    let domains: BTreeSet<String> = addresses
        .filter_map(|m| Some(m["address"].as_str()?.rsplit_once('@')?.1.to_owned()))
        .filter(|d| is_domain(d))
        .collect();
    domains.into_iter().collect()
}

/// Leaves in the plan what does not come from cPanel's calendar server, and names it: the users who have no mailbox,
/// the files attached to entries, and who shares a calendar with whom.
fn name_calendars(read: &mut ReadResult) {
    let boxes = read.plan["mailboxes"].as_array().into_iter().flatten();
    let mut logins: Vec<String> = (boxes.filter_map(|m| m["address"].as_str()))
        .map(str::to_ascii_lowercase)
        .collect();
    if main_inbox(&read.plan).is_some() {
        logins.extend(
            read.plan["sourceUsername"]
                .as_str()
                .map(str::to_ascii_lowercase),
        );
    }
    let Some(held) = read.plan["webmailCalendars"].as_array_mut() else {
        return;
    };
    held.retain(|c| {
        !(c["user"].as_str()).is_some_and(|u| logins.contains(&u.to_ascii_lowercase()))
    });
    let held = held.clone();
    let users: Vec<String> = (held.iter())
        .filter_map(|c| Some(format!("{} ({})", c["user"].as_str()?, c["entries"])))
        .collect();
    let left = |what: &str| held.iter().find(|c| c["left"] == what);
    let mut notes = Vec::new();
    if !users.is_empty() {
        notes.push(format!(
            "users of the old panel's calendar server who have no mailbox here, with the number of their entries: {}; their files stay in the home",
            listed(&users, ", ", 1000)
        ));
    }
    if let Some(files) = left("attachments") {
        notes.push(format!(
            "files attached to entries of the old panel's calendar server: {}; the entries come without them, and the files stay in the home",
            files["entries"]
        ));
    }
    if left("shares").is_some() {
        notes.push("the calendars that users of the old server share with each other are not shared here; each owner shares them again".to_owned());
    }
    for note in notes {
        read.note("review", "webmail-calendars-not-imported", note);
    }
}

/// The counts of `found` in the plan, and a notice for each thing that stays on the old server.
fn name(read: &mut ReadResult, found: &Webmail) {
    let inbox = main_inbox(&read.plan).map(str::to_owned);
    let own: BTreeSet<String> = read.plan["mailboxes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["address"].as_str().map(str::to_ascii_lowercase))
        .collect();
    let mut boxes: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    let (mut over, mut gone, mut settings) = (Vec::new(), 0u64, 0u64);
    for user in &found.users {
        let mailbox = if user.login.contains('@') {
            Some(&user.login)
        } else {
            inbox.as_ref()
        };
        let Some(mailbox) = mailbox.filter(|m| own.contains(*m)) else {
            gone += u64::from(user.contacts > 0);
            continue;
        };
        settings += u64::from(user.settings);
        if !user.whole {
            over.push(format!("{mailbox} ({})", user.contacts));
            continue;
        }
        let counts = boxes.entry(mailbox.clone()).or_default();
        for (sum, n) in counts
            .iter_mut()
            .zip([user.contacts, user.groups, user.identities])
        {
            *sum += n;
        }
    }
    read.plan["webmail"] = boxes
        .iter()
        .filter(|(_, counts)| counts.iter().any(|n| *n > 0))
        .map(|(mailbox, [contacts, groups, identities])| {
            json!({ "mailbox": mailbox, "contacts": contacts, "groups": groups, "identities": identities })
        })
        .collect();
    if !over.is_empty() {
        read.note(
            "review",
            "webmail-contacts-not-imported",
            format!(
                "the contacts of these mailboxes are more than a move takes along and stay in the old webmail; each user exports them there and imports them here: {}",
                listed(&over, ", ", 1000)
            ),
        );
    }
    if gone > 0 {
        read.note(
            "review",
            "webmail-contacts-not-imported",
            format!("address books of the old webmail without a mailbox in the account stay there: {gone}"),
        );
    }
    for (what, detail) in &found.left {
        let message = match what.as_str() {
            "webmail" => format!(
                "the contacts that mailboxes keep in {detail} are not carried; each user exports them there and imports them here"
            ),
            "settings" => format!(
                "the settings of the old webmail in {detail} are not there, not plain or open to more users than its own, so its contacts are not carried; each user exports them there and imports them here"
            ),
            "remote" => format!(
                "the old webmail keeps its contacts on another database server ({detail}), which is not asked; each user exports them there and imports them here"
            ),
            "database" => format!(
                "the database {detail} of the old webmail did not give all its contacts; compare the address books after the import"
            ),
            "collected" => format!(
                "the addresses that the old webmail gathered by itself are no contacts of its users and are not carried; users with such addresses: {detail}"
            ),
            "others" => format!(
                "address books of the old webmail that belong to users of another mail server stay there: {detail}"
            ),
            "horde" => {
                read.note(
                    "review",
                    "webmail-calendars-not-imported",
                    format!(
                        "calendars, tasks and notes of Horde are not carried; each user exports them there and imports them here; users who have some: {detail}"
                    ),
                );
                continue;
            }
            "size" => "the contacts of the old webmail in the backup are more than an import reads; each user exports them there and imports them here".to_owned(),
            _ => "the old server did not say what its webmail holds, so its contacts are not carried; fetch the account again to have them".to_owned(),
        };
        read.note("review", "webmail-contacts-not-imported", message);
    }
    if settings > 0 {
        read.note(
            "review",
            "webmail-settings-not-carried",
            format!("users who changed settings of the old webmail: {settings}; this webmail keeps its own, and each user sets them once"),
        );
    }
}

// ---- into the mailboxes ------------------------------------------------------------------------

/// Where a mailbox's webmail data are, as the plan's `webmailFrom` has it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum Place {
    /// In the file beside the import.
    Kept,
    /// In a file of its own in the home, as cPanel keeps it.
    Home,
    /// Where the old panel keeps them on this server.
    Server {
        panel: String,
        account: String,
        domains: Vec<String>,
    },
}

/// A request about the webmail of an import, checked.
struct Asked {
    from: Place,
    import: String,
    /// The account's login at the source, and the mailbox here that its own inbox became.
    login: Option<String>,
    inbox: Option<String>,
}

impl Asked {
    fn parse(payload: &Value) -> Result<Self> {
        let body = &payload["body"];
        let refused = || xpanel_err(ErrorCode::Validation, "invalid place of the webmail data");
        let from: Place = serde_json::from_value(body["from"].clone()).map_err(|_| refused())?;
        let word = |v: &Value| v.as_str().map(str::to_ascii_lowercase);
        let import = body["import"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == **id))
            .ok_or_else(refused)?;
        let plain = |name: &str| {
            !name.is_empty()
                && name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if let Place::Server {
            panel,
            account,
            domains,
        } = &from
            && !(plain(panel) && plain(account) && domains.iter().all(|d| is_domain(d)))
        {
            return Err(refused());
        }
        let login = word(&body["from"]["login"]);
        if login.as_ref().is_some_and(|l| !plain(l)) {
            return Err(refused());
        }
        Ok(Self {
            from,
            import: import.to_owned(),
            login,
            inbox: word(&body["from"]["inbox"]),
        })
    }

    /// The names under which the webmail knows `mailbox`: its address, and the account's login for its own inbox.
    fn logins(&self, mailbox: &str) -> Vec<String> {
        let own = self
            .login
            .clone()
            .filter(|_| self.inbox.as_deref() == Some(mailbox));
        std::iter::once(mailbox.to_owned()).chain(own).collect()
    }

    /// Asks this server's own webmail: `count`, or `page` for one login.
    async fn ask(&self, part: &[&str]) -> Webmail {
        let Place::Server {
            panel,
            account,
            domains,
        } = &self.from
        else {
            return Webmail::default();
        };
        let words = ["/bin/bash", "-s", "--", "webmail", panel, account];
        let argv: Vec<String> = words.iter().chain(part).map(|w| (*w).to_owned()).collect();
        let executor = LinuxHostExecutor::with_limits(25_000, MAX_ANSWER);
        heard(
            executor
                .run_command_input(&argv, None, Some(script(Some(domains)).as_bytes()))
                .await,
        )
    }
}

/// `webmail.carry.list`: the mailboxes of the account that the old webmail holds something for, with how much, and
/// whether it did not give all (`short`).
pub(crate) async fn list(store: &FileDesiredStateStore, payload: &Value) -> Result<Value> {
    let asked = Asked::parse(payload)?;
    let account = payload["accountId"].as_str().unwrap_or_default();
    let mailboxes: Vec<String> = store
        .read_snapshot()?
        .service_users
        .iter()
        .filter(|u| u.account_id == account && u.services.email)
        .map(|u| u.login.to_ascii_lowercase())
        .collect();
    let (mut out, mut short) = (Vec::new(), false);
    if matches!(asked.from, Place::Home) {
        for mailbox in mailboxes {
            let ctx = mail_ops::resolve_mailbox_context(store, payload, None, Some(&mailbox))?;
            let there = |path: &PathBuf| {
                safe_path::entry(path, false).is_ok_and(|(_, at)| at.symlink_metadata().is_ok())
            };
            let mut files = files_of(&ctx, &asked);
            files.push(Path::new(&ctx.account.account.home).join(horde::FILE));
            if files.iter().any(there) || has_calendars(&ctx, &asked)? {
                out.push(json!({ "mailbox": mailbox }));
            }
        }
    } else {
        let found = match asked.from {
            Place::Kept => kept(store.root_dir(), &asked.import)?.unwrap_or_default(),
            _ => asked.ask(&["count"]).await,
        };
        short = found.failed() || found.users.iter().any(|u| !u.whole);
        for mailbox in mailboxes {
            let logins = asked.logins(&mailbox);
            let users: Vec<&User> = found
                .users
                .iter()
                .filter(|u| u.whole && logins.contains(&u.login))
                .collect();
            let sum = |of: fn(&User) -> u64| users.iter().map(|u| of(u)).sum::<u64>();
            let contacts = sum(|u| u.contacts);
            if contacts + sum(|u| u.groups) + sum(|u| u.identities) > 0 {
                out.push(json!({ "mailbox": mailbox, "contacts": contacts }));
            }
        }
    }
    Ok(json!({ "mailboxes": out, "short": short }))
}

/// The webmail files that cPanel keeps for a mailbox below the account's home.
fn files_of(ctx: &ResolvedMailbox, asked: &Asked) -> Vec<PathBuf> {
    let etc = Path::new(&ctx.account.account.home).join("etc");
    let own = asked
        .login
        .as_ref()
        .filter(|_| asked.inbox.as_deref() == Some(ctx.email.as_str()))
        .map(|login| etc.join(format!("{login}.rcube.db")));
    let file = format!("{}.rcube.db", ctx.local_part);
    std::iter::once(etc.join(&ctx.domain).join(file))
        .chain(own)
        .collect()
}

/// Whether cPanel's calendar server keeps something for a mailbox, or a file that cannot be read.
fn has_calendars(ctx: &ResolvedMailbox, asked: &Asked) -> Result<bool> {
    let home = Path::new(&ctx.account.account.home);
    let (files, unread) =
        account_calendars::sources(home, &asked.logins(&ctx.email)).map_err(|_| unread())?;
    Ok(!files.is_empty() || unread > 0)
}

/// The next contacts of a mailbox after `after`, with its groups and, on the first page, its identities; or the next of
/// its calendar entries, which follow the contacts.
#[derive(Default)]
struct Page {
    cards: Vec<Card>,
    names: Vec<(u64, String, String)>,
    senders: Vec<Sender>,
    entries: Vec<Entry>,
    /// The last number of the page, while more follow.
    next: Option<u64>,
    /// With the first page of a mailbox that keeps its contacts in files of its own: how many they hold, and how many of
    /// the files cannot be read through a fault of their own.
    held: Option<u64>,
    unread: u64,
    /// The same of its calendars and address books in cPanel's calendar server.
    entries_held: Option<u64>,
    entries_unread: u64,
}

/// An entry of a calendar at the source.
struct Entry {
    id: u64,
    key: String,
    /// The calendar it comes from, and what it is called there; None for the one that every mailbox has.
    calendar: Option<(String, account_calendars::Description)>,
    entry: account_calendars::Entry,
}

impl Page {
    fn of(found: Webmail, logins: &[String], after: u64) -> Self {
        let mut page = Self::default();
        for user in found.users {
            if user.whole && logins.contains(&user.login) {
                let first = match user.store.as_str() {
                    "snappymail" => SNAPPYMAIL,
                    "horde" => HORDE,
                    _ => 0,
                };
                let key = |id: u64| format!("{}:{id}", user.store);
                let cards = user.cards.into_iter();
                page.cards.extend(cards.map(|c| Card {
                    key: key(c.id),
                    id: first + c.id,
                    groups: c.groups.iter().map(|id| first + id).collect(),
                    ..c
                }));
                let names = user.names.into_iter();
                page.names
                    .extend(names.map(|(id, name)| (first + id, key(id), name)));
                let senders = user.senders.into_iter();
                page.senders.extend(senders.map(|s| Sender {
                    key: key(s.id),
                    ..s
                }));
            }
        }
        page.cut(after);
        page
    }

    /// At most [`PAGE`] contacts after `after`, and the default identity first.
    fn cut(&mut self, after: u64) {
        self.senders.sort_by_key(|s| !s.standard);
        self.cards.retain(|c| c.id > after);
        self.cards.sort_by_key(|c| c.id);
        let more = self.cards.len() > PAGE;
        self.cards.truncate(PAGE);
        self.next = self.cards.last().filter(|_| more).map(|c| c.id);
        if after > 0 {
            self.senders.clear();
        }
    }
}

async fn page(state_root: &Path, ctx: &ResolvedMailbox, asked: &Asked, after: u64) -> Result<Page> {
    let logins = asked.logins(&ctx.email);
    match &asked.from {
        Place::Kept => {
            let found = kept(state_root, &asked.import)?.unwrap_or_default();
            Ok(Page::of(found, &logins, after))
        }
        Place::Server { .. } => {
            let (mut all, start, most) = (
                Webmail::default(),
                after.to_string(),
                (PAGE + 1).to_string(),
            );
            for login in &logins {
                let found = asked.ask(&["page", login, &start, &most]).await;
                if found.failed() {
                    return Err(unread());
                }
                all.users.extend(found.users);
            }
            Ok(Page::of(all, &logins, after))
        }
        Place::Home if after >= CALENDARS => {
            let home = PathBuf::from(&ctx.account.account.home);
            let uid = ctx.account.account.uid;
            crate::job_progress::blocking(move || calendar_page(&home, &logins, uid, after))
                .await
                .map_err(|_| unread())?
                .map_err(|_| unread())
        }
        Place::Home => {
            let (files, private) = (files_of(ctx, asked), ctx.state_dir.clone());
            let login = ctx.email.clone();
            let (home, uid) = (
                PathBuf::from(&ctx.account.account.home),
                ctx.account.account.uid,
            );
            crate::job_progress::blocking(move || {
                let mut all = Webmail::default();
                // A mailbox has one file; the account's own inbox may have a second one, under its login. Its numbers
                // are its own, so they go on after those of the first.
                let mut damaged = 0;
                for (at, file) in files.iter().enumerate() {
                    let base = at as u64 * WEBMAIL_NUMBERS;
                    let start = after.saturating_sub(base).min(WEBMAIL_NUMBERS);
                    let mut user = match read_file(&home, file, uid, &private, start) {
                        Ok(user) => user,
                        Err(e) if e.kind() == ErrorKind::NotFound => continue,
                        Err(e) if e.kind() == ErrorKind::InvalidData => {
                            damaged += 1;
                            continue;
                        }
                        Err(_) => return Err(unread()),
                    };
                    user.login.clone_from(&login);
                    "roundcube".clone_into(&mut user.store);
                    for id in (user.cards.iter_mut())
                        .flat_map(|c| std::iter::once(&mut c.id).chain(&mut c.groups))
                        .chain(user.names.iter_mut().map(|(id, _)| id))
                        .chain(user.senders.iter_mut().map(|s| &mut s.id))
                    {
                        *id += base;
                    }
                    all.users.push(user);
                }
                match horde::read(&home, uid, &private, &logins) {
                    Ok(user) => all.users.push(user),
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) if e.kind() == ErrorKind::InvalidData => damaged += 1,
                    Err(_) => return Err(unread()),
                }
                let held = all.users.iter().map(|u| u.contacts).sum();
                let mut page = Page::of(all, &[login], after);
                if after == 0 {
                    (page.held, page.unread) = (Some(held), damaged);
                }
                Ok(page)
            })
            .await
            .map_err(|_| unread())?
        }
    }
}

/// The next vCards or calendar entries that cPanel's calendar server keeps for the webmail `users` of one mailbox. The
/// number of one is that of its file, counted from [`CALENDARS`].
fn calendar_page(home: &Path, users: &[String], uid: u32, after: u64) -> std::io::Result<Page> {
    let (files, _) = account_calendars::sources(home, users)?;
    let from = (after - CALENDARS) as usize;
    let mut page = Page::default();
    if from == 0 {
        let held = account_calendars::count(home, users, uid)?;
        (page.held, page.entries_held) = (Some(held.cards), Some(held.entries));
        page.entries_unread = held.unread;
    }
    let mut said = BTreeMap::new();
    for user in users {
        said.insert(user, account_calendars::descriptions(home, user, uid)?);
    }
    let described = |f: &account_calendars::Source| {
        let own = said[&f.user]
            .get(&f.collection)
            .cloned()
            .unwrap_or_default();
        let name = Some(own.name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| f.collection.clone());
        account_calendars::Description { name, ..own }
    };
    // The number of an entry in its file sets it apart from the others there.
    let key = |f: &account_calendars::Source, n: usize| match n {
        0 => format!("caldav:{}", f.key()),
        n => format!("caldav:{}#{n}", f.key()),
    };

    // The groups of the contacts still to come: a vCard that lists others, and each address book beside the default one.
    let books = files.iter().take_while(|f| !f.calendar).count();
    let mut members: BTreeMap<(&str, &str, String), Vec<u64>> = BTreeMap::new();
    let mut shelves: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for (at, file) in files[..books].iter().enumerate().filter(|_| from < books) {
        let place = (file.user.as_str(), file.collection.as_str());
        let text = file.read(home, uid)?.unwrap_or_default();
        for (n, card) in account_calendars::split_vcards(&text)
            .into_iter()
            .enumerate()
        {
            let Some(uids) = account_calendars::group_members(&card) else {
                continue;
            };
            let id = page.names.len() as u64;
            let name = parse_card(&card, "").unwrap_or_default();
            let name = name["fullName"].as_str().unwrap_or_default().to_owned();
            page.names.push((id, key(file, n), name));
            for uid in uids {
                members.entry((place.0, place.1, uid)).or_default().push(id);
            }
        }
        if !file.is_default() && at >= from && !shelves.contains_key(&place) {
            let id = page.names.len() as u64;
            shelves.insert(place, id);
            let key = format!("caldav:{}/{}", file.user, file.collection);
            page.names.push((id, key, described(file).name));
        }
    }

    let mut bytes = 0;
    for (at, file) in files.iter().enumerate().skip(from) {
        if page.cards.len() + page.entries.len() >= PAGE || bytes > PAGE_BYTES {
            page.next = Some(CALENDARS + at as u64);
            break;
        }
        let id = CALENDARS + at as u64 + 1;
        // What cannot be read is told with the count.
        let text = file.read(home, uid)?.unwrap_or_default();
        bytes += text.len();
        if file.calendar {
            let calendar = (!file.is_default()).then(|| {
                (
                    format!("{}/{}", file.user, file.collection),
                    described(file),
                )
            });
            let own = id_of("caldav", &file.key());
            let all = account_calendars::entries(&text, &own).unwrap_or_default();
            for (n, entry) in all.into_iter().enumerate().filter(|(_, e)| e.timed) {
                let (key, calendar) = (key(file, n), calendar.clone());
                page.entries.push(Entry {
                    id,
                    key,
                    calendar,
                    entry,
                });
            }
            continue;
        }
        let place = (file.user.as_str(), file.collection.as_str());
        for (n, vcard) in account_calendars::split_vcards(&text)
            .into_iter()
            .enumerate()
        {
            if account_calendars::group_members(&vcard).is_some() {
                continue;
            }
            let own = account_calendars::unfold(&vcard);
            let own = own.iter().filter_map(|l| account_calendars::split_line(l));
            let own = own
                .filter(|(name, _, _)| name == "UID")
                .map(|(_, _, v)| account_calendars::plain_uid(v));
            let mut groups: Vec<u64> = shelves.get(&place).copied().into_iter().collect();
            for uid in own {
                groups.extend(members.get(&(place.0, place.1, uid)).into_iter().flatten());
            }
            let said = parse_card(&vcard, "").unwrap_or_default();
            let words = said["groups"].as_array().into_iter().flatten();
            page.cards.push(Card {
                id,
                key: key(file, n),
                groups,
                categories: words.filter_map(|w| Some(w.as_str()?.to_owned())).collect(),
                vcard,
                ..Card::default()
            });
        }
    }
    Ok(page)
}

fn unread() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        "the old webmail did not give this mailbox's contacts",
    )
}

/// The next contacts of a cPanel mailbox's webmail file, read from a private copy in `private`, and how many it holds.
/// The kind of an error says whose fault it is, as [`account_database::open`] has it.
fn read_file(
    home: &Path,
    file: &Path,
    uid: u32,
    private: &Path,
    after: u64,
) -> std::io::Result<User> {
    let below = file.strip_prefix(home).map_err(std::io::Error::other)?;
    let db = account_database::open(home, below, uid, private, PAGE_TIME)?;
    let contacts = account_database::webmail_contacts(&db)?;
    let user = rows_of(&db, after).map_err(account_database::fault)?;
    Ok(User { contacts, ..user })
}

fn rows_of(db: &rusqlite::Connection, after: u64) -> rusqlite::Result<User> {
    let mut user = User {
        whole: true,
        ..User::default()
    };
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    let text = |r: &rusqlite::Row<'_>, at: usize| -> rusqlite::Result<String> {
        Ok(match r.get_ref(at)? {
            rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                String::from_utf8_lossy(t).into_owned()
            }
            rusqlite::types::ValueRef::Integer(n) => n.to_string(),
            _ => String::new(),
        })
    };
    let number = |r: &rusqlite::Row<'_>, at: usize| -> rusqlite::Result<u64> {
        let n = r.get_ref(at)?.as_i64().unwrap_or_default();
        Ok(u64::try_from(n).unwrap_or_default() % WEBMAIL_NUMBERS)
    };
    let mut asked = db.prepare(WEBMAIL_CONTACTS)?;
    let mut rows = asked.query((CARD_BYTES as i64, after, PAGE as i64 + 1))?;
    while let Some(r) = rows.next()? {
        user.cards.push(Card {
            id: number(r, 0)?,
            name: text(r, 1)?,
            email: text(r, 2)?,
            first: text(r, 3)?,
            last: text(r, 4)?,
            vcard: text(r, 5)?,
            large: r.get::<_, Option<bool>>(6)?.unwrap_or(false),
            ..Card::default()
        });
    }
    let mut asked = db.prepare(WEBMAIL_GROUPS)?;
    let mut rows = asked.query(())?;
    while let Some(r) = rows.next()? {
        user.names.push((number(r, 0)?, text(r, 1)?));
    }
    if let (Some(first), Some(last)) = (user.cards.first(), user.cards.last()) {
        let mut asked = db.prepare(WEBMAIL_MEMBERS)?;
        let mut rows = asked.query((first.id as i64, last.id as i64, 100_000))?;
        while let Some(r) = rows.next()? {
            let (contact, group) = (number(r, 0)?, number(r, 1)?);
            if let Ok(at) = user.cards.binary_search_by_key(&contact, |c| c.id) {
                user.cards[at].groups.push(group);
            }
        }
    }
    if after == 0 {
        let mut asked = db.prepare(WEBMAIL_IDENTITIES)?;
        let mut rows = asked.query(())?;
        while let Some(r) = rows.next()? {
            user.senders.push(Sender {
                id: number(r, 0)?,
                standard: number(r, 1)? == 1,
                name: text(r, 2)?,
                organization: text(r, 3)?,
                email: text(r, 4)?,
                reply_to: text(r, 5)?,
                bcc: text(r, 6)?,
                html: number(r, 7)? == 1,
                signature: text(r, 8)?,
                ..Sender::default()
            });
        }
    }
    Ok(user)
}

/// What an import brought into a mailbox before, by the numbers the old webmail gave it: a repeat adds nothing twice, and
/// what its user changed or deleted here stays so.
#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    /// The mailbox itself: one made again under the same address starts anew.
    principal: String,
    contacts: BTreeSet<String>,
    groups: BTreeSet<String>,
    identities: BTreeSet<String>,
    /// Calendar entries and calendars, by the names that cPanel's calendar server gave them.
    #[serde(default)]
    entries: BTreeSet<String>,
    #[serde(default)]
    calendars: BTreeSet<String>,
}

impl Ledger {
    fn path(ctx: &ResolvedMailbox) -> PathBuf {
        ctx.state_dir.join("webmail-carried.json")
    }

    fn open(ctx: &ResolvedMailbox, principal: &str) -> Result<Self> {
        let saved: Option<Self> = read_json_if_exists(&Self::path(ctx))?;
        Ok(saved
            .filter(|l| l.principal == principal)
            .unwrap_or_else(|| Self {
                principal: principal.to_owned(),
                ..Self::default()
            }))
    }

    fn save(&self, ctx: &ResolvedMailbox) -> Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|e| super::io_err(e.into()))?;
        atomic_write_root_only(&Self::path(ctx), &bytes)
    }
}

/// The id of a carried contact: the same for the same contact of the same mailbox, so a run that ended between the
/// contact and the ledger finds it again.
fn id_of(principal: &str, key: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(format!("webmail/{principal}/{key}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// `text` on one line of at most `max` characters.
fn line(text: &str, max: usize) -> String {
    let words = text.replace(|c: char| c.is_control(), " ");
    super::clip(words.trim(), max)
}

/// The contact of `card` as the address book takes it, with the vCard it comes from, and whether that is all of it.
fn contact(card: &Card, mailbox: &str, groups: &[String]) -> Result<(Value, bool)> {
    let written = |text: &str| crate::mail_calendar::encode_text(text);
    let read = Some(card.vcard.replace('\0', ""))
        .and_then(|v| account_calendars::split_vcards(&v).into_iter().next())
        .and_then(|v| parse_card(&v, ""));
    let whole = !card.large && (read.is_some() || card.vcard.trim().is_empty());
    let (vcard, parsed) = match read {
        Some(parsed) => (
            parsed["vcard"].as_str().unwrap_or_default().to_owned(),
            parsed,
        ),
        None => {
            let mut lines = vec!["BEGIN:VCARD".to_owned()];
            lines.push(format!("FN:{}", written(&card.name)));
            if !card.first.is_empty() || !card.last.is_empty() {
                lines.push(format!(
                    "N:{};{};;;",
                    written(&card.last),
                    written(&card.first)
                ));
            }
            let addresses = card
                .email
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty());
            lines.extend(addresses.map(|a| format!("EMAIL;TYPE=INTERNET:{}", written(a))));
            lines.push("END:VCARD\r\n".to_owned());
            let vcard = lines.join("\r\n");
            let parsed = parse_card(&vcard, "").unwrap_or_default();
            (vcard, parsed)
        }
    };
    let of = |key: &str| parsed[key].as_str().unwrap_or_default().to_owned();
    let both = format!("{} {}", card.first, card.last);
    let first = |words: &[String]| words.iter().find(|w| !w.trim().is_empty()).cloned();
    let email = first(&[
        of("email"),
        card.email.split(',').next().unwrap_or_default().to_owned(),
    ])
    .unwrap_or_default();
    let full = [
        of("fullName"),
        card.name.clone(),
        both,
        email.clone(),
        of("phone"),
        of("organization"),
    ];
    let mut entry = mail_ops::contact_entry(
        mailbox,
        &json!({
            // A contact says who it is: one that holds only a note is listed under this.
            "fullName": line(&first(&full).unwrap_or_else(|| "?".to_owned()), 256),
            "email": line(&email, 254),
            "phone": line(&of("phone"), 64),
            "organization": line(&of("organization"), 256),
            "title": line(&of("title"), 256),
            "groups": groups,
        }),
    )?;
    entry["vcard"] = json!(vcard);
    Ok((entry, whole))
}

/// `webmail.carry`: brings the next contacts of one mailbox from the old webmail into its address book here and, with the
/// first of them, its groups and identities; then what cPanel's calendar server keeps for it. The answer holds counts
/// only, and `next` while more follow.
pub(crate) async fn carry(store: &FileDesiredStateStore, payload: &Value) -> Result<Value> {
    let ctx = mail_ops::resolve_mailbox_context(store, payload, None, None)?;
    let asked = Asked::parse(payload)?;
    let after = payload["body"]["after"].as_u64().unwrap_or(0);
    let session = crate::mail_calendar::mailbox_session(store, &ctx)?;
    Ok(json!(
        bring(store.root_dir(), &ctx, session, &asked, after).await?
    ))
}

async fn bring(
    state_root: &Path,
    ctx: &ResolvedMailbox,
    session: Session,
    asked: &Asked,
    after: u64,
) -> Result<Done> {
    std::fs::create_dir_all(&ctx.state_dir).map_err(super::io_err)?;
    let page = page(state_root, ctx, asked, after).await?;
    let mut ledger = Ledger::open(ctx, &session.principal)?;
    let mut done = Done {
        held: page.held,
        unread: page.unread,
        entries_held: page.entries_held,
        entries_unread: page.entries_unread,
        next: page.next,
        ..Done::default()
    };
    let started = Instant::now();
    let mut ended = into_book(&mut done, &mut ledger, &page, ctx, &session, started).await;
    if ended.is_ok() {
        senders(&mut done, &mut ledger, &page, ctx);
    }
    // One that was cut goes on with its own next contact.
    if ended.is_ok() && done.next == page.next {
        ended = into_calendars(&mut done, &mut ledger, &page, &session, started).await;
    }
    // What came is remembered, also where the rest of it did not.
    ledger.save(ctx)?;
    ended?;
    if done.next.is_none()
        && after < CALENDARS
        && matches!(asked.from, Place::Home)
        && has_calendars(ctx, asked)?
    {
        done.next = Some(CALENDARS);
    }
    Ok(done)
}

/// Brings the calendar entries of `page` into the mailbox's calendars. Every mailbox has the default one, and another
/// one is made with its first entry.
async fn into_calendars(
    done: &mut Done,
    ledger: &mut Ledger,
    page: &Page,
    session: &Session,
    started: Instant,
) -> Result<()> {
    for (
        at,
        Entry {
            id,
            key,
            calendar,
            entry,
        },
    ) in page.entries.iter().enumerate()
    {
        if ledger.entries.contains(key) {
            done.entries_before += 1;
        } else {
            let to = match calendar {
                Some((from, _)) => id_of(&session.principal, &format!("caldav:{from}")),
                None => DEFAULT_CALENDAR.to_owned(),
            };
            // One that came before and is not here any more was deleted here.
            if let Some((from, said)) = calendar
                && !ledger.calendars.contains(from)
            {
                let takes: &[&str] = if said.tasks {
                    &["VTODO"]
                } else {
                    &["VEVENT", "VTODO", "VJOURNAL"]
                };
                let (name, color) = (line(&said.name, 128), said.color.as_deref());
                session.ensure_calendar(&to, &name, color, takes).await?;
                ledger.calendars.insert(from.clone());
            }
            let own = id_of(&session.principal, key);
            let item = format!("{own}.ics");
            let mut put = session.put_item(&to, &item, entry.text.clone(), None).await;
            // An entry that the store does not take whole comes with what the panel shows of it.
            if let Err(refused) = &put
                && refused.detail.get("status").and_then(Value::as_u64) == Some(400)
                && let Some(plain) = plain_entry(entry, &own)
            {
                put = session.put_item(&to, &item, plain, None).await;
                done.entries_plain += u64::from(put.is_ok());
            }
            match put {
                Ok(()) => done.entries += 1,
                Err(refused) => match refused.detail.get("status").and_then(Value::as_u64) {
                    // The one with this name is there: it came with a run that ended before it was remembered.
                    None if refused.detail.get("reason") == Some(&json!("dav_item_changed")) => {
                        done.entries += 1;
                    }
                    // The calendar has its UID, from the source or from a device that synced it here.
                    Some(409) => done.entries_before += 1,
                    _ => return Err(refused),
                },
            }
            ledger.entries.insert(key.clone());
        }
        let last = page.entries.get(at + 1).is_none_or(|next| next.id != *id);
        if started.elapsed() > PAGE_TIME && last && at + 1 < page.entries.len() {
            done.next = Some(*id);
            break;
        }
    }
    Ok(())
}

/// What one call of [`carry`] did.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Done {
    /// Contacts that came now, and those that an earlier run brought.
    contacts: u64,
    before: u64,
    /// As the first [`Page`] has them.
    #[serde(skip_serializing_if = "Option::is_none")]
    held: Option<u64>,
    unread: u64,
    /// Contacts whose vCard was too large or damaged: their name, addresses and groups came.
    plain: u64,
    /// Groups that found no place, or lost a part of their name.
    groups_left: u64,
    groups_changed: u64,
    identities: u64,
    /// Identities of another address, those that were not saved, and the parts of others that have no place here.
    identities_other: u64,
    identities_left: u64,
    identity_parts: u64,
    /// Calendar entries that came now, those that were here, how many the source holds, and those that came without the
    /// parts the store refuses; and the files of cPanel's calendar server that cannot be read.
    entries: u64,
    entries_before: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries_held: Option<u64>,
    entries_plain: u64,
    entries_unread: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<u64>,
}

/// A group's name as the address book takes one; None where nothing is left of it.
fn group_name(name: &str) -> Option<String> {
    let safe: String = name
        .chars()
        .filter(|c| !mail_ops::is_forbidden_group_char(*c))
        .collect();
    let cut = super::clip(safe.trim(), 64);
    mail_ops::normalize_contact_group_name(&cut).ok()
}

async fn into_book(
    done: &mut Done,
    ledger: &mut Ledger,
    page: &Page,
    ctx: &ResolvedMailbox,
    session: &Session,
    started: Instant,
) -> Result<()> {
    if page.cards.is_empty() && page.names.is_empty() {
        return Ok(());
    }
    let mut book = Book::open(session.clone(), &[]).await?;
    let known = book.contacts();
    let have: BTreeSet<&str> = known.iter().filter_map(|c| c["id"].as_str()).collect();
    let mut catalog = book.groups();
    let listed = catalog.len();
    let mut names: BTreeSet<String> = (catalog.iter().filter_map(|g| g["name"].as_str()))
        .chain(
            known
                .iter()
                .flat_map(|c| c["groups"].as_array().into_iter().flatten())
                .filter_map(Value::as_str),
        )
        .map(str::to_owned)
        .collect();
    let mut groups: BTreeMap<u64, String> = BTreeMap::new();
    for (id, key, said) in &page.names {
        let first = !ledger.groups.contains(key);
        let Some(name) = group_name(said) else {
            done.groups_left += u64::from(first);
            continue;
        };
        if !names.contains(&name) {
            // One that an earlier run brought and that is not here any more was deleted here.
            if !first {
                continue;
            }
            if names.len() >= mail_ops::CONTACT_GROUPS_PER_MAILBOX_MAX {
                done.groups_left += 1;
                continue;
            }
            names.insert(name.clone());
            catalog.push(json!({
                "id": uuid::Uuid::new_v4().to_string(),
                "name": name,
                "createdAt": crate::ports::now_iso_utc(),
            }));
        }
        done.groups_changed += u64::from(first && name != said.trim());
        ledger.groups.insert(key.clone());
        groups.insert(*id, name);
    }
    if catalog.len() > listed {
        book.save_groups(&catalog).await?;
    }
    for (at, card) in page.cards.iter().enumerate() {
        let id = id_of(&session.principal, &card.key);
        if ledger.contacts.contains(&card.key) || have.contains(id.as_str()) {
            ledger.contacts.insert(card.key.clone());
            done.before += 1;
            continue;
        }
        let mut of: Vec<String> = Vec::new();
        for name in card.groups.iter().filter_map(|g| groups.get(g)) {
            if !of.contains(name) {
                of.push(name.clone());
            }
        }
        for said in &card.categories {
            let room = names.len() < mail_ops::CONTACT_GROUPS_PER_MAILBOX_MAX;
            match group_name(said).filter(|name| room || names.contains(name)) {
                Some(name) => {
                    names.insert(name.clone());
                    if !of.contains(&name) {
                        of.push(name);
                    }
                }
                None => done.groups_left += 1,
            }
        }
        let most = mail_ops::CONTACT_GROUPS_PER_CONTACT_MAX;
        done.groups_left += of.len().saturating_sub(most) as u64;
        of.truncate(most);
        let (mut entry, mut whole) = contact(card, &ctx.email, &of)?;
        entry["id"] = json!(id);
        if let Err(refused) = book.add(&entry).await {
            match refused.detail.get("reason").and_then(Value::as_str) {
                // It is there, and only too large for the store to list.
                Some("dav_item_changed") => {}
                // A card that the store does not take whole comes with what the panel shows of it.
                Some("dav_write_refused") => {
                    entry["vcard"] = Value::Null;
                    book.add(&entry).await?;
                    whole = false;
                }
                _ => return Err(refused),
            }
        }
        ledger.contacts.insert(card.key.clone());
        done.contacts += 1;
        done.plain += u64::from(!whole);
        if started.elapsed() > PAGE_TIME && page.cards.get(at + 1).is_some_and(|c| c.id != card.id)
        {
            done.next = Some(card.id);
            break;
        }
    }
    Ok(())
}

/// `text` without the marks that turn its direction around and the control characters an identity may not have.
fn safe(text: &str) -> String {
    let kept = |c: &char| {
        matches!(c, '\n' | '\r' | '\t' | '\u{61c}' | '\u{200e}' | '\u{200f}')
            || !mail_ops::is_forbidden_group_char(*c)
    };
    text.chars().filter(kept).collect()
}

/// The sender names and signatures of the mailbox itself. One that says no more than the address does is no work of its
/// user's.
fn senders(done: &mut Done, ledger: &mut Ledger, page: &Page, ctx: &ResolvedMailbox) {
    let ask =
        |op: &str, body: Value| mail_ops::handle_identities(ctx, op, &json!({ "body": body }));
    let mut here = match ask("webmail.identities.list", Value::Null) {
        Ok(v) => v["identities"].as_array().cloned().unwrap_or_default(),
        Err(_) => {
            done.identities_left += page.senders.len() as u64;
            return;
        }
    };
    for sender in &page.senders {
        let key = sender.key.clone();
        if ledger.identities.contains(&key) {
            continue;
        }
        let email = sender.email.trim().to_ascii_lowercase();
        let name = line(&safe(&sender.name), 100);
        let reply_to = sender.reply_to.trim().to_ascii_lowercase();
        let signature = safe(sender.signature.trim());
        let speaks = !signature.is_empty()
            || !(reply_to.is_empty() || reply_to == ctx.email)
            || !(name.is_empty()
                || name == ctx.local_part
                || name.eq_ignore_ascii_case(&ctx.email));
        if !email.is_empty() && email != ctx.email {
            done.identities_other += 1;
            ledger.identities.insert(key);
            continue;
        }
        if !sender.bcc.trim().is_empty() || !sender.organization.trim().is_empty() {
            done.identity_parts += 1;
        }
        if !speaks {
            ledger.identities.insert(key);
            continue;
        }
        let mut body = json!({
            "email": ctx.email, "displayName": name, "replyTo": reply_to, "isDefault": here.is_empty(),
        });
        body[if sender.html {
            "htmlSignature"
        } else {
            "textSignature"
        }] = json!(signature);
        let mut saved = ask("webmail.identities.create", body.clone());
        if saved.is_err() {
            // A signature over the limit, or an address to answer to that is none: the rest comes.
            done.identity_parts += 1;
            for key in ["htmlSignature", "textSignature"] {
                if body[key]
                    .as_str()
                    .is_some_and(|s| s.len() > mail_ops::SIGNATURE_MAX_BYTES)
                {
                    body[key] = json!("");
                }
            }
            if !crate::mail_messages::is_address(&reply_to) {
                body["replyTo"] = json!("");
            }
            saved = ask("webmail.identities.create", body);
        }
        match saved {
            Ok(v) => {
                here.push(v["identity"].clone());
                done.identities += 1;
                ledger.identities.insert(key);
            }
            Err(_) => done.identities_left += 1,
        }
    }
}

#[cfg(test)]
mod tests;
