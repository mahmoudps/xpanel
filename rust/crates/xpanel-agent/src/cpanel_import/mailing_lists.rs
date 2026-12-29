//! The mailing lists of other panels, in the fields a list here has. What a list here cannot do
//! is named for each list.
//!
//! cPanel and Plesk run Mailman 2, which keeps a list in `config.pck`: a Python pickle of
//! protocol 1. A pickle can name any function for Python to run, so Python never reads it here.
//! [`Pickle`] knows the instructions Mailman's file is made of, builds plain values and leaves
//! each object of a class unread.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};
use xpanel_os::mail_routing::{MAX_LIST_MEMBERS, list_policy};

use super::{ReadState, clip, is_address, listed};

/// Values one `config.pck` may hold; a list with 1000 members has about 5000.
const MAX_VALUES: usize = 1 << 20;

/// `Moderate` of a member's options.
const MODERATE: i64 = 128;

/// A mailing list as its source describes it.
#[derive(Default)]
pub(super) struct List {
    pub(super) members: Vec<String>,
    /// The members who got a digest.
    pub(super) digest: Vec<String>,
    /// It put a prefix before each subject.
    pub(super) prefix: bool,
    /// Who may write to it: `open`, `members` or `moderated`.
    pub(super) posting: &'static str,
    /// Anyone may join.
    pub(super) joins: bool,
    /// The source switched it off.
    pub(super) off: bool,
    pub(super) mailman: Option<Mailman>,
}

/// What only Mailman says of a list.
#[derive(Default)]
pub(super) struct Mailman {
    policy: Value,
    /// Its rules are not known, only its members and owners.
    unread: bool,
    /// Members who had switched the delivery off or lost it.
    silent: Vec<String>,
    /// Sender rules that are no plain address.
    patterns: Vec<String>,
    /// It wrote a text above or below each message.
    footer: bool,
    archive: bool,
    /// Replies went to the list or to an address of its own.
    replies: bool,
    anonymous: bool,
    /// New members started moderated.
    checks_new: bool,
}

/// Adds `list` to the plan as `address`, and names what of it changes here.
pub(super) fn add(s: &mut ReadState, address: &str, list: List) {
    const CODE: &str = "mailing-list-changed";
    let shown = clip(address, 100);
    let mut members: Vec<String> = Vec::new();
    let mut known = BTreeSet::new();
    let mut take = |names: Vec<String>| {
        let before = members.len();
        for one in names {
            let one = one.to_ascii_lowercase();
            if !is_address(&one) {
                s.warn(
                    CODE,
                    format!(
                        "{} of mailing list {shown} is no address and is not a member here",
                        clip(&one, 100)
                    ),
                    None,
                );
            } else if known.insert(one.clone()) {
                members.push(one);
            }
        }
        members.len() - before
    };
    take(list.members);
    let digest = take(list.digest);
    if members.len() > MAX_LIST_MEMBERS {
        s.warn(
            "mailing-list-skipped",
            format!(
                "mailing list {shown} has {} members, more than the {MAX_LIST_MEMBERS} a list here can have, and is not imported",
                members.len()
            ),
            None,
        );
        return;
    }
    if digest > 0 {
        s.warn(
            CODE,
            format!("{digest} members of mailing list {shown} got a digest at the source; here they get each message"),
            None,
        );
    }
    if list.prefix {
        s.warn(
            CODE,
            format!("mailing list {shown} put a prefix before each subject at the source; lists here add none"),
            None,
        );
    }
    let mut row = json!({
        "address": address,
        "members": members,
        "moderation": list.posting,
        "selfSubscription": if list.joins { "open" } else { "closed" },
    });
    if let Some(m) = list.mailman {
        match list_policy(Some(&m.policy)) {
            Ok(policy) => row["policy"] = policy,
            // Without its rules nobody writes to the list unread.
            Err(why) => {
                row["moderation"] = json!("moderated");
                s.warn(
                    CODE,
                    format!("the posting rules of mailing list {shown} are not carried, so it holds each message here: {why}"),
                    None,
                );
            }
        }
        m.name_changes(s, &shown);
    }
    if list.off {
        row["moderation"] = json!("moderated");
        s.warn(
            CODE,
            format!("mailing list {shown} was switched off at the source; here it holds each message until a moderator decides"),
            None,
        );
    }
    s.mailing_lists.push(row);
}

