//! Spam quarantine of one mailbox: the messages the mailbox spam policy filed into `Junk`, read,
//! released to Inbox and deleted through `doveadm` as root. Every argv is fixed; the mailbox comes
//! only from an email login the desired state gives the account, and message identities are
//! checked GUIDs and UIDs. Each change is read back before it is reported.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::now_iso_millis_utc;
use crate::state_store::FileDesiredStateStore;

/// The folder the mailbox spam policy files spam into.
pub const QUARANTINE_FOLDER: &str = "Junk";
pub const PAGE_UIDS: u32 = 100;
/// Held messages older than this are removed by an expiry run.
pub const RETENTION_DAYS: i64 = 30;
const DOVEADM: &str = "/usr/bin/doveadm";
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
const STATUS_FIELDS: &str = "guid uidvalidity uidnext messages";
const SUMMARY_FIELDS: &str = "mailbox-guid uid guid date.received.unixtime date.saved.unixtime size.virtual hdr.from hdr.to hdr.subject hdr.x-spam-score hdr.x-spam-status";
const ID_FIELDS: &str = "mailbox-guid uid guid";

/// One quarantine change at a time, so a read-back sees only its own change.
static LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn unchanged(code: ErrorCode, msg: &str) -> XpanelError {
    xpanel_err_detail(code, msg, &[("stateChanged", json!(false))])
}

fn is_guid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_revision(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn uint(v: &Value, allow_zero: bool) -> Result<u32> {
    let n = match v {
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse::<u64>().ok()
        }
        Value::Number(n) => n.as_u64(),
        _ => None,
    };
    n.filter(|n| *n <= u64::from(u32::MAX) && (allow_zero || *n >= 1))
        .map(|n| n as u32)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "quarantine source returned an invalid integer",
            )
        })
}

/// A header value on one line, without control or bidi override characters.
fn header(v: &Value, max: usize) -> Result<String> {
    match v {
        Value::Null => Ok(String::new()),
        Value::String(s) if s.len() <= max => {
            let cleaned: String = s
                .chars()
                .map(|c| {
                    if c.is_control()
                        || ('\u{2028}'..='\u{202e}').contains(&c)
                        || ('\u{2066}'..='\u{2069}').contains(&c)
                    {
                        ' '
                    } else {
                        c
                    }
                })
                .collect();
            Ok(cleaned.split_whitespace().collect::<Vec<_>>().join(" "))
        }
        _ => Err(unchanged(
            ErrorCode::PreconditionFailed,
            "quarantine source returned invalid headers",
        )),
    }
}

fn unix_date(v: &Value) -> Option<String> {
    let secs = match v {
        Value::String(s) => s.parse::<i64>().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }?;
    if !(0..=253_402_300_799).contains(&secs) {
        return None;
    }
    let dt = OffsetDateTime::from_unix_timestamp(secs).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    ))
}

fn digest(v: &Value) -> String {
    sha256_hex(v.to_string().as_bytes())
}

/// The mailbox `account_id` holds for email, as its canonical login.
pub fn owned_mailbox(
    store: &FileDesiredStateStore,
    account_id: &str,
    mailbox: &str,
) -> Result<String> {
    let snapshot = store.read_snapshot()?;
    let account = snapshot
        .accounts
        .iter()
        .find(|a| a.account.id == account_id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "account not found"))?;
    if account.account.status != AccountStatus::Active {
        return Err(unchanged(ErrorCode::NotFound, "account is unavailable"));
    }
    let wanted = mailbox.trim().to_ascii_lowercase();
    snapshot
        .service_users
        .iter()
        .find(|su| {
            su.account_id == account_id
                && su.services.email
                && su.login.eq_ignore_ascii_case(&wanted)
        })
        .map(|su| su.login.to_ascii_lowercase())
        .filter(|m| {
            m.len() <= 254
                && m.split_once('@')
                    .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty())
                && m.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._+-@".contains(&b))
        })
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "mailbox not found"))
}

