//! What cPanel's calendar server keeps for a webmail user in an account's home, `~/.caldav/<user>/<collection>/`: a
//! file for each calendar entry (`.ics`) and vCard (`.vcf`) as a device sent it, and `.metadata`, which describes the
//! collections. Root reads it while the account can change it, and one reading serves the count and the copy.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Result};
use std::path::{Path, PathBuf};

use crate::account_database::whose;
use crate::safe_path;

/// The calendars and address books of this server's own calendar server in an account's home, one folder for each
/// mailbox's user.
pub const STORE: &str = ".caldav/collection-root";

/// Whether that server (Radicale) takes `name` below [`STORE`] for a collection or an entry. All it keeps for itself,
/// a cache with a file named like each entry among it, begins with a dot; what ends with `~` it passes over.
pub fn is_entry(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.ends_with('~')
}

const FOLDER: &str = ".caldav";
const CALENDAR: &str = "calendar";
const ADDRESS_BOOK: &str = "addressbook";
/// The limits of one webmail user: what is over them is not read, and counted as such.
const MAX_FILE: u64 = 4 << 20;
const MAX_BYTES: u64 = 256 << 20;
const MAX_FILES: usize = 50_000;
const MAX_COLLECTIONS: usize = 100;

// ---- the text of an entry ------------------------------------------------------------------------

pub fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&raw[1..]);
            }
        } else if !raw.is_empty() {
            lines.push(raw.to_owned());
        }
    }
    lines
}

/// Folds a content line at 75 octets, on character boundaries.
pub fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out
}

/// `NAME;PARAMS:VALUE` as name, params and value.
pub fn split_line(line: &str) -> Option<(String, &str, &str)> {
    let mut quoted = false;
    let colon = line.char_indices().find_map(|(i, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        (c == ':' && !quoted).then_some(i)
    })?;
    let (left, value) = (&line[..colon], &line[colon + 1..]);
    let (name, params) = left.split_once(';').unwrap_or((left, ""));
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some((name.to_ascii_uppercase(), params, value))
}

/// A date (`20270106`) or a time (`20270106T090000`, with `Z` for UTC) that there is.
pub fn valid_timestamp(v: &str) -> bool {
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok())?
    };
    let date = |s: &str| -> Option<time::Date> {
        let year = number(s.get(..4)?).filter(|y: &u16| *y > 0)?;
        let month = time::Month::try_from(number(s.get(4..6)?)? as u8).ok()?;
        time::Date::from_calendar_date(year.into(), month, number(s.get(6..)?)? as u8).ok()
    };
    let (day, clock) = v.split_at_checked(8).unwrap_or(("", ""));
    let clock = clock
        .strip_suffix('Z')
        .filter(|c| !c.is_empty())
        .unwrap_or(clock);
    let within = |at: std::ops::Range<usize>, end: u16| {
        clock.get(at).and_then(number).is_some_and(|n| n < end)
    };
    date(day).is_some()
        && (clock.is_empty()
            || (clock.len() == 7
                && clock.starts_with('T')
                && within(1..3, 24)
                && within(3..5, 60)
                && within(5..7, 60)))
}

/// One event with its exceptions, one task or one journal entry of an iCalendar file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `VEVENT`, `VTODO` or `VJOURNAL`.
    pub kind: String,
    /// None where the file gives none; the text then has the one that [`entries`] was given for it.
    pub uid: Option<String>,
    /// Whether an event says when it is.
    pub timed: bool,
    /// The entry as a file of its own, with the time zones of the file it was in.
    pub text: String,
}