/// The lists of `s.mailman` on the account's own domains. Mailman on cPanel names a list
/// `<list>_<domain>`.
pub(super) fn add_mailman(s: &mut ReadState, own: &BTreeSet<String>) {
    for (name, list) in std::mem::take(&mut s.mailman) {
        let address = name
            .rsplit_once('_')
            .filter(|(_, domain)| own.contains(*domain))
            .map(|(list, domain)| format!("{list}@{domain}"));
        match (address, list) {
            (Some(address), Some(list)) => add(s, &address, list),
            _ => skipped(s, &name),
        }
    }
}

/// Names a list whose file is missing or not as Mailman writes it.
pub(super) fn skipped(s: &mut ReadState, list: &str) {
    let list = clip(list, 100);
    s.warn(
        "mailing-list-skipped",
        format!("mailing list {list} is not imported; recreate it"),
        None,
    );
}

impl Mailman {
    fn name_changes(self, s: &mut ReadState, shown: &str) {
        const CODE: &str = "mailing-list-changed";
        if self.unread {
            s.warn(
                CODE,
                format!("the backup names the members and owners of mailing list {shown} but not its rules; here its members write to it and other messages wait: check its rules"),
                None,
            );
        }
        if !self.silent.is_empty() {
            s.warn(
                CODE,
                format!(
                    "these got no messages of mailing list {shown} at the source and are no members here: {}",
                    listed(&self.silent, ", ", 300)
                ),
                None,
            );
        }
        if !self.patterns.is_empty() {
            s.warn(
                CODE,
                format!(
                    "sender rules of mailing list {shown} that are no plain address are not carried: {}",
                    listed(&self.patterns, ", ", 300)
                ),
                None,
            );
        }
        if self.footer {
            s.warn(
                CODE,
                format!("mailing list {shown} put a text above or below each message at the source; lists here add none"),
                None,
            );
        }
        if self.replies {
            s.warn(
                CODE,
                format!("replies to a message of mailing list {shown} went to the list or to another address at the source; here they go to who wrote the message"),
                None,
            );
        }
        if self.anonymous {
            s.warn(
                CODE,
                format!("mailing list {shown} hid who wrote a message at the source; here the sender is shown"),
                None,
            );
        }
        if self.checks_new {
            s.warn(
                CODE,
                format!("mailing list {shown} held the messages of each new member at the source; here choose the members whose messages wait"),
                None,
            );
        }
        if self.archive {
            s.warn(
                CODE,
                format!(
                    "the old messages mailing list {shown} kept on its own page are not carried"
                ),
                None,
            );
        }
        s.warn(
            CODE,
            format!("the administrator password of mailing list {shown} is not carried; set a new one in Mailing Lists"),
            None,
        );
    }
}

impl List {
    /// A list of which only the members and owners are known.
    pub(super) fn without_rules(members: &[String], owners: &[String]) -> Self {
        Self {
            members: members.to_vec(),
            posting: "members",
            mailman: Some(Mailman {
                policy: json!({ "moderators": addresses(owners) }),
                unread: true,
                ..Mailman::default()
            }),
            ..Self::default()
        }
    }

    /// The list of a `config.pck`; None for a file that is not as Mailman 2 writes it.
    pub(super) fn of_mailman(file: &[u8]) -> Option<Self> {
        let pickle = Pickle::read(file)?;
        let set = pickle.settings()?;
        let number = |key: &str| match set.get(key.as_bytes()) {
            Some(Item::Number(n)) => *n,
            _ => 0,
        };
        let on = |key: &str| number(key) != 0;
        let text = |key: &str| match set.get(key.as_bytes()) {
            Some(Item::Text(t)) => !t.trim_ascii().is_empty(),
            _ => false,
        };
        let names = |key: &str| -> Vec<String> {
            let Some(Item::List(items)) = set.get(key.as_bytes()) else {
                return Vec::new();
            };
            let mut read = BTreeSet::new();
            (items.iter())
                .filter(|i| read.insert(**i))
                .filter_map(|i| pickle.text(*i))
                .collect()
        };
        let of_members = |key: &str| -> Option<BTreeMap<String, &Item<'_>>> {
            let Item::Dict(pairs) = set.get(key.as_bytes())? else {
                return None;
            };
            // Each text is copied once: a file can name one long text a million times.
            let pairs: BTreeMap<u32, u32> = pairs.iter().copied().collect();
            let pairs = pairs.into_iter();
            Some(
                pairs
                    .filter_map(|(k, v)| Some((pickle.text(k)?, pickle.item(v)?)))
                    .collect(),
            )
        };