fn s(v: &str) -> String {
    v.to_owned()
}

pub fn status_argv(mailbox: &str, folder: &str) -> Vec<String> {
    vec![
        s(DOVEADM),
        s("-f"),
        s("json"),
        s("mailbox"),
        s("status"),
        s("-u"),
        s(mailbox),
        s(STATUS_FIELDS),
        s(folder),
    ]
}

pub fn fetch_argv(
    mailbox: &str,
    fields: &str,
    mailbox_guid: &str,
    range: &str,
    message_guid: Option<&str>,
) -> Vec<String> {
    let mut argv = vec![
        s(DOVEADM),
        s("-f"),
        s("json"),
        s("fetch"),
        s("-u"),
        s(mailbox),
        s(fields),
        s("mailbox-guid"),
        s(mailbox_guid),
        s("uid"),
        s(range),
    ];
    if let Some(g) = message_guid {
        argv.extend([s("guid"), s(g)]);
    }
    argv
}

pub fn inbox_fetch_argv(mailbox: &str, message_guid: &str) -> Vec<String> {
    vec![
        s(DOVEADM),
        s("-f"),
        s("json"),
        s("fetch"),
        s("-u"),
        s(mailbox),
        s(ID_FIELDS),
        s("mailbox"),
        s("INBOX"),
        s("guid"),
        s(message_guid),
    ]
}

pub fn move_argv(mailbox: &str, l: &Locator) -> Vec<String> {
    vec![
        s(DOVEADM),
        s("move"),
        s("-u"),
        s(mailbox),
        s("INBOX"),
        s("mailbox-guid"),
        s(&l.mailbox_guid),
        s("uid"),
        l.uid.to_string(),
        s("guid"),
        s(&l.message_guid),
    ]
}

