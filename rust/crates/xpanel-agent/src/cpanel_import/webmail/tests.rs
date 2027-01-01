use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;
use crate::test_dir::TestDir;

const MAILBOX: &str = "info@shop.example";
const PRINCIPAL: &str = "33333333-3333-4333-8333-333333333333";
/// A card with two addresses, a name in Arabic, and lines that this panel does not show.
const ARABIC: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:\u{62e}\u{627}\u{644}\u{62f};\u{644}\u{64a}\u{644}\u{649};;;\r\nFN:\u{644}\u{64a}\u{644}\u{649} \u{62e}\u{627}\u{644}\u{62f}\r\nEMAIL;TYPE=INTERNET;TYPE=HOME:laila@elsewhere.example\r\nitem1.EMAIL;TYPE=WORK:laila@work.example\r\nitem1.X-ABLABEL:Work\r\nADR;TYPE=HOME:;;Street 5;Town;;;\r\nNOTE:Met in May\\, twice\r\nEND:VCARD\r\n";

fn card(id: u64, name: &str, email: &str, vcard: &str, groups: &[u64]) -> Card {
    Card {
        id,
        name: name.to_owned(),
        email: email.to_owned(),
        vcard: vcard.to_owned(),
        groups: groups.to_vec(),
        ..Card::default()
    }
}

/// One mailbox with a card of each kind and two groups, as a server's Roundcube has it.
fn book() -> Webmail {
    Webmail {
        stores: BTreeSet::from(["roundcube".to_owned()]),
        users: vec![User {
            store: "roundcube".to_owned(),
            login: MAILBOX.to_owned(),
            contacts: 3,
            groups: 2,
            identities: 1,
            whole: true,
            cards: vec![
                card(4, "", "", ARABIC, &[7, 8]),
                card(5, "Bob", "bob@one.example, bob@two.example", "", &[7]),
                card(9, "Gone", "gone@one.example", "", &[]),
            ],
            names: vec![
                (7, "\u{639}\u{627}\u{626}\u{644}\u{629}".to_owned()),
                (8, "Work".to_owned()),
            ],
            senders: vec![Sender {
                id: 1,
                standard: true,
                name: "The Shop".to_owned(),
                email: MAILBOX.to_owned(),
                html: true,
                signature: "<p>Best</p><script>x()</script>".to_owned(),
                ..Sender::default()
            }],
            ..User::default()
        }],
        left: Vec::new(),
    }
}

fn plan_with(mailboxes: Value) -> ReadResult {
    ReadResult {
        plan: json!({ "format": "hestia", "sourceUsername": "bob", "mailboxes": mailboxes, "warnings": [] }),
        unmapped: Vec::new(),
        certificates: Vec::new(),
        dkim: Default::default(),
        user_ini: Vec::new(),
    }
}

/// The notices of a plan, code and text.
fn notes(read: &ReadResult) -> Vec<(String, String)> {
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let list = read.plan["warnings"].as_array().cloned();
    list.unwrap_or_default()
        .iter()
        .map(|w| (word(&w["code"]), word(&w["message"])))
        .collect()
}

#[test]
fn what_stays_in_the_old_calendar_server_is_named() {
    let dir = TestDir::new("xpanel-webmail-calendars");
    let held = json!([{ "user": MAILBOX, "entries": 3 }, { "user": "bob", "entries": 1 }]);
    let left = |mailboxes: Value, held: &Value| {
        let mut read = plan_with(mailboxes);
        read.plan["webmailCalendars"] = held.clone();
        settle(&mut read, &dir, &uuid::Uuid::new_v4().to_string()).unwrap();
        let said = notes(&read).into_iter();
        let said = said.filter(|(code, _)| code == "webmail-calendars-not-imported");
        let said: Vec<String> = said.map(|(_, message)| message).collect();
        (read.plan["webmailCalendars"].clone(), said)
    };
    let own = json!({ "address": MAILBOX, "mainInbox": true });
    assert_eq!(left(json!([own]), &held), (json!([]), vec![]));
    // Without an inbox of its own the account has no mailbox for what its login keeps.
    let (rows, said) = left(json!([{ "address": MAILBOX }]), &held);
    assert_eq!(rows, json!([{ "user": "bob", "entries": 1 }]));
    assert!(
        said.len() == 1 && said[0].contains(": bob (1);"),
        "{said:?}"
    );
    let more = json!([{ "left": "attachments", "entries": 2 }, { "left": "shares" }]);
    let (rows, said) = left(json!([own]), &more);
    assert_eq!((rows, said.len()), (more, 2));
    assert!(said[0].contains(": 2;"), "{said:?}");
}

// ---- the store ---------------------------------------------------------------------------------

/// The address book and the calendars of a mailbox as Radicale answers for them, on a socket in a test folder.
#[derive(Default)]
struct Dav {
    /// What each calendar was made with, and its entries.
    calendars: BTreeMap<String, (String, BTreeMap<String, String>)>,
    made: bool,
    groups: String,
    items: BTreeMap<String, String>,
    /// A word that no card may hold.
    refuses: Option<&'static str>,
}