        let silent: BTreeSet<String> = of_members("delivery_status")
            .unwrap_or_default()
            .into_keys()
            .collect();
        let mut members = of_members("members")?;
        let digest = of_members("digest_members").unwrap_or_default();
        let all: BTreeSet<String> = (members.iter().chain(&digest))
            .map(|(member, _)| member.clone())
            .collect();
        members.retain(|member, _| !silent.contains(member));
        let moderated: Vec<String> = of_members("user_options")
            .unwrap_or_default()
            .into_iter()
            .filter(|(m, o)| all.contains(m) && matches!(o, Item::Number(n) if n & MODERATE != 0))
            .map(|(member, _)| member)
            .collect();
        let silent: Vec<String> = silent.into_iter().filter(|m| all.contains(m)).collect();

        let mut patterns = Vec::new();
        let mut senders = |key: &str| -> Vec<String> {
            let (plain, other) = names(key)
                .into_iter()
                .map(|sender| sender.trim().to_ascii_lowercase())
                .partition(|sender| is_address(sender));
            patterns.extend::<Vec<String>>(other);
            plain
        };
        let mut accept = senders("accept_these_nonmembers");
        let hold = senders("hold_these_nonmembers");
        let reject = senders("reject_these_nonmembers");
        let discard = senders("discard_these_nonmembers");
        // A member without delivery may still write to the list.
        accept.extend(silent.iter().filter(|m| !moderated.contains(m)).cloned());
        let moderators = addresses(&[names("owner"), names("moderator")].concat());
        let action = |n: i64| ["hold", "reject", "discard"][n.clamp(0, 2) as usize];

        Some(Self {
            members: members.into_keys().collect(),
            digest: (digest.into_keys())
                .filter(|member| !silent.contains(member))
                .collect(),
            prefix: text("subject_prefix"),
            posting: if on("emergency") {
                "moderated"
            } else if number("generic_nonmember_action") == 0 {
                "open"
            } else {
                "members"
            },
            joins: on("advertised") && number("subscribe_policy") < 2,
            off: false,
            mailman: Some(Mailman {
                unread: false,
                policy: json!({
                    "moderators": moderators,
                    "moderatedMembers": moderated,
                    "nonMemberAction": action(number("generic_nonmember_action") - 1),
                    "memberAction": action(number("member_moderation_action")),
                    "acceptSenders": accept,
                    "holdSenders": hold,
                    "rejectSenders": reject,
                    "discardSenders": discard,
                    "maxMessageKb": number("max_message_size"),
                    "notifyModerators": on("admin_immed_notify"),
                    "notifySender": on("respond_to_post_requests"),
                }),
                silent,
                patterns,
                footer: text("msg_header") || text("msg_footer"),
                // The number of the next message.
                archive: on("archive") && number("post_id") > 1,
                replies: on("reply_goes_to_list"),
                anonymous: on("anonymous_list"),
                checks_new: on("default_member_moderation"),
            }),
        })
    }
}

/// The names that are an address, as a list here keeps them.
fn addresses(names: &[String]) -> Vec<String> {
    let names = names.iter().map(|a| a.trim().to_ascii_lowercase());
    names.filter(|a| is_address(a)).collect()
}

/// One value of a pickle. A list or dictionary names its items by their place in
/// [`Pickle::items`], so an item used many times is stored once.
enum Item<'a> {
    Number(i64),
    Text(&'a [u8]),
    List(Vec<u32>),
    Dict(Vec<(u32, u32)>),
    /// None, or an object of a class.
    Other,
}

struct Pickle<'a> {
    left: &'a [u8],
    items: Vec<Item<'a>>,
    stack: Vec<u32>,
    marks: Vec<usize>,
    memo: HashMap<u32, u32>,
}

impl<'a> Pickle<'a> {
    fn read(file: &'a [u8]) -> Option<Self> {
        let mut p = Pickle {
            left: file,
            items: Vec::new(),
            stack: Vec::new(),
            marks: Vec::new(),
            memo: HashMap::new(),
        };
        while p.step()? {}
        Some(p)
    }

