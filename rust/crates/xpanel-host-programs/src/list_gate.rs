use crate::boxtrapper::{MAX_ROW, strip_leading_release_header};
use crate::mime::{
    MAX_HEAD, MAX_VIEW, addresses, clean, compact_day, is_valid_id, iso_utc_millis, parse_head,
    wildcard,
};
use crate::notice::{
    MailMessage, NoticeTemplate, NoticeValues, allow_notice, header_all, header_last, new_id,
    notify, read_message,
};
use crate::sendmail::{
    SendmailInput, SendmailRunner, SystemSendmail, ensure_dir_700, open_file, read_text, spool,
    write_file_600,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};
use time::{Duration, OffsetDateTime};

pub const LIST_RELEASE_HEADER: &str = "X-List-Release";
pub const MAX_HELD: usize = 5000;
pub const MAX_ROWS: usize = 500;
pub const MAX_ADOPT: usize = 200;
pub const DAILY_NOTICES: usize = 200;
pub const NOTICE_BUDGET_MS: u64 = 10_000;

const ACTIONS: [&str; 3] = ["approve", "reject", "discard"];

pub fn reason_text(key: &str) -> &'static str {
    match key {
        "non_member" => "The sender is not a member of this list.",
        "moderated_member" => "Posts from this member need approval.",
        "moderated_list" => "Every post to this list needs approval.",
        "sender_filter" => "The sender matches a rule of this list.",
        "too_large" => "The message is larger than this list allows.",
        "automated" => "The message looks automated.",
        "gate_failed" => "The list could not check this message during delivery.",
        _ => "",
    }
}

fn is_known_reason(key: &str) -> bool {
    matches!(
        key,
        "non_member"
            | "moderated_member"
            | "moderated_list"
            | "sender_filter"
            | "too_large"
            | "automated"
            | "gate_failed"
    )
}