fn dav(dir: &Path) -> (Session, Arc<Mutex<Dav>>) {
    let user = dir.join("alice").display().to_string();
    // The launcher makes the default one before it answers.
    let calendars = BTreeMap::from([("calendar".to_owned(), Default::default())]);
    let held = Arc::new(Mutex::new(Dav {
        calendars,
        ..Dav::default()
    }));
    let listener = tokio::net::UnixListener::bind(format!("{user}.sock")).unwrap();
    let store = held.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                let Some((head, _)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head.split("Content-Length: ").nth(1).unwrap();
                let length: usize = length.lines().next().unwrap().trim().parse().unwrap();
                if raw.len() >= head.len() + 4 + length {
                    break;
                }
            }
            let text = String::from_utf8(raw).unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            let mut words = head.split(' ');
            let (method, path) = (words.next().unwrap(), words.next().unwrap());
            let (status, said) = answer(&mut store.lock().unwrap(), method, path, head, body);
            let reply = format!(
                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\n\r\n{said}",
                said.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let session = Session {
        user,
        principal: PRINCIPAL.to_owned(),
        mailbox: MAILBOX.to_owned(),
    };
    (session, held)
}

fn answer(dav: &mut Dav, method: &str, path: &str, head: &str, body: &str) -> (u16, String) {
    let name = path.rsplit('/').next().unwrap().to_owned();
    let calendar = path.split('/').nth(2).unwrap_or_default();
    let refused = dav.refuses.is_some_and(|word| body.contains(word));
    let uid = |text: &str| {
        text.lines()
            .find(|l| l.starts_with("UID:"))
            .map(str::to_owned)
    };
    match method {
        "MKCALENDAR" if dav.calendars.contains_key(calendar) => (409, String::new()),
        "MKCALENDAR" => {
            let made = (body.to_owned(), BTreeMap::new());
            dav.calendars.insert(calendar.to_owned(), made);
            (201, String::new())
        }
        "PUT" if name.ends_with(".ics") => {
            let Some((_, entries)) = dav.calendars.get_mut(calendar) else {
                return (409, String::new());
            };
            if refused {
                return (400, String::new());
            }
            if entries.contains_key(&name) {
                return (412, String::new());
            }
            if entries.values().any(|text| uid(text) == uid(body)) {
                return (409, String::new());
            }
            entries.insert(name, body.to_owned());
            (201, String::new())
        }
        "GET" => {
            let items: Vec<Value> = dav
                .items
                .iter()
                .map(|(href, text)| json!({ "href": href, "text": text }))
                .collect();
            let props =
                json!({ "tag": "VADDRESSBOOK", "{urn:xpanel:dav}contact-groups": dav.groups });
            let own = json!({ "owner": PRINCIPAL, "name": "addressbook", "props": props, "items": items });
            let held = if dav.made { vec![own] } else { Vec::new() };
            (200, json!({ "collections": held }).to_string())
        }
        "MKCOL" => {
            dav.made = true;
            (201, String::new())
        }
        "PROPPATCH" => {
            let doc = body.split("<X:contact-groups>").nth(1).unwrap();
            let doc = doc.split("</X:contact-groups>").next().unwrap();
            dav.groups = doc.replace("&quot;", "\"").replace("&amp;", "&");
            (207, String::new())
        }
        "PUT" if refused => (400, String::new()),
        "PUT" if head.contains("If-None-Match: *") && dav.items.contains_key(&name) => {
            (412, String::new())
        }
        "PUT" => {
            dav.items.insert(name, body.to_owned());
            (201, String::new())
        }
        _ => (405, String::new()),
    }
}

fn mailbox(dir: &Path) -> ResolvedMailbox {
    let snapshot: crate::ports::StateSnapshot = serde_json::from_value(json!({
        "accounts": [{ "id": "11111111-1111-4111-8111-111111111111", "username": "alice", "uid": nix::unistd::getuid().as_raw(), "gid": nix::unistd::getgid().as_raw(),
            "home": dir.join("home"), "primaryDomain": "shop.example", "status": "active",
            "planId": "p", "contactEmail": "a@shop.example", "ipv4": "192.0.2.10",
            "shell": "none", "createdAt": "2026-01-01T00:00:00.000Z" }],
        "serviceUsers": [],
    }))
    .unwrap();
    ResolvedMailbox {
        shared: Default::default(),
        account: snapshot.accounts[0].clone(),
        email: MAILBOX.to_owned(),
        local_part: "info".to_owned(),
        domain: "shop.example".to_owned(),
        maildir: dir.join("mail"),
        state_dir: dir.join("info%40shop.example"),
    }
}

fn asked(from: Value, import: &str) -> Asked {
    Asked::parse(&json!({ "body": { "import": import, "from": from } })).unwrap()
}

#[tokio::test]
async fn contacts_come_once_and_what_their_user_changed_or_deleted_here_stays() {
    let dir = TestDir::new("xpanel-webmail");
    let (session, store) = dav(&dir);
    let ctx = mailbox(&dir);
    let import = uuid::Uuid::new_v4().to_string();
    beside::keep(&dir, &import, beside::WEBMAIL, &json!(book())).unwrap();
    let asked = asked(
        json!({ "kind": "kept", "login": "bob", "inbox": null }),
        &import,
    );
    let run = || bring(&dir, &ctx, session.clone(), &asked, 0);

    let done = run().await.unwrap();
    assert_eq!((done.contacts, done.before, done.plain), (3, 0, 0));
    assert_eq!((done.identities, done.identities_left), (1, 0));
    assert_eq!(done.next, None);
    let cards: Vec<Value> = {
        let held = store.lock().unwrap();
        assert!(held.groups.contains("\u{639}\u{627}\u{626}\u{644}\u{629}"));
        held.items
            .iter()
            .map(|(href, text)| parse_card(text, href).unwrap())
            .collect()
    };
    let named = |name: &str| cards.iter().find(|c| c["fullName"] == name).unwrap();
    let laila = named("\u{644}\u{64a}\u{644}\u{649} \u{62e}\u{627}\u{644}\u{62f}");
    assert_eq!(laila["email"], "laila@elsewhere.example");
    assert_eq!(
        laila["groups"],
        json!(["\u{639}\u{627}\u{626}\u{644}\u{629}", "Work"])
    );
    let whole = account_calendars::unfold(laila["vcard"].as_str().unwrap()).join("\n");
    for line in [
        "N:\u{62e}\u{627}\u{644}\u{62f};\u{644}\u{64a}\u{644}\u{649};;;",
        "EMAIL;TYPE=INTERNET;TYPE=HOME:laila@elsewhere.example",
        "item1.EMAIL;TYPE=WORK:laila@work.example",
        "item1.X-ABLABEL:Work",
        "ADR;TYPE=HOME:;;Street 5;Town;;;",
        "NOTE:Met in May\\, twice",
    ] {
        assert!(whole.lines().any(|l| l == line), "{line} in {whole}");
    }
    let bob = named("Bob")["vcard"].as_str().unwrap().to_owned();
    assert!(
        bob.contains("bob@one.example") && bob.contains("bob@two.example"),
        "{bob}"
    );
    let saved = ctx.state_dir.join("identities.json");
    let sender = std::fs::read_to_string(&saved).unwrap();
    assert!(
        sender.contains("The Shop") && sender.contains("Best"),
        "{sender}"
    );
    assert!(
        !sender.contains("script"),
        "a signature is cleaned: {sender}"
    );

    // The memory of what came holds numbers and no word of a contact.
    let memory = std::fs::read_to_string(Ledger::path(&ctx)).unwrap();
    assert!(
        memory.contains("roundcube:4") && !memory.contains('@'),
        "{memory}"
    );
    let mode = std::fs::metadata(Ledger::path(&ctx))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // The user changes one contact, deletes another with a group, and removes the identity.
    {
        let mut held = store.lock().unwrap();
        let of = |held: &Dav, word: &str| {
            let found = held.items.iter().find(|(_, text)| text.contains(word));
            found.unwrap().0.clone()
        };
        let gone = of(&held, "gone@one.example");
        held.items.remove(&gone);
        let changed = of(&held, "bob@one.example");
        let text = held.items[&changed].replace("FN:Bob", "FN:Robert");
        held.items.insert(changed, text);
        held.groups = "[]".to_owned();
        for text in held.items.values_mut() {
            *text = text
                .lines()
                .filter(|l| !l.starts_with("CATEGORIES"))
                .map(|l| format!("{l}\r\n"))
                .collect();
        }
    }
    std::fs::write(&saved, "[]").unwrap();
    let there = store.lock().unwrap().items.clone();
    let done = run().await.unwrap();
    assert_eq!((done.contacts, done.before, done.identities), (0, 3, 0));
    assert_eq!(store.lock().unwrap().items, there);
    assert_eq!(store.lock().unwrap().groups, "[]");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "[]");

    // A run that ended before it could remember what it brought adds nothing twice.
    std::fs::remove_file(Ledger::path(&ctx)).unwrap();
    let done = run().await.unwrap();
    assert_eq!(
        (done.contacts, done.before),
        (1, 2),
        "only the deleted one is unknown then"
    );

    // A mailbox made again under the same address starts anew.
    let again = Session {
        principal: "44444444-4444-4444-8444-444444444444".to_owned(),
        ..session.clone()
    };
    assert!(
        Ledger::open(&ctx, &again.principal)
            .unwrap()
            .contacts
            .is_empty()
    );
}

#[tokio::test]
async fn a_card_that_the_store_refuses_comes_with_its_fields_and_is_counted() {
    let dir = TestDir::new("xpanel-webmail-refused");
    let (session, store) = dav(&dir);
    store.lock().unwrap().refuses = Some("Street 5");
    let ctx = mailbox(&dir);
    let import = uuid::Uuid::new_v4().to_string();
    let mut held = book();
    held.users[0].cards[1].large = true;
    held.users[0].names.push((11, "\u{202e}\u{7}".to_owned()));
    held.users[0].names.push((12, "g".repeat(80)));
    held.users[0].senders.push(Sender {
        id: 2,
        email: "boss@shop.example".to_owned(),
        ..Sender::default()
    });
    held.users[0].senders.push(Sender {
        id: 3,
        name: "Desk\u{202e}".to_owned(),
        bcc: "x@shop.example".to_owned(),
        signature: "s".repeat(20_001),
        ..Sender::default()
    });
    beside::keep(&dir, &import, beside::WEBMAIL, &json!(held)).unwrap();
    let asked = asked(json!({ "kind": "kept" }), &import);
    let done = bring(&dir, &ctx, session, &asked, 0).await.unwrap();
    assert_eq!((done.contacts, done.plain), (3, 2));
    assert_eq!((done.groups_left, done.groups_changed), (1, 1));
    assert_eq!((done.identities, done.identities_other), (2, 1));
    assert!(done.identity_parts > 0);
    let held = store.lock().unwrap();
    let laila = held
        .items
        .values()
        .find(|t| t.contains("laila@elsewhere.example"))
        .unwrap();
    assert!(!laila.contains("Street 5"), "{laila}");
    let said = json!(done).to_string();
    assert!(!said.contains('@'), "counts only: {said}");
}

#[test]
fn a_long_address_book_comes_page_by_page() {
    let mut found = book();
    let many = (1..=250).map(|n| card(n, &format!("c{n}"), "", "", &[]));
    found.users[0].cards = many.collect();
    let logins = [MAILBOX.to_owned()];
    let mut after = 0;
    let mut seen = Vec::new();
    loop {
        let page = Page::of(found.clone(), &logins, after);
        assert_eq!(
            page.senders.len(),
            usize::from(after == 0),
            "identities come once"
        );
        seen.push(page.cards.len());
        after = page.cards.last().unwrap().id;
        if page.next.is_none() {
            break;
        }
    }
    assert_eq!((seen, after), (vec![100, 100, 50], 250));
    assert!(
        Page::of(found, &["other@shop.example".to_owned()], 0)
            .cards
            .is_empty()
    );
}

// ---- what the review says ------------------------------------------------------------------------

#[test]
fn the_plan_holds_counts_and_the_review_names_what_stays() {
    let dir = TestDir::new("xpanel-webmail-review");
    let id = uuid::Uuid::new_v4().to_string();
    let mut found = book();
    found.users[0].settings = true;
    found.users.push(User {
        login: "big@shop.example".to_owned(),
        contacts: 90_000,
        ..User::default()
    });
    found.users.push(User {
        login: "bob".to_owned(),
        contacts: 2,
        whole: true,
        ..User::default()
    });
    found.users.push(User {
        login: "old@shop.example".to_owned(),
        contacts: 1,
        whole: true,
        ..User::default()
    });
    for (what, detail) in [
        ("webmail", "SnappyMail"),
        ("others", "2"),
        ("collected", "3"),
        ("remote", "db.example.net"),
        ("horde", "4"),
    ] {
        found.left.push((what.to_owned(), detail.to_owned()));
    }
    beside::keep(&dir, &id, beside::WEBMAIL, &json!(found)).unwrap();
    let boxes = json!([{ "address": MAILBOX }, { "address": "big@shop.example" }, { "address": "bob@shop.example", "mainInbox": true }]);
    let mut read = plan_with(boxes);
    settle(&mut read, &dir, &id).unwrap();
    assert_eq!(
        read.plan["webmail"],
        json!([
            { "mailbox": "bob@shop.example", "contacts": 2, "groups": 0, "identities": 0 },
            { "mailbox": MAILBOX, "contacts": 3, "groups": 2, "identities": 1 },
        ])
    );
    assert_eq!(
        read.plan["webmailFrom"],
        json!({ "kind": "kept", "login": "bob", "inbox": "bob@shop.example" })
    );
    let said = notes(&read);
    let names = |code: &str, words: &str| said.iter().any(|(c, m)| c == code && m.contains(words));
    assert!(
        names("webmail-contacts-not-imported", "big@shop.example (90000)"),
        "{said:?}"
    );
    assert!(names(
        "webmail-contacts-not-imported",
        "without a mailbox in the account stay there: 1"
    ));
    for words in [
        "SnappyMail",
        "another mail server stay there: 2",
        "such addresses: 3",
        "db.example.net",
    ] {
        assert!(
            names("webmail-contacts-not-imported", words),
            "{words}: {said:?}"
        );
    }
    assert!(names("webmail-settings-not-carried", "the old webmail: 1;"));
    assert!(names("webmail-calendars-not-imported", "who have some: 4"));
    let plan = read.plan.to_string();
    assert!(
        !plan.contains("laila") && !plan.contains("The Shop"),
        "no contact in a plan"
    );

    // A source without a webmail, and a file that was never asked for.
    let empty = uuid::Uuid::new_v4().to_string();
    beside::keep(
        &dir,
        &empty,
        beside::WEBMAIL,
        &json!(parse("read\n").unwrap()),
    )
    .unwrap();
    let mut read = plan_with(json!([{ "address": MAILBOX }]));
    settle(&mut read, &dir, &empty).unwrap();
    assert_eq!(read.plan["webmail"], json!([]));
    assert!(notes(&read).is_empty());
    // A backup file says nothing of it.
    for (boxes, named) in [(json!([]), 0), (json!([{ "address": MAILBOX }]), 1)] {
        let mut read = plan_with(boxes);
        settle(&mut read, &dir, &uuid::Uuid::new_v4().to_string()).unwrap();
        assert!(read.plan.get("webmailFrom").is_none());
        assert_eq!(notes(&read).len(), named);
    }
}

