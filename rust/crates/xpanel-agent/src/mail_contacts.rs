//! A mailbox's contacts in its account's Radicale store, the one devices sync over CardDAV. Each
//! contact is a vCard in the mailbox's default address book; contact groups are the cards'
//! CATEGORIES, and the group catalog (groups without members included) is a property of that
//! address book. Every write is a CardDAV request through the account's own Radicale, as for
//! calendars, so Radicale writes as the account inside the account's store.
//!
//! A contact is shared one card at a time with another mailbox of the same account. The grants
//! are a property of the owner's address book, which also names every grantee's service user,
//! so the store page lists that book to them; a grantee sees only the cards a grant names.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_lifecycle::account_calendars::{fold, split_line, unfold};

use crate::mail_calendar::{
    Collection, DavRequest, Session, decode_text, encode_text, grant_change, grantees_of,
    grants_session, invalid, is_tag, read_visible, xml_escape,
};

pub const ADDRESS_BOOK: &str = "addressbook";
const X_GROUPS: &str = "{urn:xpanel:dav}contact-groups";
/// Contact id to the grants of that contact, as JSON.
const X_SHARES: &str = "{urn:xpanel:dav}contact-shares";

type Shares = BTreeMap<String, Vec<Value>>;
/// Properties the panel writes; every other line of a card (a photo, an address) is kept as a
/// device saved it.
const MANAGED: &[&str] = &[
    "BEGIN",
    "END",
    "VERSION",
    "UID",
    "FN",
    "N",
    "EMAIL",
    "TEL",
    "ORG",
    "TITLE",
    "CATEGORIES",
    "X-XPANEL-CREATED",
];

/// A line of a card as name, params and value; a group before the name (`item1.EMAIL`) stays out.
fn card_line(line: &str) -> Option<(String, &str, &str)> {
    split_line(line).or_else(|| {
        let (group, rest) = line.split_once('.')?;
        let plain = |c: u8| c.is_ascii_alphanumeric() || c == b'-';
        (!group.is_empty() && group.bytes().all(plain)).then(|| split_line(rest))?
    })
}