/// The entries of the iCalendar file `ics`; None where it is no such file or cut short. `name` gives the UID of those
/// that have none.
pub fn entries(ics: &str, name: &str) -> Option<Vec<Entry>> {
    let lines = unfold(ics.trim_start_matches('\u{feff}'));
    let is = |line: &str, word: &str| line.trim_end().eq_ignore_ascii_case(word);
    if !lines.first().is_some_and(|l| is(l, "BEGIN:VCALENDAR")) {
        return None;
    }
    let (mut head, mut zones) = (Vec::new(), Vec::new());
    let mut found: Vec<(Entry, Vec<String>)> = Vec::new();
    let mut at = 1;
    while !is(lines.get(at)?, "END:VCALENDAR") {
        let upper = lines[at].trim_end().to_ascii_uppercase();
        let Some(kind) = upper.strip_prefix("BEGIN:") else {
            head.push(lines[at].clone());
            at += 1;
            continue;
        };
        let (mut depth, mut end) = (1, at);
        let (mut uid, mut start) = (None, None);
        while depth > 0 {
            end += 1;
            let line = lines.get(end)?;
            match split_line(line) {
                Some((name, _, _)) if name == "BEGIN" => depth += 1,
                Some((name, _, _)) if name == "END" => depth -= 1,
                Some((name, _, v)) if depth == 1 && name == "UID" && !v.trim().is_empty() => {
                    uid.get_or_insert_with(|| v.trim().to_owned());
                }
                Some((name, _, v)) if depth == 1 && name == "DTSTART" => {
                    start.get_or_insert_with(|| v.trim().to_owned());
                }
                _ => {}
            }
        }
        let mut block = lines[at..=end].to_vec();
        at = end + 1;
        match kind {
            "VTIMEZONE" => zones.append(&mut block),
            "VEVENT" | "VTODO" | "VJOURNAL" => {
                let timed = kind != "VEVENT" || start.is_some_and(|s| valid_timestamp(&s));
                let same = |e: &Entry| uid.is_some() && e.uid == uid && e.kind == kind;
                if let Some((entry, lines)) = found.iter_mut().find(|(e, _)| same(e)) {
                    entry.timed &= timed;
                    lines.append(&mut block);
                    continue;
                }
                if uid.is_none() {
                    block.insert(1, format!("UID:{name}-{}", found.len()));
                }
                let kind = kind.to_owned();
                let text = String::new();
                found.push((
                    Entry {
                        kind,
                        uid,
                        timed,
                        text,
                    },
                    block,
                ));
            }
            _ => {}
        }
    }
    for (name, value) in [("PRODID", "-//xPanel//xMail//EN"), ("VERSION", "2.0")] {
        if !head
            .iter()
            .any(|l| split_line(l).is_some_and(|(n, _, _)| n == name))
        {
            head.insert(0, format!("{name}:{value}"));
        }
    }
    let whole = |(mut entry, block): (Entry, Vec<String>)| {
        let first = std::iter::once("BEGIN:VCALENDAR");
        let lines = first
            .chain(head.iter().chain(&zones).chain(&block).map(String::as_str))
            .chain(["END:VCALENDAR", ""]);
        entry.text = lines.map(fold).collect::<Vec<_>>().join("\r\n");
        entry
    };
    Some(found.into_iter().map(whole).collect())
}

pub fn split_vcards(text: &str) -> Vec<String> {
    let mut cards = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.eq_ignore_ascii_case("BEGIN:VCARD") {
            current = Some(vec![line]);
        } else if let Some(lines) = current.as_mut() {
            lines.push(line);
            if line.eq_ignore_ascii_case("END:VCARD") {
                cards.push(lines.join("\r\n") + "\r\n");
                current = None;
            }
        }
    }
    cards
}

/// The UIDs a vCard lists when it is a group of others and no contact: `KIND` and `MEMBER`, or Apple's form of both.
pub fn group_members(card: &str) -> Option<Vec<String>> {
    let lines = unfold(card);
    let values = |name: &str| -> Vec<String> {
        let own = |(n, _, v): (String, &str, &str)| {
            (n.strip_prefix("X-ADDRESSBOOKSERVER-").unwrap_or(&n) == name).then(|| plain_uid(v))
        };
        (lines.iter())
            .filter_map(|l| split_line(l).and_then(own))
            .collect()
    };
    (values("KIND").iter().any(|kind| kind == "group")).then(|| values("MEMBER"))
}

/// A UID as a group and the card itself may both write it.
pub fn plain_uid(uid: &str) -> String {
    let uid = uid.trim().to_ascii_lowercase();
    uid.strip_prefix("urn:uuid:").unwrap_or(&uid).to_owned()
}

