use crate::mime::{
    addresses, clean, compact_day, contains_word_ci, decode_words, encode_header,
    extract_spam_score, extract_verify_token, is_valid_address, rfc2822_utc,
    starts_with_yes_word_ci,
};
use crate::sendmail::{SendmailInput, SendmailRunner, ensure_dir_700};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use time::OffsetDateTime;

pub const RELEASE_HEADER: &str = "X-BoxTrapper-Release";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoticeTemplate {
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, Default)]
pub struct NoticeValues<'a> {
    pub sender: &'a str,
    pub subject: &'a str,
    pub mailbox: &'a str,
    pub name: &'a str,
    pub token: &'a str,
    pub reason: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MailMessage {
    pub from: String,
    pub to: Vec<String>,
    pub envelope: String,
    pub subject: String,
    pub token: Option<String>,
    pub release_id: String,
    pub score: Option<f64>,
    pub automated: bool,
    pub flagged: bool,
    pub addressed: bool,
    pub own: bool,
}

pub fn new_id(now: OffsetDateTime) -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill(&mut bytes);
    format!("{}-{}", compact_day(now), hex::encode(bytes))
}

pub fn header_all<'a>(head: &'a BTreeMap<String, Vec<String>>, name: &str) -> &'a [String] {
    head.get(name).map(Vec::as_slice).unwrap_or(&[])
}

pub fn header_last<'a>(head: &'a BTreeMap<String, Vec<String>>, name: &str) -> &'a str {
    header_all(head, name)
        .last()
        .map(String::as_str)
        .unwrap_or("")
}

pub fn read_message(
    head: &BTreeMap<String, Vec<String>>,
    envelope: &str,
    spam_bypass: Option<f64>,
    mailbox: &str,
    extra_addresses: &[String],
) -> MailMessage {
    let from_joined = header_all(head, "from").join(",");
    let from = addresses(&from_joined)
        .into_iter()
        .next()
        .unwrap_or_default();
    let subject = clean(&decode_words(header_last(head, "subject")), 998);

    let mut to_joined_parts = Vec::new();
    to_joined_parts.extend(header_all(head, "to").iter().map(String::as_str));
    to_joined_parts.extend(header_all(head, "cc").iter().map(String::as_str));
    let mut seen = HashSet::new();
    let mut to = Vec::new();
    for addr in addresses(&to_joined_parts.join(",")) {
        if seen.insert(addr.clone()) {
            to.push(addr);
        }
    }

    let env_lower = envelope.to_lowercase();
    let env_valid = is_valid_address(&env_lower);
    let env_out = if env_valid { env_lower } else { String::new() };

    let auto = header_last(head, "auto-submitted").to_lowercase();
    let score = spam_bypass.and_then(|_| extract_spam_score(header_last(head, "x-spam-status")));

    let automated = !env_valid
        || (!auto.is_empty() && auto != "no")
        || contains_word_ci(header_last(head, "precedence"), &["bulk", "list", "junk"])
        || !header_all(head, "list-id").is_empty()
        || !header_all(head, "list-unsubscribe").is_empty()
        || from.starts_with("mailer-daemon@")
        || from.starts_with("postmaster@")
        || from.starts_with("noreply@")
        || from.starts_with("no-reply@");

    let flagged = starts_with_yes_word_ci(header_last(head, "x-spam"))
        || starts_with_yes_word_ci(header_last(head, "x-spam-flag"));

    let mut own_list: Vec<&str> = Vec::with_capacity(1 + extra_addresses.len());
    own_list.push(mailbox);
    for e in extra_addresses {
        own_list.push(e.as_str());
    }

    let addressed = to.iter().any(|item| own_list.contains(&item.as_str()));
    let own = own_list.contains(&from.as_str());

    MailMessage {
        from,
        to,
        envelope: env_out,
        subject: subject.clone(),
        token: extract_verify_token(&subject),
        release_id: header_last(head, &RELEASE_HEADER.to_lowercase()).to_string(),
        score,
        automated,
        flagged,
        addressed,
        own,
    }
}

pub fn fill_template(template: &str, values: &NoticeValues<'_>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < template.len() {
        let rest = &template[i..];
        if rest.starts_with("{sender}") {
            out.push_str(values.sender);
            i += 8;
        } else if rest.starts_with("{subject}") {
            out.push_str(values.subject);
            i += 9;
        } else if rest.starts_with("{mailbox}") {
            out.push_str(values.mailbox);
            i += 9;
        } else if rest.starts_with("{name}") {
            out.push_str(values.name);
            i += 6;
        } else if rest.starts_with("{token}") {
            out.push_str(values.token);
            i += 7;
        } else if rest.starts_with("{reason}") {
            out.push_str(values.reason);
            i += 8;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub fn notify(
    mailbox: &str,
    display_name: &str,
    template: &NoticeTemplate,
    to: &str,
    values: &NoticeValues<'_>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
) -> bool {
    let domain = mailbox.split('@').nth(1).unwrap_or("");
    let name_prefix = if display_name.is_empty() {
        String::new()
    } else {
        format!("{} ", encode_header(display_name))
    };
    let subj = encode_header(&clean(&fill_template(&template.subject, values), 200));
    let mut msg_bytes = [0u8; 16];
    rand::rng().fill(&mut msg_bytes);
    let msg_id = hex::encode(msg_bytes);
    let body = fill_template(&template.body, values);

    let message = [
        format!("From: {name_prefix}<{mailbox}>"),
        format!("To: <{to}>"),
        format!("Subject: {subj}"),
        format!("Date: {}", rfc2822_utc(now)),
        format!("Message-ID: <{msg_id}@{domain}>"),
        "Auto-Submitted: auto-replied".to_string(),
        "X-Auto-Response-Suppress: All".to_string(),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
        "Content-Transfer-Encoding: 8bit".to_string(),
        String::new(),
        body,
        String::new(),
    ]
    .join("\n");

    let args = vec![
        "-i".to_string(),
        "-f".to_string(),
        "<>".to_string(),
        "--".to_string(),
        to.to_string(),
    ];
    sendmail.send(&args, SendmailInput::Text(&message))
}

/// One notice of a kind to a sender per day, and a daily cap per mailbox: the backscatter guard.
/// Exclusive create (`O_CREAT | O_EXCL`), because deliveries run in parallel.
pub fn allow_notice(
    daily_notices: usize,
    store: &Path,
    now: OffsetDateTime,
    kind: &str,
    to: &str,
) -> io::Result<bool> {
    let dir = store.join("sent").join(compact_day(now));
    ensure_dir_700(&dir)?;
    if std::fs::read_dir(&dir)?.count() >= daily_notices {
        return Ok(false);
    }
    let hash = hex::encode(Sha256::digest(format!("{kind} {to}").as_bytes()));
    let path = dir.join(hash);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}