/// Splits a vCard list value on commas that are not escaped.
fn split_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for c in raw.chars() {
        if escaped {
            cur.push('\\');
            cur.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ',' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|v| decode_text(&v).trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

fn safe_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 128
        && !v.starts_with('.')
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
}

/// A stored card as the panel's contact record; `None` when it is not a vCard.
pub fn parse_card(text: &str, href: &str) -> Option<Value> {
    let lines = unfold(text);
    if !lines.first()?.eq_ignore_ascii_case("BEGIN:VCARD") {
        return None;
    }
    let mut rec = json!({ "fullName": "", "email": "", "phone": "", "organization": "",
        "title": "", "groups": [], "createdAt": "" });
    let mut uid = None;
    for line in &lines {
        let Some((name, _, value)) = card_line(line) else {
            continue;
        };
        let text = || decode_text(value);
        let first = |key: &str| rec[key].as_str().is_some_and(str::is_empty);
        match name.as_str() {
            "UID" => uid = Some(value.trim().to_owned()),
            "FN" => rec["fullName"] = json!(text()),
            "EMAIL" if first("email") => rec["email"] = json!(text()),
            "TEL" if first("phone") => rec["phone"] = json!(text()),
            "ORG" => {
                rec["organization"] = json!(decode_text(value.split(';').next().unwrap_or("")))
            }
            "TITLE" => rec["title"] = json!(text()),
            "CATEGORIES" => rec["groups"] = json!(split_list(value)),
            "X-XPANEL-CREATED" => rec["createdAt"] = json!(value.trim()),
            _ => {}
        }
    }
    let stem = href.rsplit('/').next().unwrap_or(href);
    let stem = stem.strip_suffix(".vcf").unwrap_or(stem);
    let id = uid
        .filter(|u| safe_id(u))
        .unwrap_or_else(|| stem.to_owned());
    rec["id"] = json!(id);
    rec["displayName"] = rec["fullName"].clone();
    rec["vcard"] = json!(text);
    Some(rec)
}

/// The card for `rec`. What `existing` holds beyond it is kept: lines the panel does not manage, a value that did not
/// change with its params and parts, and further addresses and numbers until the first one is cleared.
pub fn render_card(rec: &Value, existing: Option<&str>) -> String {
    let s = |k: &str| rec[k].as_str().unwrap_or("").to_owned();
    let kept = existing.map(unfold).unwrap_or_default();
    let before = existing.and_then(|text| parse_card(text, ""));
    let same = |key: &str| before.as_ref().is_some_and(|b| b[key] == rec[key]);
    let mut lines = vec![
        "BEGIN:VCARD".to_owned(),
        "VERSION:3.0".to_owned(),
        format!("UID:{}", s("id")),
        format!("FN:{}", encode_text(&s("fullName"))),
    ];
    for (key, name, prop) in [
        ("fullName", "N", "N"),
        ("email", "EMAIL", "EMAIL;TYPE=INTERNET"),
        ("phone", "TEL", "TEL;TYPE=CELL"),
        ("organization", "ORG", "ORG"),
        ("title", "TITLE", "TITLE"),
    ] {
        if s(key).is_empty() {
            continue;
        }
        let mut old: Vec<String> = kept
            .iter()
            .filter(|l| card_line(l).is_some_and(|(n, _, v)| n == name && !v.trim().is_empty()))
            .cloned()
            .collect();
        if old.is_empty() || !same(key) {
            let parts = if name == "N" { ";;;;" } else { "" };
            let new = format!("{prop}:{}{parts}", encode_text(&s(key)));
            old.splice(..old.len().min(1), [new]);
        }
        lines.extend(old);
    }
    let groups: Vec<String> = rec["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(encode_text)
        .collect();
    if !groups.is_empty() {
        lines.push(format!("CATEGORIES:{}", groups.join(",")));
    }
    if !s("createdAt").is_empty() {
        lines.push(format!("X-XPANEL-CREATED:{}", s("createdAt")));
    }
    for line in kept {
        if card_line(&line).is_some_and(|(n, _, _)| !MANAGED.contains(&n.as_str()))
            && !line.contains(|c: char| c.is_control() && c != '\t')
        {
            lines.push(line);
        }
    }
    lines.push("END:VCARD".to_owned());
    let mut out = lines
        .iter()
        .map(|l| fold(l))
        .collect::<Vec<_>>()
        .join("\r\n");
    out.push_str("\r\n");
    out
}

/// Contact and group counts of a mailbox's address books, for the owner's overview.
pub fn summary(all: &[Collection]) -> Value {
    let mut count = 0;
    let mut groups = BTreeSet::new();
    for book in all.iter().filter(|c| is_tag(c, "VADDRESSBOOK")) {
        for (href, text) in &book.items {
            if let Some(rec) = parse_card(text, href) {
                count += 1;
                for g in rec["groups"].as_array().into_iter().flatten() {
                    groups.insert(g.as_str().unwrap_or("").to_owned());
                }
            }
        }
        if book.name == ADDRESS_BOOK {
            for g in catalog(book) {
                groups.insert(g["name"].as_str().unwrap_or("").to_owned());
            }
        }
    }
    json!({ "count": count, "groupCount": groups.len() })
}

fn catalog(book: &Collection) -> Vec<Value> {
    book.props
        .get(X_GROUPS)
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|g| g["name"].as_str().is_some_and(|n| !n.trim().is_empty()))
        .collect()
}

fn shares_of(book: &Collection) -> Shares {
    book.props
        .get(X_SHARES)
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Shares>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(id, grants)| {
            let valid = grants
                .into_iter()
                .filter(|g| {
                    g["principal"].is_string()
                        && g["sharedAt"].is_string()
                        && matches!(g["permission"].as_str(), Some("read" | "read-write"))
                })
                .collect::<Vec<_>>();
            (id, valid)
        })
        .filter(|(_, grants)| !grants.is_empty())
        .collect()
}

