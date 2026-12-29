//! Horde's address books, whose rows name an address book, a contact or a group by a word and not by a number. Plesk has
//! them in its database, which `webmail.sh` asks, and cPanel had them in a file of each account until it left Horde.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Result};
use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use sha2::Digest as _;
use xpanel_lifecycle::{account_calendars, account_database};

use super::cards::{self, Field};
use super::{CARD_BYTES, Card, PAGE_TIME, User};

/// Where cPanel keeps them, below the home.
pub(super) const FILE: &str = ".cphorde/horde.sqlite";
/// The columns that are no part of a contact, or that a vCard here does not take.
const OTHER: [&str; 8] = [
    "id",
    "type",
    "uid",
    "members",
    "photo",
    "logo",
    "pgppublickey",
    "smimepublickey",
];

/// The number of the contact, group or address book `id`: 52 bits of its hash.
pub(super) fn number(id: &[u8]) -> u64 {
    let digest = sha2::Sha256::digest(id);
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first) >> 12
}

/// The numbers of the contacts in a group: a list as PHP writes it, `a:1:{i:0;s:4:"abcd";}`. One of another address
/// book has the name of that before it.
pub(super) fn members(list: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut rest = list;
    while let Some(at) = rest.windows(2).position(|w| w == b"s:") {
        rest = &rest[at + 2..];
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let length = std::str::from_utf8(&rest[..digits]).ok();
        let length: Option<usize> = length.and_then(|n| n.parse().ok());
        let word = length
            .filter(|_| rest[digits..].starts_with(b":\""))
            .and_then(|n| rest[digits + 2..].get(..n));
        if let Some(word) = word {
            rest = &rest[digits + 2 + word.len()..];
            let id = word.rsplit(|b| *b == b':').next().unwrap_or(word);
            out.push(number(id));
        }
    }
    out
}

/// The address books of the mailbox `logins` in cPanel's file, as [`account_database::open`] reads one. When cPanel left
/// Horde, it put its contacts into the calendar server's address book: a mailbox that has one there has them all.
pub(super) fn read(home: &Path, uid: u32, private: &Path, logins: &[String]) -> Result<User> {
    let (files, _) = account_calendars::sources(home, logins)?;
    if files.iter().any(|f| !f.calendar) {
        return Err(ErrorKind::NotFound.into());
    }
    let db = account_database::open(home, Path::new(FILE), uid, private, PAGE_TIME)?;
    rows_of(&db, logins).map_err(account_database::fault)
}

/// The text in the column `name` of `row`; empty where there is none.
fn text(row: &Row<'_>, name: &str) -> String {
    match row.get_ref(name) {
        Ok(ValueRef::Text(t) | ValueRef::Blob(t)) => String::from_utf8_lossy(t).into_owned(),
        Ok(ValueRef::Integer(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn rows_of(db: &Connection, logins: &[String]) -> rusqlite::Result<User> {
    let mut user = User {
        store: "horde".to_owned(),
        login: logins.first().cloned().unwrap_or_default(),
        whole: true,
        ..User::default()
    };
    let there = |table: &str| {
        let sql = "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1";
        db.query_row(sql, [table], |r| Ok(r.get::<_, i64>(0)? == 1))
    };
    if !there("turba_objects")? {
        return Ok(user);
    }
    // The owner of each address book, and the name of one that is not its owner's first.
    let mut books: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for table in ["turba_shares", "turba_sharesng"] {
        if !there(table)? {
            continue;
        }
        let mut asked = db.prepare(&format!("SELECT * FROM {table}"))?;
        let mut rows = asked.query(())?;
        while let Some(r) = rows.next()? {
            let (book, owner) = (text(r, "share_name"), text(r, "share_owner"));
            let first = book == owner || text(r, "attribute_params").contains("\"default\";b:1;");
            let name = (!first).then(|| text(r, "attribute_name"));
            books.insert(book, (owner, name));
        }
    }
    let mut asked = db.prepare("SELECT * FROM turba_objects ORDER BY object_id")?;
    let columns: Vec<String> = (asked.column_names())
        .filter_map(|c| c.strip_prefix("object_"))
        .filter(|c| !OTHER.contains(c))
        .map(str::to_owned)
        .collect();
    let mut within: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut rows = asked.query(())?;
    while let Some(r) = rows.next()? {
        let book = text(r, "owner_id");
        let (owner, extra) = match books.get(&book) {
            Some((owner, extra)) => (owner.to_lowercase(), extra.as_ref()),
            None => (book.to_lowercase(), None),
        };
        // What belongs to no mailbox is of the account's own login, as cPanel has it.
        let mine = if owner.contains('@') {
            logins.contains(&owner)
        } else {
            logins.len() > 1
        };
        if !mine {
            continue;
        }
        let id = number(text(r, "object_id").as_bytes());
        if text(r, "object_type") == "Group" {
            user.names.push((id, text(r, "object_lastname")));
            for contact in members(text(r, "object_members").as_bytes()) {
                within.entry(contact).or_default().push(id);
            }
            continue;
        }
        let mut card = Card {
            id,
            ..Card::default()
        };
        if let Some(name) = extra {
            let shelf = number(book.as_bytes());
            if user.names.iter().all(|(id, _)| *id != shelf) {
                user.names.push((shelf, name.clone()));
            }
            card.groups.push(shelf);
        }
        let mut fields = Vec::new();
        for name in &columns {
            let value = text(r, &format!("object_{name}"));
            if value.len() > CARD_BYTES {
                card.large = true;
            } else if !value.is_empty() {
                fields.push(Field {
                    name: name.clone(),
                    kinds: String::new(),
                    value,
                });
            }
        }
        card.vcard = cards::vcard("horde", &fields);
        user.cards.push(card);
    }
    for card in &mut user.cards {
        card.groups
            .extend(within.remove(&card.id).unwrap_or_default());
    }
    user.contacts = user.cards.len() as u64;
    user.groups = user.names.len() as u64;
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_members_of_a_group_are_read_from_a_php_list() {
        let list = br#"a:4:{i:0;s:3:"abc";i:1;s:10:"other:abcd";i:2;s:3:"x"y";i:3;s:99:"cut";}"#;
        let named = [&b"abc"[..], b"abcd", b"x\"y"].map(number);
        assert_eq!(members(list), named);
        assert!(members(b"s:18446744073709551615:\"x\"; s:").is_empty());
        assert!(members(b"").is_empty());
    }
}