#[test]
fn an_answer_that_stops_is_not_taken_for_an_empty_address_book() {
    let row = "store\troundcube\nuser\t1\t61\t0\t0\t0\t0\t1\n";
    assert!(parse(row).is_none(), "no end");
    assert!(
        parse(&format!("{row}contact\t1\t2\t4\nread\n")).is_none(),
        "a damaged row"
    );
    assert!(parse(&format!("{row}read\n")).is_some());
    let said = CommandResult {
        ok: true,
        code: 0,
        stdout: row.to_owned(),
        stderr: String::new(),
    };
    assert_eq!(heard(Ok(said)).left[0].0, "answer");
}

#[test]
fn a_place_from_the_record_is_checked() {
    let id = uuid::Uuid::new_v4().to_string();
    let server = |account: &str, domain: &str| json!({ "kind": "server", "panel": "hestia", "account": account, "domains": [domain] });
    let parsed = |from: Value| Asked::parse(&json!({ "body": { "import": id, "from": from } }));
    assert!(parsed(server("bob", "shop.example")).is_ok());
    for from in [
        server("../bob", "shop.example"),
        server("bob", "x'; touch /x; '"),
        json!({ "kind": "home", "login": "../x" }),
        json!({ "kind": "elsewhere" }),
    ] {
        assert!(parsed(from).is_err());
    }
    let mut body = json!({ "body": { "import": "../x", "from": { "kind": "kept" } } });
    assert!(Asked::parse(&body).is_err());
    body["body"]["import"] = json!(id);
    assert!(Asked::parse(&body).is_ok());
}

// ---- the forms -----------------------------------------------------------------------------------

#[test]
fn the_webmail_of_a_directadmin_backup_is_read() {
    let coded =
        |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
    let own = "\t<EMAIL>\n\t\t<USERNAME>fred</USERNAME>\n\t\t<CONTACTS>\n\t\t\t<CONTACT>\n\t\t\t\t<EMAIL>x%40one.example</EMAIL>\n\t\t\t\t<NAME>X</NAME>\n\t\t\t</CONTACT>\n\t\t</CONTACTS>\n\t</EMAIL>\n";
    let xml = format!(
        "<ROUNDCUBE>\n\t<EMAIL>\n\t\t<USERNAME>info%40shop.example</USERNAME>\n\t\t<PREFERENCES>a%3A0%3A%7B%7D</PREFERENCES>\n\t\t<INDENTITIES>\n\t\t\t<INDENTITY>\n\t\t\t\t<EMAIL>info%40shop.example</EMAIL>\n\t\t\t\t<STANDARD>1</STANDARD>\n\t\t\t\t<NAME>The+Shop</NAME>\n\t\t\t\t<REPLY-TO></REPLY-TO>\n\t\t\t\t<SIGNATURE>a+%2B+b%0Ac</SIGNATURE>\n\t\t\t\t<HTML_SIGNATURE>0</HTML_SIGNATURE>\n\t\t\t</INDENTITY>\n\t\t</INDENTITIES>\n\t\t<CONTACTS>\n\t\t\t<CONTACT>\n\t\t\t\t<EMAIL>laila%40elsewhere.example</EMAIL>\n\t\t\t\t<NAME>{}</NAME>\n\t\t\t\t<VCARD>{}</VCARD>\n\t\t\t\t<GROUPS>\n\t\t\t\t\t<GROUP>\n\t\t\t\t\t\t<NAME>Work</NAME>\n\t\t\t\t\t</GROUP>\n\t\t\t\t</GROUPS>\n\t\t\t</CONTACT>\n\t\t\t<CONTACT>\n\t\t\t\t<EMAIL>bob%40one.example</EMAIL>\n\t\t\t\t<FIRSTNAME>Bob</FIRSTNAME>\n\t\t\t\t<SURNAME>B</SURNAME>\n\t\t\t\t<GROUPS>\n\t\t\t\t\t<GROUP>\n\t\t\t\t\t\t<NAME>Work</NAME>\n\t\t\t\t\t</GROUP>\n\t\t\t\t</GROUPS>\n\t\t\t</CONTACT>\n\t\t</CONTACTS>\n\t</EMAIL>\n{own}</ROUNDCUBE>\n",
        coded("\u{644}\u{64a}\u{644}\u{649}"),
        coded(ARABIC),
    );
    let mut out = Webmail::default();
    read_directadmin(&mut out, &mut xml.as_bytes()).unwrap();
    // The file of the account's second domain lists its own login once more.
    read_directadmin(
        &mut out,
        &mut format!("<ROUNDCUBE>\n{own}</ROUNDCUBE>\n").as_bytes(),
    )
    .unwrap();
    assert_eq!(out.users.len(), 2);
    let info = &out.users[0];
    assert_eq!(
        (info.login.as_str(), info.contacts, info.groups),
        (MAILBOX, 2, 1)
    );
    assert_eq!(info.cards[0].vcard, ARABIC);
    assert_eq!(info.cards[1].first, "Bob");
    assert_eq!(
        (info.cards[0].groups.clone(), info.cards[1].groups.clone()),
        (vec![1], vec![1])
    );
    let sender = &info.senders[0];
    assert!(sender.standard && !sender.html);
    assert_eq!(
        (sender.name.as_str(), sender.signature.as_str()),
        ("The Shop", "a + b\nc")
    );
    assert_eq!(
        (out.users[1].login.as_str(), out.users[1].cards[0].id),
        ("fred", 3)
    );

    // A backup without contacts holds the tags alone.
    let mut empty = Webmail::default();
    read_directadmin(&mut empty, &mut &b"<ROUNDCUBE>\n</ROUNDCUBE>\n"[..]).unwrap();
    assert!(empty.users.is_empty() && empty.left.is_empty());

    // The plan gives the account's own login to its own inbox, and never holds the rows.
    let dir = TestDir::new("xpanel-webmail-directadmin");
    let id = uuid::Uuid::new_v4().to_string();
    let boxes =
        json!([{ "address": MAILBOX }, { "address": "fred@shop.example", "mainInbox": true }]);
    let mut read = plan_with(boxes);
    read.plan[IN_PLAN] = json!(out);
    // What the server answered of itself did not reach its webmail's database.
    let unread = Webmail {
        left: vec![("answer".to_owned(), String::new())],
        ..Webmail::default()
    };
    beside::keep(&dir, &id, beside::WEBMAIL, &json!(unread)).unwrap();
    settle(&mut read, &dir, &id).unwrap();
    assert!(read.plan.get(IN_PLAN).is_none());
    assert_eq!(
        read.plan["webmail"][0],
        json!({ "mailbox": "fred@shop.example", "contacts": 1, "groups": 0, "identities": 0 })
    );
    assert_eq!(kept(&dir, &id).unwrap().unwrap(), out);
    assert!(notes(&read).is_empty());

    // The backup holds Roundcube's alone: what the server said of another webmail comes beside it, and what it said of
    // Roundcube itself is the newer one.
    let own = |store: &str| User {
        store: store.to_owned(),
        login: MAILBOX.to_owned(),
        contacts: 5,
        whole: true,
        ..User::default()
    };
    for (stores, contacts) in [
        (vec!["snappymail"], 7),
        (vec!["roundcube", "snappymail"], 10),
    ] {
        let said = Webmail {
            users: stores.iter().map(|s| own(s)).collect(),
            stores: stores.iter().map(|s| (*s).to_owned()).collect(),
            left: Vec::new(),
        };
        beside::keep(&dir, &id, beside::WEBMAIL, &json!(said)).unwrap();
        let mut read = plan_with(json!([{ "address": MAILBOX }]));
        read.plan[IN_PLAN] = json!(out);
        settle(&mut read, &dir, &id).unwrap();
        assert_eq!(read.plan["webmail"][0]["contacts"], contacts, "{stores:?}");
    }
}