pub fn expunge_argv(mailbox: &str, l: &Locator) -> Vec<String> {
    vec![
        s(DOVEADM),
        s("expunge"),
        s("-u"),
        s(mailbox),
        s("mailbox-guid"),
        s(&l.mailbox_guid),
        s("uid"),
        l.uid.to_string(),
        s("guid"),
        s(&l.message_guid),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    pub mailbox_guid: String,
    pub uid_validity: u32,
    pub uid: u32,
    pub message_guid: String,
}

impl Locator {
    fn json(&self) -> Value {
        json!({ "mailboxGuid": self.mailbox_guid, "uidValidity": self.uid_validity,
            "uid": self.uid, "messageGuid": self.message_guid })
    }
}

/// The exact message identity a caller captured, and nothing else.
pub fn parse_locator(v: &Value) -> Result<Locator> {
    let bad = || unchanged(ErrorCode::Validation, "invalid quarantine message identity");
    let m = v.as_object().filter(|m| m.len() == 4).ok_or_else(bad)?;
    let text = |k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .filter(|g| is_guid(g))
            .map(str::to_owned)
            .ok_or_else(bad)
    };
    let int = |k: &str| {
        m.get(k)
            .and_then(Value::as_u64)
            .filter(|n| (1..=u64::from(u32::MAX)).contains(n))
            .map(|n| n as u32)
            .ok_or_else(bad)
    };
    Ok(Locator {
        mailbox_guid: text("mailboxGuid")?,
        uid_validity: int("uidValidity")?,
        uid: int("uid")?,
        message_guid: text("messageGuid")?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Folder {
    uid_validity: u32,
    uid_next: u32,
    total: u32,
}

struct Mailbox<'a> {
    executor: &'a LinuxHostExecutor,
    account_id: String,
    mailbox: String,
}

impl Mailbox<'_> {
    async fn rows(&self, argv: &[String]) -> Result<Vec<Map<String, Value>>> {
        let out = self.executor.run_command(argv).await?;
        if !out.ok || out.code != 0 || out.stdout.len() > MAX_JSON_BYTES {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "quarantine source could not be read",
            ));
        }
        parse_rows(&out.stdout)
    }

    async fn status(&self, folder: &str) -> Result<(String, Folder)> {
        let rows = self.rows(&status_argv(&self.mailbox, folder)).await?;
        let row = match rows.as_slice() {
            [row] => row,
            _ => {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "quarantine mailbox identity is unavailable",
                ));
            }
        };
        let guid = row
            .get("guid")
            .and_then(Value::as_str)
            .filter(|g| is_guid(g))
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "quarantine mailbox identity is unavailable",
                )
            })?;
        let number = |key: &str, zero| uint(row.get(key).unwrap_or(&Value::Null), zero);
        Ok((
            guid.to_owned(),
            Folder {
                uid_validity: number("uidvalidity", false)?,
                uid_next: number("uidnext", false)?,
                total: number("messages", true)?,
            },
        ))
    }

    fn binding(&self) -> Value {
        json!({ "accountId": self.account_id, "mailbox": self.mailbox,
            "folder": QUARANTINE_FOLDER, "retentionDays": RETENTION_DAYS })
    }

    fn project(&self, guid: &str, folder: Folder, row: &Map<String, Value>) -> Result<Value> {
        project(&self.binding(), guid, folder, row)
    }

    async fn page(&self, before_uid: Option<u32>) -> Result<Value> {
        let (guid, folder) = self.status(QUARANTINE_FOLDER).await?;
        let last = folder.uid_next.saturating_sub(1);
        let end = before_uid.map_or(last, |b| last.min(b.saturating_sub(1)));
        let start = end.saturating_sub(PAGE_UIDS - 1).max(1);
        let rows = if end < 1 {
            Vec::new()
        } else {
            self.rows(&fetch_argv(
                &self.mailbox,
                SUMMARY_FIELDS,
                &guid,
                &format!("{start}:{end}"),
                None,
            ))
            .await?
        };
        let mut messages = rows
            .iter()
            .map(|r| self.project(&guid, folder, r))
            .collect::<Result<Vec<_>>>()?;
        messages.sort_by_key(|m| std::cmp::Reverse(m["locator"]["uid"].as_u64()));
        let mut uids: Vec<u64> = messages
            .iter()
            .filter_map(|m| m["locator"]["uid"].as_u64())
            .collect();
        uids.dedup();
        if uids.len() != messages.len()
            || uids
                .iter()
                .any(|u| *u < u64::from(start) || *u > u64::from(end))
        {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "quarantine source returned messages outside the requested window",
            ));
        }
        let observed = self.status(QUARANTINE_FOLDER).await?;
        if observed != (guid.clone(), folder) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "quarantine changed during the read; reload the page",
            ));
        }
        let revisions: Vec<Value> = messages.iter().map(|m| m["revision"].clone()).collect();
        let scope = json!({ "accountId": self.account_id, "mailbox": self.mailbox });
        Ok(json!({
            "state": "available",
            "scope": scope,
            "source": { "kind": "dovecot", "folder": QUARANTINE_FOLDER, "observedAt": now_iso_millis_utc() },
            "revision": digest(&json!({ "scope": scope, "binding": self.binding(), "guid": guid,
                "uidValidity": folder.uid_validity, "uidNext": folder.uid_next, "total": folder.total,
                "start": start, "end": end, "messages": revisions })),
            "messages": messages,
            "totalMessages": folder.total,
            "nextBeforeUid": if start > 1 { json!(start) } else { Value::Null },
            "policy": { "retentionDays": RETENTION_DAYS, "retentionMode": "manual_expiry",
                "senderAllowAvailable": false, "digestAvailable": false },
        }))
    }

    /// The held message as it is now, when it still matches what the caller saw.
    async fn current(&self, l: &Locator, expected: &str) -> Result<Value> {
        let (guid, folder) = self.status(QUARANTINE_FOLDER).await?;
        if guid != l.mailbox_guid || folder.uid_validity != l.uid_validity {
            return Err(unchanged(
                ErrorCode::Conflict,
                "quarantine mailbox identity changed",
            ));
        }
        let rows = self
            .rows(&fetch_argv(
                &self.mailbox,
                SUMMARY_FIELDS,
                &guid,
                &l.uid.to_string(),
                Some(&l.message_guid),
            ))
            .await?;
        let [row] = rows.as_slice() else {
            return Err(unchanged(
                ErrorCode::NotFound,
                "held message is no longer present",
            ));
        };
        let message = self.project(&guid, folder, row)?;
        if message["revision"] != expected || message["locator"] != l.json() {
            return Err(unchanged(
                ErrorCode::Conflict,
                "held message changed; reload before retrying",
            ));
        }
        Ok(message)
    }

    async fn absent(&self, l: &Locator) -> Result<bool> {
        let (guid, folder) = self.status(QUARANTINE_FOLDER).await?;
        if guid != l.mailbox_guid || folder.uid_validity != l.uid_validity {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "quarantine identity changed during readback",
            ));
        }
        let rows = self
            .rows(&fetch_argv(
                &self.mailbox,
                ID_FIELDS,
                &guid,
                &l.uid.to_string(),
                Some(&l.message_guid),
            ))
            .await?;
        Ok(rows.is_empty())
    }

    async fn in_inbox(&self, message_guid: &str) -> Result<usize> {
        let (guid, _) = self.status("INBOX").await?;
        let rows = self
            .rows(&inbox_fetch_argv(&self.mailbox, message_guid))
            .await?;
        if rows.iter().any(|r| {
            r.get("mailbox-guid").and_then(Value::as_str) != Some(guid.as_str())
                || r.get("guid").and_then(Value::as_str) != Some(message_guid)
        }) {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "Inbox readback returned a different message",
            ));
        }
        Ok(rows.len())
    }

    fn outcome(&self, l: &Locator, expected: &str) -> Map<String, Value> {
        let Value::Object(m) = json!({
            "state": "unknown",
            "scope": { "accountId": self.account_id, "mailbox": self.mailbox },
            "locator": l.json(),
            "sourceRevision": expected,
            // this mail stack has no per-account spam learning to correct
            "correction": "not_attempted",
            "deliveredToInbox": false,
            "sourcePresent": true,
            "deleted": false,
            "stateChanged": false,
            "verificationRequired": true,
            "observedAt": now_iso_millis_utc(),
        }) else {
            unreachable!()
        };
        m
    }

    async fn release(&self, l: &Locator, expected: &str) -> Result<Value> {
        self.current(l, expected).await?;
        if self.in_inbox(&l.message_guid).await? != 0 {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "a matching message is already in Inbox; inspect it before releasing the held copy",
            ));
        }
        let mut r = self.outcome(l, expected);
        r.insert("stateChanged".into(), json!(true));
        let moved = self
            .executor
            .run_command(&move_argv(&self.mailbox, l))
            .await;
        let absent = self.absent(l).await;
        let delivered = self.in_inbox(&l.message_guid).await;
        match (moved, absent, delivered) {
            (Ok(_), Ok(true), Ok(1)) => {
                r.insert("state".into(), json!("released"));
                r.insert("deliveredToInbox".into(), json!(true));
                r.insert("sourcePresent".into(), json!(false));
                r.insert("verificationRequired".into(), json!(false));
            }
            (_, absent, delivered) => {
                r.insert("state".into(), json!("partial"));
                r.insert("reason".into(), json!("move_unverified"));
                r.insert(
                    "deliveredToInbox".into(),
                    delivered.map_or(Value::Null, |n| json!(n == 1)),
                );
                r.insert(
                    "sourcePresent".into(),
                    absent.map_or(Value::Null, |a| json!(!a)),
                );
            }
        }
        r.insert("observedAt".into(), json!(now_iso_millis_utc()));
        Ok(Value::Object(r))
    }

    async fn delete(&self, l: &Locator, expected: &str) -> Result<Value> {
        self.current(l, expected).await?;
        let mut r = self.outcome(l, expected);
        r.insert("stateChanged".into(), json!(true));
        let ran = self
            .executor
            .run_command(&expunge_argv(&self.mailbox, l))
            .await;
        match (ran, self.absent(l).await) {
            (Ok(_), Ok(true)) => {
                r.insert("state".into(), json!("deleted"));
                r.insert("deleted".into(), json!(true));
                r.insert("sourcePresent".into(), json!(false));
                r.insert("verificationRequired".into(), json!(false));
            }
            (_, Ok(false)) => {
                r.insert("state".into(), json!("partial"));
                r.insert("reason".into(), json!("delete_unverified"));
            }
            _ => {
                r.insert("deleted".into(), Value::Null);
                r.insert("sourcePresent".into(), Value::Null);
                r.insert("reason".into(), json!("delete_unverified"));
            }
        }
        r.insert("observedAt".into(), json!(now_iso_millis_utc()));
        Ok(Value::Object(r))
    }

    async fn expire(&self, expected: &str, before_uid: Option<u32>) -> Result<Value> {
        let page = self.page(before_uid).await?;
        if page["revision"] != expected {
            return Err(unchanged(
                ErrorCode::Conflict,
                "quarantine page changed; reload before expiring messages",
            ));
        }
        let cutoff = OffsetDateTime::now_utc().unix_timestamp() - RETENTION_DAYS * 86_400;
        let empty = Vec::new();
        let messages = page["messages"].as_array().unwrap_or(&empty);
        let mut results = Vec::new();
        let mut interrupted = false;
        for m in messages {
            if !held_before(&m["heldAt"], cutoff) {
                continue;
            }
            let l = parse_locator(&m["locator"])?;
            let rev = m["revision"].as_str().unwrap_or_default();
            match self.delete(&l, rev).await {
                Ok(r) => {
                    let done = r["state"] == "deleted";
                    results.push(r);
                    if !done {
                        interrupted = true;
                        break;
                    }
                }
                Err(e) if results.is_empty() => return Err(e),
                Err(_) => {
                    interrupted = true;
                    break;
                }
            }
        }
        let removed = results.iter().filter(|r| r["state"] == "deleted").count();
        Ok(json!({
            "state": if interrupted { "partial" } else { "expired" },
            "scope": { "accountId": self.account_id, "mailbox": self.mailbox },
            "removed": removed,
            "considered": messages.len(),
            "results": results,
        }))
    }
}