// ---- the files -----------------------------------------------------------------------------------

/// A file of a calendar or an address book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Whether it is a calendar's.
    pub calendar: bool,
    pub user: String,
    pub collection: String,
    pub file: String,
    size: u64,
}

impl Source {
    /// The name that the old server knows it by.
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.user, self.collection, self.file)
    }

    /// Whether it is in the calendar or address book that every user has.
    pub fn is_default(&self) -> bool {
        self.collection
            == if self.calendar {
                CALENDAR
            } else {
                ADDRESS_BOOK
            }
    }

    /// Its text; None where the account's file is the reason that it cannot be read.
    pub fn read(&self, home: &Path, uid: u32) -> Result<Option<String>> {
        let at = Path::new(FOLDER).join(&self.user).join(&self.collection);
        Ok(text_below(home, &at.join(&self.file), uid, self.size)?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// The bytes of the account's own file of at most `most`; None where it is another one or not there.
fn text_below(home: &Path, file: &Path, uid: u32, most: u64) -> Result<Option<Vec<u8>>> {
    let opened = safe_path::open_below(home, file, uid).map_err(whose);
    let source = match opened {
        Ok((source, _)) => source,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    source.take(most + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= most).then_some(bytes))
}

/// What the webmail `users` of one mailbox keep, and how many files are none that can be read. The order is the same
/// each time: vCards first, then as `users` are given, so of two entries with one UID the first user's comes. An empty one is no entry: the old server leaves it behind when it refuses what a device sent.
pub fn sources(home: &Path, users: &[String]) -> Result<(Vec<Source>, u64)> {
    let (mut found, mut unread) = (Vec::new(), 0);
    let names = |at: &Path, unread: &mut u64| match safe_path::names(at).map_err(whose) {
        Ok(names) => Ok(names),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(Vec::new())
        }
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            *unread += 1;
            Ok(Vec::new())
        }
        Err(e) => Err(e),
    };
    for user in users {
        if user.starts_with('.') || user.contains('/') || user.is_empty() {
            continue;
        }
        let top = home.join(FOLDER).join(user);
        let mut collections = names(&top, &mut unread)?;
        collections.retain(|name| !name.as_encoded_bytes().starts_with(b"."));
        collections.sort();
        for (n, collection) in collections.into_iter().enumerate() {
            let at = top.join(&collection);
            for file in names(&at, &mut unread)? {
                let name = file.as_encoded_bytes();
                let calendar = name.ends_with(b".ics");
                if name.starts_with(b".") || !(calendar || name.ends_with(b".vcf")) {
                    continue;
                }
                let size = match std::fs::symlink_metadata(at.join(&file)) {
                    Ok(m) if m.is_dir() || (m.is_file() && m.len() == 0) => continue,
                    Ok(m) => m.len(),
                    Err(_) => continue,
                };
                match (collection.to_str(), file.into_string()) {
                    (Some(collection), Ok(file)) if size <= MAX_FILE && n < MAX_COLLECTIONS => {
                        found.push(Source {
                            calendar,
                            user: user.clone(),
                            collection: collection.to_owned(),
                            file,
                            size,
                        });
                    }
                    _ => unread += 1,
                }
            }
        }
    }
    let of_user = |s: &Source| users.iter().position(|u| *u == s.user);
    found.sort_by(|a, b| {
        (a.calendar, of_user(a), &a.collection, &a.file).cmp(&(
            b.calendar,
            of_user(b),
            &b.collection,
            &b.file,
        ))
    });
    let mut bytes = 0;
    let within = found.iter().take(MAX_FILES).take_while(|s| {
        bytes += s.size;
        bytes <= MAX_BYTES
    });
    let within = within.count();
    unread += (found.len() - within) as u64;
    found.truncate(within);
    Ok((found, unread))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    /// Events, tasks and journal entries: one for each UID of a calendar, as the store here keeps them.
    pub entries: u64,
    /// Contacts; a group of them is none.
    pub cards: u64,
    /// Files and entries that are damaged, over a limit or no plain file of the account.
    pub unread: u64,
}