/// A webmail file as cPanel's Roundcube makes it.
fn roundcube_file(at: &Path, contacts: usize) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(at).unwrap();
    db.execute_batch(
        "CREATE TABLE contacts (contact_id integer PRIMARY KEY, user_id integer NOT NULL, changed datetime, del tinyint NOT NULL default 0, name varchar(128) NOT NULL default '', email text NOT NULL default '', firstname varchar(128) NOT NULL default '', surname varchar(128) NOT NULL default '', vcard text NOT NULL default '', words text NOT NULL default '');
         CREATE TABLE contactgroups (contactgroup_id integer PRIMARY KEY, user_id integer NOT NULL default 0, changed datetime, del tinyint NOT NULL default 0, name varchar(128) NOT NULL default '');
         CREATE TABLE contactgroupmembers (contactgroup_id integer NOT NULL, contact_id integer NOT NULL default 0, created datetime);
         CREATE TABLE identities (identity_id integer PRIMARY KEY, user_id integer NOT NULL default 0, changed datetime, del tinyint NOT NULL default 0, standard tinyint NOT NULL default 0, name varchar(128) NOT NULL default '', organization varchar(128) default '', email varchar(128) NOT NULL default '', \"reply-to\" varchar(128) NOT NULL default '', bcc varchar(128) NOT NULL default '', signature text NOT NULL default '', html_signature tinyint NOT NULL default 0);
         INSERT INTO contactgroups VALUES (1, 1, '', 0, 'Work'), (2, 1, '', 1, 'Old');
         INSERT INTO contactgroupmembers VALUES (1, 1, ''), (2, 1, '');
         INSERT INTO identities VALUES (1, 1, '', 0, 1, 'The Shop', NULL, 'info@shop.example', '', '', 'Best', 0), (2, 1, '', 1, 0, 'Old', '', 'info@shop.example', '', '', '', 0);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO contacts (contact_id, user_id, name, email, vcard) VALUES (1, 1, '', '', ?1)",
        [ARABIC],
    )
    .unwrap();
    for n in 2..=contacts {
        db.execute(
            "INSERT INTO contacts (contact_id, user_id, name, email) VALUES (?1, 1, ?2, ?3)",
            (n as i64, format!("c{n}"), format!("c{n}@one.example")),
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO contacts (user_id, del, name) VALUES (1, 1, 'Deleted')",
        (),
    )
    .unwrap();
}

#[tokio::test]
async fn the_webmail_file_of_a_cpanel_mailbox_comes_from_the_home() {
    let dir = TestDir::new("xpanel-webmail-cpanel");
    let (session, store) = dav(&dir);
    let ctx = mailbox(&dir);
    let import = uuid::Uuid::new_v4().to_string();
    let file = dir.join("home/etc/shop.example/info.rcube.db");
    // The mailbox is the account's own inbox, so a file under its login is its as well.
    let asked = asked(
        json!({ "kind": "home", "login": "bob", "inbox": MAILBOX }),
        &import,
    );
    let run = |after| bring(&dir, &ctx, session.clone(), &asked, after);
    let refused = async || {
        let done = run(0).await.unwrap();
        (done.unread, done.contacts, done.before)
    };

    // A mailbox that never opened its webmail.
    let done = run(0).await.unwrap();
    assert_eq!((done.contacts, done.next), (0, None));

    roundcube_file(&file, 101);
    roundcube_file(&dir.join("home/etc/bob.rcube.db"), 1);
    let done = run(0).await.unwrap();
    assert_eq!((done.contacts, done.identities), (100, 2));
    assert_eq!((done.held, done.unread), (Some(102), 0));
    let after = done.next.unwrap();
    let done = run(after).await.unwrap();
    assert_eq!((done.contacts, done.identities, done.next), (2, 0, None));
    assert_eq!(done.held, None, "said once");
    {
        let held = store.lock().unwrap();
        assert_eq!(held.items.len(), 102);
        assert!(held.items.values().all(|t| !t.contains("Deleted")));
        assert_eq!(
            held.items
                .values()
                .filter(|t| t.contains("CATEGORIES:Work"))
                .count(),
            2
        );
        assert!(!held.groups.contains("Old"));
    }
    let left = std::fs::read_dir(&ctx.state_dir).unwrap().flatten();
    let left: Vec<_> = left.map(|e| e.file_name()).collect();
    assert!(
        left.iter()
            .all(|n| !n.to_string_lossy().contains("database")),
        "the copy goes: {left:?}"
    );

    // Its owner can put anything in its place: only a plain file of this kind is read, and the other one still comes.
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", &file).unwrap();
    assert_eq!(refused().await, (1, 0, 1));
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, "no database").unwrap();
    assert_eq!(refused().await, (1, 0, 1));
    std::fs::remove_file(&file).unwrap();
    std::fs::hard_link(dir.join("home/etc/bob.rcube.db"), &file).unwrap();
    assert_eq!(refused().await, (2, 0, 0), "two names of one file");
    std::fs::remove_file(&file).unwrap();
    nix::unistd::mkfifo(&file, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), run(0)).await;
    // A reader that waits at the pipe goes on with this, so the test ends when it fails too.
    let _partner = std::os::unix::fs::OpenOptionsExt::custom_flags(
        std::fs::OpenOptions::new().write(true),
        libc::O_NONBLOCK,
    )
    .open(&file);
    assert!(
        answer.is_ok_and(|done| done.is_ok_and(|done| done.unread == 1)),
        "a pipe is refused at once"
    );
    std::fs::remove_file(&file).unwrap();

    // Without a place for the copy it is this server that cannot read, which is no fault of the file.
    let (home, private) = (dir.join("home"), dir.join("nowhere"));
    let uid = ctx.account.account.uid;
    let own = read_file(&home, &home.join("etc/bob.rcube.db"), uid, &private, 0);
    assert_eq!(own.err().map(|e| e.kind()), Some(ErrorKind::Other));
}

/// The files are in the form cPanel 11.138 gave them.
#[tokio::test]
async fn the_calendars_and_address_books_of_a_cpanel_mailbox_come_once_with_their_names() {
    let dir = TestDir::new("xpanel-webmail-caldav");
    let (session, store) = dav(&dir);
    store.lock().unwrap().refuses = Some("FREQ=SOMETIMES");
    let ctx = mailbox(&dir);
    let uid = ctx.account.account.uid;
    let home = dir.join("home");
    let import = uuid::Uuid::new_v4().to_string();
    let from = json!({ "kind": "home", "login": "bob", "inbox": MAILBOX });
    let asked = asked(from, &import);
    let put = |file: &str, text: &str| {
        let at = home.join(".caldav").join(file);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    };
    let entry = |kind: &str, lines: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:{kind}\r\n{lines}\r\nEND:{kind}\r\nEND:VCALENDAR\r\n"
        )
    };
    let event = |uid: &str, more: &str| {
        entry(
            "VEVENT",
            &format!("UID:{uid}\r\nDTSTART:20270106T090000Z\r\nSUMMARY:{uid}{more}"),
        )
    };
    let card = |uid: &str, more: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{uid}\r\nN:{uid};;;;\r\n{more}END:VCARD\r\n"
        )
    };
    // All calls of one import, as the API makes them.
    let run = async || {
        let (mut after, mut sum) = (0, serde_json::Map::new());
        loop {
            let done = bring(&dir, &ctx, session.clone(), &asked, after)
                .await
                .unwrap();
            for (key, n) in json!(done).as_object().unwrap() {
                let had = sum.get(key).and_then(Value::as_u64).unwrap_or(0);
                sum.insert(key.clone(), json!(had + n.as_u64().unwrap()));
            }
            match done.next {
                Some(next) if next > after => after = next,
                next => {
                    assert_eq!(next, None);
                    return Value::Object(sum);
                }
            }
        }
    };
    std::fs::create_dir_all(&home).unwrap();
    assert_eq!(
        run().await["entries"],
        0,
        "a home without a calendar server"
    );

    put(
        "info@shop.example/.metadata",
        "[w1]\ntype VCALENDAR\ndisplayname \u{639}\u{645}\u{644} & co\ncalendar-color #ff6c2c\n[t1]\ntype VTODO\ndisplayname To do\n[b2]\ntype VADDRESSBOOK\ndisplayname Friends\n",
    );
    put(
        "info@shop.example/calendar/a.ics",
        &event(
            "a",
            "\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM",
        ),
    );
    put(
        "info@shop.example/calendar/\u{639}\u{645}\u{644}.ics",
        &entry("VEVENT", "DTSTART;VALUE=DATE:20270106"),
    );
    put(
        "info@shop.example/calendar/task.ics",
        &entry("VTODO", "UID:task\r\nSUMMARY:Buy"),
    );
    let two = event("two-a", "").replace("END:VCALENDAR\r\n", "")
        + event("two-b", "").split_once("PRODID:x\r\n").unwrap().1;
    put("info@shop.example/calendar/two.ics", &two);
    put(
        "info@shop.example/calendar/rule.ics",
        &event("rule", "\r\nRRULE:FREQ=SOMETIMES"),
    );
    put(
        "info@shop.example/calendar/old-task.ics",
        &entry(
            "VTODO",
            "UID:old\r\nSUMMARY:Call\r\nDUE:20270106T100000Z\r\nRRULE:FREQ=SOMETIMES",
        ),
    );
    put("info@shop.example/calendar/empty.ics", "");
    put("info@shop.example/calendar/cut.ics", "BEGIN:VCALENDAR\r\n");
    put("info@shop.example/w1/a.ics", &event("a", ""));
    put(
        "info@shop.example/t1/t.ics",
        &entry("VTODO", "UID:t\r\nSUMMARY:List"),
    );
    put(
        "info@shop.example/addressbook/c1.vcf",
        &card("c1", "TEL:+15550100\r\n"),
    );
    put(
        "info@shop.example/addressbook/c2.vcf",
        &card("c2", "CATEGORIES:Work,Family\r\n"),
    );
    put(
        "info@shop.example/addressbook/g.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Family\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:C1\r\nEND:VCARD\r\n",
    );
    put("info@shop.example/b2/c1.vcf", &card("c1", "NOTE:other\r\n"));
    put("bob/calendar/own.ics", &event("own", ""));
    put("bob/calendar/a.ics", &event("a", ""));

    let users = [MAILBOX.to_owned(), "bob".to_owned()];
    let count = account_calendars::count(&home, &users, uid).unwrap();
    assert_eq!((count.entries, count.cards, count.unread), (10, 3, 1));
    let sum = run().await;
    let of = |key: &str| sum[key].as_u64().unwrap();
    assert_eq!((of("contacts"), of("held"), of("plain")), (3, 3, 0));
    assert_eq!(
        (of("entries"), of("entriesHeld"), of("entriesUnread")),
        (10, 10, 1)
    );
    assert_eq!(
        (of("entriesBefore"), of("entriesPlain")),
        (1, 2),
        "the second user has a, too"
    );
    {
        let held = store.lock().unwrap();
        let all: usize = held
            .calendars
            .values()
            .map(|(_, entries)| entries.len())
            .sum();
        assert_eq!(
            all as u64, count.entries,
            "what was counted is what is here"
        );
        let made = |word: &str| {
            held.calendars
                .values()
                .find(|(made, _)| made.contains(word))
                .unwrap()
        };
        let (work, entries) = made("<D:displayname>\u{639}\u{645}\u{644} &amp; co<");
        assert!(
            work.contains("#ff6c2c") && work.contains("VTODO") && entries.len() == 1,
            "{work}"
        );
        let (tasks, _) = made("<D:displayname>To do<");
        assert!(!tasks.contains("VEVENT"), "{tasks}");
        let own: Vec<&String> = held.calendars["calendar"].1.values().collect();
        let with = |word: &str| own.iter().find(|text| text.contains(word)).unwrap();
        assert!(
            with("UID:a\r\n").contains("TRIGGER:-PT15M"),
            "an entry comes whole"
        );
        assert!(with("SUMMARY:rule").contains("DTSTART:20270106T090000Z"));
        assert!(with("SUMMARY:Call").contains("DUE:20270106T100000Z"));
        assert!(!own.iter().any(|text| text.contains("SOMETIMES")));
        let cards = |word: &str| held.items.values().find(|t| t.contains(word)).unwrap();
        assert!(cards("TEL:+15550100").contains("CATEGORIES:Family"));
        assert!(cards("FN:c2").contains("CATEGORIES:Work,Family"));
        assert!(cards("NOTE:other").contains("CATEGORIES:Friends"));
    }

    // A repeat brings what is new there, and nothing that came before: not what its user deleted here either.
    put("info@shop.example/calendar/new.ics", &event("new", ""));
    let there = {
        let mut held = store.lock().unwrap();
        held.calendars
            .get_mut("calendar")
            .unwrap()
            .1
            .retain(|_, text| !text.contains("UID:a\r\n"));
        held.calendars
            .retain(|_, (made, _)| !made.contains("To do"));
        held.items.clone()
    };
    let sum = run().await;
    assert_eq!(
        (&sum["entries"], &sum["entriesBefore"], &sum["contacts"]),
        (&json!(1), &json!(11), &json!(0))
    );
    assert_eq!(store.lock().unwrap().items, there);
    assert_eq!(store.lock().unwrap().calendars.len(), 2);

    // A run that ended before it could remember what it brought finds it again under the same name.
    std::fs::remove_file(Ledger::path(&ctx)).unwrap();
    let before = store.lock().unwrap().calendars["calendar"].1.len();
    run().await;
    assert_eq!(
        store.lock().unwrap().calendars["calendar"].1.len(),
        before + 1,
        "only the deleted one"
    );
}