/// A grant as the owner sees it, without the grantee's service user.
fn public_grant(grant: &Value) -> Value {
    json!({ "principal": grant["principal"], "permission": grant["permission"], "sharedAt": grant["sharedAt"] })
}

/// A contact another mailbox of the account shared with this one.
pub struct SharedContact {
    owner: Session,
    href: String,
    text: String,
    pub permission: String,
    /// The contact, with its owner and only the grant that names this mailbox.
    pub record: Value,
}

/// The cards of `owner`'s address book `book` that a grant shares with `s`.
fn shared_with(s: &Session, owner: &Session, book: &Collection) -> Vec<SharedContact> {
    let shares = shares_of(book);
    book.items
        .iter()
        .filter_map(|(href, text)| {
            let mut rec = parse_card(text, href)?;
            let grant = shares
                .get(rec["id"].as_str()?)?
                .iter()
                .find(|g| grants_session(g, s))?;
            rec["owner"] = json!(owner.mailbox);
            rec["shares"] = json!([public_grant(grant)]);
            Some(SharedContact {
                owner: owner.clone(),
                href: href.clone(),
                text: text.clone(),
                permission: grant["permission"].as_str()?.to_owned(),
                record: rec,
            })
        })
        .collect()
}

/// The default address book of one mailbox and the contacts shared with it, read once per
/// request.
pub struct Book {
    s: Session,
    exists: bool,
    /// contact id, href and card text
    cards: Vec<(String, String, String)>,
    contacts: Vec<Value>,
    groups: Vec<Value>,
    shares: Shares,
    shared: Vec<SharedContact>,
}

impl Book {
    /// `peers` are the email service users of the mailbox's account: only they can share.
    pub async fn open(s: Session, peers: &[Session]) -> Result<Book> {
        let mut book = None;
        let mut shared = Vec::new();
        for (owner, c) in read_visible(&s.user, &s.principal).await? {
            if c.name != ADDRESS_BOOK || !is_tag(&c, "VADDRESSBOOK") {
                continue;
            }
            if owner == s.principal {
                book = Some(c);
            } else if let Some(from) = peers.iter().find(|p| p.principal == owner) {
                shared.extend(shared_with(&s, from, &c));
            }
        }
        let shares = book.as_ref().map(shares_of).unwrap_or_default();
        let mut cards = Vec::new();
        let mut contacts = Vec::new();
        for (href, text) in book.iter().flat_map(|b| b.items.iter()) {
            if let Some(mut rec) = parse_card(text, href) {
                rec["owner"] = json!(s.mailbox);
                let id = rec["id"].as_str().unwrap_or_default().to_owned();
                if cards.iter().any(|(i, _, _)| *i == id) {
                    continue;
                }
                rec["shares"] = json!(
                    shares
                        .get(&id)
                        .into_iter()
                        .flatten()
                        .map(public_grant)
                        .collect::<Vec<_>>()
                );
                cards.push((id, href.clone(), text.clone()));
                contacts.push(rec);
            }
        }
        // a shared card whose id this mailbox already has stays out, so every id names one card
        let mut seen: BTreeSet<String> = cards.iter().map(|(id, _, _)| id.clone()).collect();
        shared.retain(|c| seen.insert(c.record["id"].as_str().unwrap_or_default().to_owned()));
        Ok(Book {
            exists: book.is_some(),
            groups: book.as_ref().map(catalog).unwrap_or_default(),
            s,
            cards,
            contacts,
            shares,
            shared,
        })
    }

    pub fn contacts(&self) -> Vec<Value> {
        self.contacts.clone()
    }

    pub fn shared(&self) -> &[SharedContact] {
        &self.shared
    }

