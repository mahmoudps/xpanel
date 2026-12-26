use crate::mime::{
    MAX_VIEW, RuleField, SENT_HEAD, addresses, clean, compact_day, is_valid_day, is_valid_id,
    iso_day, iso_utc_millis, iso_utc_secs, parse_head, parse_rule, wildcard,
};
use crate::notice::{
    MailMessage, NoticeTemplate, NoticeValues, RELEASE_HEADER, allow_notice, new_id, notify,
    read_message,
};
use crate::sendmail::{
    SendmailInput, SendmailRunner, SystemSendmail, append_file_600, confine_child, ensure_dir_700,
    open_file, read_text, spool, write_file_600,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use time::{Duration, OffsetDateTime};

pub const MAX_HELD_PER_DAY: usize = 5000;
pub const MAX_LIST_BYTES: usize = 60 * 1024;
pub const MAX_RULES: usize = 1000;
pub const MAX_RELEASE: usize = 200;
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub const MAX_ASSOCIATED: usize = 20;
pub const SENT_SCAN: usize = 500;
/// A list or a day of the log; the log stops growing at half of it.
const MAX_TEXT: u64 = 2 * MAX_LOG_BYTES;
/// The facts of one held message.
pub(crate) const MAX_ROW: u64 = 64 * 1024;

const LISTS: [&str; 3] = ["allow", "ignore", "deny"];
const ACTIONS: [&str; 5] = ["deliver", "allow", "delete", "ignore", "deny"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoxTrapperTemplates {
    pub verify: NoticeTemplate,
    pub released: NoticeTemplate,
    pub failed: NoticeTemplate,
    pub deny: NoticeTemplate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperRules {
    pub mailbox: String,
    pub store: String,
    pub extra_addresses: Vec<String>,
    pub display_name: String,
    pub retention_days: i64,
    pub spam_bypass: Option<f64>,
    pub auto_allow_sent: bool,
    pub allow_by_association: bool,
    pub daily_notices: usize,
    pub templates: BoxTrapperTemplates,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxTrapperLists {
    pub allow: Vec<String>,
    pub ignore: Vec<String>,
    pub deny: Vec<String>,
}

impl BoxTrapperLists {
    fn list_mut(&mut self, name: &str) -> &mut Vec<String> {
        match name {
            "allow" => &mut self.allow,
            "ignore" => &mut self.ignore,
            _ => &mut self.deny,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedRow {
    pub id: String,
    pub at: String,
    pub from: String,
    pub envelope: String,
    pub subject: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicQueueRow {
    pub id: String,
    pub at: String,
    pub from: String,
    pub subject: String,
    pub size: u64,
}

fn public_row(row: &QueuedRow) -> PublicQueueRow {
    PublicQueueRow {
        id: row.id.clone(),
        at: row.at.clone(),
        from: clean(&row.from, 254),
        subject: clean(&row.subject, 300),
        size: row.size,
    }
}

fn matches_rules(lines: &[String], message: &MailMessage) -> bool {
    let subj_lower = message.subject.to_lowercase();
    lines.iter().any(|line| {
        let Some(rule) = parse_rule(line) else {
            return false;
        };
        match rule.field {
            RuleField::Subject => wildcard(&rule.pattern, &subj_lower),
            RuleField::To => message.to.iter().any(|item| wildcard(&rule.pattern, item)),
            RuleField::From => wildcard(&rule.pattern, &message.from),
        }
    })
}

pub trait DecisionContext {
    fn take_pass(&mut self, value: &str) -> bool;
    fn wrote_to(&mut self, from: &str) -> bool;
}

/// Ignore beats deny beats allow; a stranger's automatic mail never earns a challenge.
pub fn decide(
    rules: &BoxTrapperRules,
    lists: &BoxTrapperLists,
    message: &MailMessage,
    context: &mut dyn DecisionContext,
) -> &'static str {
    if !message.release_id.is_empty() && context.take_pass(&message.release_id) {
        return "pass";
    }
    if matches_rules(&lists.ignore, message) {
        return "ignore";
    }
    if matches_rules(&lists.deny, message) {
        return "deny";
    }
    if message.token.is_some() && !message.automated {
        return "verify";
    }
    if matches_rules(&lists.allow, message) {
        return "allow";
    }
    if let (Some(score), Some(bypass)) = (message.score, rules.spam_bypass)
        && score < bypass
    {
        return "bypass";
    }
    if rules.auto_allow_sent
        && !message.from.is_empty()
        && !message.own
        && context.wrote_to(&message.from)
    {
        return "sent";
    }
    if message.from.is_empty()
        || message.automated
        || message.flagged
        || !message.addressed
        || message.own
    {
        "quiet"
    } else {
        "challenge"
    }
}

fn read_list(store: &Path, list: &str) -> io::Result<Vec<String>> {
    let path = store.join(format!("{list}.txt"));
    match read_text(&path, MAX_TEXT) {
        Ok(text) => Ok(text
            .split('\n')
            .filter(|line| !line.is_empty())
            .take(MAX_RULES)
            .map(ToString::to_string)
            .collect()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

pub fn read_lists(store: &Path) -> io::Result<BoxTrapperLists> {
    Ok(BoxTrapperLists {
        allow: read_list(store, "allow")?,
        ignore: read_list(store, "ignore")?,
        deny: read_list(store, "deny")?,
    })
}

pub fn lists_revision(lists: &BoxTrapperLists) -> String {
    let encoded = serde_json::to_string(lists).unwrap_or_default();
    hex::encode(Sha256::digest(encoded.as_bytes()))
}

fn add_rule(store: &Path, list: &str, line: &str) -> io::Result<()> {
    if read_list(store, list)?
        .iter()
        .any(|existing| existing == line)
    {
        return Ok(());
    }
    append_file_600(
        &store.join(format!("{list}.txt")),
        format!("{line}\n").as_bytes(),
    )
}

fn write_log(
    store: &Path,
    now: OffsetDateTime,
    action: &str,
    from: &str,
    subject: &str,
) -> io::Result<()> {
    let dir = store.join("log");
    ensure_dir_700(&dir)?;
    let day_iso = iso_day(&compact_day(now));
    let file = dir.join(format!("{day_iso}.log"));
    if let Ok(meta) = fs::metadata(&file)
        && meta.len() > MAX_LOG_BYTES
    {
        return Ok(());
    }
    let from_disp = if from.is_empty() { "-" } else { from };
    let line = format!(
        "{} {action} {from_disp} {}\n",
        iso_utc_secs(now),
        clean(subject, 200)
    );
    append_file_600(&file, line.as_bytes())
}

fn read_queued(store: &Path, id: &str) -> Option<QueuedRow> {
    if !is_valid_id(id) {
        return None;
    }
    let path = store
        .join("queue")
        .join(&id[..8])
        .join(format!("{id}.json"));
    let text = read_text(&path, MAX_ROW).ok()?;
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
    Some(QueuedRow {
        id: id.to_string(),
        at,
        from,
        envelope,
        subject,
        size,
    })
}

fn queue_rows(store: &Path, day: &str) -> io::Result<Vec<QueuedRow>> {
    if !is_valid_day(day) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid_day"));
    }
    let dir = confine_child(&store.join("queue"), day)?;
    let entries = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut rows = Vec::new();
    for entry in entries.flatten().take(MAX_HELD_PER_DAY * 2) {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(stem) = name_str.strip_suffix(".json")
            && is_valid_id(stem)
            && let Some(row) = read_queued(store, stem)
        {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    Ok(rows)
}

fn queue_days(store: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(store.join("queue")) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut days: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_valid_day(name))
        .collect();
    days.sort();
    days.reverse();
    Ok(days)
}

fn drop_queued(store: &Path, id: &str) {
    if !is_valid_id(id) {
        return;
    }
    let dir = store.join("queue").join(&id[..8]);
    for ext in [".eml", ".json"] {
        let _ = fs::remove_file(dir.join(format!("{id}{ext}")));
    }
}

fn same_sender(store: &Path, from: &str) -> io::Result<Vec<QueuedRow>> {
    let mut matched = Vec::new();
    for day in queue_days(store)? {
        for row in queue_rows(store, &day)? {
            if row.from == from {
                matched.push(row);
                if matched.len() >= MAX_RELEASE {
                    return Ok(matched);
                }
            }
        }
    }
    Ok(matched)
}

fn release(
    store: &Path,
    mailbox: &str,
    row: &QueuedRow,
    sendmail: &mut dyn SendmailRunner,
) -> io::Result<bool> {
    if !is_valid_id(&row.id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid_id"));
    }
    let eml = store
        .join("queue")
        .join(&row.id[..8])
        .join(format!("{}.eml", row.id));
    let pass_dir = store.join("pass");
    ensure_dir_700(&pass_dir)?;
    let mark = pass_dir.join(&row.id);
    write_file_600(&mark, b"")?;

    let envelope = if row.envelope.is_empty() {
        "<>"
    } else {
        row.envelope.as_str()
    };
    let args = vec![
        "-i".to_string(),
        "-f".to_string(),
        envelope.to_string(),
        "--".to_string(),
        mailbox.to_string(),
    ];
    let sent = sendmail.send(&args, SendmailInput::File(&eml));
    if sent {
        drop_queued(store, &row.id);
    } else {
        let _ = fs::remove_file(&mark);
    }
    Ok(sent)
}

fn wrote_to(store: &Path, from: &str) -> bool {
    let Some(box_dir) = store.parent() else {
        return false;
    };
    for folder in [".Sent/cur", ".Sent/new"] {
        let dir = box_dir.join(folder);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort_by_key(|name| {
            let prefix_len = name.bytes().take_while(|b| b.is_ascii_digit()).count();
            let num = if prefix_len > 0 {
                name[..prefix_len].parse::<i64>().unwrap_or(0)
            } else {
                0
            };
            std::cmp::Reverse(num)
        });

        for name in names.into_iter().take(SENT_SCAN) {
            let Ok(mut f) = open_file(&dir.join(name)) else {
                continue;
            };
            let mut buf = vec![0u8; SENT_HEAD];
            let Ok(n) = f.read(&mut buf) else {
                continue;
            };
            let head = parse_head(&buf[..n]);
            let mut joined = Vec::new();
            for field in ["to", "cc", "bcc"] {
                if let Some(vals) = head.get(field) {
                    joined.extend(vals.iter().map(String::as_str));
                }
            }
            if addresses(&joined.join(",")).iter().any(|addr| addr == from) {
                return true;
            }
        }
    }
    false
}

fn purge(store: &Path, rules: &BoxTrapperRules, now: OffsetDateTime) -> io::Result<()> {
    let mark = store.join(".purged");
    let today = compact_day(now);
    if let Ok(existing) = read_text(&mark, MAX_ROW)
        && existing == today
    {
        return Ok(());
    }
    let cutoff = now - Duration::seconds(rules.retention_days.saturating_mul(86_400));
    let oldest = compact_day(cutoff);
    for name in queue_days(store)? {
        if name < oldest {
            let _ = fs::remove_dir_all(store.join("queue").join(name));
        }
    }
    for sub in ["sent", "log"] {
        let dir = store.join(sub);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            let normalized = name.trim_end_matches(".log").replace('-', "");
            if normalized < oldest {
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

struct FsDecisionContext<'a> {
    store: &'a Path,
}

impl DecisionContext for FsDecisionContext<'_> {
    fn take_pass(&mut self, value: &str) -> bool {
        if !is_valid_id(value) {
            return false;
        }
        fs::remove_file(self.store.join("pass").join(value)).is_ok()
    }

    fn wrote_to(&mut self, from: &str) -> bool {
        wrote_to(self.store, from)
    }
}

pub fn filter(
    rules_path: &Path,
    input: &mut dyn Read,
    env: &HashMap<String, String>,
    sendmail: &mut dyn SendmailRunner,
    now: OffsetDateTime,
) -> Result<String, Box<dyn std::error::Error>> {
    let rules_text = fs::read_to_string(rules_path)?;
    let rules: BoxTrapperRules = serde_json::from_str(&rules_text)?;
    let store = Path::new(&rules.store);
    ensure_dir_700(store)?;
    purge(store, &rules, now)?;

    let day = compact_day(now);
    let id = new_id(now);
    let lists = read_lists(store)?;
    let queue_day_dir = store.join("queue").join(&day);
    let spooled = spool(&queue_day_dir, &id, input, RELEASE_HEADER)?;
    let target = spooled.target;

    let res = (|| -> Result<String, Box<dyn std::error::Error>> {
        let head = parse_head(&spooled.head);
        let sender = env.get("SENDER").map(String::as_str).unwrap_or("");
        let message = read_message(
            &head,
            sender,
            rules.spam_bypass,
            &rules.mailbox,
            &rules.extra_addresses,
        );
        let mut ctx = FsDecisionContext { store };
        let action = decide(&rules, &lists, &message, &mut ctx);
        let subj_short = clean(&message.subject, 120);
        let values = NoticeValues {
            sender: &message.from,
            subject: &subj_short,
            mailbox: &rules.mailbox,
            name: &rules.display_name,
            token: &id,
            reason: "",
        };
        write_log(store, now, action, &message.from, &message.subject)?;

        if action == "pass" {
            let _ = fs::remove_file(&target);
            return Ok("allow".to_string());
        }
        if action == "ignore" {
            let _ = fs::remove_file(&target);
            return Ok("hold".to_string());
        }
        if action == "deny" {
            let _ = fs::remove_file(&target);
            if !message.automated
                && allow_notice(rules.daily_notices, store, now, "deny", &message.envelope)?
            {
                notify(
                    &rules.mailbox,
                    &rules.display_name,
                    &rules.templates.deny,
                    &message.envelope,
                    &values,
                    sendmail,
                    now,
                );
            }
            return Ok("hold".to_string());
        }
        if action == "verify" {
            let _ = fs::remove_file(&target);
            let token_id = message.token.as_deref().unwrap_or("");
            if let Some(row) = read_queued(store, token_id) {
                if row.from == message.from
                    || (!row.envelope.is_empty() && row.envelope == message.envelope)
                {
                    add_rule(store, "allow", &format!("from {}", row.from))?;
                    for item in same_sender(store, &row.from)? {
                        let _ = release(store, &rules.mailbox, &item, sendmail);
                    }
                    let rel_subj = clean(&row.subject, 120);
                    let rel_values = NoticeValues {
                        subject: &rel_subj,
                        ..values
                    };
                    notify(
                        &rules.mailbox,
                        &rules.display_name,
                        &rules.templates.released,
                        &message.envelope,
                        &rel_values,
                        sendmail,
                        now,
                    );
                    write_log(store, now, "released", &row.from, &row.subject)?;
                } else if allow_notice(
                    rules.daily_notices,
                    store,
                    now,
                    "failed",
                    &message.envelope,
                )? {
                    notify(
                        &rules.mailbox,
                        &rules.display_name,
                        &rules.templates.failed,
                        &message.envelope,
                        &values,
                        sendmail,
                        now,
                    );
                }
            } else if allow_notice(rules.daily_notices, store, now, "failed", &message.envelope)? {
                notify(
                    &rules.mailbox,
                    &rules.display_name,
                    &rules.templates.failed,
                    &message.envelope,
                    &values,
                    sendmail,
                    now,
                );
            }
            return Ok("hold".to_string());
        }
        if action == "allow" || action == "bypass" || action == "sent" {
            let _ = fs::remove_file(&target);
            if action == "sent" {
                add_rule(store, "allow", &format!("from {}", message.from))?;
            }
            if action == "allow" && rules.allow_by_association {
                let mut own = vec![rules.mailbox.as_str()];
                for extra in &rules.extra_addresses {
                    own.push(extra.as_str());
                }
                for item in message
                    .to
                    .iter()
                    .filter(|addr| !own.contains(&addr.as_str()))
                    .take(MAX_ASSOCIATED)
                {
                    let rule_line = format!("from {item}");
                    if !lists.deny.contains(&rule_line) && !lists.ignore.contains(&rule_line) {
                        add_rule(store, "allow", &rule_line)?;
                    }
                }
            }
            return Ok("allow".to_string());
        }

        if fs::read_dir(&queue_day_dir)?.count() > MAX_HELD_PER_DAY * 2 {
            let _ = fs::remove_file(&target);
            return Ok("keep".to_string());
        }

        let row = QueuedRow {
            id: id.clone(),
            at: iso_utc_millis(now),
            from: message.from.clone(),
            envelope: message.envelope.clone(),
            subject: message.subject.clone(),
            size: spooled.size,
        };
        write_file_600(
            &queue_day_dir.join(format!("{id}.json")),
            serde_json::to_string(&row)?.as_bytes(),
        )?;
        fs::rename(&target, queue_day_dir.join(format!("{id}.eml")))?;

        if action == "challenge"
            && allow_notice(rules.daily_notices, store, now, "verify", &message.envelope)?
        {
            notify(
                &rules.mailbox,
                &rules.display_name,
                &rules.templates.verify,
                &message.envelope,
                &values,
                sendmail,
                now,
            );
        }
        Ok("hold".to_string())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&target);
    }
    res
}

pub fn queue_view(store: &Path, wanted: &str) -> io::Result<serde_json::Value> {
    if wanted != "latest" && !is_valid_day(wanted) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid_day"));
    }
    let days = queue_days(store)?;
    let day = if wanted == "latest" {
        days.first().cloned().unwrap_or_default()
    } else {
        wanted.to_string()
    };

    let mut day_counts = Vec::new();
    for item in days.iter().take(60) {
        let count = queue_rows(store, item)?.len();
        day_counts.push(serde_json::json!({
            "day": iso_day(item),
            "count": count,
        }));
    }

    let (day_json, rows_json) = if day.is_empty() {
        (serde_json::Value::Null, Vec::new())
    } else {
        let rows: Vec<PublicQueueRow> = queue_rows(store, &day)?
            .iter()
            .take(500)
            .map(public_row)
            .collect();
        (serde_json::Value::String(iso_day(&day)), rows)
    };

    Ok(serde_json::json!({
        "days": day_counts,
        "day": day_json,
        "rows": rows_json,
    }))
}

pub fn message_view(store: &Path, id: &str) -> io::Result<serde_json::Value> {
    let Some(row) = read_queued(store, id) else {
        return Ok(serde_json::json!({ "found": false }));
    };
    let eml_path = store.join("queue").join(&id[..8]).join(format!("{id}.eml"));
    let mut f = open_file(&eml_path)?;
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
    let stripped = strip_leading_release_header(&raw_text, RELEASE_HEADER);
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
        "headers": headers,
        "body": body,
        "truncated": total_size > MAX_VIEW as u64,
    }))
}

pub(crate) fn strip_leading_release_header<'a>(text: &'a str, header_name: &str) -> &'a str {
    let prefix = format!("{header_name}: ");
    if let Some(rest) = text.strip_prefix(&prefix)
        && let Some(nl) = rest.find('\n')
    {
        let value = rest[..nl].strip_suffix('\r').unwrap_or(&rest[..nl]);
        if !value.is_empty() && !value.chars().any(char::is_whitespace) {
            return &rest[nl + 1..];
        }
    }
    text
}

pub fn log_view(store: &Path, wanted: &str) -> io::Result<serde_json::Value> {
    if wanted != "latest" && !is_valid_day(wanted) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid_day"));
    }
    let dir = store.join("log");
    let mut names: Vec<String> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| is_iso_log_filename(name))
            .collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err),
    };
    names.sort();
    names.reverse();

    let wanted_name = if wanted == "latest" {
        names.first().cloned()
    } else {
        Some(format!("{}.log", iso_day(wanted)))
    };

    let text = match &wanted_name {
        Some(name) if names.contains(name) => read_text(&dir.join(name), MAX_TEXT)?,
        _ => String::new(),
    };
    let all_lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
    let start = all_lines.len().saturating_sub(1000);
    let lines: Vec<&str> = all_lines[start..].to_vec();
    let days: Vec<&str> = names.iter().take(60).map(|n| &n[..10]).collect();
    let day = wanted_name
        .as_deref()
        .map(|n| serde_json::Value::String(n[..10].to_string()))
        .unwrap_or(serde_json::Value::Null);

    Ok(serde_json::json!({
        "days": days,
        "day": day,
        "lines": lines,
    }))
}

fn is_iso_log_filename(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 14
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit())
        && &b[10..] == b".log"
}