fn template_for(kind: &str) -> NoticeTemplate {
    match kind {
        "moderator" => NoticeTemplate {
            subject: "Message held for {mailbox}: {subject}".to_string(),
            body: "A message to {mailbox} is waiting for moderation.\n\nFrom: {sender}\nSubject: {subject}\nReason: {reason}\n\nApprove, reject or discard it on the Mailing lists page in xPanel, or under List administration in webmail.\n".to_string(),
        },
        "held" => NoticeTemplate {
            subject: "Your message to {mailbox} is waiting for approval".to_string(),
            body: "Your message with the subject \"{subject}\" is being held until a moderator of {mailbox} reviews it.\n\n{reason}\n".to_string(),
        },
        _ => NoticeTemplate {
            subject: "Your message to {mailbox} was not delivered".to_string(),
            body: "Your message with the subject \"{subject}\" was not delivered to {mailbox}.\n\n{reason}\n".to_string(),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListGateRules {
    pub address: String,
    pub store: String,
    pub members: Vec<String>,
    pub moderators: Vec<String>,
    pub moderated_members: Vec<String>,
    pub posting: String,
    pub non_member_action: String,
    pub member_action: String,
    pub accept_senders: Vec<String>,
    pub hold_senders: Vec<String>,
    pub reject_senders: Vec<String>,
    pub discard_senders: Vec<String>,
    pub max_message_kb: u64,
    pub notify_moderators: bool,
    pub notify_sender: bool,
    pub retention_days: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListPost {
    pub base: MailMessage,
    pub author: String,
    pub from: String,
    pub release_id: String,
    pub list_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeldRow {
    pub id: String,
    pub at: String,
    pub from: String,
    pub envelope: String,
    pub subject: String,
    pub size: u64,
    pub reason: String,
    pub automated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicHeldRow {
    pub id: String,
    pub at: String,
    pub from: String,
    pub subject: String,
    pub size: u64,
    pub reason: String,
}

fn public_row(row: &HeldRow) -> PublicHeldRow {
    PublicHeldRow {
        id: row.id.clone(),
        at: row.at.clone(),
        from: clean(&row.from, 254),
        subject: clean(&row.subject, 300),
        size: row.size,
        reason: if is_known_reason(&row.reason) {
            row.reason.clone()
        } else {
            "gate_failed".to_string()
        },
    }
}

pub fn list_id(address: &str) -> String {
    format!("<{}>", address.replacen('@', ".", 1))
}

/// The facts the decision reads. Two authors name no single sender, so neither counts as a member.
pub fn read_post(head: &BTreeMap<String, Vec<String>>, envelope: &str) -> ListPost {
    let base = read_message(head, envelope, None, "", &[]);
    let authors = addresses(&header_all(head, "from").join(","));
    let author = authors.first().cloned().unwrap_or_default();
    let from = if authors.len() == 1 {
        authors[0].clone()
    } else {
        String::new()
    };
    let release_id = header_last(head, &LIST_RELEASE_HEADER.to_lowercase()).to_string();
    let list_ids = header_all(head, "list-id").to_vec();
    ListPost {
        base,
        author,
        from,
        release_id,
        list_ids,
    }
}

fn listed(patterns: &[String], sender: &str) -> bool {
    !sender.is_empty() && patterns.iter().any(|pattern| wildcard(pattern, sender))
}

/// Mailman's order: a member's own moderation flag, then a non-member's accept, hold, reject and discard filters, then the list.
pub fn decide(
    rules: &ListGateRules,
    post: &ListPost,
    size: u64,
    take_pass: &mut dyn FnMut(&str) -> bool,
) -> Decision {
    if !post.release_id.is_empty() && take_pass(&post.release_id) {
        return Decision {
            action: "pass".to_string(),
            reason: "approved",
        };
    }
    let expected_list_id = list_id(&rules.address);
    if post
        .list_ids
        .iter()
        .any(|value| value.contains(&expected_list_id))
    {
        return Decision {
            action: "discard".to_string(),
            reason: "loop",
        };
    }
    if post.base.automated {
        return Decision {
            action: "hold".to_string(),
            reason: "automated",
        };
    }
    let sender = &post.from;
    if !sender.is_empty() && rules.members.iter().any(|m| m == sender) {
        if rules.moderated_members.iter().any(|m| m == sender) {
            return Decision {
                action: rules.member_action.clone(),
                reason: "moderated_member",
            };
        }
    } else if !listed(&rules.accept_senders, sender) {
        if listed(&rules.hold_senders, sender) {
            return Decision {
                action: "hold".to_string(),
                reason: "sender_filter",
            };
        }
        if listed(&rules.reject_senders, sender) {
            return Decision {
                action: "reject".to_string(),
                reason: "sender_filter",
            };
        }
        if listed(&rules.discard_senders, sender) {
            return Decision {
                action: "discard".to_string(),
                reason: "sender_filter",
            };
        }
        if rules.posting != "open" {
            return Decision {
                action: rules.non_member_action.clone(),
                reason: "non_member",
            };
        }
    }
    if rules.posting == "moderated" {
        return Decision {
            action: "hold".to_string(),
            reason: "moderated_list",
        };
    }
    if rules.max_message_kb > 0 && size > rules.max_message_kb.saturating_mul(1024) {
        return Decision {
            action: "hold".to_string(),
            reason: "too_large",
        };
    }
    Decision {
        action: "pass".to_string(),
        reason: "allowed",
    }
}

fn is_dropped_outgoing_header(line: &[u8]) -> bool {
    let mut name_end = 0;
    while name_end < line.len() && line[name_end] != b':' {
        name_end += 1;
    }
    if name_end == line.len() {
        return false;
    }
    let name = &line[..name_end];
    let trimmed = trim_trailing_htab_space(name);
    trimmed.eq_ignore_ascii_case(b"return-path")
        || trimmed.eq_ignore_ascii_case(b"delivered-to")
        || trimmed.eq_ignore_ascii_case(b"x-list-release")
        || trimmed.eq_ignore_ascii_case(b"list-id")
        || trimmed.eq_ignore_ascii_case(b"list-post")
        || trimmed.eq_ignore_ascii_case(b"precedence")
}

fn trim_trailing_htab_space(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    &bytes[..end]
}

fn find_header_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    // Match first /\r?\n\r?\n/, returning (index, length_of_first_newline)
    let mut i = 0;
    while i < buf.len() {
        let first_len = if buf[i] == b'\r' && i + 1 < buf.len() && buf[i + 1] == b'\n' {
            2
        } else if buf[i] == b'\n' {
            1
        } else {
            i += 1;
            continue;
        };
        let next = i + first_len;
        if next < buf.len()
            && (buf[next] == b'\n'
                || (buf[next] == b'\r' && next + 1 < buf.len() && buf[next + 1] == b'\n'))
        {
            return Some((i, first_len));
        }
        i += first_len;
    }
    None
}

fn split_header_fields(head_bytes: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < head_bytes.len() {
        let nl_len =
            if head_bytes[i] == b'\r' && i + 1 < head_bytes.len() && head_bytes[i + 1] == b'\n' {
                2
            } else if head_bytes[i] == b'\n' {
                1
            } else {
                i += 1;
                continue;
            };
        let after = i + nl_len;
        if after == head_bytes.len() || (head_bytes[after] != b' ' && head_bytes[after] != b'\t') {
            parts.push(&head_bytes[start..i]);
            start = after;
        }
        i = after;
    }
    if start <= head_bytes.len() && (start < head_bytes.len() || parts.is_empty()) {
        parts.push(&head_bytes[start..]);
    }
    parts
}

/// The fan-out copy: delivery trace of the hidden user goes, the list headers of RFC 2369 and RFC 2919 come in.
pub fn write_outgoing(rules: &ListGateRules, source: &Path, target: &Path) -> io::Result<()> {
    let mut input = open_file(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)?;

    let mut first = vec![0u8; MAX_HEAD];
    let mut read_len = 0;
    while read_len < MAX_HEAD {
        let n = input.read(&mut first[read_len..])?;
        if n == 0 {
            break;
        }
        read_len += n;
    }
    let slice = &first[..read_len];

    let mut prefix = format!(
        "List-Id: {}\nList-Post: <mailto:{}>\nPrecedence: list\n",
        list_id(&rules.address),
        rules.address
    )
    .into_bytes();

    let position = if let Some((end_idx, first_nl_len)) = find_header_boundary(slice) {
        let kept_fields: Vec<&[u8]> = split_header_fields(&slice[..end_idx])
            .into_iter()
            .filter(|line| !is_dropped_outgoing_header(line))
            .collect();
        for (idx, field) in kept_fields.iter().enumerate() {
            if idx > 0 {
                prefix.push(b'\n');
            }
            prefix.extend_from_slice(field);
        }
        prefix.push(b'\n');
        (end_idx + first_nl_len) as u64
    } else {
        0
    };

    output.write_all(&prefix)?;
    input.seek(SeekFrom::Start(position))?;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        output.write_all(&chunk[..n])?;
    }
    Ok(())
}

fn fan_out(
    rules: &ListGateRules,
    source: &Path,
    envelope: &str,
    sendmail: &mut dyn SendmailRunner,
) -> io::Result<bool> {
    let outgoing = Path::new(&format!("{}.out", source.display())).to_path_buf();
    write_outgoing(rules, source, &outgoing)?;
    let env_arg = if envelope.is_empty() { "<>" } else { envelope };
    let mut args = vec![
        "-i".to_string(),
        "-f".to_string(),
        env_arg.to_string(),
        "--".to_string(),
    ];
    args.extend(rules.members.iter().cloned());
    let sent = sendmail.send(&args, SendmailInput::File(&outgoing));
    let _ = fs::remove_file(&outgoing);
    Ok(sent)
}

fn held_file(store: &Path, id: &str, ext: &str) -> PathBuf {
    store.join("held").join(format!("{id}{ext}"))
}

fn hold(
    store: &Path,
    target: &Path,
    id: &str,
    post: &ListPost,
    size: u64,
    reason: &str,
    now: OffsetDateTime,
) -> io::Result<()> {
    let row = HeldRow {
        id: id.to_string(),
        at: iso_utc_millis(now),
        from: post.author.clone(),
        envelope: post.base.envelope.clone(),
        subject: post.base.subject.clone(),
        size,
        reason: reason.to_string(),
        automated: post.base.automated,
    };
    write_file_600(
        &held_file(store, id, ".json"),
        serde_json::to_string(&row)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .as_bytes(),
    )?;
    fs::rename(target, held_file(store, id, ".eml"))
}

fn read_held(store: &Path, id: &str) -> Option<HeldRow> {
    if !is_valid_id(id) {
        return None;
    }
    let text = read_text(&held_file(store, id, ".json"), MAX_ROW).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    let obj = val.as_object()?;
    if obj.get("id").and_then(|v| v.as_str()) != Some(id) {
        return None;
    }
    let from = obj.get("from")?.as_str()?.to_string();
    let at = obj.get("at")?.as_str()?.to_string();
    let envelope = obj
        .get("envelope")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let subject = obj
        .get("subject")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let size = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
    let reason = obj
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let automated = obj
        .get("automated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Some(HeldRow {
        id: id.to_string(),
        at,
        from,
        envelope,
        subject,
        size,
        reason,
        automated,
    })
}

fn drop_held(store: &Path, id: &str) {
    if !is_valid_id(id) {
        return;
    }
    for ext in [".eml", ".json"] {
        let _ = fs::remove_file(held_file(store, id, ext));
    }
}

fn held_ids(store: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(store.join("held")) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".json").map(ToString::to_string))
        .filter(|id| is_valid_id(id))
        .collect();
    ids.sort();
    ids.reverse();
    Ok(ids)
}

fn purge(store: &Path, rules: &ListGateRules, now: OffsetDateTime) -> io::Result<()> {
    let mark = store.join(".purged");
    let today = compact_day(now);
    if let Ok(existing) = read_text(&mark, MAX_ROW)
        && existing == today
    {
        return Ok(());
    }
    let days_back = rules.retention_days.max(1);
    let oldest = compact_day(now - Duration::seconds(days_back.saturating_mul(86_400)));
    if rules.retention_days > 0 {
        for id in held_ids(store)? {
            if &id[..8] < oldest.as_str() {
                drop_held(store, &id);
            }
        }
    }
    for sub in ["sent", "pass"] {
        let dir = store.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().into_string().ok() else {
                continue;
            };
            if name.len() >= 8 && &name[..8] < oldest.as_str() {
                let p = dir.join(&name);
                if p.is_dir() {
                    let _ = fs::remove_dir_all(p);
                } else {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
    write_file_600(&mark, today.as_bytes())
}

fn tell_moderators(
    rules: &ListGateRules,
    store: &Path,
    id: &str,
    values: &NoticeValues<'_>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
    in_time: &dyn Fn() -> bool,
) -> io::Result<()> {
    if rules.notify_moderators {
        let tmpl = template_for("moderator");
        let kind = format!("held {id}");
        for moderator in &rules.moderators {
            if in_time() && allow_notice(DAILY_NOTICES, store, now, &kind, moderator)? {
                notify(&rules.address, "", &tmpl, moderator, values, sendmail, now);
            }
        }
    }
    Ok(())
}

pub fn filter(
    rules_path: &Path,
    input: &mut dyn Read,
    env: &HashMap<String, String>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
) -> Result<String, Box<dyn std::error::Error>> {
    let clock = || -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(StdDuration::ZERO)
            .as_millis() as u64
    };
    filter_with_clock(rules_path, input, env, sendmail, now, &clock)
}

pub fn filter_with_clock(
    rules_path: &Path,
    input: &mut dyn Read,
    env: &HashMap<String, String>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
    clock_ms: &dyn Fn() -> u64,
) -> Result<String, Box<dyn std::error::Error>> {
    let rules: ListGateRules = serde_json::from_str(&fs::read_to_string(rules_path)?)?;
    let store = Path::new(&rules.store);
    let dir = store.join("held");
    let started = clock_ms();
    let in_time = || clock_ms().saturating_sub(started) < NOTICE_BUDGET_MS;

    ensure_dir_700(store)?;
    purge(store, &rules, now)?;

    let id = new_id(now);
    let spooled = spool(&dir, &id, input, LIST_RELEASE_HEADER)?;
    let target = spooled.target;

    let res = (|| -> Result<String, Box<dyn std::error::Error>> {
        let sender = env.get("SENDER").map(String::as_str).unwrap_or("");
        let post = read_post(&parse_head(&spooled.head), sender);
        let mut take_pass = |val: &str| -> bool {
            if !is_valid_id(val) {
                return false;
            }
            fs::remove_file(store.join("pass").join(val)).is_ok()
        };
        let decision = decide(&rules, &post, spooled.size, &mut take_pass);

        let sender_disp = if post.author.is_empty() {
            "-"
        } else {
            post.author.as_str()
        };
        let subj_short = clean(&post.base.subject, 120);
        let values = NoticeValues {
            sender: sender_disp,
            subject: &subj_short,
            mailbox: &rules.address,
            name: "",
            token: "",
            reason: reason_text(decision.reason),
        };

        if decision.action == "pass" {
            if !fan_out(&rules, &target, &post.base.envelope, sendmail)? {
                return Err("fan_out_failed".into());
            }
            let _ = fs::remove_file(&target);
        } else if decision.action == "reject" {
            let _ = fs::remove_file(&target);
            send_sender_notice(
                &rules, store, &post, &values, "rejected", sendmail, now, &in_time,
            )?;
        } else if decision.action == "discard" {
            let _ = fs::remove_file(&target);
        } else {
            if fs::read_dir(&dir)?.count() > MAX_HELD * 2 {
                return Err("queue_full".into());
            }
            hold(
                store,
                &target,
                &id,
                &post,
                spooled.size,
                decision.reason,
                now,
            )?;
            tell_moderators(&rules, store, &id, &values, sendmail, now, &in_time)?;
            if rules.notify_sender {
                send_sender_notice(
                    &rules, store, &post, &values, "held", sendmail, now, &in_time,
                )?;
            }
        }
        Ok(String::new())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&target);
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn send_sender_notice(
    rules: &ListGateRules,
    store: &Path,
    post: &ListPost,
    values: &NoticeValues<'_>,
    kind: &str,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
    in_time: &dyn Fn() -> bool,
) -> io::Result<()> {
    if in_time()
        && !post.base.envelope.is_empty()
        && !post.base.automated
        && allow_notice(DAILY_NOTICES, store, now, kind, &post.base.envelope)?
    {
        let tmpl = template_for(kind);
        notify(
            &rules.address,
            "",
            &tmpl,
            &post.base.envelope,
            values,
            sendmail,
            now,
        );
    }
    Ok(())
}

fn adopt(store: &Path, maildir: &Path, now: OffsetDateTime) -> io::Result<()> {
    let incoming = maildir.join("new");
    let entries = match fs::read_dir(&incoming) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .take(MAX_ADOPT)
        .collect();
    for name in names {
        let file_path = incoming.join(&name);
        let mut f = open_file(&file_path)?;
        let id = new_id(now);
        let spooled = spool(&store.join("held"), &id, &mut f, LIST_RELEASE_HEADER)?;
        drop(f);
        let parsed = parse_head(&spooled.head);
        let return_path = header_all(&parsed, "return-path").join(",");
        let envelope = addresses(&return_path)
            .into_iter()
            .next()
            .unwrap_or_default();
        let post = read_post(&parsed, &envelope);
        hold(
            store,
            &spooled.target,
            &id,
            &post,
            spooled.size,
            "gate_failed",
            now,
        )?;
        fs::remove_file(&file_path)?;
    }
    Ok(())
}

pub fn queue_view(
    store: &Path,
    maildir: &Path,
    now: OffsetDateTime,
) -> io::Result<serde_json::Value> {
    adopt(store, maildir, now)?;
    let ids = held_ids(store)?;
    let total = ids.len();
    let rows: Vec<PublicHeldRow> = ids
        .iter()
        .take(MAX_ROWS)
        .filter_map(|id| read_held(store, id))
        .map(|row| public_row(&row))
        .collect();
    Ok(serde_json::json!({
        "total": total,
        "rows": rows,
    }))
}

pub fn message_view(store: &Path, id: &str) -> io::Result<serde_json::Value> {
    let Some(row) = read_held(store, id) else {
        return Ok(serde_json::json!({ "found": false }));
    };
    let mut f = open_file(&held_file(store, id, ".eml"))?;
    let total_size = f.metadata()?.len();
    let mut buf = vec![0u8; MAX_VIEW];
    let mut read_len = 0;
    while read_len < MAX_VIEW {
        let n = f.read(&mut buf[read_len..])?;
        if n == 0 {
            break;
        }
        read_len += n;
    }
    let raw_text = String::from_utf8_lossy(&buf[..read_len]);
    let stripped = strip_leading_release_header(&raw_text, LIST_RELEASE_HEADER);
    let normalized = stripped.replace("\r\n", "\n");
    let (headers, body) = match normalized.find("\n\n") {
        Some(idx) => (&normalized[..idx], &normalized[idx + 2..]),
        None => (normalized.as_str(), ""),
    };
    let pub_row = public_row(&row);
    Ok(serde_json::json!({
        "found": true,
        "id": pub_row.id,
        "at": pub_row.at,
        "from": pub_row.from,
        "subject": pub_row.subject,
        "size": pub_row.size,
        "reason": pub_row.reason,
        "headers": headers,
        "body": body,
        "truncated": total_size > MAX_VIEW as u64,
    }))
}

fn release(
    store: &Path,
    address: &str,
    row: &HeldRow,
    sendmail: &mut dyn SendmailRunner,
) -> io::Result<bool> {
    let pass_dir = store.join("pass");
    ensure_dir_700(&pass_dir)?;
    let mark = pass_dir.join(&row.id);
    write_file_600(&mark, b"")?;

    let eml = held_file(store, &row.id, ".eml");
    let env_arg = if row.envelope.is_empty() {
        "<>"
    } else {
        row.envelope.as_str()
    };
    let args = vec![
        "-i".to_string(),
        "-f".to_string(),
        env_arg.to_string(),
        "--".to_string(),
        address.to_string(),
    ];
    let sent = sendmail.send(&args, SendmailInput::File(&eml));
    if sent {
        drop_held(store, &row.id);
    } else {
        let _ = fs::remove_file(&mark);
    }
    Ok(sent)
}

pub fn act(
    store: &Path,
    address: &str,
    action: &str,
    reason_b64: &str,
    ids: &[String],
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let reason_text = if reason_b64 == "-" {
        String::new()
    } else {
        let decoded = STANDARD.decode(reason_b64)?;
        clean(&String::from_utf8_lossy(&decoded), 500)
    };
    let mut done: usize = 0;
    let mut failed: usize = 0;
    let rejected_tmpl = template_for("rejected");

    for id in ids {
        let Some(row) = read_held(store, id) else {
            continue;
        };
        if action == "approve" {
            if release(store, address, &row, sendmail)? {
                done += 1;
            } else {
                failed += 1;
            }
            continue;
        }
        if action == "reject"
            && !row.envelope.is_empty()
            && !row.automated
            && allow_notice(
                DAILY_NOTICES,
                store,
                now,
                &format!("rejected {id}"),
                &row.envelope,
            )?
        {
            let subj_short = clean(&row.subject, 120);
            let values = NoticeValues {
                sender: "",
                subject: &subj_short,
                mailbox: address,
                name: "",
                token: "",
                reason: &reason_text,
            };
            notify(
                address,
                "",
                &rejected_tmpl,
                &row.envelope,
                &values,
                sendmail,
                now,
            );
        }
        drop_held(store, id);
        done += 1;
    }

    Ok(serde_json::json!({
        "done": done,
        "failed": failed,
    }))
}

pub fn run_main(
    argv: &[String],
    input: &mut dyn Read,
    env: &HashMap<String, String>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
) -> Result<String, Box<dyn std::error::Error>> {
    let op = argv.first().map(String::as_str).unwrap_or("");
    let target = argv.get(1).map(String::as_str).unwrap_or("");
    if op == "filter" {
        if target.is_empty() {
            return Err("missing_rules_path".into());
        }
        return filter(Path::new(target), input, env, sendmail, now);
    }
    let store = Path::new(target);
    if target.is_empty() || !store.is_absolute() {
        return Err("store_path".into());
    }
    match op {
        "queue" => {
            let maildir_str = argv.get(2).map(String::as_str).ok_or("missing_maildir")?;
            let maildir = Path::new(maildir_str);
            if !maildir.is_absolute() {
                return Err("maildir_path".into());
            }
            Ok(serde_json::to_string(&queue_view(store, maildir, now)?)?)
        }
        "message" => {
            let id = argv.get(2).map(String::as_str).ok_or("missing_id")?;
            Ok(serde_json::to_string(&message_view(store, id)?)?)
        }
        "act" => {
            let address = argv.get(2).map(String::as_str).ok_or("missing_address")?;
            let action = argv.get(3).map(String::as_str).ok_or("missing_action")?;
            let reason = argv.get(4).map(String::as_str).ok_or("missing_reason")?;
            if !ACTIONS.contains(&action) {
                return Err("unknown_operation".into());
            }
            let ids = if argv.len() > 5 { &argv[5..] } else { &[] };
            Ok(serde_json::to_string(&act(
                store, address, action, reason, ids, sendmail, now,
            )?)?)
        }
        "purge" => {
            let maildir_str = argv.get(2).map(String::as_str).ok_or("missing_maildir")?;
            let maildir = Path::new(maildir_str);
            if !maildir.is_absolute() {
                return Err("maildir_path".into());
            }
            for dir in [store, maildir] {
                match fs::remove_dir_all(dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
            Ok("{\"purged\":true}".to_string())
        }
        _ => Err("unknown_operation".into()),
    }
}

pub fn cli_main() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let env: HashMap<String, String> = std::env::vars().collect();
    let mut stdin = io::stdin().lock();
    let mut sendmail = SystemSendmail;
    match run_main(
        &argv,
        &mut stdin,
        &env,
        &mut sendmail,
        OffsetDateTime::now_utc(),
    ) {
        Ok(out) => {
            let mut stdout = io::stdout().lock();
            if stdout.write_all(out.as_bytes()).is_err() || stdout.flush().is_err() {
                75
            } else {
                0
            }
        }
        Err(e) => {
            eprintln!("{e}");
            75
        }
    }
}