fn held_before(held_at: &Value, cutoff: i64) -> bool {
    held_at
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|t| t.unix_timestamp() < cutoff)
}

pub fn parse_rows(stdout: &str) -> Result<Vec<Map<String, Value>>> {
    let bad = |m: &str| unchanged(ErrorCode::PreconditionFailed, m);
    let parsed: Value = if stdout.trim().is_empty() {
        json!([])
    } else {
        serde_json::from_str(stdout).map_err(|_| bad("quarantine source returned invalid JSON"))?
    };
    let Value::Array(items) = parsed else {
        return Err(bad("quarantine source returned an invalid collection"));
    };
    if items.len() > PAGE_UIDS as usize {
        return Err(bad("quarantine source returned an invalid collection"));
    }
    items
        .into_iter()
        .map(|i| match i {
            Value::Object(m) => Ok(m),
            _ => Err(bad("quarantine source returned an invalid collection")),
        })
        .collect()
}

/// One held message as the page shows it; its revision covers every shown field.
fn project(binding: &Value, guid: &str, folder: Folder, row: &Map<String, Value>) -> Result<Value> {
    let message_guid = row
        .get("guid")
        .and_then(Value::as_str)
        .filter(|g| is_guid(g));
    let (Some(message_guid), true) = (
        message_guid,
        row.get("mailbox-guid").and_then(Value::as_str) == Some(guid),
    ) else {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "quarantine source message identity is invalid",
        ));
    };
    let null = Value::Null;
    let field = |k: &str| row.get(k).unwrap_or(&null);
    let locator = Locator {
        mailbox_guid: guid.to_owned(),
        uid_validity: folder.uid_validity,
        uid: uint(field("uid"), false)?,
        message_guid: message_guid.to_owned(),
    };
    let size = uint(field("size.virtual"), true)?;
    let from = header(field("hdr.from"), 2048)?;
    let to = header(field("hdr.to"), 2048)?;
    let subject = header(field("hdr.subject"), 2048)?;
    let reason = header(field("hdr.x-spam-status"), 4096)?;
    let mut score_text = header(field("hdr.x-spam-score"), 2048)?;
    if score_text.is_empty()
        && let Some(i) = reason.to_ascii_lowercase().find("score=")
    {
        score_text = reason[i + 6..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
    }
    let score = score_text
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map_or(Value::Null, |f| json!(f));
    let headers = [
        ("From", &from),
        ("To", &to),
        ("Subject", &subject),
        ("X-Spam-Score", &score_text),
        ("X-Spam-Status", &reason),
    ]
    .iter()
    .map(|(k, v)| format!("{k}: {v}"))
    .collect::<Vec<_>>()
    .join("\n");
    let mut value = json!({
        "locator": locator.json(),
        "from": from, "to": to, "subject": subject,
        "receivedAt": unix_date(field("date.received.unixtime")),
        "heldAt": unix_date(field("date.saved.unixtime")),
        "sizeBytes": size, "score": score, "reason": reason, "headers": headers,
        "releaseEligible": true,
    });
    let revision = digest(&json!({ "binding": binding, "message": value }));
    value["revision"] = json!(revision);
    Ok(value)
}