    /// Saves a changed shared contact into its owner's address book, as the owner.
    pub async fn save_shared(&self, rec: &Value) -> Result<()> {
        let c = self
            .shared
            .iter()
            .find(|c| c.record["id"] == rec["id"])
            .ok_or_else(|| {
                xpanel_core::XpanelError::new(ErrorCode::NotFound, "contact not found")
            })?;
        let item = c.href.rsplit('/').next().unwrap_or(&c.href).to_owned();
        c.owner
            .send(
                DavRequest {
                    method: "PUT",
                    path: c.owner.path(ADDRESS_BOOK, Some(&item)),
                    body: Some((render_card(rec, Some(&c.text)), "text/vcard")),
                    if_match: None,
                    if_none_match: false,
                },
                &[200, 201, 204],
            )
            .await?;
        Ok(())
    }

    /// Grants (or revokes) one mailbox of the account access to the own contact `id`, and
    /// returns the contact's grants as the owner sees them.
    pub async fn share(
        &mut self,
        id: &str,
        body: &Value,
        revoke: bool,
        peers: &[Session],
        account_id: &str,
        now: &str,
    ) -> Result<Vec<Value>> {
        let current = self.shares.get(id).cloned().unwrap_or_default();
        let next = grant_change(
            current,
            body,
            revoke,
            &self.s.mailbox,
            peers,
            account_id,
            now,
        )?;
        let mut shares = self.shares.clone();
        if next.is_empty() {
            shares.remove(id);
        } else {
            shares.insert(id.to_owned(), next.clone());
        }
        self.write_shares(shares).await?;
        Ok(next.iter().map(public_grant).collect())
    }