    /// Runs one instruction; false after the last. None for one Mailman's file never has.
    fn step(&mut self) -> Option<bool> {
        match self.bytes(1)?[0] {
            b'.' => return self.stack.last().map(|_| false),
            b'(' => self.marks.push(self.stack.len()),
            b'N' => self.push(Item::Other)?,
            // A boolean is written as `01` or `00`.
            b'I' | b'L' => {
                let line = std::str::from_utf8(self.line()?).ok()?;
                let number = line.trim_end_matches('L').parse().ok()?;
                self.push(Item::Number(number))?;
            }
            b'J' => {
                let n = i32::from_le_bytes(self.bytes(4)?.try_into().ok()?);
                self.push(Item::Number(n.into()))?;
            }
            b'K' => {
                let n = self.bytes(1)?[0];
                self.push(Item::Number(n.into()))?;
            }
            b'M' => {
                let n = u16::from_le_bytes(self.bytes(2)?.try_into().ok()?);
                self.push(Item::Number(n.into()))?;
            }
            b'G' => {
                let n = f64::from_be_bytes(self.bytes(8)?.try_into().ok()?);
                self.push(Item::Number(n as i64))?;
            }
            b'U' => {
                let len = self.bytes(1)?[0];
                self.text_of(len.into())?;
            }
            b'T' | b'X' => {
                let len = self.long()?;
                self.text_of(len)?;
            }
            b'}' => self.push(Item::Dict(Vec::new()))?,
            b']' | b')' => self.push(Item::List(Vec::new()))?,
            b't' => {
                let items = self.since_mark()?;
                self.push(Item::List(items))?;
            }
            b'a' => {
                let item = self.pop()?;
                self.extend(vec![item])?;
            }
            b'e' => {
                let items = self.since_mark()?;
                self.extend(items)?;
            }
            b's' => {
                let value = self.pop()?;
                let key = self.pop()?;
                self.set(&[key, value])?;
            }
            b'u' => {
                let items = self.since_mark()?;
                self.set(&items)?;
            }
            b'q' => {
                let at = self.bytes(1)?[0];
                self.memo.insert(at.into(), *self.stack.last()?);
            }
            b'r' => {
                let at = self.long()?;
                self.memo.insert(at, *self.stack.last()?);
            }
            b'h' => {
                let at = self.bytes(1)?[0];
                self.stack.push(*self.memo.get(&at.into())?);
            }
            b'j' => {
                let at = self.long()?;
                self.stack.push(*self.memo.get(&at)?);
            }
            // A class by its name, an object made of it, and the object's state.
            b'c' => {
                self.line()?;
                self.line()?;
                self.push(Item::Other)?;
            }
            b'o' => {
                self.since_mark()?;
                self.push(Item::Other)?;
            }
            b'R' => {
                self.pop()?;
                self.pop()?;
                self.push(Item::Other)?;
            }
            b'b' => {
                self.pop()?;
                self.stack.last()?;
            }
            _ => return None,
        }
        Some(true)
    }

    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, left) = self.left.split_at_checked(len)?;
        self.left = left;
        Some(taken)
    }

    fn line(&mut self) -> Option<&'a [u8]> {
        let end = self.left.iter().position(|b| *b == b'\n')?;
        let line = self.bytes(end)?;
        self.bytes(1)?;
        Some(line)
    }

    fn long(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    fn text_of(&mut self, len: u32) -> Option<()> {
        let text = self.bytes(len.try_into().ok()?)?;
        self.push(Item::Text(text))
    }

    fn push(&mut self, item: Item<'a>) -> Option<()> {
        let at = self.items.len();
        if at >= MAX_VALUES {
            return None;
        }
        self.items.push(item);
        self.stack.push(at as u32);
        Some(())
    }

    fn pop(&mut self) -> Option<u32> {
        let floor = self.marks.last().copied().unwrap_or(0);
        (self.stack.len() > floor).then(|| self.stack.pop())?
    }

    fn since_mark(&mut self) -> Option<Vec<u32>> {
        let at = self.marks.pop()?;
        (at <= self.stack.len()).then(|| self.stack.split_off(at))
    }

    fn extend(&mut self, more: Vec<u32>) -> Option<()> {
        match self.items.get_mut(*self.stack.last()? as usize)? {
            Item::List(items) => items.extend(more),
            Item::Other => {}
            _ => return None,
        }
        Some(())
    }

    fn set(&mut self, items: &[u32]) -> Option<()> {
        match self.items.get_mut(*self.stack.last()? as usize)? {
            Item::Dict(pairs) => {
                let (new, []) = items.as_chunks::<2>() else {
                    return None;
                };
                pairs.extend(new.iter().map(|[key, value]| (*key, *value)));
            }
            Item::Other => {}
            _ => return None,
        }
        Some(())
    }

    fn item(&self, at: u32) -> Option<&Item<'a>> {
        self.items.get(at as usize)
    }

    fn text(&self, at: u32) -> Option<String> {
        match self.item(at)? {
            Item::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
            _ => None,
        }
    }

    /// The list's settings by name: the dictionary the file is.
    fn settings(&self) -> Option<BTreeMap<&'a [u8], &Item<'a>>> {
        let Item::Dict(pairs) = self.item(*self.stack.last()?)? else {
            return None;
        };
        let named = pairs.iter().filter_map(|(key, value)| {
            let Item::Text(key) = self.item(*key)? else {
                return None;
            };
            Some((*key, self.item(*value)?))
        });
        Some(named.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::super::formats::tests::{Item, codes, gz, plan_of, tar_of};
    use super::*;

    /// The same list as Mailman 2.1.39 under Python 2.7 and cPanel's Mailman 2.2 under Python 3
    /// saved it.
    const PYTHON2: &[u8] = include_bytes!("../../tests/fixtures/mailman/python2.pck");
    const PYTHON3: &[u8] = include_bytes!("../../tests/fixtures/mailman/python3.pck");

    fn added(address: &str, list: List) -> (Value, Vec<String>) {
        let mut s = ReadState::default();
        add(&mut s, address, list);
        let said = (s.warnings.iter()).map(|w| w["message"].as_str().unwrap().to_owned());
        let said = said.collect();
        (s.mailing_lists.pop().unwrap_or_default(), said)
    }

    #[test]
    fn both_mailmans_give_the_list_with_its_rules() {
        for file in [PYTHON2, PYTHON3] {
            let list = List::of_mailman(file).expect("a list");
            let (row, said) = added("news_letters@bob.example", list);
            assert_eq!(
                row,
                json!({
                    "address": "news_letters@bob.example",
                    "members": ["laila@elsewhere.example", "omar@one.example", "reader@one.example", "digest@one.example"],
                    "moderation": "members",
                    "selfSubscription": "closed",
                    "policy": {
                        "moderators": ["owner@bob.example", "chief@bob.example"],
                        "moderatedMembers": ["away@one.example", "digest@one.example", "omar@one.example", "reader@one.example"],
                        "nonMemberAction": "discard",
                        "memberAction": "reject",
                        "acceptSenders": ["partner@two.example"],
                        "holdSenders": [],
                        "rejectSenders": [],
                        "discardSenders": ["spam@two.example"],
                        "maxMessageKb": 200,
                        "notifyModerators": true,
                        "notifySender": true,
                        "retentionDays": 14,
                        "blockAutomated": false,
                    },
                })
            );
            let list = "mailing list news_letters@bob.example";
            let expected = [
                format!(
                    "1 members of {list} got a digest at the source; here they get each message"
                ),
                format!(
                    "{list} put a prefix before each subject at the source; lists here add none"
                ),
                format!(
                    "these got no messages of {list} at the source and are no members here: away@one.example"
                ),
                format!(
                    "sender rules of {list} that are no plain address are not carried: ^.*@trusted\\.example$"
                ),
                format!(
                    "{list} put a text above or below each message at the source; lists here add none"
                ),
                format!(
                    "replies to a message of {list} went to the list or to another address at the source; here they go to who wrote the message"
                ),
                format!(
                    "{list} held the messages of each new member at the source; here choose the members whose messages wait"
                ),
                format!("the old messages {list} kept on its own page are not carried"),
                format!(
                    "the administrator password of {list} is not carried; set a new one in Mailing Lists"
                ),
            ];
            assert_eq!(said, expected);
        }
    }

    #[test]
    fn a_pickle_names_nothing_to_run_and_no_other_file_is_a_list() {
        // What `pickle.dumps` writes for an object whose loading runs a command.
        let harmful = b"}q\x00X\x07\x00\x00\x00membersq\x01cposix\nsystem\nq\x02(X\x02\x00\x00\x00idq\x03tq\x04Rq\x05s.";
        assert!(Pickle::read(harmful).is_some());
        assert!(
            List::of_mailman(harmful).is_none(),
            "its members are an object"
        );
        for odd in [
            &b""[..],
            b".",
            b"]q\x00.",
            b"\x80\x04}.",
            b"}(u.",
            b"}(K\x01u.",
            b"(((e.",
            b"a.",
            b"h\x07.",
            b"T\xff\xff\xff\xffx.",
            b"X\x05\x00\x00\x00ab.",
            b"I12",
            b"Inan\n.",
        ] {
            assert!(List::of_mailman(odd).is_none(), "{odd:?}");
        }
        assert!(List::of_mailman(&PYTHON3[..PYTHON3.len() - 1]).is_none());
        assert!(Pickle::read(&vec![b'N'; MAX_VALUES + 1]).is_none());
    }

    #[test]
    fn a_text_named_again_and_again_is_read_once() {
        // `owner` holds one long text 60,000 times, and `members` has it as often as a key.
        let long = vec![b'a'; 60_000];
        let mut file = b"}(X\x05\x00\x00\x00owner](X".to_vec();
        file.extend((long.len() as u32).to_le_bytes());
        file.extend(&long);
        file.extend(b"q\x01");
        file.extend(b"h\x01".repeat(long.len()));
        file.extend(b"eX\x07\x00\x00\x00members}(");
        file.extend(b"h\x01K\x00".repeat(long.len()));
        file.extend(b"uu.");
        let list = List::of_mailman(&file).unwrap();
        assert_eq!(list.members, [String::from_utf8(long).unwrap()]);
    }

    #[test]
    fn a_list_that_cannot_keep_its_rules_or_its_size_opens_to_nobody() {
        let many: Vec<String> = (0..=MAX_LIST_MEMBERS)
            .map(|n| format!("m{n}@one.example"))
            .collect();
        let (row, said) = added("big@bob.example", List::without_rules(&many, &[]));
        assert_eq!(row, Value::Null);
        assert_eq!(
            said,
            [
                "mailing list big@bob.example has 1001 members, more than the 1000 a list here can have, and is not imported"
            ]
        );
        let (row, said) = added(
            "team@bob.example",
            List::without_rules(&many[..2], &many[..21]),
        );
        assert_eq!(
            (&row["moderation"], &row["policy"]),
            (&json!("moderated"), &Value::Null)
        );
        assert!(said[0].starts_with("the posting rules of mailing list team@bob.example are not carried, so it holds each message here: "), "{said:?}");
        let off = List {
            off: true,
            ..List::without_rules(&many[..2], &many[..1])
        };
        let (row, said) = added("off@bob.example", off);
        assert_eq!(row["moderation"], "moderated");
        assert_eq!(row["policy"]["moderators"], json!(["m0@one.example"]));
        assert_eq!(
            said,
            [
                "the backup names the members and owners of mailing list off@bob.example but not its rules; here its members write to it and other messages wait: check its rules",
                "the administrator password of mailing list off@bob.example is not carried; set a new one in Mailing Lists",
                "mailing list off@bob.example was switched off at the source; here it holds each message until a moderator decides",
            ]
        );
    }

    #[test]
    fn a_cpanel_archive_brings_its_lists_also_of_a_suspended_account() {
        let archive = gz(&tar_of(&[
            Item::File("cpmove-bob/cp/bob", b"USER=bob\nDNS=bob.example\n"),
            Item::File(
                "cpmove-bob/userdata/main",
                b"---\nmain_domain: bob.example\naddon_domains: {}\nparked_domains: []\nsub_domains: []\n",
            ),
            Item::File(
                "cpmove-bob/userdata/bob.example",
                b"---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nservername: bob.example\n",
            ),
            Item::File("cpmove-bob/homedir/public_html/index.html", b"hi"),
            Item::File("cpmove-bob/mm/news_letters_bob.example/config.pck", PYTHON3),
            Item::File("cpmove-bob/mm/news_letters_bob.example/config.pck.last", b"x"),
            Item::File("cpmove-bob/mms/team_bob.example/config.pck", PYTHON2),
            Item::File("cpmove-bob/mm/torn_bob.example/config.pck", b"x"),
            Item::File("cpmove-bob/mm/other_ann.example/config.pck", PYTHON2),
            Item::File("cpmove-bob/mma/priv/team_bob.example.mbox/team_bob.example.mbox", b"From x"),
        ]));
        let plan = plan_of(&archive).unwrap().plan;
        let addresses: Vec<&str> = (plan["mailingLists"].as_array().unwrap().iter())
            .filter_map(|l| l["address"].as_str())
            .collect();
        assert_eq!(addresses, ["news_letters@bob.example", "team@bob.example"]);
        let said = plan["warnings"].to_string();
        for skipped in ["torn_bob.example", "other_ann.example"] {
            assert!(
                said.contains(&format!(
                    "mailing list {skipped} is not imported; recreate it"
                )),
                "{said}"
            );
        }
        assert!(
            !codes(&plan).contains(&"unsupported-item".to_owned()),
            "{said}"
        );
    }
}