/// How much the webmail `users` of one mailbox keep, once every file of theirs was read.
pub fn count(home: &Path, users: &[String], uid: u32) -> Result<Count> {
    let (sources, unread) = sources(home, users)?;
    let mut n = Count {
        unread,
        ..Count::default()
    };
    // The default calendars of all `users` come into the one that the mailbox has here.
    let mut had = BTreeSet::new();
    for source in &sources {
        let text = source.read(home, uid)?.unwrap_or_default();
        if source.calendar {
            let all = entries(&text, "").unwrap_or_default();
            n.unread += u64::from(all.is_empty());
            for entry in all {
                if !entry.timed {
                    n.unread += 1;
                    continue;
                }
                let calendar = (!source.is_default()).then_some((&source.user, &source.collection));
                let new = entry.uid.is_none_or(|uid| had.insert((calendar, uid)));
                n.entries += u64::from(new);
            }
        } else {
            let cards = split_vcards(&text);
            n.unread += u64::from(cards.is_empty());
            n.cards += cards.iter().filter(|c| group_members(c).is_none()).count() as u64;
        }
    }
    Ok(n)
}

/// What the old server says of a calendar or an address book.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Description {
    pub name: String,
    /// `#rrggbb`.
    pub color: Option<String>,
    /// Whether it is a list of tasks.
    pub tasks: bool,
}