    async fn write_shares(&mut self, shares: Shares) -> Result<()> {
        self.ensure().await?;
        let doc = serde_json::to_string(&shares).map_err(|_| {
            xpanel_core::XpanelError::new(ErrorCode::Validation, "the shares cannot be saved")
        })?;
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propertyupdate xmlns:D=\"DAV:\" xmlns:X=\"urn:xpanel:dav\"><D:set><D:prop><X:contact-shares>{}</X:contact-shares><X:grantees>{}</X:grantees></D:prop></D:set></D:propertyupdate>",
            xml_escape(&doc),
            xml_escape(&grantees_of(shares.values().flatten()))
        );
        self.s
            .send(
                DavRequest {
                    method: "PROPPATCH",
                    path: self.s.path(ADDRESS_BOOK, None),
                    body: Some((xml, "application/xml")),
                    if_match: None,
                    if_none_match: false,
                },
                &[207],
            )
            .await?;
        self.shares = shares;
        Ok(())
    }

    pub fn groups(&self) -> Vec<Value> {
        self.groups.clone()
    }

    async fn ensure(&mut self) -> Result<()> {
        if self.exists {
            return Ok(());
        }
        let xml = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:mkcol xmlns:D=\"DAV:\" xmlns:CR=\"urn:ietf:params:xml:ns:carddav\"><D:set><D:prop><D:resourcetype><D:collection/><CR:addressbook/></D:resourcetype><D:displayname>Contacts</D:displayname></D:prop></D:set></D:mkcol>";
        self.s
            .send(
                DavRequest {
                    method: "MKCOL",
                    path: self.s.path(ADDRESS_BOOK, None),
                    body: Some((xml.to_owned(), "application/xml")),
                    if_match: None,
                    if_none_match: false,
                },
                &[201],
            )
            .await?;
        self.exists = true;
        Ok(())
    }

    /// Writes one contact that is not in the book yet, with the lines of its own `vcard`.
    pub async fn add(&mut self, rec: &Value) -> Result<()> {
        self.ensure().await?;
        let id = rec["id"].as_str().unwrap_or_default();
        if !safe_id(id) {
            return Err(invalid("contact identifier is invalid"));
        }
        self.s
            .send(
                DavRequest {
                    method: "PUT",
                    path: self.s.path(ADDRESS_BOOK, Some(&format!("{id}.vcf"))),
                    body: Some((render_card(rec, rec["vcard"].as_str()), "text/vcard")),
                    if_match: None,
                    if_none_match: true,
                },
                &[200, 201, 204],
            )
            .await?;
        Ok(())
    }

    /// Writes the difference between the contacts read and `after`: new cards, changed cards and
    /// removed cards, one CardDAV request each.
    pub async fn save(&mut self, after: &[Value]) -> Result<()> {
        self.ensure().await?;
        for rec in after {
            let id = rec["id"].as_str().unwrap_or_default();
            if !safe_id(id) {
                return Err(invalid("contact identifier is invalid"));
            }
            let stored = self.cards.iter().find(|(i, _, _)| i == id).cloned();
            let before = self.contacts.iter().find(|c| c["id"] == id);
            if before == Some(rec) {
                continue;
            }
            let (href, existing) = match &stored {
                Some((_, href, text)) => (href.clone(), Some(text.as_str())),
                None => (format!("{id}.vcf"), rec["vcard"].as_str()),
            };
            let item = href.rsplit('/').next().unwrap_or(&href).to_owned();
            self.s
                .send(
                    DavRequest {
                        method: "PUT",
                        path: self.s.path(ADDRESS_BOOK, Some(&item)),
                        body: Some((render_card(rec, existing), "text/vcard")),
                        if_match: None,
                        if_none_match: stored.is_none(),
                    },
                    &[200, 201, 204],
                )
                .await?;
        }
        for (id, href, _) in &self.cards {
            if after.iter().all(|c| c["id"] != id.as_str()) {
                let item = href.rsplit('/').next().unwrap_or(href).to_owned();
                self.s
                    .send(
                        DavRequest {
                            method: "DELETE",
                            path: self.s.path(ADDRESS_BOOK, Some(&item)),
                            body: None,
                            if_match: None,
                            if_none_match: false,
                        },
                        &[200, 204, 404],
                    )
                    .await?;
            }
        }
        self.contacts = after.to_vec();
        // the grants of a removed contact go with it
        if self
            .shares
            .keys()
            .any(|id| after.iter().all(|c| c["id"] != id.as_str()))
        {
            let mut kept = self.shares.clone();
            kept.retain(|id, _| after.iter().any(|c| c["id"] == id.as_str()));
            self.write_shares(kept).await?;
        }
        Ok(())
    }

    /// Saves the group catalog on the address book.
    pub async fn save_groups(&mut self, groups: &[Value]) -> Result<()> {
        self.ensure().await?;
        let doc = serde_json::to_string(groups).map_err(|_| {
            xpanel_core::XpanelError::new(
                ErrorCode::Validation,
                "the group catalog cannot be saved",
            )
        })?;
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propertyupdate xmlns:D=\"DAV:\" xmlns:X=\"urn:xpanel:dav\"><D:set><D:prop><X:contact-groups>{}</X:contact-groups></D:prop></D:set></D:propertyupdate>",
            xml_escape(&doc)
        );
        self.s
            .send(
                DavRequest {
                    method: "PROPPATCH",
                    path: self.s.path(ADDRESS_BOOK, None),
                    body: Some((xml, "application/xml")),
                    if_match: None,
                    if_none_match: false,
                },
                &[207],
            )
            .await?;
        self.groups = groups.to_vec();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_round_trips_and_keeps_device_lines() {
        let device = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c1\r\nFN:Ann\\, Lee\r\nEMAIL:ann@a.test\r\nPHOTO;VALUE=URI:https://x.test/p.png\r\nCATEGORIES:Team\\,A,Friends\r\nEND:VCARD\r\n";
        let rec = parse_card(device, "/p/addressbook/c1.vcf").unwrap();
        assert_eq!(rec["id"], "c1");
        assert_eq!(rec["fullName"], "Ann, Lee");
        assert_eq!(rec["groups"], json!(["Team,A", "Friends"]));
        let mut next = rec.clone();
        next["groups"] = json!(["Friends"]);
        next["phone"] = json!("+1 555");
        let card = render_card(&next, Some(device));
        assert!(card.contains("UID:c1\r\n"));
        assert!(card.contains("FN:Ann\\, Lee\r\n"));
        assert!(card.contains("TEL;TYPE=CELL:+1 555\r\n"));
        assert!(card.contains("CATEGORIES:Friends\r\n"));
        assert!(card.contains("PHOTO;VALUE=URI:https://x.test/p.png\r\n"));
        assert_eq!(card.matches("BEGIN:VCARD").count(), 1);
        assert_eq!(
            parse_card(&card, "c1.vcf").unwrap()["groups"],
            json!(["Friends"])
        );
    }

    fn session(principal: &str, mailbox: &str) -> Session {
        Session {
            user: "alice".into(),
            principal: principal.into(),
            mailbox: mailbox.into(),
        }
    }

    #[test]
    fn a_grantee_sees_only_the_cards_shared_with_its_mailbox() {
        let owner = session("p-owner", "a@x.test");
        let b = session("p-b", "b@x.test");
        let c = session("p-c", "c@x.test");
        let peers = [owner.clone(), b.clone(), c.clone()];
        let now = "2026-12-16T00:00:00Z";
        let grant = |to: &str, permission: &str| {
            grant_change(
                Vec::new(),
                &json!({ "principal": to, "permission": permission }),
                false,
                &owner.mailbox,
                &peers,
                "acc1",
                now,
            )
            .unwrap()
        };
        let shares: Shares = [
            ("c1".to_owned(), grant("b@x.test", "read-write")),
            ("c2".to_owned(), grant("c@x.test", "read")),
        ]
        .into();
        let card = |id: &str| {
            format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{id}\r\nFN:{id}\r\nEND:VCARD\r\n")
        };
        let book = Collection {
            name: ADDRESS_BOOK.into(),
            props: [
                ("tag".to_owned(), json!("VADDRESSBOOK")),
                (
                    X_SHARES.to_owned(),
                    json!(serde_json::to_string(&shares).unwrap()),
                ),
            ]
            .into_iter()
            .collect(),
            items: vec![
                ("/p-owner/addressbook/c1.vcf".into(), card("c1")),
                ("/p-owner/addressbook/c2.vcf".into(), card("c2")),
                ("/p-owner/addressbook/c3.vcf".into(), card("c3")),
            ],
        };
        let seen = shared_with(&b, &owner, &book);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].record["id"], "c1");
        assert_eq!(seen[0].record["owner"], "a@x.test");
        assert_eq!(seen[0].permission, "read-write");
        assert_eq!(
            seen[0].record["shares"],
            json!([{ "principal": "b@x.test", "permission": "read-write", "sharedAt": now }])
        );
        let seen = shared_with(&c, &owner, &book);
        assert_eq!(seen.len(), 1);
        assert_eq!(
            (seen[0].record["id"].as_str(), seen[0].permission.as_str()),
            (Some("c2"), "read")
        );
        // a mailbox made again under the same address has a new service user and no grant
        assert!(shared_with(&session("p-b2", "b@x.test"), &owner, &book).is_empty());
        assert_eq!(grantees_of(shares.values().flatten()), "p-b,p-c");
    }

    #[test]
    fn a_card_without_a_safe_uid_takes_its_file_name() {
        let rec = parse_card(
            "BEGIN:VCARD\nUID:../x\nFN:A\nEND:VCARD",
            "/p/addressbook/k9.vcf",
        )
        .unwrap();
        assert_eq!(rec["id"], "k9");
        assert!(parse_card("BEGIN:VCALENDAR\nEND:VCALENDAR", "x.ics").is_none());
    }
}