fn before_uid(v: Option<&Value>) -> Result<Option<u32>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=u64::from(u32::MAX)).contains(n))
            .map(|n| Some(n as u32))
            .ok_or_else(|| unchanged(ErrorCode::Validation, "beforeUid must be a positive UID")),
    }
}

/// `action` is list, release, delete or expire; the API has already checked the caller may act
/// for `accountId`, and the mailbox is checked again here against the desired state.
pub async fn run(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    action: &str,
    body: &Value,
) -> Result<Value> {
    let account_id = body
        .get("accountId")
        .and_then(Value::as_str)
        .ok_or_else(|| unchanged(ErrorCode::Validation, "accountId is required"))?;
    let mailbox = body
        .get("mailbox")
        .and_then(Value::as_str)
        .ok_or_else(|| unchanged(ErrorCode::Validation, "mailbox is required"))?;
    let mailbox = owned_mailbox(store, account_id, mailbox)?;
    if !std::path::Path::new(DOVEADM).exists() {
        if action == "list" {
            return Ok(json!({
                "state": "unavailable",
                "scope": { "accountId": account_id, "mailbox": mailbox },
                "reason": "dovecot_unavailable",
            }));
        }
        return Err(xpanel_err_detail(
            ErrorCode::EngineUnavailable,
            "Dovecot's doveadm is not installed on this server",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("host_gated")),
            ],
        ));
    }
    let m = Mailbox {
        executor,
        account_id: account_id.to_owned(),
        mailbox,
    };
    let expected = || {
        body.get("expectedRevision")
            .and_then(Value::as_str)
            .filter(|r| is_revision(r))
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::Validation,
                    "saved quarantine revision is required",
                )
            })
    };
    let _guard = LOCK.lock().await;
    match action {
        "list" => m.page(before_uid(body.get("beforeUid"))?).await,
        "release" => {
            m.release(&parse_locator(&body["locator"])?, expected()?)
                .await
        }
        "delete" => {
            m.delete(&parse_locator(&body["locator"])?, expected()?)
                .await
        }
        "expire" => {
            m.expire(expected()?, before_uid(body.get("beforeUid"))?)
                .await
        }
        _ => Err(unchanged(ErrorCode::NotFound, "unknown quarantine action")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G1: &str = "0123456789abcdef0123456789abcdef";
    const G2: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn commands_are_fixed_argv_for_the_owned_mailbox() {
        let l = Locator {
            mailbox_guid: G1.into(),
            uid_validity: 7,
            uid: 42,
            message_guid: G2.into(),
        };
        assert_eq!(
            status_argv("a@x.test", "Junk").join(" "),
            "/usr/bin/doveadm -f json mailbox status -u a@x.test guid uidvalidity uidnext messages Junk"
        );
        assert_eq!(
            move_argv("a@x.test", &l).join(" "),
            format!("/usr/bin/doveadm move -u a@x.test INBOX mailbox-guid {G1} uid 42 guid {G2}")
        );
        assert_eq!(
            expunge_argv("a@x.test", &l).join(" "),
            format!("/usr/bin/doveadm expunge -u a@x.test mailbox-guid {G1} uid 42 guid {G2}")
        );
        let fetch = fetch_argv("a@x.test", SUMMARY_FIELDS, G1, "1:100", None);
        assert_eq!(fetch.len(), 11);
        assert_eq!(fetch[6], SUMMARY_FIELDS);
        assert_eq!(inbox_fetch_argv("a@x.test", G2)[8], "INBOX");
    }

    #[test]
    fn locators_accept_only_the_exact_identity() {
        let ok = json!({"mailboxGuid": G1, "uidValidity": 7, "uid": 42, "messageGuid": G2});
        assert_eq!(parse_locator(&ok).unwrap().uid, 42);
        for bad in [
            json!({"mailboxGuid": G1, "uidValidity": 7, "uid": 0, "messageGuid": G2}),
            json!({"mailboxGuid": "x", "uidValidity": 7, "uid": 1, "messageGuid": G2}),
            json!({"mailboxGuid": G1, "uidValidity": 7, "uid": 1, "messageGuid": G2, "all": true}),
            json!({"mailboxGuid": G1, "uidValidity": 7, "uid": "1 2", "messageGuid": G2}),
        ] {
            assert!(parse_locator(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rows_project_to_messages_with_a_revision() {
        let rows = parse_rows(&format!(
            r#"[{{"mailbox-guid":"{G1}","uid":"5","guid":"{G2}","date.received.unixtime":"1700000000",
            "date.saved.unixtime":"1700000060","size.virtual":"812","hdr.from":"Spam <s@x.test>",
            "hdr.to":"a@x.test","hdr.subject":"Win\r\n big","hdr.x-spam-score":"",
            "hdr.x-spam-status":"Yes, score=9.5 required=5"}}]"#
        ))
        .unwrap();
        let folder = Folder {
            uid_validity: 7,
            uid_next: 6,
            total: 1,
        };
        let b = json!({"mailbox": "a@x.test"});
        let m = project(&b, G1, folder, &rows[0]).unwrap();
        assert_eq!(m["locator"]["uid"], 5);
        assert_eq!(m["subject"], "Win big");
        assert_eq!(m["score"], 9.5);
        assert_eq!(m["heldAt"], "2023-11-14T22:14:20.000Z");
        assert!(is_revision(m["revision"].as_str().unwrap()));
        assert_ne!(
            m["revision"],
            project(&json!({"mailbox": "b@x.test"}), G1, folder, &rows[0]).unwrap()["revision"]
        );
        assert!(project(&b, G2, folder, &rows[0]).is_err());
        assert!(parse_rows("{}").is_err());
        assert!(parse_rows("").unwrap().is_empty());
        assert!(held_before(
            &json!("2023-11-14T22:14:20.000Z"),
            1_800_000_000
        ));
        assert!(!held_before(&Value::Null, 1_800_000_000));
    }
}