pub fn set_lists(
    store: &Path,
    revision: &str,
    encoded: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let current = read_lists(store)?;
    if lists_revision(&current) != revision {
        return Ok(serde_json::json!({ "saved": false, "reason": "lists_changed" }));
    }
    let decoded = STANDARD.decode(encoded)?;
    let raw_text = String::from_utf8(decoded)?;
    let next_val: serde_json::Value = serde_json::from_str(&raw_text)?;
    let encoded_size = serde_json::to_vec(&next_val)?.len();

    let Some(obj) = next_val.as_object() else {
        return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
    };
    if encoded_size > MAX_LIST_BYTES {
        return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
    }

    let mut next = BoxTrapperLists {
        allow: Vec::new(),
        ignore: Vec::new(),
        deny: Vec::new(),
    };
    for list in LISTS {
        let Some(arr) = obj.get(list).and_then(|v| v.as_array()) else {
            return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
        };
        if arr.len() > MAX_RULES {
            return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
        }
        let target_vec = next.list_mut(list);
        for item in arr {
            let Some(line) = item.as_str() else {
                return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
            };
            if parse_rule(line).is_none() {
                return Ok(serde_json::json!({ "saved": false, "reason": "lists_invalid" }));
            }
            target_vec.push(line.to_string());
        }
    }

    ensure_dir_700(store)?;
    let pid = std::process::id();
    for list in LISTS {
        let temporary = store.join(format!(".{list}.{pid}"));
        let mut content = String::new();
        for line in match list {
            "allow" => &next.allow,
            "ignore" => &next.ignore,
            _ => &next.deny,
        } {
            content.push_str(line);
            content.push('\n');
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        f.write_all(content.as_bytes())?;
        drop(f);
        fs::rename(&temporary, store.join(format!("{list}.txt")))?;
    }

    let lists = read_lists(store)?;
    let rev = lists_revision(&lists);
    Ok(serde_json::json!({
        "saved": true,
        "lists": lists,
        "revision": rev,
    }))
}

pub fn act(
    store: &Path,
    mailbox: &str,
    action: &str,
    ids: &[String],
    sendmail: &mut dyn SendmailRunner,
) -> io::Result<serde_json::Value> {
    ensure_dir_700(store)?;
    let mut done: usize = 0;
    let mut failed: usize = 0;
    for id in ids {
        let Some(row) = read_queued(store, id) else {
            continue;
        };
        let rows = if action == "deliver" || action == "delete" || row.from.is_empty() {
            vec![row.clone()]
        } else {
            same_sender(store, &row.from)?
        };
        if (action == "allow" || action == "ignore" || action == "deny") && !row.from.is_empty() {
            add_rule(store, action, &format!("from {}", row.from))?;
        }
        for item in rows {
            if action == "deliver" || action == "allow" {
                if release(store, mailbox, &item, sendmail)? {
                    done += 1;
                } else {
                    failed += 1;
                }
            } else {
                drop_queued(store, &item.id);
                done += 1;
            }
        }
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
            let wanted = argv.get(2).map(String::as_str).ok_or("missing_day")?;
            Ok(serde_json::to_string(&queue_view(store, wanted)?)?)
        }
        "message" => {
            let id = argv.get(2).map(String::as_str).ok_or("missing_id")?;
            Ok(serde_json::to_string(&message_view(store, id)?)?)
        }
        "log" => {
            let wanted = argv.get(2).map(String::as_str).ok_or("missing_day")?;
            Ok(serde_json::to_string(&log_view(store, wanted)?)?)
        }
        "lists" => {
            let lists = read_lists(store)?;
            let revision = lists_revision(&lists);
            Ok(serde_json::to_string(&serde_json::json!({
                "lists": lists,
                "revision": revision,
            }))?)
        }
        "lists-set" => {
            let rev = argv.get(2).map(String::as_str).ok_or("missing_revision")?;
            let b64 = argv.get(3).map(String::as_str).ok_or("missing_lists_b64")?;
            Ok(serde_json::to_string(&set_lists(store, rev, b64)?)?)
        }
        "act" => {
            let mailbox = argv.get(2).map(String::as_str).ok_or("missing_mailbox")?;
            let action = argv.get(3).map(String::as_str).ok_or("missing_action")?;
            if !ACTIONS.contains(&action) {
                return Err("unknown_operation".into());
            }
            let ids = if argv.len() > 4 { &argv[4..] } else { &[] };
            Ok(serde_json::to_string(&act(
                store, mailbox, action, ids, sendmail,
            )?)?)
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