/// More than one page, and a file whose entries stay together.
#[test]
fn the_pages_of_a_calendar_go_on_where_the_last_one_ended() {
    let dir = TestDir::new("xpanel-webmail-caldav-pages");
    let uid = nix::unistd::getuid().as_raw();
    let at = dir.join(".caldav/info@shop.example/calendar");
    std::fs::create_dir_all(&at).unwrap();
    for n in 0..250 {
        let text = format!(
            "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:{n}-a\nEND:VTODO\nBEGIN:VTODO\nUID:{n}-b\nEND:VTODO\nEND:VCALENDAR\n"
        );
        std::fs::write(at.join(format!("{n:03}.ics")), text).unwrap();
    }
    let users = [MAILBOX.to_owned()];
    let (mut after, mut keys, mut pages) = (CALENDARS, BTreeSet::new(), 0);
    loop {
        let page = calendar_page(&dir, &users, uid, after).unwrap();
        assert_eq!(page.entries_held, (after == CALENDARS).then_some(500));
        pages += 1;
        keys.extend(page.entries.into_iter().map(|e| e.key));
        match page.next {
            Some(next) => after = next,
            None => break,
        }
    }
    assert_eq!((keys.len(), pages), (500, 5));
}

// ---- the script ----------------------------------------------------------------------------------

/// A server with HestiaCP's Roundcube below a folder, and stand-ins for the programs that tell owners, change the user
/// and ask the database.
struct Server(TestDir);

impl Server {
    fn new() -> Self {
        let server = Self(TestDir::new("xpanel-webmail-server"));
        for (name, body) in [
            (
                "namei",
                "echo \"f: $3\"; echo ' drwxr-xr-x root root /'\ncase $3 in */bin/*) echo ' -rwxr-xr-x root root x' ;; *) cat \"$ROOT/keeper\" ;; esac",
            ),
            (
                "runuser",
                "echo \"$2 $5\" >> \"$ROOT/ran\"; shift 3; exec \"$@\"",
            ),
            ("hostname", "echo mail.server.example"),
            ("ps", "echo '10 mysql mariadbd'; echo '11 bob mysqld'"),
            (
                "ss",
                "echo 'u_str LISTEN 0 80 /home/bob/x.sock 1 * 0 users:((\"mysqld\",pid=11,fd=1))'; echo 'u_str LISTEN 0 80 /run/mysqld/mysqld.sock 1 * 0 users:((\"mariadbd\",pid=10,fd=1))'",
            ),
            (
                "mariadb",
                "said=$(cat); printf '%s\\n' \"$*\" >> \"$ROOT/asked\"; printf '%s\\n' \"$MYSQL_PWD\" > \"$ROOT/pass\"; printf '%s\\n' \"$said\" >> \"$ROOT/statements\"\ncase $said in\n*information_schema.TABLES*) printf '%s\\n' turba_objects turba_sharesng kronolith_events ;;\n*information_schema.COLUMNS*) printf '%s\\n' object_id object_firstname object_email object_photo\\' ;;\n*'GROUP BY name'*) cat \"$ROOT/horde-users\" ;;\n*kronolith_events*) echo AA; echo AA; echo BB ;;\n*SHA2*) cat \"$ROOT/horde-rows\" ;;\n*'SHOW TABLES'*) echo rainloop_ab_contacts ;;\n*rainloop_users*) cat \"$ROOT/snappy-users\" ;;\n*rainloop_ab_*) cat \"$ROOT/snappy-rows\" ;;\n*collected_addresses*) cat \"$ROOT/collected\" ;;\n*'u.mail_host'*) cat \"$ROOT/users\" ;;\n*\"'contact'\"*) cat \"$ROOT/rows\" ;;\n*\"'identity'\"*) cat \"$ROOT/senders\" ;;\nesac 2>/dev/null\n[ -e \"$ROOT/cut\" ] || echo end",
            ),
        ] {
            let at = format!("bin/{name}");
            server.file(&at, &format!("#!/bin/bash\n{body}\n"));
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(server.0.join(at), mode).unwrap();
        }
        server.file("keeper", " drwxr-x--- hestiamail www-data roundcube\n -rw-r----- hestiamail www-data config.inc.php\n");
        server.file(
            "usr/local/hestia/data/users/bob/mail.conf",
            "DOMAIN='shop.example' ANTIVIRUS='yes'\n",
        );
        server.dsn("mysql://roundcube:p%40ss%2Fw@localhost/roundcube");
        let h = |text: &str| hex::encode_upper(text);
        server.file(
            "users",
            &format!(
                "1\t{}\tx{}\t2\t1\t1\t900\t1\n2\t{}\tx{}\t5\t0\t0\t100\t0\n3\t{}\tx\t70000\t0\t0\t99999999\t0\n",
                h(MAILBOX), h("localhost"), h(MAILBOX), h("mail.elsewhere.example"), h("big@shop.example"),
            ),
        );
        server.file(
            "rows",
            &format!(
                "group\t1\t7\t{}\nmember\t7\t4\ncontact\t1\t4\t\t\t\t\t{}\t0\ncontact\t1\t5\t{}\t{}\t\t\t\t1\n",
                h("Work"), h(ARABIC), h("Bob"), h("bob@one.example"),
            ),
        );
        server.file(
            "senders",
            &format!(
                "identity\t1\t1\t1\t{}\t\t{}\t\t\t0\t{}\n",
                h("The Shop"),
                h(MAILBOX),
                h("Best")
            ),
        );
        server
    }