/// The descriptions in the `.metadata` of `user`, by collection: a section `[name]` for each, lines of a word and its
/// value, and further lines of a value after `^^^^ `.
pub fn descriptions(home: &Path, user: &str, uid: u32) -> Result<BTreeMap<String, Description>> {
    let at: PathBuf = [FOLDER, user, ".metadata"].iter().collect();
    let bytes = text_below(home, &at, uid, 1 << 20)?.unwrap_or_default();
    let mut found: BTreeMap<String, Description> = BTreeMap::new();
    let mut of = None;
    for line in String::from_utf8_lossy(&bytes).lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            of = Some(found.entry(name.to_owned()).or_default());
        } else if let (Some(of), Some((word, value))) = (&mut of, line.split_once(' ')) {
            let value = value.trim();
            let hex = |c: &str| c.len() == 6 && c.bytes().all(|b| b.is_ascii_hexdigit());
            match word {
                "displayname" => of.name = value.to_owned(),
                "calendar-color" if value.strip_prefix('#').is_some_and(hex) => {
                    of.color = Some(value.to_owned());
                }
                "type" => of.tasks = value == "VTODO",
                _ => {}
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use std::os::unix::fs::{MetadataExt, symlink};

    fn event(uid: &str, more: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\n{uid}DTSTART:20270106T090000Z\r\n{more}END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn a_file_gives_one_text_for_each_of_its_entries() {
        let one = event("UID:a\r\n", "SUMMARY:\u{645}\u{648}\u{639}\u{62f}\r\n");
        let all = entries(&one, "x").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].uid.as_deref(), &all[0].text), (Some("a"), &one));
        // Lines without a carriage return, a mark before the first and a long one that is folded.
        let long = format!("DESCRIPTION:{}\r\n", "\u{639}".repeat(200));
        let whole = event("UID:a\r\n", &long);
        let sent = format!("\u{feff}{}", whole.replace("\r\n", "\n"));
        let all = entries(&sent, "x").unwrap();
        assert_eq!(unfold(&all[0].text), unfold(&whole));
        assert!(all[0].text.split("\r\n").all(|l| l.len() <= 75));

        let several = "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nTZID:Z\nBEGIN:STANDARD\nDTSTART:19700101T000000\nEND:STANDARD\nEND:VTIMEZONE\n\
            BEGIN:VEVENT\nUID:a\nDTSTART;TZID=Z:20270106T090000\nBEGIN:VALARM\nUID:alarm\nEND:VALARM\nEND:VEVENT\n\
            BEGIN:VEVENT\nUID:a\nRECURRENCE-ID;TZID=Z:20270107T090000\nDTSTART;TZID=Z:20270107T100000\nEND:VEVENT\n\
            BEGIN:VTODO\nUID:a\nSUMMARY:t\nEND:VTODO\nBEGIN:VEVENT\nDTSTART:20270106\nEND:VEVENT\n\
            BEGIN:VEVENT\nUID:late\nSUMMARY:no time\nEND:VEVENT\nEND:VCALENDAR\n";
        let all = entries(several, "name").unwrap();
        let said: Vec<_> = (all.iter())
            .map(|e| (e.kind.as_str(), e.uid.as_deref(), e.timed))
            .collect();
        assert_eq!(
            said,
            [
                ("VEVENT", Some("a"), true),
                ("VTODO", Some("a"), true),
                ("VEVENT", None, true),
                ("VEVENT", Some("late"), false),
            ]
        );
        assert_eq!(all[0].text.matches("BEGIN:VEVENT").count(), 2);
        assert!(
            all.iter()
                .all(|e| e.text.contains("TZID:Z\r\n") && e.text.contains("VERSION:2.0"))
        );
        assert!(all[2].text.contains("UID:name-2\r\n"), "{}", all[2].text);

        for none in [
            "",
            "hello",
            "BEGIN:VCARD\nEND:VCARD\n",
            &one[..one.len() - 20],
            "BEGIN:VCALENDAR",
        ] {
            assert_eq!(entries(none, "x"), None, "{none}");
        }
    }

    #[test]
    fn a_time_is_one_that_there_is() {
        for good in [
            "20270106",
            "20280229",
            "20270106T235959",
            "20270106T000000Z",
        ] {
            assert!(valid_timestamp(good), "{good}");
        }
        for bad in [
            "",
            "2027010",
            "20270229",
            "00000101",
            "20271301",
            "20270106Z",
            "20270106T2400",
            "20270106T240000",
            "20270106T006000",
            "20270106T00000",
            "20270106T000000z",
            "2027\u{661}\u{661}",
            "+2027010",
            "20270106T+10000",
        ] {
            assert!(!valid_timestamp(bad), "{bad}");
        }
    }

    #[test]
    fn a_group_of_cards_lists_their_uids_in_both_forms() {
        let apple = "BEGIN:VCARD\r\nFN:Family\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:AB-1\r\nEND:VCARD\r\n";
        assert_eq!(group_members(apple), Some(vec!["ab-1".to_owned()]));
        let own = "BEGIN:VCARD\r\nKIND:group\r\nMEMBER:c-1\r\nMEMBER:urn:uuid:c-2\r\nEND:VCARD\r\n";
        assert_eq!(group_members(own).unwrap(), ["c-1", "c-2"]);
        assert_eq!(
            group_members("BEGIN:VCARD\r\nKIND:individual\r\nEND:VCARD\r\n"),
            None
        );
    }

    /// The files as cPanel 11.138 keeps them.
    #[test]
    fn the_folder_of_a_webmail_user_is_counted_as_it_is_read() {
        let dir = TestDir::new("xpanel-account-calendars");
        let home = dir.join("home");
        let uid = std::fs::metadata(&*dir).unwrap().uid();
        let put = |file: &str, text: &str| {
            let at = home.join(".caldav").join(file);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        let card = |uid: &str| {
            format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{uid}\r\nEND:VCARD\r\n")
        };
        let users = ["info@bob.example".to_owned(), "bob".to_owned()];
        let count = || count(&home, &users, uid).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(
            count(),
            Count::default(),
            "a user who never opened a calendar"
        );

        put(
            "info@bob.example/.metadata",
            "# made by hand\n[calendar]\ntype VCALENDAR\ncalendar-color #ff6c2c\ndisplayname cPanel CalDAV Calendar\nprotected 1\n[w1]\ndisplayname \u{639}\u{645}\u{644}\ndescription a\n^^^^ displayname b\ncalendar-color red\n[t1]\ntype VTODO\ndisplayname To do\n",
        );
        put("info@bob.example/.freebusy.json", "{}");
        put("info@bob.example/calendar/.tmp.ics", "x");
        assert_eq!(count(), Count::default(), "a user without an entry");

        put("info@bob.example/calendar/a.ics", &event("UID:a\r\n", ""));
        put(
            "info@bob.example/calendar/\u{639}\u{645}\u{644}.ics",
            &event("", ""),
        );
        put(
            "info@bob.example/calendar/a\\b.ics",
            &event("UID:b\r\n", ""),
        );
        put(
            "info@bob.example/calendar/again.ics",
            &event("UID:a\r\n", ""),
        );
        put("info@bob.example/calendar/refused.ics", "");
        put(
            "info@bob.example/calendar/a.cpd/attachment-1-x/plan.ics",
            "attached",
        );
        put("info@bob.example/w1/a.ics", &event("UID:a\r\n", ""));
        put(
            "info@bob.example/addressbook/two.vcf",
            &format!("{}{}", card("c1"), card("c2")),
        );
        put(
            "info@bob.example/addressbook/group.vcf",
            "BEGIN:VCARD\r\nKIND:group\r\nMEMBER:c1\r\nEND:VCARD\r\n",
        );
        put("bob/calendar/own.ics", &event("UID:a\r\n", ""));
        put("bob/calendar/other.ics", &event("UID:c\r\n", ""));
        put("other@bob.example/calendar/x.ics", &event("UID:x\r\n", ""));
        let good = Count {
            entries: 5,
            cards: 2,
            unread: 0,
        };
        assert_eq!(count(), good);

        let (all, _) = sources(&home, &users).unwrap();
        assert_eq!(all[0].key(), "info@bob.example/addressbook/group.vcf");
        assert_eq!((all[0].is_default(), all.len()), (true, 9));
        let said = descriptions(&home, "info@bob.example", uid).unwrap();
        assert_eq!(said["calendar"].color.as_deref(), Some("#ff6c2c"));
        assert_eq!(
            (said["w1"].name.as_str(), &said["w1"].color),
            ("\u{639}\u{645}\u{644}", &None)
        );
        assert!(said["t1"].tasks && !said["w1"].tasks);
        assert!(descriptions(&home, "bob", uid).unwrap().is_empty());

        // What is damaged, planted or too large is told apart, and the rest is counted all the same.
        put(
            "bob/calendar/cut.ics",
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n",
        );
        put(
            "bob/calendar/none.ics",
            &event("UID:n\r\n", "").replace("DTSTART", "X-START"),
        );
        put("bob/addressbook/no.vcf", "hello");
        std::fs::write(home.join(".caldav/bob/addressbook/bytes.vcf"), [0xff, 0xfe]).unwrap();
        std::fs::write(dir.join("other.ics"), event("UID:o\r\n", "")).unwrap();
        symlink(
            dir.join("other.ics"),
            home.join(".caldav/bob/calendar/link.ics"),
        )
        .unwrap();
        std::fs::hard_link(
            dir.join("other.ics"),
            home.join(".caldav/bob/calendar/hard.ics"),
        )
        .unwrap();
        symlink("/etc", home.join(".caldav/bob/etc")).unwrap();
        let large = std::fs::File::create(home.join(".caldav/bob/calendar/large.ics")).unwrap();
        large.set_len(MAX_FILE + 1).unwrap();
        assert_eq!(count(), Count { unread: 8, ..good });
        assert!(super::count(&home, &["../..".to_owned()], uid).unwrap() == Count::default());
    }

    #[test]
    fn files_over_the_limit_of_a_user_are_not_read() {
        let dir = TestDir::new("xpanel-account-calendars-limit");
        let at = dir.join(".caldav/bob/addressbook");
        std::fs::create_dir_all(&at).unwrap();
        // They take no room on the disk.
        for n in 0..70 {
            let file = std::fs::File::create(at.join(format!("{n:02}.vcf"))).unwrap();
            file.set_len(MAX_FILE).unwrap();
        }
        let (found, unread) = sources(&dir, &["bob".to_owned()]).unwrap();
        assert_eq!((found.len(), unread), (64, 6));
    }
}