    fn file(&self, path: &str, text: &str) {
        let at = self.0.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    fn dsn(&self, address: &str) {
        self.file(
            "etc/roundcube/config.inc.php",
            &format!("<?php\n$config = [];\n// $config['db_dsnw'] = 'mysql://a:b@localhost/none';\n$config['db_dsnw'] = '{address}';\n$config['imap_host'] = 'localhost:143';\n"),
        );
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    fn said(&self, domains: Option<&[String]>, words: &[&str]) -> String {
        let root = self.0.display().to_string();
        let mut text = script(domains);
        for path in [
            "/usr/local/hestia",
            "/usr/local/vesta",
            "/var/lib/xpanel-inplace",
            "/etc/roundcube",
            "/etc/psa-webmail",
            "/var/lib/snappymail",
            "/usr/bin/mariadb",
            "/usr/bin/mysql",
        ] {
            let at = if path.starts_with("/usr/bin") {
                path.replace("/usr", &root)
            } else {
                format!("{root}{path}")
            };
            text = text.replace(path, &at);
        }
        let text = text.replace("export PATH=", &format!("export PATH={root}/bin:"));
        let mut ran = Command::new("bash")
            .args(["-s", "--", "webmail"])
            .args(words)
            .env("ROOT", &root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // A script that ends early does not read the rest of itself.
        let _ = ran.stdin.take().unwrap().write_all(text.as_bytes());
        String::from_utf8(ran.wait_with_output().unwrap().stdout).unwrap()
    }
}

#[test]
fn roundcube_on_a_server_is_asked_as_the_user_who_owns_its_settings() {
    let server = Server::new();
    server.file("collected", "2\n");
    let found = parse(&server.said(None, &["hestia", "bob", "whole"])).unwrap();
    assert_eq!(found.stores, BTreeSet::from(["roundcube".to_owned()]));
    let [info, big] = &found.users[..] else {
        panic!("{:?}", found.users)
    };
    assert_eq!(
        (info.login.as_str(), info.contacts, info.whole),
        (MAILBOX, 2, true)
    );
    assert!(info.settings);
    assert_eq!(
        (
            info.cards[0].vcard.as_str(),
            info.cards[0].groups.as_slice()
        ),
        (ARABIC, &[7][..])
    );
    assert!(info.cards[1].large && info.cards[1].vcard.is_empty());
    assert_eq!(info.senders[0].signature, "Best");
    assert_eq!(
        (big.contacts, big.whole),
        (70_000, false),
        "over what a move takes along"
    );
    // The user of the same name at another mail server is counted, not taken.
    let left: Vec<(&str, &str)> = found
        .left
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(left, [("others", "1"), ("collected", "2")]);

    assert_eq!(server.read("pass"), "p@ss/w\n");
    let (asked, ran) = (server.read("asked"), server.read("ran"));
    assert!(!asked.contains("p@ss") && !ran.contains("p@ss"));
    for line in asked.lines() {
        assert!(
            line.starts_with(
                "--no-defaults --socket=/run/mysqld/mysqld.sock --user=roundcube --local-infile=0"
            ),
            "{line}"
        );
    }
    assert!(
        ran.lines().count() > 3 && ran.lines().all(|l| l.starts_with("hestiamail ")),
        "{ran}"
    );
    let statements = server.read("statements");
    assert!(statements.contains("IN ('shop.example')"), "{statements}");
    assert!(
        statements.contains("user_id IN (1)"),
        "only the ones that fit: {statements}"
    );
    let starts = |l: &str| {
        [
            "SELECT", "FROM", "JOIN", "WHERE", "(SELECT", "COALESCE", "IF(", "ORDER", "",
        ]
        .iter()
        .any(|w| l.trim().starts_with(w))
    };
    assert!(statements.lines().all(starts));

    // A conversion counts, and later asks for one mailbox at a time.
    let domains = ["shop.example".to_owned()];
    let counted = parse(&server.said(Some(&domains), &["hestia", "bob", "count"])).unwrap();
    assert!(counted.users.iter().all(|u| u.whole && u.cards.is_empty()));
    server.file(
        "users",
        &format!("1\t{}\tx\t2\t1\t1\t900\t0\n", hex::encode_upper(MAILBOX)),
    );
    std::fs::remove_file(server.0.join("statements")).unwrap();
    let said = server.said(
        Some(&domains),
        &["hestia", "bob", "page", MAILBOX, "3", "101"],
    );
    let page = parse(&said).unwrap();
    assert_eq!(
        (page.users[0].cards.len(), page.users[0].senders.len()),
        (2, 0)
    );
    let statements = server.read("statements");
    assert!(
        statements.contains(&format!("= '{}'", hex::encode(MAILBOX))),
        "{statements}"
    );
    assert!(
        statements.contains("contact_id > 3 ORDER BY contact_id LIMIT 101"),
        "{statements}"
    );
}

#[test]
fn settings_that_a_customer_or_several_users_can_change_are_not_read() {
    let file = |owner: &str, mode: &str| {
        format!(" drwxr-xr-x root root roundcube\n {mode} {owner} config.inc.php\n")
    };
    for (why, keeper) in [
        ("a customer's", file("bob bob", "-rw-r-----")),
        ("another user's", file("www-data www-data", "-rw-r-----")),
        ("open to a group", file("root www-data", "-rw-rw----")),
        ("open to all", file("hestiamail www-data", "-rw-r--rw-")),
        ("two users'", " drwxr-xr-x www-data www-data roundcube\n -rw-r----- hestiamail www-data config.inc.php\n".to_owned()),
    ] {
        let server = Server::new();
        server.file("keeper", &keeper);
        let found = parse(&server.said(None, &["hestia", "bob", "whole"])).unwrap();
        assert!(found.users.is_empty(), "{why}");
        assert_eq!(found.left[0].0, "settings", "{why}");
        assert!(server.read("ran").is_empty() && server.read("asked").is_empty(), "{why}");
    }
    // The panel's own user that is an account of it too.
    let server = Server::new();
    server.file("usr/local/hestia/data/users/hestiamail/user.conf", "");
    assert_eq!(
        parse(&server.said(None, &["hestia", "bob", "whole"]))
            .unwrap()
            .left[0]
            .0,
        "settings"
    );
}

#[test]
fn only_a_database_of_this_server_is_asked() {
    for (address, what, detail) in [
        (
            "mysql://roundcube:secret@db.example.net/roundcube",
            "remote",
            "db.example.net",
        ),
        (
            "mysql://roundcube:secret@192.0.2.9:3306/roundcube",
            "remote",
            "192.0.2.9:3306",
        ),
        (
            "pgsql://roundcube:secret@localhost/roundcube",
            "settings",
            "roundcube",
        ),
        (
            "mysql://roundcube:secret@localhost/round`cube",
            "settings",
            "roundcube",
        ),
    ] {
        let server = Server::new();
        server.dsn(address);
        let said = server.said(None, &["hestia", "bob", "whole"]);
        let found = parse(&said).unwrap();
        assert_eq!(found.left[0].0, what, "{address}");
        assert!(
            found.left[0].1.contains(detail),
            "{address}: {:?}",
            found.left
        );
        assert!(server.read("asked").is_empty(), "{address}");
        assert!(!said.contains("secret"));
    }
    for (address, way) in [
        (
            "mysql://roundcube:x@127.0.0.1:3307/roundcube",
            "--host=127.0.0.1 --protocol=tcp --port=3307",
        ),
        (
            "mysql://roundcube:x@unix(/run/my.sock)/roundcube",
            "--socket=/run/my.sock",
        ),
    ] {
        let server = Server::new();
        server.dsn(address);
        parse(&server.said(None, &["hestia", "bob", "count"])).unwrap();
        assert!(server.read("asked").contains(way), "{address}");
    }
    let server = Server::new();
    let config = server.read("etc/roundcube/config.inc.php");
    server.file(
        "etc/roundcube/config.inc.php",
        &format!("{config}$config['db_prefix'] = 'rc_; DROP';\n"),
    );
    assert_eq!(
        parse(&server.said(None, &["hestia", "bob", "whole"]))
            .unwrap()
            .left[0]
            .0,
        "settings"
    );
    server.file(
        "etc/roundcube/config.inc.php",
        &format!("{config}$config['db_prefix'] = 'rc_';\n"),
    );
    parse(&server.said(None, &["hestia", "bob", "count"])).unwrap();
    assert!(server.read("statements").contains("FROM rc_users u"));
}

#[test]
fn a_server_without_a_webmail_or_with_a_cut_answer_says_so() {
    let server = Server::new();
    server.file("cut", "");
    let found = parse(&server.said(None, &["hestia", "bob", "whole"])).unwrap();
    assert_eq!(found.left[0].0, "database");
    std::fs::remove_dir_all(server.0.join("etc/roundcube")).unwrap();
    assert_eq!(
        parse(&server.said(None, &["hestia", "bob", "whole"])),
        Some(Webmail::default())
    );
    for panel in ["aapanel", "linux", "cyberpanel", "cpanel"] {
        assert_eq!(
            parse(&server.said(None, &[panel, "bob", "whole"])),
            Some(Webmail::default()),
            "{panel}"
        );
    }
}

#[test]
fn a_cyberpanel_that_a_conversion_moved_away_is_still_asked() {
    let server = Server::new();
    let domains = ["shop.example".to_owned()];
    let said = || server.said(Some(&domains), &["cyberpanel", "shop.example", "count"]);
    assert_eq!(parse(&said()).unwrap(), Webmail::default(), "no panel");
    let base = "var/lib/xpanel-inplace/quarantine/r1/usr/local/CyberCP";
    let python = format!("{base}/bin/python");
    server.file(
        &python,
        "#!/bin/bash\ncat > /dev/null; printf 'left\\tothers\\t%s\\n' \"${2#$ROOT/}\"\n",
    );
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(server.0.join(python), mode).unwrap();
    let found = parse(&said()).unwrap();
    assert_eq!(found.left, [("others".to_owned(), base.to_owned())]);
}

/// A SQLite file that a webmail's own programs made, from its text in the fixtures.
fn made_of(sql: &str, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(at).unwrap();
    db.execute_batch(sql).unwrap();
}
const HORDE_FILE: &str = include_str!("../../../tests/fixtures/webmail/horde.sql");
/// The same address books as the script reads them from Plesk's database.
const HORDE_ROWS: &str = include_str!("../../../tests/fixtures/webmail/horde.rows");
const SNAPPYMAIL_FILE: &str = include_str!("../../../tests/fixtures/webmail/snappymail.sql");

/// The lines of the vCards of `user`, by the first address of each.
fn lines_of(user: &User) -> BTreeMap<String, Vec<String>> {
    let of = |card: &Card| {
        let entry = contact(card, MAILBOX, &[]).unwrap().0;
        let lines = card.vcard.lines().map(str::to_owned).collect();
        (entry["email"].as_str().unwrap().to_owned(), lines)
    };
    user.cards.iter().map(of).collect()
}

#[test]
fn hordes_address_books_are_the_same_from_plesks_database_and_from_cpanels_file() {
    let server = Server::new();
    server.file(
        "keeper",
        " drwxr-xr-x root root horde\n -rw-r----- root horde_sysgroup .horde.shadow\n",
    );
    server.file("etc/psa-webmail/horde/.horde.shadow", "p@ss\n");
    server.file(
        "etc/psa-webmail/horde/horde/conf.php",
        "<?php\n$conf['sql']['username'] = 'horde'; // default: 'horde'\n$conf['sql']['protocol'] = 'unix';\n$conf['sql']['socket'] = '/run/my.sock';\n$conf['sql']['port'] = null;\n$conf['sql']['database'] = 'horde';\n",
    );
    let h = |text: &str| hex::encode_upper(text);
    let big = h("big@shop.example");
    server.file(
        "horde-users",
        &format!("{0}\t4\t2\t900\n{big}\t70000\t0\t99999999\n", h(MAILBOX)),
    );
    let mine = |line: &&str| !line.contains(&h("both@shop.example"));
    let rows: Vec<&str> = HORDE_ROWS.lines().filter(mine).collect();
    server.file("horde-rows", &(rows.join("\n") + "\n"));
    let domains = ["shop.example".to_owned()];
    let said = server.said(Some(&domains), &["plesk", "shop.example", "whole"]);
    let found = parse(&said).unwrap();
    assert_eq!(found.left, [("horde".to_owned(), "2".to_owned())]);
    let [info, big] = &found.users[..] else {
        panic!("{:?}", found.users)
    };
    assert_eq!((big.contacts, big.whole), (70_000, false));
    assert_eq!((info.contacts, info.groups, info.whole), (4, 2, true));

    let of = lines_of(info);
    let laila = &of["laila@elsewhere.example"];
    for line in [
        "FN:Laila \u{62e}\u{644}\u{64a}\u{644}",
        "N:\u{62e}\u{644}\u{64a}\u{644};Laila;;;",
        "EMAIL;TYPE=INTERNET:laila@elsewhere.example",
        "TEL;TYPE=CELL:+970 59 000 0001",
        "TEL;TYPE=WORK:02 111 2222",
        "TITLE:\u{645}\u{62f}\u{64a}\u{631}\u{629}",
        "ORG:\u{634}\u{631}\u{643}\u{629} \u{627}\u{644}\u{645}\u{62b}\u{627}\u{644};\u{627}\u{644}\u{645}\u{628}\u{64a}\u{639}\u{627}\u{62a}",
        "ADR;TYPE=HOME:;;\u{634}\u{627}\u{631}\u{639} 1;\u{631}\u{627}\u{645} \u{627}\u{644}\u{644}\u{647};;;",
        "BDAY:1990-02-03",
        "URL:https://elsewhere.example/",
    ] {
        assert!(laila.iter().any(|l| l == line), "{line} in {laila:?}");
    }
    let note = laila.iter().find(|l| l.starts_with("NOTE:")).unwrap();
    assert!(note.contains("\\n") && note.contains("\\,") && note.contains("\\;"));
    // Without a name the company says who it is.
    assert!(of["co@two.example"].contains(&"FN:Only Company".to_owned()));
    // The members of a group are the contacts it names, and a second address book is a group.
    let groups = |user: &User| {
        let mut all: Vec<(String, usize)> = (user.names.iter())
            .map(|(id, name)| {
                let within = user.cards.iter().filter(|c| c.groups.contains(id));
                (name.clone(), within.count())
            })
            .collect();
        all.sort();
        all
    };
    let two = [
        (
            "\u{627}\u{644}\u{639}\u{645}\u{644}\u{627}\u{621}".to_owned(),
            1,
        ),
        ("\u{641}\u{631}\u{64a}\u{642}".to_owned(), 2),
    ];
    assert_eq!(groups(info), two);

    let (asked, ran) = (server.read("asked"), server.read("ran"));
    assert!(
        asked
            .lines()
            .all(|l| l.contains("--socket=/run/my.sock --user=horde "))
    );
    assert!(
        !asked.contains("p@ss") && ran.is_empty(),
        "root asks: {ran}"
    );
    let statements = server.read("statements");
    assert!(statements.contains("o.object_firstname") && !statements.contains("o.object_photo"));

    // cPanel's file holds the same tables.
    let dir = TestDir::new("xpanel-webmail-horde");
    let home = dir.join("home");
    made_of(HORDE_FILE, &home.join(horde::FILE));
    let uid = nix::unistd::getuid().as_raw();
    let read = |logins: &[&str]| {
        let logins: Vec<String> = logins.iter().map(|l| (*l).to_owned()).collect();
        horde::read(&home, uid, &dir, &logins)
    };
    let own = read(&[MAILBOX]).unwrap();
    assert_eq!((own.contacts, own.groups), (4, 2));
    assert_eq!((lines_of(&own), groups(&own)), (of, two.to_vec()));
    assert_eq!(read(&["both@shop.example"]).unwrap().contacts, 3);
    assert_eq!(read(&["new@shop.example"]).unwrap().contacts, 0);
    // An address book of nobody's is of the account's own login.
    let db = rusqlite::Connection::open(home.join(horde::FILE)).unwrap();
    db.execute(
        "INSERT INTO turba_objects (object_id, owner_id, object_firstname) VALUES ('x', 'lostbook', 'Lost')",
        (),
    )
    .unwrap();
    drop(db);
    assert_eq!(read(&["fred@shop.example", "fred"]).unwrap().contacts, 1);
    assert_eq!(read(&[MAILBOX]).unwrap().contacts, 4);
    // cPanel put them into its calendar server when it left Horde, and they come from there.
    let there = home.join(".caldav").join(MAILBOX).join("addressbook/a.vcf");
    std::fs::create_dir_all(there.parent().unwrap()).unwrap();
    std::fs::write(there, "BEGIN:VCARD\r\nEND:VCARD\r\n").unwrap();
    assert_eq!(read(&[MAILBOX]).err().unwrap().kind(), ErrorKind::NotFound);
}

/// The settings of a SnappyMail as its own program writes them.
fn snappymail(server: &Server, contacts: &str) -> PathBuf {
    let data = "var/lib/snappymail/data/_data_/_default_";
    let text = format!(
        "[webmail]\ntitle = \"x\"\ntype = \"no\"\n\n[contacts]\n; Enable contacts\nenable = On\n{contacts}\n[security]\npdo_user = \"no\"\n"
    );
    server.file(&format!("{data}/configs/application.ini"), &text);
    server.0.join(data)
}

#[test]
fn the_contacts_of_snappymail_are_read_from_its_files() {
    let server = Server::new();
    std::fs::remove_dir_all(server.0.join("etc/roundcube")).unwrap();
    let data = snappymail(&server, "type = \"sqlite\"\nsqlite_global = Off");
    let global = data.join("AddressBook.sqlite");
    made_of(SNAPPYMAIL_FILE, &global);
    let said = |part: &[&str]| {
        let words = [&["hestia", "bob"], part].concat();
        parse(&server.said(None, &words)).unwrap()
    };
    assert!(said(&["whole"]).users.is_empty(), "no file of a user's");

    snappymail(&server, "type = \"sqlite\"\nsqlite_global = On");
    let found = said(&["whole"]);
    assert_eq!(found.stores, BTreeSet::from(["snappymail".to_owned()]));
    assert_eq!(found.users.len(), 2, "the account's own domains only");
    let info = found.users.iter().find(|u| u.login == MAILBOX).unwrap();
    assert_eq!((info.contacts, info.cards.len()), (3, 3), "none deleted");
    let of = lines_of(info);
    let laila = &of["laila@elsewhere.example"];
    for line in [
        "FN:\u{644}\u{64a}\u{644}\u{649} \u{62e}\u{644}\u{64a}\u{644}",
        "N:\u{62e}\u{644}\u{64a}\u{644};\u{644}\u{64a}\u{644}\u{649};;;",
        "EMAIL;TYPE=home:laila@elsewhere.example",
        "EMAIL;TYPE=work:laila@work.example",
        "TEL;TYPE=cell:+970 599 000001",
        "ORG:\u{634}\u{631}\u{643}\u{629} \u{627}\u{644}\u{645}\u{62b}\u{627}\u{644};\u{627}\u{644}\u{645}\u{628}\u{64a}\u{639}\u{627}\u{62a}",
    ] {
        assert!(laila.iter().any(|l| l == line), "{line} in {laila:?}");
    }
    assert!(
        laila
            .iter()
            .any(|l| l.starts_with("NOTE:") && l.contains("\\n"))
    );
    assert_eq!(laila.iter().filter(|l| l.starts_with("VERSION")).count(), 1);
    assert!(
        server
            .read("ran")
            .lines()
            .all(|l| l.starts_with("hestiamail "))
    );

    // One file for each user, and one page of it.
    snappymail(&server, "type = \"sqlite\"\nsqlite_global = Off");
    let own = data.join("storage/Shop.example/info/AddressBook.sqlite");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::rename(&global, &own).unwrap();
    let counted = said(&["count"]);
    assert_eq!(counted.users.len(), 1, "a file is of its own user");
    assert_eq!(
        (counted.users[0].contacts, counted.users[0].cards.len()),
        (3, 0)
    );
    let last = (SNAPPYMAIL + 1).to_string();
    let page = said(&["page", MAILBOX, &last, "1"]);
    let ids: Vec<u64> = page.users[0].cards.iter().map(|c| c.id).collect();
    assert_eq!(ids, [2]);
    let page = Page::of(page, &[MAILBOX.to_owned()], SNAPPYMAIL + 1);
    let first = &page.cards[0];
    assert_eq!(
        (first.id, first.key.as_str()),
        (SNAPPYMAIL + 2, "snappymail:2")
    );
    std::fs::write(&own, "no database").unwrap();
    let damaged = said(&["whole"]);
    assert_eq!(
        damaged.left,
        [("database".to_owned(), "SnappyMail".to_owned())]
    );
    assert!(damaged.failed());
}

#[test]
fn the_contacts_of_snappymail_are_read_from_its_database() {
    let server = Server::new();
    std::fs::remove_dir_all(server.0.join("etc/roundcube")).unwrap();
    let dsn = |address: &str| {
        format!(
            "type = \"mysql\"\npdo_dsn = \"{address}\"\npdo_user = \"snappy\"\npdo_password = \"p@ss\""
        )
    };
    let h = |text: &str| hex::encode_upper(text);
    server.file("snappy-users", &format!("7\t{}\t2\t90\n", h(MAILBOX)));
    // RainLoop keeps no jCard.
    let field = |id: u64, kind: u64, types: &str, value: &str| {
        format!("field\t7\t{id}\t{kind}\t{}\t{}\n", h(types), h(value))
    };
    let rows = [
        format!(
            "contact\t7\t3\t{}\t\t\t\t\t0\ncontact\t7\t4\t{}\t\t\t\t\t1\n",
            h("Bob B"),
            h("Large")
        ),
        field(3, 15, "", "Bob"),
        field(3, 16, "", "B"),
        field(3, 30, "Home", "bob@one.example"),
        field(3, 31, "Mobile,Work", "+1 555"),
        field(3, 110, "", "one, two\r\nthree"),
        field(4, 30, "", "large@one.example"),
    ];
    server.file("snappy-rows", &rows.concat());
    snappymail(
        &server,
        &dsn("mysql:host=127.0.0.1;port=3306;dbname=snappymail"),
    );
    let found = parse(&server.said(None, &["hestia", "bob", "whole"])).unwrap();
    assert!(found.left.is_empty(), "{:?}", found.left);
    let cards = &found.users[0].cards;
    assert_eq!(
        cards[0].vcard,
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Bob B\r\nN:B;Bob;;;\r\nEMAIL;TYPE=HOME:bob@one.example\r\nTEL;TYPE=CELL,WORK:+1 555\r\nNOTE:one\\, two\\nthree\r\nEND:VCARD\r\n"
    );
    let (large, whole) = contact(&cards[1], MAILBOX, &[]).unwrap();
    assert_eq!(
        (&large["email"], whole),
        (&json!("large@one.example"), false)
    );
    let asked = server.read("asked");
    assert!(asked.contains("--host=127.0.0.1 --protocol=tcp --port=3306 --user=snappy "));
    assert!(!asked.contains("p@ss"));

    for (what, settings) in [
        (
            "elsewhere",
            dsn("host=db.example.net;port=3306;dbname=snappymail"),
        ),
        ("PostgreSQL", "type = \"pgsql\"".to_owned()),
        ("no name", dsn("host=127.0.0.1;dbname=a b")),
    ] {
        std::fs::remove_file(server.0.join("asked")).unwrap_or_default();
        snappymail(&server, &settings);
        let found = parse(&server.said(None, &["hestia", "bob", "whole"])).unwrap();
        assert_eq!(
            found.left,
            [("webmail".to_owned(), "SnappyMail".to_owned())],
            "{what}"
        );
        assert!(server.read("asked").is_empty() && !found.failed(), "{what}");
    }
}

#[test]
fn a_page_goes_through_the_webmails_one_after_the_other() {
    let row = |store: &str, id: u64| {
        format!(
            "store\t{store}\nuser\t1\t{}\t1\t1\t0\t0\t1\ncontact\t1\t{id}\t61\t\t\t\t\t0\ngroup\t1\t{id}\t62\nmember\t{id}\t{id}\n",
            hex::encode(MAILBOX)
        )
    };
    // The same numbers in each of them.
    let all = row("snappymail", 5) + &row("horde", 5) + &row("roundcube", 5) + "read\n";
    let found = parse(&all).unwrap();
    assert!(found.users.iter().all(|u| u.cards[0].groups == [5]));
    let logins = [MAILBOX.to_owned()];
    let page = Page::of(found.clone(), &logins, 0);
    let ids: Vec<u64> = page.cards.iter().map(|c| c.id).collect();
    assert_eq!(ids, [5, SNAPPYMAIL + 5, HORDE + 5]);
    for card in &page.cards {
        assert_eq!(card.groups, [card.id]);
        assert!(
            page.names
                .iter()
                .any(|(id, key, _)| (*id, key) == (card.id, &card.key))
        );
    }
    assert_eq!(Page::of(found, &logins, SNAPPYMAIL).cards.len(), 2);
    const { assert!(HORDE + (1 << 52) < CALENDARS) };
}

/// CyberPanel's tables in a SQLite file, asked through stand-ins for Django.
const CYBERPANEL: &str = r#"
import sqlite3, sys, types
db = sqlite3.connect(sys.argv.pop(1))
class Cursor:
    def __enter__(self):
        self.cursor = db.cursor()
        return self
    def __exit__(self, *_):
        pass
    def execute(self, statement, values):
        self.cursor.execute(statement.replace('%s', '?'), values)
    def fetchall(self):
        return self.cursor.fetchall()
def module(name, **held):
    sys.modules[name] = types.ModuleType(name)
    sys.modules[name].__dict__.update(held)
tables = lambda: [r[0] for r in db.execute("SELECT name FROM sqlite_master")]
connection = types.SimpleNamespace(cursor=Cursor, introspection=types.SimpleNamespace(table_names=tables))
children = types.SimpleNamespace(values_list=lambda *_, **__: ['blog.shop.example'])
module('django', setup=lambda: None)
module('django.db', connection=connection)
module('websiteFunctions')
module('websiteFunctions.models', ChildDomains=types.SimpleNamespace(objects=types.SimpleNamespace(filter=lambda **_: children)))
"#;

#[test]
fn the_webmail_of_cyberpanel_is_read_from_its_own_tables() {
    let dir = TestDir::new("xpanel-webmail-cyberpanel");
    let file = dir.join("db").display().to_string();
    let db = rusqlite::Connection::open(&file).unwrap();
    let said = |part: &str, more: [&str; 5]| {
        let ran = Command::new("python3")
            .args([
                "-I",
                "-c",
                &format!("{CYBERPANEL}\n{}", include_str!("../webmail.py")),
            ])
            .args([file.as_str(), "/nowhere", "shop.example", part])
            .args(more)
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        parse(&(String::from_utf8(ran.stdout).unwrap() + "read\n")).unwrap()
    };
    let all = ["", "0", "1000000", "1000000", "262144"];
    assert_eq!(
        said("whole", all),
        Webmail::default(),
        "a release before its webmail"
    );
    db.execute_batch(
        "CREATE TABLE wm_contacts (id integer PRIMARY KEY, owner_email text, display_name text, email_address text, phone text, organization text, notes text, is_auto_collected int, created_at text);
         CREATE TABLE wm_contact_groups (id integer PRIMARY KEY, owner_email text, name text);
         CREATE TABLE wm_contact_group_members (contact_id int, group_id int);
         CREATE TABLE wm_settings (email_account text PRIMARY KEY, display_name text, signature_html text);
         INSERT INTO wm_contacts VALUES (1, 'info@shop.example', '\u{644}\u{64a}\u{644}\u{649}', 'laila@elsewhere.example', '+1 555', 'A, B', 'two\nlines', 0, ''), (2, 'x@blog.shop.example', '', 'y@one.example', '', '', '', 0, ''), (3, 'z@other.example', 'No', 'no@one.example', '', '', '', 0, '');
         INSERT INTO wm_contact_groups VALUES (5, 'info@shop.example', 'Work');
         INSERT INTO wm_contact_group_members VALUES (1, 5);
         INSERT INTO wm_settings VALUES ('info@shop.example', 'The Shop', '<p>Best</p>');",
    )
    .unwrap();
    let found = said("whole", all);
    assert_eq!(found.stores, BTreeSet::from(["cyberpanel".to_owned()]));
    let info = found.users.iter().find(|u| u.login == MAILBOX).unwrap();
    assert_eq!(found.users.len(), 2, "its own domains only");
    assert_eq!((info.contacts, info.groups, info.identities), (1, 1, 1));
    assert_eq!(info.cards[0].groups, [5]);
    let rec = contact(&info.cards[0], MAILBOX, &[]).unwrap().0;
    assert_eq!(
        (&rec["fullName"], &rec["phone"]),
        (&json!("\u{644}\u{64a}\u{644}\u{649}"), &json!("+1 555"))
    );
    assert_eq!(rec["organization"], "A, B");
    assert!(rec["vcard"].as_str().unwrap().contains("NOTE:two\\nlines"));
    assert!(info.senders[0].html && info.senders[0].signature == "<p>Best</p>");
    let page = said("page", [MAILBOX, "1", "101", "1000000", "262144"]);
    assert!(page.users[0].cards.is_empty() && page.users[0].senders.is_empty());
    let over = said("whole", ["", "0", "1000000", "10", "262144"]);
    assert!(
        over.users
            .iter()
            .all(|u| !u.whole && u.cards.is_empty() && u.contacts > 0)
    );
}
