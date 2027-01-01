//! The webmail's messages and folders of one mailbox, through Dovecot's `doveadm -u <mailbox>`
//! run by the agent. A message is named by its IMAP UID together with its folder's UIDVALIDITY,
//! the same pair an IMAP client sees. Every change is checked against the UIDVALIDITY the page
//! read, and is read back before it is reported.

use std::path::Path;

use mail_parser::{MessageParser, MessagePart};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::mail_access::ShareRights;

use crate::crypto_util::base64_decode;
use crate::error::{host_gated, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::mail_ops::ResolvedMailbox;

pub(crate) const DOVEADM: &str = "/usr/bin/doveadm";
const SENDMAIL: &str = "/usr/sbin/sendmail";
/// The hierarchy separator of the inbox namespace xPanel renders for Dovecot.
const DELIMITER: char = '.';
/// The special-use folders xPanel's Dovecot configuration creates and subscribes.
pub const SPECIAL_USE: [(&str, &str); 5] = [
    ("Sent", "\\Sent"),
    ("Drafts", "\\Drafts"),
    ("Junk", "\\Junk"),
    ("Trash", "\\Trash"),
    ("Archive", "\\Archive"),
];
const STATUS_FIELDS: &str = "uidvalidity uidnext messages unseen vsize";
const SUMMARY_FIELDS: &str = "uid flags date.received.unixtime size.virtual hdr";
const PAGE_MAX: usize = 100;
const FOLDERS_MAX: usize = 500;
const MESSAGE_MAX_BYTES: u64 = 50 * 1024 * 1024;
const BODY_MAX_BYTES: usize = 1024 * 1024;
const LIST_OUTPUT_MAX: usize = 16 * 1024 * 1024;
const RECIPIENTS_MAX: usize = 100;
const TEXT_MAX_BYTES: usize = 1024 * 1024;
const ATTACHMENTS_MAX: usize = 10;
const ATTACHMENT_MAX_BYTES: usize = 512 * 1024;
pub const MEASURE_MAX: usize = 50_000;
pub const ACTION_MAX: usize = 5_000;

fn unchanged(code: ErrorCode, msg: &str) -> XpanelError {
    xpanel_err_detail(code, msg, &[("stateChanged", json!(false))])
}

fn changed_folder(msg: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::Conflict,
        msg,
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("uid_validity_changed")),
        ],
    )
}

fn unknown_outcome(msg: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        msg,
        &[
            ("stateChanged", json!(true)),
            ("verificationRequired", json!(true)),
            ("unknownOutcome", json!(true)),
        ],
    )
}

/// One email address as an envelope recipient or header value takes it.
pub fn is_address(s: &str) -> bool {
    s.len() <= 254
        && !s.starts_with('-')
        && s.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty()
                && l.len() <= 64
                && d.contains('.')
                && !d.starts_with(['.', '-'])
                && !d.ends_with(['.', '-'])
                && d.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
        })
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || ('\u{2028}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{feff}')
}

fn leaf_ok(part: &str) -> bool {
    !part.is_empty()
        && part.chars().count() <= 64
        && part.trim() == part
        && !part.starts_with(['~', '-'])
        && !part
            .chars()
            .any(|c| is_unsafe_char(c) || "%*\"\\/".contains(c))
}

/// A folder path as Dovecot names it; `INBOX` in any case is the inbox.
pub fn folder_name(raw: &str) -> Result<String> {
    let invalid = || unchanged(ErrorCode::Validation, "folder must be a mail folder name");
    if raw.len() > 255 {
        return Err(invalid());
    }
    let mut parts: Vec<&str> = raw.split(DELIMITER).collect();
    if parts[0].eq_ignore_ascii_case("INBOX") {
        parts[0] = "INBOX";
    }
    if parts
        .iter()
        .enumerate()
        .any(|(i, p)| !(leaf_ok(p) && !(i > 0 && p.eq_ignore_ascii_case("INBOX"))))
    {
        return Err(invalid());
    }
    Ok(parts.join("."))
}

/// One level of a new folder name: no separator, and not the inbox.
pub fn leaf_name(raw: &str) -> Result<String> {
    if !leaf_ok(raw) || raw.contains(DELIMITER) || raw.eq_ignore_ascii_case("INBOX") {
        return Err(unchanged(
            ErrorCode::Validation,
            "a folder name is 1 to 64 characters without . / \\ % * or quotes",
        ));
    }
    Ok(raw.to_owned())
}

fn special_use_of(folder: &str) -> Option<&'static str> {
    SPECIAL_USE
        .iter()
        .find(|(name, _)| *name == folder)
        .map(|(_, usage)| *usage)
}

fn is_system(folder: &str) -> bool {
    folder == "INBOX" || special_use_of(folder).is_some()
}

/// `doveadm [-f <format>] <command> -u <mailbox> <args>`; every value is one argument.
pub fn doveadm_argv(
    user: &str,
    format: Option<&str>,
    command: &[&str],
    args: &[&str],
) -> Vec<String> {
    let mut argv = vec![DOVEADM.to_owned()];
    if let Some(format) = format {
        argv.extend(["-f".to_owned(), format.to_owned()]);
    }
    argv.extend(command.iter().map(|s| (*s).to_owned()));
    argv.extend(["-u".to_owned(), user.to_owned()]);
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    argv
}

/// An IMAP UID set: ascending ranges, `1:3,7`.
pub fn uid_set(uids: &[u32]) -> String {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        while i + 1 < sorted.len() && sorted[i + 1] == sorted[i] + 1 {
            i += 1;
        }
        out.push(if sorted[i] == start {
            start.to_string()
        } else {
            format!("{start}:{}", sorted[i])
        });
        i += 1;
    }
    out.join(",")
}

/// The message in `doveadm -f flow fetch text`: `text=<message>` and a line end.
fn flow_text(said: &[u8]) -> Option<&[u8]> {
    said.strip_prefix(b"text=")?.strip_suffix(b"\n")
}

pub fn parse_rows(stdout: &str) -> Result<Vec<Map<String, Value>>> {
    let bad = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the mail server returned an unreadable answer",
        )
    };
    if stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    let Value::Array(items) = serde_json::from_str(stdout).map_err(|_| bad())? else {
        return Err(bad());
    };
    items
        .into_iter()
        .map(|i| match i {
            Value::Object(m) => Ok(m),
            _ => Err(bad()),
        })
        .collect()
}

fn uint(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

fn uid_of(row: &Map<String, Value>) -> Option<u32> {
    uint(row.get("uid"))
        .filter(|n| (1..=u64::from(u32::MAX)).contains(n))
        .map(|n| n as u32)
}

fn iso(secs: i64) -> Option<String> {
    let t = OffsetDateTime::from_unix_timestamp(secs).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub uid_validity: u32,
    pub uid_next: u32,
    pub messages: u32,
    pub unseen: u32,
    pub vsize: u64,
}

fn parse_status(row: &Map<String, Value>) -> Option<Status> {
    let n = |k: &str| uint(row.get(k)).and_then(|v| u32::try_from(v).ok());
    Some(Status {
        uid_validity: n("uidvalidity").filter(|v| *v > 0)?,
        uid_next: n("uidnext")?,
        messages: n("messages")?,
        unseen: n("unseen")?,
        vsize: uint(row.get("vsize"))?,
    })
}

/// The messages Dovecot serves to `address`, in all its folders. An index that was copied with a
/// mailbox in use can be older or newer than its messages, and a status is answered from the index
/// alone, so Dovecot reads the folders first.
pub(crate) async fn count(executor: &LinuxHostExecutor, address: &str) -> Result<u64> {
    let mailbox = Dovecot::of_user(executor, address.to_owned());
    let read = mailbox.argv(false, &["force-resync"], &["*"]);
    if !mailbox.succeeded(&read, None).await? {
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server did not answer the mailbox request",
        ));
    }
    Ok(mailbox
        .statuses(&[])
        .await?
        .iter()
        .map(|(_, status)| u64::from(status.messages))
        .sum())
}

/// The mailbox as Dovecot serves it to its owner.
pub struct Dovecot<'a> {
    executor: &'a LinuxHostExecutor,
    user: String,
    shared: SharedFolders,
}

/// The folders of other mailboxes that a mailbox sees. `doveadm` opens and changes a folder
/// whatever the access rules say (only IMAP keeps to them), so webmail asks here first.
#[derive(Debug, Clone, Default)]
pub struct SharedFolders(Vec<SharedRule>);

#[derive(Debug, Clone)]
struct SharedRule {
    owner: String,
    /// Where the owner's mailbox stands among the folders.
    top: String,
    folder: Option<String>,
    rights: ShareRights,
    send_as: bool,
}

impl SharedFolders {
    pub fn of<'s>(
        mailbox: &str,
        owners: impl IntoIterator<Item = (&'s str, &'s xpanel_state::MailAccess)>,
    ) -> Self {
        let seen = xpanel_state::mail_access::shared_with(mailbox, owners);
        let rules = seen.iter().flat_map(|s| {
            s.shares.iter().map(|share| SharedRule {
                owner: s.owner.to_owned(),
                top: format!("{}{}", xpanel_os::mail::SHARED_PREFIX, s.name),
                folder: share.folder.clone(),
                rights: share.rights,
                send_as: share.send_as,
            })
        });
        Self(rules.collect())
    }

    /// The owner of `folder`, `None` for a folder of the mailbox itself.
    fn owner(&self, folder: &str) -> Option<&str> {
        let rule = self.0.iter().find(|r| is_or_below(folder, &r.top))?;
        Some(&rule.owner)
    }

    /// What the mailbox may do in `folder` of another one, `None` for nothing. No two shares cover
    /// one folder, so the first rule that fits is the only one.
    fn rights(&self, folder: &str) -> Option<ShareRights> {
        let covers = |r: &&SharedRule| match r.folder.as_deref() {
            None => is_or_below(folder, &r.top),
            Some("INBOX") => folder == r.top,
            Some(f) => is_or_below(folder, &format!("{}{DELIMITER}{f}", r.top)),
        };
        self.0.iter().find(covers).map(|r| r.rights)
    }

    fn shows(&self, folder: &str) -> bool {
        self.owner(folder).is_none() || self.rights(folder).is_some()
    }

    fn readable(&self, folder: &str) -> Result<()> {
        if self.shows(folder) {
            return Ok(());
        }
        Err(unchanged(ErrorCode::NotFound, "folder not found"))
    }

    fn writable(&self, folder: &str) -> Result<()> {
        self.readable(folder)?;
        if self.owner(folder).is_none() || self.rights(folder) == Some(ShareRights::Write) {
            return Ok(());
        }
        Err(xpanel_err_detail(
            ErrorCode::Forbidden,
            "this folder is shared with you for reading only",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("shared_read_only")),
            ],
        ))
    }

    /// The mailboxes whose address this one may send with.
    pub fn senders(&self) -> std::collections::BTreeSet<&str> {
        let allowed = self.0.iter().filter(|r| r.send_as);
        allowed.map(|r| r.owner.as_str()).collect()
    }

    /// The top of every shared tree and the folders shared alone.
    pub fn roots(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|r| match r.folder.as_deref() {
                None | Some("INBOX") => r.top.clone(),
                Some(f) => format!("{}{DELIMITER}{f}", r.top),
            })
            .collect()
    }
}

fn is_or_below(folder: &str, top: &str) -> bool {
    folder
        .strip_prefix(top)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(DELIMITER))
}

impl<'a> Dovecot<'a> {
    pub fn new(executor: &'a LinuxHostExecutor, ctx: &ResolvedMailbox) -> Self {
        Self {
            executor,
            user: ctx.email.clone(),
            shared: ctx.shared.clone(),
        }
    }

    /// A hidden mail user of the server itself, which nobody shares anything with.
    pub(crate) fn of_user(executor: &'a LinuxHostExecutor, user: String) -> Self {
        Self {
            executor,
            user,
            shared: SharedFolders::default(),
        }
    }

    fn argv(&self, json: bool, command: &[&str], args: &[&str]) -> Vec<String> {
        doveadm_argv(&self.user, json.then_some("json"), command, args)
    }

    async fn run(
        &self,
        argv: &[String],
        input: Option<&[u8]>,
        max_output: usize,
    ) -> Result<CommandResult> {
        if !Path::new(DOVEADM).is_file() {
            return Err(host_gated(
                "Dovecot's doveadm is not installed on this server, so the mailbox cannot be opened",
            ));
        }
        if max_output > self.executor.max_output_bytes {
            let wide = LinuxHostExecutor::with_limits(
                self.executor.timeout.as_millis() as u64,
                max_output,
            );
            return wide.run_command_input(argv, None, input).await;
        }
        self.executor.run_command_input(argv, None, input).await
    }

    async fn rows(&self, argv: &[String], max_output: usize) -> Result<Vec<Map<String, Value>>> {
        let out = self.run(argv, None, max_output).await?;
        if !out.ok {
            if out.stderr.contains("doesn't exist") || out.stderr.contains("not found") {
                return Err(unchanged(ErrorCode::NotFound, "folder not found"));
            }
            return Err(unchanged(
                ErrorCode::ServiceUnavailable,
                "the mail server did not answer the mailbox request",
            ));
        }
        parse_rows(&out.stdout)
    }

    async fn succeeded(&self, argv: &[String], input: Option<&[u8]>) -> Result<bool> {
        Ok(self
            .run(argv, input, self.executor.max_output_bytes)
            .await?
            .ok)
    }

    pub async fn status(&self, folder: &str) -> Result<Status> {
        self.shared.readable(folder)?;
        let rows = self
            .rows(
                &self.argv(true, &["mailbox", "status"], &[STATUS_FIELDS, folder]),
                self.executor.max_output_bytes,
            )
            .await?;
        match rows.as_slice() {
            [row] => parse_status(row).ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "the folder's identity is unavailable",
                )
            }),
            [] => Err(unchanged(ErrorCode::NotFound, "folder not found")),
            _ => Err(unchanged(
                ErrorCode::PreconditionFailed,
                "the folder's identity is ambiguous",
            )),
        }
    }

    /// The folder's state when it is still the one the page read.
    pub async fn selected(&self, folder: &str, expected: u32) -> Result<Status> {
        let status = self.status(folder).await?;
        if status.uid_validity != expected {
            return Err(changed_folder(
                "the folder changed since it was read; reload it",
            ));
        }
        Ok(status)
    }

    /// The state of the mailbox's own folders and of `shared`, those of others.
    pub async fn statuses(&self, shared: &[&str]) -> Result<Vec<(String, Status)>> {
        // With a pattern Dovecot names each row's folder itself; `mailbox` is no status field. The
        // pattern does not reach the folders of others.
        let mut args = vec![STATUS_FIELDS, "*"];
        args.extend(shared);
        let rows = self
            .rows(
                &self.argv(true, &["mailbox", "status"], &args),
                LIST_OUTPUT_MAX,
            )
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| Some((r.get("mailbox")?.as_str()?.to_owned(), parse_status(r)?)))
            .collect())
    }

    pub async fn folders(&self, subscribed: bool) -> Result<Vec<String>> {
        let args: &[&str] = if subscribed { &["-s"] } else { &[] };
        let rows = self
            .rows(
                &self.argv(true, &["mailbox", "list"], args),
                LIST_OUTPUT_MAX,
            )
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get("mailbox")?.as_str().map(str::to_owned))
            .filter(|f| self.shared.shows(f))
            .collect())
    }

    /// Ends what is signed in to the mailbox now. `doveadm` says 68 when there was nothing.
    pub async fn end_connections(&self) -> Result<bool> {
        let argv = [DOVEADM, "kick", &self.user].map(str::to_owned);
        let out = self
            .run(&argv, None, self.executor.max_output_bytes)
            .await?;
        Ok(out.ok || out.code == 68)
    }

    /// Lists the folders others share with the mailbox in its mail programs, which show only
    /// subscribed ones.
    pub async fn subscribe_shared(&self) -> Result<bool> {
        let shared = self.shared.roots();
        if shared.is_empty() {
            return Ok(true);
        }
        let folders: Vec<&str> = shared.iter().map(String::as_str).collect();
        self.succeeded(&self.argv(false, &["mailbox", "subscribe"], &folders), None)
            .await
    }

    /// The UIDs of the folder's messages that match `query`, ascending.
    pub async fn search(&self, folder: &str, query: &[&str]) -> Result<Vec<u32>> {
        self.shared.readable(folder)?;
        let mut args = vec!["mailbox", folder];
        args.extend_from_slice(query);
        let rows = self
            .rows(&self.argv(true, &["search"], &args), LIST_OUTPUT_MAX)
            .await?;
        let mut uids: Vec<u32> = rows.iter().filter_map(uid_of).collect();
        uids.sort_unstable();
        uids.dedup();
        Ok(uids)
    }

    pub async fn fetch(
        &self,
        folder: &str,
        fields: &str,
        uids: &[u32],
        max_output: usize,
    ) -> Result<Vec<Map<String, Value>>> {
        self.shared.readable(folder)?;
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let set = uid_set(uids);
        self.rows(
            &self.argv(true, &["fetch"], &[fields, "mailbox", folder, "uid", &set]),
            max_output,
        )
        .await
    }

    async fn flags_of(&self, folder: &str, uid: u32) -> Result<Option<Vec<String>>> {
        let rows = self
            .fetch(folder, "uid flags", &[uid], self.executor.max_output_bytes)
            .await?;
        Ok(rows.iter().find(|r| uid_of(r) == Some(uid)).map(|r| {
            r.get("flags")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        }))
    }

    async fn set_flag(&self, folder: &str, uids: &[u32], flag: &str, on: bool) -> Result<bool> {
        self.shared.writable(folder)?;
        let set = uid_set(uids);
        let verb = if on { "add" } else { "remove" };
        self.succeeded(
            &self.argv(
                false,
                &["flags", verb],
                &[flag, "mailbox", folder, "uid", &set],
            ),
            None,
        )
        .await
    }

    async fn move_to(&self, folder: &str, uids: &[u32], target: &str) -> Result<bool> {
        self.shared.writable(folder)?;
        self.shared.writable(target)?;
        let set = uid_set(uids);
        self.succeeded(
            &self.argv(false, &["move"], &[target, "mailbox", folder, "uid", &set]),
            None,
        )
        .await
    }

    pub(crate) async fn expunge(&self, folder: &str, uids: &[u32]) -> Result<bool> {
        self.shared.writable(folder)?;
        let set = uid_set(uids);
        self.succeeded(
            &self.argv(false, &["expunge"], &["mailbox", folder, "uid", &set]),
            None,
        )
        .await
    }

    /// Stores a message in `folder` and finds it again by its Message-ID.
    async fn save(&self, folder: &str, raw: &[u8], message_id: &str) -> Result<Option<(u32, u32)>> {
        self.shared.writable(folder)?;
        if !self
            .succeeded(&self.argv(false, &["save"], &["-m", folder]), Some(raw))
            .await?
        {
            return Ok(None);
        }
        let status = self.status(folder).await?;
        let uids = self
            .search(folder, &["header", "message-id", message_id])
            .await?;
        Ok(uids.last().map(|uid| (*uid, status.uid_validity)))
    }

    async fn guid_of(&self, folder: &str, uid: u32) -> Result<Option<String>> {
        let rows = self
            .fetch(folder, "uid guid", &[uid], self.executor.max_output_bytes)
            .await?;
        Ok(rows
            .iter()
            .find(|r| uid_of(r) == Some(uid))
            .and_then(|r| r.get("guid")?.as_str().map(str::to_owned)))
    }

    /// One message's own fields, and the message byte for byte: Dovecot's JSON would put U+FFFD in the place of
    /// every letter that is not UTF-8.
    pub(crate) async fn raw_message(
        &self,
        folder: &str,
        uid: u32,
    ) -> Result<(Map<String, Value>, Vec<u8>)> {
        let missing = || unchanged(ErrorCode::NotFound, "message not found");
        let rows = self
            .fetch(
                folder,
                "uid flags date.received.unixtime size.physical size.virtual",
                &[uid],
                self.executor.max_output_bytes,
            )
            .await?;
        let row = rows.into_iter().find(|r| uid_of(r) == Some(uid));
        let row = row.ok_or_else(missing)?;
        let size = uint(row.get("size.physical")).ok_or_else(missing)?;
        if size > MESSAGE_MAX_BYTES {
            return Err(unchanged(
                ErrorCode::LimitExceeded,
                "this message is larger than 50 MB and cannot be shown in webmail",
            ));
        }
        let set = uid.to_string();
        let argv = doveadm_argv(
            &self.user,
            Some("flow"),
            &["fetch"],
            &["text", "mailbox", folder, "uid", &set],
        );
        let wide = LinuxHostExecutor::with_limits(
            self.executor.timeout.as_millis() as u64,
            (size as usize).saturating_mul(2) + 64 * 1024,
        );
        let said = wide.run_command_bytes(&argv, None).await?.ok_or_else(|| {
            unchanged(
                ErrorCode::ServiceUnavailable,
                "the mail server did not answer the mailbox request",
            )
        })?;
        let text = flow_text(&said).ok_or_else(missing)?.to_vec();
        Ok((row, text))
    }
}

fn mailbox_list(list: Option<mail_parser::AddressList<'_>>) -> Vec<(Option<String>, String)> {
    list.map(|l| {
        l.mailboxes()
            .filter_map(|m| Some((m.name().map(clean_line), m.address()?.to_ascii_lowercase())))
            .collect()
    })
    .unwrap_or_default()
}

fn joined(list: &[(Option<String>, String)]) -> String {
    list.iter()
        .map(|(_, a)| a.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A header value on one line, without control or direction override characters.
fn clean_line(s: &str) -> String {
    s.chars()
        .map(|c| if is_unsafe_char(c) { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn flag_set(row: &Map<String, Value>) -> Vec<&str> {
    row.get("flags")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split_whitespace()
        .collect()
}

fn received_at(row: &Map<String, Value>) -> Option<String> {
    uint(row.get("date.received.unixtime")).and_then(|s| iso(s as i64))
}

/// One message as the message list shows it.
pub fn summary(row: &Map<String, Value>, uid_validity: u32) -> Option<Value> {
    let uid = uid_of(row)?;
    let headers = row.get("hdr").and_then(Value::as_str).unwrap_or("");
    let parsed = MessageParser::new().parse_headers(headers.as_bytes());
    let (from, to, cc, subject) = match &parsed {
        Some(m) => (
            mailbox_list(m.from()),
            mailbox_list(m.to()),
            mailbox_list(m.cc()),
            m.subject().map(clean_line).unwrap_or_default(),
        ),
        None => Default::default(),
    };
    let flags = flag_set(row);
    let first = from.first();
    Some(json!({
        "uid": uid,
        "uidValidity": uid_validity,
        "uidValidityObserved": true,
        "from": first.map(|(_, a)| a.as_str()).unwrap_or(""),
        "fromName": first.and_then(|(n, _)| n.clone()),
        "to": joined(&to),
        "cc": joined(&cc),
        "subject": subject,
        "receivedAt": received_at(row),
        "unread": !flags.contains(&"\\Seen"),
        "flagged": flags.contains(&"\\Flagged"),
        "sizeBytes": uint(row.get("size.virtual")).unwrap_or(0),
        "receiptCandidate": parsed.as_ref().is_some_and(|m| crate::mail_receipts::report_type(&m.root_part())),
        "readReceiptRequested": parsed.as_ref().and_then(crate::mail_receipts::destination).is_some(),
    }))
}

fn is_safe_remote_image_url(raw: &str) -> bool {
    if raw.len() > 2048 || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host() else {
        return false;
    };
    match host {
        url::Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
            {
                return false;
            }
            lower.contains('.')
        }
        url::Host::Ipv4(ip) => xpanel_core::validation::is_public_ip(&ip.to_string()),
        url::Host::Ipv6(ip) => xpanel_core::validation::is_public_ip(&ip.to_string()),
    }
}

fn remote_images(html: &str) -> Vec<Value> {
    let tag = regex::Regex::new(r"(?is)<img\b[^>]*>").expect("valid pattern");
    let src = regex::Regex::new(r#"(?is)(?:<img|\s)src\s*=\s*(?:"(https?://[^"]+)"|'(https?://[^']+)'|(https?://[^"'\s>]+))"#).expect("valid pattern");
    let alt = regex::Regex::new(r#"(?is)(?:<img|\s)alt\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("valid pattern");
    tag.find_iter(html)
        .filter_map(|t| {
            let caps = src.captures(t.as_str())?;
            let raw_url = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))?
                .as_str()
                .replace("&amp;", "&");
            if !is_safe_remote_image_url(&raw_url) {
                return None;
            }
            let text = alt
                .captures(t.as_str())
                .and_then(|c| c.get(1).or_else(|| c.get(2)))
                .map(|a| clean_line(a.as_str()))
                .unwrap_or_default();
            Some(json!({ "src": raw_url, "alt": text }))
        })
        .take(100)
        .collect()
}

fn truncate_filename_utf8(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_owned();
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 16 && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    let suffix = ext.map(|e| format!(".{e}")).unwrap_or_default();
    let keep = max_bytes.saturating_sub(suffix.len());
    let mut cut = keep.min(name.len());
    while cut > 0 && !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let stem = name[..cut].trim_end_matches([' ', '.']);
    if stem.is_empty() {
        format!("attachment{suffix}")
    } else {
        format!("{stem}{suffix}")
    }
}

fn attachment_name(part: &MessagePart<'_>) -> String {
    part.attachment_name()
        .map(|raw| {
            let cleaned: String = clean_line(raw)
                .chars()
                .map(|c| if c == '/' || c == '\\' { '_' } else { c })
                .collect();
            truncate_filename_utf8(cleaned.trim(), 255)
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "attachment".to_owned())
}

fn attachment_view(part: &MessagePart<'_>) -> Value {
    json!({ "name": attachment_name(part), "sizeBytes": part.decoded_len() })
}

/// The files of message `uid`, each with the address of its download: the message's own numbers, the place of the file
/// in it, and the folder.
fn attachment_list(raw: &[u8], folder: &str, uid: u32, uid_validity: u32) -> Vec<Value> {
    let Some(message) = MessageParser::new().parse(raw) else {
        return Vec::new();
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("folder", folder)
        .finish();
    message
        .attachments()
        .enumerate()
        .map(|(place, part)| {
            let kind = part
                .content_type()
                .and_then(|c| Some(format!("{}/{}", c.ctype(), c.subtype()?)))
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            json!({
                "filename": attachment_name(&part),
                "contentType": kind,
                "sizeBytes": part.decoded_len(),
                "downloadPath": format!(
                    "/api/webmail/attachment-download/{uid}-{uid_validity}-{place}?{query}"
                ),
            })
        })
        .collect()
}

/// `GET /api/webmail/attachment-workspace`: the files of one message.
pub async fn attachments_of(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let folder = folder_arg(query_str(payload, "folder"))?;
    let uid = uid_arg(payload.get("query").and_then(|q| q.get("uid")), "uid")?;
    let validity = uid_arg(
        payload.get("query").and_then(|q| q.get("uidValidity")),
        "uidValidity",
    )?;
    dovecot.selected(&folder, validity).await?;
    let (_, raw) = dovecot.raw_message(&folder, uid).await?;
    Ok(json!({
        "context": {
            "mailbox": ctx.email, "folder": folder, "uid": uid, "uidValidity": validity,
        },
        "attachments": attachment_list(&raw, &folder, uid, validity),
    }))
}

/// One file of a message, by the address [`attachment_list`] gave it: its name and what it holds.
pub async fn attachment(
    dovecot: &Dovecot<'_>,
    address: &str,
    folder: Option<&str>,
) -> Result<(String, Vec<u8>)> {
    let missing = || unchanged(ErrorCode::NotFound, "attachment not found");
    let numbers: Vec<u32> = address.split('-').filter_map(|n| n.parse().ok()).collect();
    let [uid, validity, place] = numbers[..] else {
        return Err(missing());
    };
    let folder = folder_arg(folder)?;
    dovecot.selected(&folder, validity).await?;
    let (_, raw) = dovecot.raw_message(&folder, uid).await?;
    let message = MessageParser::new().parse(&raw).ok_or_else(missing)?;
    let part = message.attachments().nth(place as usize);
    let part = part.ok_or_else(missing)?;
    Ok((attachment_name(&part), part.decoded().into_owned()))
}

/// One message as the reading pane shows it: its text body (HTML-only mail as text).
pub fn detail(row: &Map<String, Value>, raw: &[u8], uid_validity: u32, with_images: bool) -> Value {
    let parsed = MessageParser::new().parse(raw);
    let mut view = summary(row, uid_validity).unwrap_or_else(|| json!({}));
    let Some(message) = parsed else {
        view["body"] = json!("");
        view["hasRemoteImages"] = json!(false);
        return view;
    };
    view["readReceiptRequested"] = json!(crate::mail_receipts::destination(&message).is_some());
    let candidate = crate::mail_receipts::report_type(&message.root_part());
    view["receiptCandidate"] = json!(candidate);
    if candidate && let Some(report) = crate::mail_receipts::displayed(raw) {
        view["readReceipt"] = report;
    }
    let from = mailbox_list(message.from());
    if let Some((name, address)) = from.first() {
        view["from"] = json!(address);
        view["fromName"] = json!(name);
    }
    view["to"] = json!(joined(&mailbox_list(message.to())));
    view["cc"] = json!(joined(&mailbox_list(message.cc())));
    view["subject"] = json!(message.subject().map(clean_line).unwrap_or_default());
    let mut body = message
        .body_text(0)
        .map(|b| b.replace("\r\n", "\n"))
        .unwrap_or_default();
    if body.len() > BODY_MAX_BYTES {
        let mut cut = BODY_MAX_BYTES;
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        body.truncate(cut);
    }
    let images = message
        .body_html(0)
        .map(|h| remote_images(&h))
        .unwrap_or_default();
    view["body"] = json!(body);
    view["hasRemoteImages"] = json!(!images.is_empty());
    if with_images {
        view["remoteImages"] = json!(images);
    }
    view["attachments"] =
        Value::Array(message.attachments().map(|p| attachment_view(&p)).collect());
    view
}

fn query_str<'v>(payload: &'v Value, key: &str) -> Option<&'v str> {
    payload
        .get("query")
        .and_then(|q| q.get(key))
        .or_else(|| payload.get(key))
        .and_then(Value::as_str)
}

fn folder_arg(raw: Option<&str>) -> Result<String> {
    folder_name(raw.unwrap_or("INBOX"))
}

fn uid_arg(v: Option<&Value>, field: &str) -> Result<u32> {
    uint(v)
        .filter(|n| (1..=u64::from(u32::MAX)).contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                &format!("{field} must be a positive integer"),
            )
        })
}

fn bounded(
    raw: Option<&str>,
    default: usize,
    min: usize,
    max: usize,
    field: &str,
) -> Result<usize> {
    match raw {
        None => Ok(default),
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::Validation,
                    &format!("{field} must be from {min} through {max}"),
                )
            }),
    }
}

async fn summaries(
    dovecot: &Dovecot<'_>,
    folder: &str,
    uids: &[u32],
    uid_validity: u32,
) -> Result<Vec<Value>> {
    let rows = dovecot
        .fetch(folder, SUMMARY_FIELDS, uids, LIST_OUTPUT_MAX)
        .await?;
    let mut out: Vec<Value> = rows
        .iter()
        .filter_map(|r| summary(r, uid_validity))
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m["uid"].as_u64()));
    Ok(out)
}

// A list refresh never marks a message seen. Read only a bounded set of small
// report candidates in one local operation. Larger reports remain available on open.
fn receipt_candidates(messages: &[Value]) -> Vec<u32> {
    messages
        .iter()
        .filter(|message| {
            message["receiptCandidate"] == true
                && message["unread"] == true
                && matches!(message["sizeBytes"].as_u64(), Some(1..=65536))
        })
        .filter_map(|message| u32::try_from(message["uid"].as_u64()?).ok())
        .take(4)
        .collect()
}

fn attach_receipts(messages: &mut [Value], rows: &[Map<String, Value>]) {
    for row in rows {
        let Some(uid) = uid_of(row) else { continue };
        let Some(raw) = row.get("text").and_then(Value::as_str) else {
            continue;
        };
        if let Some(message) = messages
            .iter_mut()
            .find(|m| m["uid"] == uid && m["receiptCandidate"] == true)
            && let Some(receipt) = crate::mail_receipts::displayed(raw)
        {
            message["readReceipt"] = receipt;
        }
    }
}

// A message in this mailbox's Sent folder corroborates the correspondence only.
// Even a matching report is a claim by a mail client, never proof of human identity.
fn matches_sent(headers: &str, sender: &str, recipient: &str, id: &str) -> bool {
    let Some(message) = MessageParser::new().parse_headers(headers.as_bytes()) else {
        return false;
    };
    let from = mailbox_list(message.from());
    message.message_id() == Some(id)
        && message.headers().all("Message-ID").count() == 1
        && crate::mail_receipts::destination(&message)
            .is_some_and(|address| address.eq_ignore_ascii_case(sender))
        && from.len() == 1
        && from[0].1.eq_ignore_ascii_case(sender)
        && mailbox_list(message.to())
            .into_iter()
            .chain(mailbox_list(message.cc()))
            .any(|(_, address)| address.eq_ignore_ascii_case(recipient))
}

async fn check_sent_copy(dovecot: &Dovecot<'_>, sender: &str, message: &mut Value) {
    if let Some(report) = message.get_mut("readReceipt")
        && let Ok(matched) = match_receipt(dovecot, sender, report).await
    {
        report["matchesSent"] = json!(matched);
    }
}

async fn match_receipt(dovecot: &Dovecot<'_>, sender: &str, receipt: &Value) -> Result<bool> {
    let Some(id) = receipt["originalMessageId"].as_str() else {
        return Ok(false);
    };
    let Some(recipient) = receipt["recipient"].as_str() else {
        return Ok(false);
    };
    // Only search for IDs in the exact shape emitted by new_message_id.
    let Some((local, domain)) = id.split_once('@') else {
        return Ok(false);
    };
    if local.len() != 32
        || !local.bytes().all(|b| b.is_ascii_hexdigit())
        || sender.split_once('@').map(|(_, d)| d) != Some(domain)
    {
        return Ok(false);
    }
    let matches = dovecot
        .search("Sent", &["header", "message-id", id])
        .await?;
    if matches.len() != 1 {
        return Ok(false);
    }
    let rows = dovecot
        .fetch("Sent", "uid hdr", &matches, 128 * 1024)
        .await?;
    Ok(rows.iter().any(|row| {
        row.get("hdr")
            .and_then(Value::as_str)
            .is_some_and(|headers| matches_sent(headers, sender, recipient, id))
    }))
}

/// `GET /api/webmail/inbox`: one page of a folder, newest first.
pub async fn list(dovecot: &Dovecot<'_>, ctx: &ResolvedMailbox, payload: &Value) -> Result<Value> {
    let folder = folder_arg(query_str(payload, "folder"))?;
    let offset = bounded(query_str(payload, "offset"), 0, 0, 10_000_000, "offset")?;
    let limit = bounded(query_str(payload, "limit"), 25, 1, PAGE_MAX, "limit")?;
    let status = dovecot.status(&folder).await?;
    let mut uids = dovecot.search(&folder, &["all"]).await?;
    uids.reverse();
    let total = uids.len();
    let page: Vec<u32> = uids.into_iter().skip(offset).take(limit).collect();
    let mut messages = summaries(dovecot, &folder, &page, status.uid_validity).await?;
    if folder.eq_ignore_ascii_case("INBOX") && offset == 0 {
        let candidates = receipt_candidates(&messages);
        if !candidates.is_empty()
            && let Ok(rows) = dovecot
                .fetch(&folder, "uid text", &candidates, 1024 * 1024)
                .await
            && dovecot.selected(&folder, status.uid_validity).await.is_ok()
        {
            attach_receipts(&mut messages, &rows);
        }
    }
    let has_more = offset + page.len() < total;
    Ok(json!({
        "mailbox": ctx.email,
        "folder": folder,
        "complete": true,
        "capabilities": { "move": true, "flag": true },
        "uidValidity": status.uid_validity,
        "messages": messages,
        "total": total,
        "offset": offset,
        "hasMore": has_more,
        "nextOffset": if has_more { json!(offset + page.len()) } else { Value::Null },
    }))
}

/// `GET /api/webmail/inbox/{uid}`: the message, marked read as an IMAP client's fetch does.
pub async fn read(dovecot: &Dovecot<'_>, ctx: &ResolvedMailbox, payload: &Value) -> Result<Value> {
    let folder = folder_arg(payload.get("folder").and_then(Value::as_str))?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let with_images = payload.get("remoteImages").and_then(Value::as_bool) == Some(true);
    let status = dovecot.status(&folder).await?;
    let (mut row, raw) = dovecot.raw_message(&folder, uid).await?;
    if !flag_set(&row).contains(&"\\Seen")
        && dovecot.shared.writable(&folder).is_ok()
        && dovecot.set_flag(&folder, &[uid], "\\Seen", true).await?
        && let Some(flags) = dovecot.flags_of(&folder, uid).await?
    {
        row.insert("flags".to_owned(), json!(flags.join(" ")));
    }
    let mut message = detail(&row, &raw, status.uid_validity, with_images);
    check_sent_copy(dovecot, &ctx.email, &mut message).await;
    Ok(json!({
        "mailbox": ctx.email,
        "folder": folder,
        "message": message,
    }))
}

/// `POST /api/webmail/inbox/{uid}/flag`: sets or clears the flag and reads it back.
pub async fn flag(dovecot: &Dovecot<'_>, ctx: &ResolvedMailbox, payload: &Value) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let folder = folder_arg(body.get("folder").and_then(Value::as_str))?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let validity = uid_arg(body.get("uidValidity"), "uidValidity")?;
    let wanted: Vec<(&str, bool)> = [("flagged", "\\Flagged"), ("seen", "\\Seen")]
        .iter()
        .filter_map(|(k, f)| body.get(*k).and_then(Value::as_bool).map(|on| (*f, on)))
        .collect();
    if wanted.is_empty() {
        return Err(unchanged(
            ErrorCode::Validation,
            "flagged or seen is required",
        ));
    }
    dovecot.selected(&folder, validity).await?;
    let before = dovecot
        .flags_of(&folder, uid)
        .await?
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "message not found"))?;
    for (flag, on) in &wanted {
        dovecot.set_flag(&folder, &[uid], flag, *on).await?;
    }
    let after = dovecot.flags_of(&folder, uid).await?.ok_or_else(|| {
        unknown_outcome("the message could not be read back after the flag change")
    })?;
    if wanted
        .iter()
        .any(|(flag, on)| after.iter().any(|f| f == flag) != *on)
    {
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server did not apply the flag change",
        ));
    }
    Ok(json!({
        "ok": true,
        "mailbox": ctx.email,
        "folder": folder,
        "uid": uid,
        "uidValidity": validity,
        "flagged": after.iter().any(|f| f == "\\Flagged"),
        "seen": after.iter().any(|f| f == "\\Seen"),
        "stateChanged": before != after,
    }))
}

/// Moves one message and finds it in the target folder by its GUID.
async fn move_message(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    folder: &str,
    uid: u32,
    validity: u32,
    target: &str,
) -> Result<Value> {
    if folder == target {
        return Err(unchanged(
            ErrorCode::Validation,
            "the message is already in that folder",
        ));
    }
    dovecot.selected(folder, validity).await?;
    let target_status = dovecot.status(target).await?;
    let guid = dovecot
        .guid_of(folder, uid)
        .await?
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "message not found"))?;
    let ran = dovecot.move_to(folder, &[uid], target).await?;
    let still_there = dovecot.search(folder, &["uid", &uid.to_string()]).await?;
    if !still_there.is_empty() {
        if ran {
            return Err(unknown_outcome(
                "the message is still in its folder after the move",
            ));
        }
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server refused the move",
        ));
    }
    let landed = dovecot.search(target, &["guid", &guid]).await?;
    let new_uid = landed.last().copied();
    Ok(json!({
        "ok": true,
        "mailbox": ctx.email,
        "from": folder,
        "sourceUid": uid,
        "sourceUidValidity": validity,
        "folder": target,
        "uid": new_uid,
        "destinationUidKnown": new_uid.is_some(),
        "stateChanged": true,
        "uidValidityObserved": true,
        "uidValidity": target_status.uid_validity,
        "verificationRequired": new_uid.is_none(),
        "unknownOutcome": new_uid.is_none(),
    }))
}

/// `POST /api/webmail/inbox/{uid}/move`.
pub async fn move_one(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let folder = folder_arg(body.get("folder").and_then(Value::as_str))?;
    let target = folder_name(
        body.get("targetFolder")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let validity = uid_arg(body.get("uidValidity"), "uidValidity")?;
    move_message(dovecot, ctx, &folder, uid, validity, &target).await
}

/// `POST /api/webmail/inbox/{uid}/report`: spam to Junk, not spam to the inbox, then trains the
/// spam filter when this server has one.
pub async fn report(
    dovecot: &Dovecot<'_>,
    store: &crate::state_store::FileDesiredStateStore,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let folder = folder_arg(body.get("folder").and_then(Value::as_str))?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let validity = uid_arg(body.get("uidValidity"), "uidValidity")?;
    let spam = match body.get("classification").and_then(Value::as_str) {
        Some("spam") => true,
        Some("ham") => false,
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                "classification must be spam or ham",
            ));
        }
    };
    let target = if spam { "Junk" } else { "INBOX" };
    let mut view = move_message(dovecot, ctx, &folder, uid, validity, target).await?;
    let snapshot = store.read_snapshot()?;
    let training = match crate::mail_policy::learn(
        dovecot.executor,
        &snapshot,
        &ctx.account.account,
        &ctx.email,
        spam,
    )
    .await
    {
        Ok(_) => "trained",
        Err(e) if e.code == ErrorCode::EngineUnavailable => "unavailable",
        Err(_) => "failed",
    };
    view["training"] = json!(training);
    view["classification"] = json!(if spam { "spam" } else { "ham" });
    Ok(view)
}

/// `DELETE /api/webmail/inbox/{uid}`: to Trash, or removed for good with `permanent=true` or
/// when it is in Trash.
pub async fn delete(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let folder = folder_arg(query_str(payload, "folder"))?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let validity = uid_arg(
        payload.get("query").and_then(|q| q.get("uidValidity")),
        "uidValidity",
    )?;
    let permanent = match query_str(payload, "permanent") {
        None => folder == "Trash",
        Some("true") => true,
        Some(_) => {
            return Err(unchanged(ErrorCode::Validation, "permanent must be true"));
        }
    };
    if !permanent {
        let moved = move_message(dovecot, ctx, &folder, uid, validity, "Trash").await?;
        return Ok(json!({
            "ok": true,
            "permanent": false,
            "mailbox": ctx.email,
            "folder": folder,
            "uid": uid,
            "uidValidity": validity,
            "trash": { "uid": moved["uid"], "uidValidity": moved["uidValidity"] },
            "stateChanged": true,
        }));
    }
    dovecot.selected(&folder, validity).await?;
    if dovecot
        .search(&folder, &["uid", &uid.to_string()])
        .await?
        .is_empty()
    {
        return Err(unchanged(ErrorCode::NotFound, "message not found"));
    }
    let ran = dovecot.expunge(&folder, &[uid]).await?;
    if !dovecot
        .search(&folder, &["uid", &uid.to_string()])
        .await?
        .is_empty()
    {
        if ran {
            return Err(unknown_outcome(
                "the message is still in its folder after deletion",
            ));
        }
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server refused the deletion",
        ));
    }
    Ok(json!({
        "ok": true,
        "permanent": true,
        "mailbox": ctx.email,
        "folder": folder,
        "uid": uid,
        "uidValidity": validity,
        "stateChanged": true,
    }))
}

/// A search term as one argument; a leading dash would read as an option.
fn search_term(raw: &str) -> Result<String> {
    let term = raw.trim().trim_start_matches('-').trim();
    if term.is_empty() || term.chars().count() > 256 || term.chars().any(is_unsafe_char) {
        return Err(unchanged(
            ErrorCode::Validation,
            "the search text is 1 to 256 characters",
        ));
    }
    Ok(term.to_owned())
}

/// `GET /api/webmail/search`: messages whose headers or text hold the words, newest first.
pub async fn search(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let folder = folder_arg(query_str(payload, "folder"))?;
    let raw = query_str(payload, "q").unwrap_or("");
    let term = search_term(raw)?;
    let limit = bounded(query_str(payload, "limit"), 20, 1, 50, "limit")?;
    let offset = bounded(query_str(payload, "cursor"), 0, 0, 10_000_000, "cursor")?;
    let status = dovecot.status(&folder).await?;
    let mut uids = dovecot.search(&folder, &["text", &term]).await?;
    uids.reverse();
    let total = uids.len();
    let page: Vec<u32> = uids.into_iter().skip(offset).take(limit).collect();
    let messages = summaries(dovecot, &folder, &page, status.uid_validity).await?;
    let next = offset + page.len();
    Ok(json!({
        "context": {
            "mailbox": ctx.email,
            "folder": folder,
            "uidValidity": status.uid_validity,
            "query": raw,
        },
        "messages": messages,
        "page": {
            "limit": limit,
            "totalMatches": total,
            "nextCursor": if next < total { json!(next.to_string()) } else { Value::Null },
        },
    }))
}

/// `GET /api/webmail/search-message`: one search result, without marking it read.
pub async fn search_message(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let folder = folder_arg(query_str(payload, "folder"))?;
    let uid = uid_arg(payload.get("query").and_then(|q| q.get("uid")), "uid")?;
    let validity = uid_arg(
        payload.get("query").and_then(|q| q.get("uidValidity")),
        "uidValidity",
    )?;
    dovecot.selected(&folder, validity).await?;
    let (row, raw) = dovecot.raw_message(&folder, uid).await?;
    let mut message = detail(&row, &raw, validity, false);
    check_sent_copy(dovecot, &ctx.email, &mut message).await;
    let truncated = message["body"].as_str().map(str::len) == Some(BODY_MAX_BYTES)
        || message["body"]
            .as_str()
            .is_some_and(|b| b.len() + 4 > BODY_MAX_BYTES);
    Ok(json!({
        "context": { "mailbox": ctx.email, "folder": folder, "uidValidity": validity },
        "message": message,
        "bodyTruncated": truncated,
    }))
}

fn quoted(text: &str) -> String {
    text.lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn prefixed(subject: &str, prefix: &str) -> String {
    let lower = subject.to_ascii_lowercase();
    if lower.starts_with(&prefix.to_ascii_lowercase()) {
        subject.to_owned()
    } else {
        format!("{prefix} {subject}")
    }
}

/// The reply or forward text of a message, as compose starts it.
pub fn compose_from(message: &Value, mode: &str, mailbox: &str, reply_to: Option<&str>) -> Value {
    let s = |k: &str| message[k].as_str().unwrap_or("").to_owned();
    let (from, subject, body, date) = (s("from"), s("subject"), s("body"), s("receivedAt"));
    let others = |list: &str| {
        list.split(", ")
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case(mailbox))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let reply_target = reply_to
        .filter(|r| !r.is_empty())
        .unwrap_or(&from)
        .to_owned();
    match mode {
        "forward" => json!({
            "to": "",
            "cc": "",
            "subject": prefixed(&subject, "Fwd:"),
            "body": format!(
                "\n\n---------- Forwarded message ----------\nFrom: {from}\nDate: {date}\nSubject: {subject}\nTo: {}\n\n{body}",
                s("to")
            ),
        }),
        _ => {
            let mut to = vec![reply_target];
            let mut cc = Vec::new();
            if mode == "reply-all" {
                to.extend(others(&s("to")));
                cc = others(&s("cc"));
            }
            to.dedup();
            json!({
                "to": to.join(", "),
                "cc": cc.join(", "),
                "subject": prefixed(&subject, "Re:"),
                "body": format!("\n\nOn {date}, {from} wrote:\n{}", quoted(&body)),
            })
        }
    }
}

/// `GET /api/webmail/compose-draft`: reply, reply-all or forward text of one message.
pub async fn compose_draft(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let folder = folder_arg(payload.get("folder").and_then(Value::as_str))?;
    let uid = uid_arg(payload.get("uid"), "uid")?;
    let mode = payload.get("mode").and_then(Value::as_str).unwrap_or("");
    if !matches!(mode, "reply" | "reply-all" | "forward") {
        return Err(unchanged(
            ErrorCode::Validation,
            "mode must be reply, reply-all, or forward",
        ));
    }
    let status = dovecot.status(&folder).await?;
    let (row, raw) = dovecot.raw_message(&folder, uid).await?;
    let message = detail(&row, &raw, status.uid_validity, false);
    let reply_to = MessageParser::new()
        .parse_headers(&raw)
        .and_then(|m| mailbox_list(m.reply_to()).first().map(|(_, a)| a.clone()));
    Ok(json!({
        "mailbox": ctx.email,
        "folder": folder,
        "uid": uid,
        "mode": mode,
        "composeDraft": compose_from(&message, mode, &ctx.email, reply_to.as_deref()),
    }))
}

/// The compose fields of a send or draft request.
pub struct Outgoing {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub request_read_receipt: bool,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

fn recipients(v: Option<&Value>, field: &str) -> Result<Vec<String>> {
    let raw = match v {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                &format!("{field} must be text"),
            ));
        }
    };
    raw.split([',', ';'])
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| {
            let a = a
                .rsplit_once('<')
                .and_then(|(_, r)| r.strip_suffix('>'))
                .unwrap_or(a)
                .trim();
            if is_address(a) {
                Ok(a.to_owned())
            } else {
                Err(unchanged(
                    ErrorCode::Validation,
                    &format!("{field} holds an address that is not valid"),
                ))
            }
        })
        .collect()
}

fn is_content_type(s: &str) -> bool {
    s.len() <= 127
        && s.split_once('/').is_some_and(|(t, st)| {
            !t.is_empty()
                && !st.is_empty()
                && format!("{t}{st}")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
        })
}

pub fn outgoing(body: &Value, require_recipient: bool) -> Result<Outgoing> {
    let text_field = |k: &str, max: usize, single_line: bool| -> Result<String> {
        match body.get(k) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s))
                if s.len() <= max
                    && !s.chars().any(|c| {
                        c.is_control() && !(!single_line && matches!(c, '\n' | '\r' | '\t'))
                    }) =>
            {
                Ok(s.clone())
            }
            _ => Err(unchanged(
                ErrorCode::Validation,
                &format!("{k} must be text of at most {max} bytes"),
            )),
        }
    };
    let out = Outgoing {
        to: recipients(body.get("to"), "to")?,
        cc: recipients(body.get("cc"), "cc")?,
        bcc: recipients(body.get("bcc"), "bcc")?,
        subject: clean_line(&text_field("subject", 998, true)?),
        request_read_receipt: match body.get("requestReadReceipt") {
            None => false,
            Some(Value::Bool(value)) => *value,
            _ => {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "requestReadReceipt must be a boolean",
                ));
            }
        },
        text: text_field("text", TEXT_MAX_BYTES, false)?,
        html: Some(text_field("html", TEXT_MAX_BYTES, false)?)
            .filter(|h| !h.trim().is_empty())
            .map(|h| ammonia::clean(&h)),
        attachments: attachments(body.get("attachments"))?,
    };
    let count = out.to.len() + out.cc.len() + out.bcc.len();
    if count > RECIPIENTS_MAX {
        return Err(unchanged(
            ErrorCode::Validation,
            "a message has at most 100 recipients",
        ));
    }
    if require_recipient && count == 0 {
        return Err(unchanged(
            ErrorCode::Validation,
            "add at least one recipient",
        ));
    }
    Ok(out)
}

fn attachments(v: Option<&Value>) -> Result<Vec<(String, String, Vec<u8>)>> {
    let items = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) if items.len() <= ATTACHMENTS_MAX => items,
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                "a message has at most 10 attachments",
            ));
        }
    };
    items
        .iter()
        .map(|item| {
            let invalid = || {
                unchanged(
                    ErrorCode::Validation,
                    "each attachment has a file name, a content type and content of at most 512 KB",
                )
            };
            let name = item["filename"].as_str().ok_or_else(invalid)?;
            let ctype = item["contentType"].as_str().ok_or_else(invalid)?;
            let data = item["contentBase64"]
                .as_str()
                .and_then(base64_decode)
                .ok_or_else(invalid)?;
            if name.is_empty()
                || name.len() > 255
                || name.chars().any(|c| is_unsafe_char(c) || "/\\".contains(c))
                || !is_content_type(ctype)
                || data.len() > ATTACHMENT_MAX_BYTES
            {
                return Err(invalid());
            }
            Ok((name.to_owned(), ctype.to_ascii_lowercase(), data))
        })
        .collect()
}

/// The message as RFC 5322 bytes. Bcc recipients stay out of the headers.
pub fn build(
    out: &Outgoing,
    from_name: &str,
    from: &str,
    reply_to: Option<&str>,
    message_id: &str,
) -> Result<Vec<u8>> {
    let mut builder = mail_builder::MessageBuilder::new()
        .from((from_name.to_owned(), from.to_owned()))
        .message_id(message_id.to_owned())
        .subject(out.subject.clone())
        .text_body(out.text.clone());
    if out.request_read_receipt {
        // Only the authenticated envelope sender can receive a receipt. Reply-To is independent.
        if !is_address(from) {
            return Err(unchanged(ErrorCode::Validation, "invalid mailbox address"));
        }
        builder = builder.header(
            "Disposition-Notification-To",
            mail_builder::headers::address::Address::from(from.to_owned()),
        );
    }
    if !out.to.is_empty() {
        builder = builder.to(out.to.clone());
    }
    if !out.cc.is_empty() {
        builder = builder.cc(out.cc.clone());
    }
    if let Some(r) = reply_to.filter(|r| *r != from) {
        builder = builder.reply_to(r.to_owned());
    }
    if let Some(html) = &out.html {
        builder = builder.html_body(html.clone());
    }
    for (name, ctype, data) in &out.attachments {
        builder = builder.attachment(ctype.clone(), name.clone(), data.clone());
    }
    builder
        .write_to_vec()
        .map_err(|_| unchanged(ErrorCode::Validation, "the message could not be built"))
}

/// `sendmail -i -f <mailbox> -- <recipients>`: the envelope comes only from argv.
pub fn sendmail_argv(from: &str, rcpts: &[String]) -> Vec<String> {
    let mut argv = vec![
        SENDMAIL.to_owned(),
        "-i".to_owned(),
        "-f".to_owned(),
        from.to_owned(),
        "--".to_owned(),
    ];
    argv.extend(rcpts.iter().cloned());
    argv
}

/// The saved identity a compose request names, checked against the revision the page read.
fn compose_identity(ctx: &ResolvedMailbox, body: &Value) -> Result<Option<Value>> {
    let identities = crate::mail_ops::read_identities(ctx)?;
    let id = body.get("identityId").and_then(Value::as_str);
    let revision = body.get("expectedIdentityRevision").and_then(Value::as_str);
    let selection = |msg: &str, code: ErrorCode| {
        xpanel_err_detail(
            code,
            msg,
            &[
                ("stateChanged", json!(false)),
                ("identitySelectionRequired", json!(true)),
            ],
        )
    };
    match (id, revision) {
        (None, None) => Ok(identities.into_iter().find(|i| i["isDefault"] == true)),
        (Some(id), Some(revision)) => {
            let identity = identities
                .into_iter()
                .find(|i| i["id"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(id)))
                .ok_or_else(|| selection("sender identity is unavailable", ErrorCode::NotFound))?;
            if crate::mail_ops::identity_revision(&identity) != revision {
                return Err(selection(
                    "sender identity changed; read and review it before sending",
                    ErrorCode::Conflict,
                ));
            }
            Ok(Some(identity))
        }
        _ => Err(unchanged(
            ErrorCode::Validation,
            "a saved identity id and revision are required together",
        )),
    }
}

/// The address a message goes out with: the identity's, which is the mailbox's own or one that
/// another mailbox lets it use.
fn sender<'i>(ctx: &'i ResolvedMailbox, identity: &'i Option<Value>) -> &'i str {
    let chosen = identity.as_ref().and_then(|i| i["email"].as_str());
    chosen.unwrap_or(&ctx.email)
}

fn identity_fields(view: &mut Value, identity: &Option<Value>) {
    if let Some(i) = identity {
        view["identityId"] = i["id"].clone();
        view["identityRevision"] = json!(crate::mail_ops::identity_revision(i));
    }
}

fn new_message_id(ctx: &ResolvedMailbox) -> String {
    format!("{}@{}", Uuid::new_v4().simple(), ctx.domain)
}

/// A fixed text message from the mailbox to one address, handed to the local mail server.
pub async fn send_plain(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<String> {
    let out = Outgoing {
        to: vec![to.to_owned()],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.to_owned(),
        request_read_receipt: false,
        text: text.to_owned(),
        html: None,
        attachments: Vec::new(),
    };
    let message_id = new_message_id(ctx);
    let raw = build(&out, &ctx.email, &ctx.email, None, &message_id)?;
    hand_to_mta(executor, &ctx.email, &out.to, &raw).await?;
    Ok(format!("<{message_id}>"))
}

/// `sendmail` exits 0 only once the local mail server queued the message.
async fn hand_to_mta(
    executor: &LinuxHostExecutor,
    from: &str,
    rcpts: &[String],
    raw: &[u8],
) -> Result<()> {
    if !Path::new(SENDMAIL).is_file() {
        return Err(host_gated(
            "no mail transfer agent (sendmail) is installed on this server, so mail cannot be sent",
        ));
    }
    let sent = executor
        .run_command_input(&sendmail_argv(from, rcpts), None, Some(raw))
        .await?;
    if !sent.ok {
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server did not accept the message",
        ));
    }
    Ok(())
}

/// `POST /api/webmail/send`: hands the message to the local MTA, then keeps a copy in Sent.
pub async fn send(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let identity = compose_identity(ctx, body)?;
    let out = outgoing(body, true)?;
    let name = identity
        .as_ref()
        .and_then(|i| i["displayName"].as_str())
        .unwrap_or(&ctx.email)
        .to_owned();
    let reply_to = identity
        .as_ref()
        .and_then(|i| i["replyTo"].as_str())
        .map(str::to_owned);
    let message_id = new_message_id(ctx);
    let from = sender(ctx, &identity);
    let raw = build(&out, &name, from, reply_to.as_deref(), &message_id)?;
    let rcpts: Vec<String> = out
        .to
        .iter()
        .chain(&out.cc)
        .chain(&out.bcc)
        .cloned()
        .collect();
    hand_to_mta(executor, from, &rcpts, &raw).await?;
    let dovecot = Dovecot::new(executor, ctx);
    let saved = matches!(dovecot.save("Sent", &raw, &message_id).await, Ok(Some(_)));
    let mut view = json!({
        "mailbox": ctx.email,
        "messageId": format!("<{message_id}>"),
        "savedToSent": saved,
        "sender": from,
    });
    identity_fields(&mut view, &identity);
    Ok(view)
}

/// `POST /api/webmail/drafts`: stores the draft, then retires the draft it replaces.
pub async fn save_draft(
    executor: &LinuxHostExecutor,
    ctx: &ResolvedMailbox,
    payload: &Value,
) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let identity = compose_identity(ctx, body)?;
    let out = outgoing(body, false)?;
    let dovecot = Dovecot::new(executor, ctx);
    let previous = match body.get("expectedDraft") {
        None | Some(Value::Null) => None,
        Some(d) => {
            let uid = uid_arg(d.get("uid"), "expectedDraft.uid")?;
            let validity = uid_arg(d.get("uidValidity"), "expectedDraft.uidValidity")?;
            let revision = d.get("revision").and_then(Value::as_str).unwrap_or("");
            dovecot.selected("Drafts", validity).await?;
            if dovecot.guid_of("Drafts", uid).await?.as_deref() != Some(revision) {
                return Err(xpanel_err_detail(
                    ErrorCode::Conflict,
                    "the draft changed since it was opened; reload it",
                    &[
                        ("stateChanged", json!(false)),
                        ("reason", json!("draft_changed")),
                    ],
                ));
            }
            Some(uid)
        }
    };
    let name = identity
        .as_ref()
        .and_then(|i| i["displayName"].as_str())
        .unwrap_or(&ctx.email)
        .to_owned();
    let message_id = new_message_id(ctx);
    let mut draft = out;
    // Bcc of a draft stays only in the stored copy, as mail clients keep it.
    let bcc = std::mem::take(&mut draft.bcc);
    let mut raw = build(&draft, &name, sender(ctx, &identity), None, &message_id)?;
    if !bcc.is_empty() {
        let mut with_bcc = format!("Bcc: {}\r\n", bcc.join(", ")).into_bytes();
        with_bcc.append(&mut raw);
        raw = with_bcc;
    }
    let (uid, validity) = dovecot
        .save("Drafts", &raw, &message_id)
        .await?
        .ok_or_else(|| unknown_outcome("the draft could not be read back after saving"))?;
    dovecot.set_flag("Drafts", &[uid], "\\Draft", true).await?;
    let guid = dovecot
        .guid_of("Drafts", uid)
        .await?
        .ok_or_else(|| unknown_outcome("the draft could not be read back after saving"))?;
    let retired = match previous {
        None => "none",
        Some(old) => {
            dovecot.expunge("Drafts", &[old]).await?;
            if dovecot
                .search("Drafts", &["uid", &old.to_string()])
                .await?
                .is_empty()
            {
                "retired"
            } else {
                "review_required"
            }
        }
    };
    let review = retired == "review_required";
    let mut view = json!({
        "mailbox": ctx.email,
        "folder": "Drafts",
        "status": if review { "partial" } else { "saved" },
        "draft": {
            "uid": uid,
            "uidValidity": validity,
            "revision": guid,
            "messageId": format!("<{message_id}>"),
        },
        "previousDraft": retired,
        "reviewRequired": review,
    });
    identity_fields(&mut view, &identity);
    Ok(view)
}

fn folder_view(
    folder: &str,
    all: &[String],
    subscribed: Option<&[String]>,
    status: Option<&Status>,
    shared: &SharedFolders,
) -> Value {
    let (parent, leaf) = match folder.rsplit_once(DELIMITER) {
        Some((p, l)) => (Some(p), l),
        None => (None, folder),
    };
    let prefix = format!("{folder}{DELIMITER}");
    let children = all
        .iter()
        .filter(|f| {
            f.strip_prefix(&prefix)
                .is_some_and(|rest| !rest.contains(DELIMITER))
        })
        .count();
    json!({
        "folder": folder,
        "name": folder,
        "nameDecoded": true,
        "leaf": leaf,
        "parent": parent,
        "depth": folder.matches(DELIMITER).count(),
        "delimiter": DELIMITER.to_string(),
        "specialUse": special_use_of(folder),
        "system": is_system(folder),
        "selectable": status.is_some(),
        "subscribed": subscribed.map(|s| folder == "INBOX" || s.iter().any(|f| f == folder)),
        "children": children,
        "messages": status.map(|s| s.messages),
        "unseen": status.map(|s| s.unseen),
        "sharedBy": shared.owner(folder),
        "readOnly": shared.writable(folder).is_err(),
    })
}

/// `GET /api/webmail/folders`: every folder with its counts and subscription.
pub async fn folders_view(dovecot: &Dovecot<'_>, ctx: &ResolvedMailbox) -> Result<Value> {
    let mut all = dovecot.folders(false).await?;
    all.sort_by(|a, b| (a != "INBOX", a).cmp(&(b != "INBOX", b)));
    all.truncate(FOLDERS_MAX);
    let subscribed = dovecot.folders(true).await.ok();
    let shared = all.iter().filter(|f| dovecot.shared.owner(f).is_some());
    let shared: Vec<&str> = shared.map(String::as_str).collect();
    let statuses = dovecot.statuses(&shared).await.ok();
    let folders: Vec<Value> = all
        .iter()
        .map(|f| {
            let status = statuses
                .as_ref()
                .and_then(|s| s.iter().find(|(n, _)| n == f).map(|(_, s)| s));
            folder_view(f, &all, subscribed.as_deref(), status, &dovecot.shared)
        })
        .collect();
    Ok(json!({
        "mailbox": ctx.email,
        "observedAt": crate::ports::now_iso_millis_utc(),
        "subscriptionsObserved": subscribed.is_some(),
        "statusComplete": statuses.is_some(),
        "folders": folders,
    }))
}

/// `POST /api/webmail/folders[/rename|/delete|/subscription]`, confirmed by a fresh listing.
pub async fn folder_change(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let body = payload.get("body").unwrap_or(&Value::Null);
    let before = dovecot.folders(false).await?;
    let exists = |list: &[String], f: &str| list.iter().any(|x| x == f);
    let existing = |field: &str| -> Result<String> {
        let f = folder_name(body.get(field).and_then(Value::as_str).unwrap_or(""))?;
        if exists(&before, &f) {
            Ok(f)
        } else {
            Err(unchanged(ErrorCode::NotFound, "folder not found"))
        }
    };
    let protected = || {
        xpanel_err_detail(
            ErrorCode::Conflict,
            "system folders and folders shared by others cannot be renamed or deleted",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("protected_folder")),
            ],
        )
    };
    let (operation, folder, ran) = match op {
        "webmail.folders.create" => {
            let leaf = leaf_name(body.get("name").and_then(Value::as_str).unwrap_or(""))?;
            let wire = match body.get("parent").and_then(Value::as_str) {
                Some(p) => format!("{}{DELIMITER}{leaf}", existing_parent(&before, p)?),
                None => leaf,
            };
            if exists(&before, &wire) {
                return Err(xpanel_err_detail(
                    ErrorCode::Conflict,
                    "a folder with that name already exists",
                    &[
                        ("stateChanged", json!(false)),
                        ("reason", json!("folder_exists")),
                    ],
                ));
            }
            if is_system(&wire) {
                return Err(protected());
            }
            dovecot.shared.writable(&wire)?;
            let ran = dovecot
                .succeeded(
                    &dovecot.argv(false, &["mailbox", "create"], &["-s", &wire]),
                    None,
                )
                .await?;
            ("create", wire, ran)
        }
        "webmail.folders.rename" => {
            let from = existing("folder")?;
            if is_system(&from) || dovecot.shared.owner(&from).is_some() {
                return Err(protected());
            }
            let leaf = leaf_name(body.get("name").and_then(Value::as_str).unwrap_or(""))?;
            let to = match from.rsplit_once(DELIMITER) {
                Some((p, _)) => format!("{p}{DELIMITER}{leaf}"),
                None => leaf,
            };
            if exists(&before, &to) || is_system(&to) {
                return Err(xpanel_err_detail(
                    ErrorCode::Conflict,
                    "a folder with that name already exists",
                    &[
                        ("stateChanged", json!(false)),
                        ("reason", json!("folder_exists")),
                    ],
                ));
            }
            let ran = dovecot
                .succeeded(
                    &dovecot.argv(false, &["mailbox", "rename"], &["-s", &from, &to]),
                    None,
                )
                .await?;
            ("rename", to, ran)
        }
        "webmail.folders.delete" => {
            let folder = existing("folder")?;
            if is_system(&folder) || dovecot.shared.owner(&folder).is_some() {
                return Err(protected());
            }
            let messages = dovecot
                .status(&folder)
                .await
                .map(|s| s.messages)
                .unwrap_or(0);
            // The count the page showed: a folder that gained messages since then is refused.
            match body.get("expectedMessages") {
                None | Some(Value::Null) if messages > 0 => {
                    return Err(xpanel_err_detail(
                        ErrorCode::Conflict,
                        "the folder still contains messages; reload it to see how many",
                        &[
                            ("stateChanged", json!(false)),
                            ("reason", json!("folder_not_empty")),
                            ("messages", json!(messages)),
                        ],
                    ));
                }
                None | Some(Value::Null) => {}
                Some(c) => {
                    if c.as_u64() != Some(u64::from(messages)) {
                        return Err(xpanel_err_detail(
                            ErrorCode::Conflict,
                            "the folder changed since it was read; review it again",
                            &[
                                ("stateChanged", json!(false)),
                                ("reason", json!("folder_changed")),
                                ("messages", json!(messages)),
                            ],
                        ));
                    }
                }
            }
            let ran = dovecot
                .succeeded(
                    &dovecot.argv(false, &["mailbox", "delete"], &["-s", &folder]),
                    None,
                )
                .await?;
            ("delete", folder, ran)
        }
        _ => {
            let folder = existing("folder")?;
            let on = body
                .get("subscribed")
                .and_then(Value::as_bool)
                .ok_or_else(|| unchanged(ErrorCode::Validation, "subscribed must be a boolean"))?;
            let verb = if on { "subscribe" } else { "unsubscribe" };
            let ran = dovecot
                .succeeded(&dovecot.argv(false, &["mailbox", verb], &[&folder]), None)
                .await?;
            (verb, folder, ran)
        }
    };
    let view = folders_view(dovecot, ctx).await?;
    let listed = |f: &str| {
        view["folders"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["folder"] == f))
    };
    let effect = match operation {
        "create" => listed(&folder),
        "rename" => {
            let old = body["folder"].as_str().unwrap_or("");
            listed(&folder) && !listed(old)
        }
        "delete" => !listed(&folder),
        _ => view["folders"].as_array().is_some_and(|a| {
            a.iter().any(|x| {
                x["folder"] == folder.as_str() && x["subscribed"] == (operation == "subscribe")
            })
        }),
    };
    if !effect && !ran {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the mail server refused the folder change",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mail_folder_refused")),
            ],
        ));
    }
    let mut out = json!({
        "operation": operation,
        "folder": folder,
        "outcome": if effect { "confirmed" } else { "unknown" },
        "stateChanged": true,
        "view": view,
    });
    if !effect {
        out["verificationRequired"] = json!(true);
    }
    Ok(out)
}

fn existing_parent(all: &[String], raw: &str) -> Result<String> {
    let parent = folder_name(raw)?;
    if all.contains(&parent) {
        Ok(parent)
    } else {
        Err(unchanged(ErrorCode::NotFound, "parent folder not found"))
    }
}

/// The doveadm search keys of a cleanup: age in days, size in MB and read state.
pub fn criteria_query(
    older_than_days: Option<u64>,
    larger_than_mb: Option<u64>,
    seen: bool,
) -> Vec<String> {
    let mut q = Vec::new();
    if let Some(d) = older_than_days {
        q.extend(["savedbefore".to_owned(), format!("{d}d")]);
    }
    if let Some(mb) = larger_than_mb {
        q.extend(["larger".to_owned(), (mb * 1024 * 1024).to_string()]);
    }
    if seen {
        q.push("seen".to_owned());
    }
    if q.is_empty() {
        q.push("all".to_owned());
    }
    q
}

/// The mailbox's storage: every folder's size and the quota Dovecot reports.
pub async fn usage(dovecot: &Dovecot<'_>, ctx: &ResolvedMailbox) -> Result<Value> {
    let mut statuses = dovecot.statuses(&[]).await?;
    statuses.sort_by(|a, b| (a.0 != "INBOX", &a.0).cmp(&(b.0 != "INBOX", &b.0)));
    let omitted = statuses.len().saturating_sub(FOLDERS_MAX);
    statuses.truncate(FOLDERS_MAX);
    let folders: Vec<Value> = statuses
        .iter()
        .map(|(f, s)| {
            json!({
                "folder": f,
                "name": f,
                "specialUse": special_use_of(f),
                "messages": s.messages,
                "unseen": s.unseen,
                "size": { "state": "measured", "bytes": s.vsize, "method": "status-size" },
            })
        })
        .collect();
    let quota = match dovecot
        .rows(&dovecot.argv(true, &["quota", "get"], &[]), 1024 * 1024)
        .await
    {
        Ok(rows) => quota_view(&rows),
        Err(e) if e.code == ErrorCode::EngineUnavailable => return Err(e),
        Err(_) => json!({ "state": "unavailable" }),
    };
    Ok(json!({
        "mailbox": ctx.email,
        "observedAt": crate::ports::now_iso_millis_utc(),
        "quota": quota,
        "folders": folders,
        "omittedFolders": omitted,
        "trash": statuses.iter().any(|(f, _)| f == "Trash").then_some("Trash"),
        "limits": { "measureMessages": MEASURE_MAX, "actionMessages": ACTION_MAX },
    }))
}

/// `doveadm quota get` rows: STORAGE in KiB and MESSAGE counts, `-` when there is no limit.
pub fn quota_view(rows: &[Map<String, Value>]) -> Value {
    let of = |kind: &str| {
        rows.iter()
            .find(|r| r.get("type").and_then(Value::as_str) == Some(kind))
    };
    let Some(storage) = of("STORAGE") else {
        return json!({ "state": if rows.is_empty() { "no-storage-limit" } else { "not-advertised" } });
    };
    // A usage Dovecot did not report as a number was not read: never shown as 0 used.
    let Some(used_kib) = uint(storage.get("value")) else {
        return json!({ "state": "unavailable" });
    };
    let limit = uint(storage.get("limit")).filter(|l| *l > 0);
    let messages = of("MESSAGE").and_then(|m| {
        let used = uint(m.get("value"))?;
        Some(json!({ "used": used, "limit": uint(m.get("limit")).filter(|l| *l > 0) }))
    });
    json!({
        "state": "read",
        "root": storage.get("root").and_then(Value::as_str).unwrap_or(""),
        "usedBytes": used_kib * 1024,
        "limitBytes": limit.map(|l| l * 1024),
        "messages": messages,
    })
}

/// The messages of a cleanup preview: how many match, and the first batch the page may act on.
pub async fn cleanup_preview(
    dovecot: &Dovecot<'_>,
    ctx: &ResolvedMailbox,
    folder: &str,
    query: &[String],
    criteria: Value,
) -> Result<Value> {
    let status = dovecot.status(folder).await?;
    if status.messages as usize > MEASURE_MAX {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "this folder holds more than 50000 messages, so its cleanup cannot be measured",
        ));
    }
    let q: Vec<&str> = query.iter().map(String::as_str).collect();
    let uids = dovecot.search(folder, &q).await?;
    let rows = dovecot
        .fetch(folder, "uid size.virtual", &uids, LIST_OUTPUT_MAX)
        .await?;
    let size = |uid: u32| {
        rows.iter()
            .find(|r| uid_of(r) == Some(uid))
            .and_then(|r| uint(r.get("size.virtual")))
            .unwrap_or(0)
    };
    let batch: Vec<u32> = uids.iter().take(ACTION_MAX).copied().collect();
    Ok(json!({
        "mailbox": ctx.email,
        "observedAt": crate::ports::now_iso_millis_utc(),
        "folder": folder,
        "name": folder,
        "uidValidity": status.uid_validity,
        "criteria": criteria,
        "matched": uids.len(),
        "matchedBytes": uids.iter().map(|u| size(*u)).sum::<u64>(),
        "batch": {
            "uids": batch,
            "count": batch.len(),
            "bytes": batch.iter().map(|u| size(*u)).sum::<u64>(),
        },
        "actionLimit": ACTION_MAX,
        "trash": "Trash",
        "isTrash": folder == "Trash",
    }))
}

/// Moves to Trash (or removes, in Trash) only the selected messages that still match.
pub async fn cleanup_apply(
    dovecot: &Dovecot<'_>,
    folder: &str,
    validity: u32,
    uids: &[u32],
    query: &[String],
    purge: bool,
) -> Result<Value> {
    dovecot.selected(folder, validity).await?;
    let set = uid_set(uids);
    let mut q = vec!["uid", set.as_str()];
    q.extend(query.iter().map(String::as_str).filter(|k| *k != "all"));
    let targets = dovecot.search(folder, &q).await?;
    let ran = if targets.is_empty() {
        true
    } else if purge {
        dovecot.expunge(folder, &targets).await?
    } else {
        dovecot.move_to(folder, &targets, "Trash").await?
    };
    let left = dovecot.search(folder, &["uid", &set]).await?;
    let completed = uids.len() - left.len();
    let outcome = if completed == uids.len() {
        "confirmed"
    } else if completed > 0 {
        "partial"
    } else if !ran {
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "the mail server refused the cleanup",
        ));
    } else {
        "unknown"
    };
    let mut out = json!({
        "operation": if purge { "delete-permanently" } else { "move-to-trash" },
        "folder": folder,
        "requested": uids.len(),
        "completed": completed,
        "outcome": outcome,
    });
    if outcome != "confirmed" {
        out["verificationRequired"] = json!(true);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_follow_the_dovecot_namespace() {
        assert_eq!(folder_name("inbox").unwrap(), "INBOX");
        assert_eq!(folder_name("INBOX.Work").unwrap(), "INBOX.Work");
        assert_eq!(folder_name("Projects.2026").unwrap(), "Projects.2026");
        for bad in [
            "",
            "-u",
            "a..b",
            "Work/x",
            "a*",
            "Work.INBOX",
            ".x",
            "a\u{202e}b",
            " x",
        ] {
            assert!(folder_name(bad).is_err(), "{bad:?}");
        }
        assert!(leaf_name("a.b").is_err());
        assert!(leaf_name("Inbox").is_err());
        assert_eq!(leaf_name("مشاريع").unwrap(), "مشاريع");
    }

    #[test]
    fn status_fields_are_ones_dovecot_reports() {
        // `doveadm mailbox status` exits fatally on any other word, `mailbox` included.
        const KNOWN: &[&str] = &[
            "messages",
            "recent",
            "uidnext",
            "uidvalidity",
            "unseen",
            "highestmodseq",
            "vsize",
            "guid",
            "firstsaved",
        ];
        assert!(STATUS_FIELDS.split(' ').all(|f| KNOWN.contains(&f)));
    }

    #[test]
    fn webmail_keeps_to_what_a_mailbox_shares() {
        use xpanel_state::mail_access::{MailAccess, MailShare};
        let share = |folder: Option<&str>, rights| MailShare {
            id: "s1".into(),
            with: "ann@a.test".into(),
            folder: folder.map(str::to_owned),
            rights,
            send_as: false,
        };
        let some = MailAccess {
            shares: vec![
                share(Some("Orders"), ShareRights::Read),
                share(Some("INBOX"), ShareRights::Write),
            ],
            ..Default::default()
        };
        let whole = MailAccess {
            shares: vec![share(None, ShareRights::Write)],
            ..Default::default()
        };
        let shared = SharedFolders::of(
            "ann@a.test",
            [("omar@a.test", &some), ("sales@a.test", &whole)],
        );
        for (folder, read, write) in [
            ("INBOX", true, true),
            ("Shared.mine", true, true),
            ("Shared.omar", true, true),
            ("Shared.omar.Orders", true, false),
            ("Shared.omar.Orders.2026", true, false),
            ("Shared.omar.Orders2", false, false),
            ("Shared.omar.Private", false, false),
            ("Shared.sales.Private", true, true),
        ] {
            assert_eq!(shared.readable(folder).is_ok(), read, "{folder}");
            assert_eq!(shared.writable(folder).is_ok(), write, "{folder}");
        }
        assert_eq!(shared.owner("Shared.omar.Orders"), Some("omar@a.test"));
        assert_eq!(shared.owner("Shared.mine"), None);
        assert_eq!(
            shared.roots(),
            ["Shared.omar.Orders", "Shared.omar", "Shared.sales"]
        );
    }

    #[test]
    fn doveadm_commands_carry_each_value_as_one_argument() {
        assert_eq!(
            doveadm_argv(
                "a@x.test",
                Some("json"),
                &["fetch"],
                &["uid flags", "mailbox", "Work", "uid", "1:3,7"]
            ),
            [
                "/usr/bin/doveadm",
                "-f",
                "json",
                "fetch",
                "-u",
                "a@x.test",
                "uid flags",
                "mailbox",
                "Work",
                "uid",
                "1:3,7"
            ]
        );
        assert_eq!(
            doveadm_argv(
                "a@x.test",
                None,
                &["move"],
                &["Trash", "mailbox", "INBOX", "uid", "4"]
            ),
            [
                "/usr/bin/doveadm",
                "move",
                "-u",
                "a@x.test",
                "Trash",
                "mailbox",
                "INBOX",
                "uid",
                "4"
            ]
        );
        assert_eq!(uid_set(&[7, 1, 2, 3, 3, 9, 10]), "1:3,7,9:10");
        assert_eq!(
            sendmail_argv("a@x.test", &["b@y.test".into()]),
            [
                "/usr/sbin/sendmail",
                "-i",
                "-f",
                "a@x.test",
                "--",
                "b@y.test"
            ]
        );
        assert_eq!(
            criteria_query(Some(30), Some(2), true),
            ["savedbefore", "30d", "larger", "2097152", "seen"]
        );
    }

    #[test]
    fn summaries_and_details_read_the_message_identity_and_text() {
        let row: Map<String, Value> = serde_json::from_value(json!({
            "uid": "42",
            "flags": "\\Flagged",
            "date.received.unixtime": "1765843200",
            "size.virtual": "321",
            "hdr": "From: Ann <Ann@Example.test>\r\nTo: b@x.test, c@x.test\r\nSubject: =?UTF-8?B?2YXYsdit2KjYpw==?=\r\n\r\n",
        }))
        .unwrap();
        let s = summary(&row, 7).unwrap();
        assert_eq!(s["uid"], 42);
        assert_eq!(s["uidValidity"], 7);
        assert_eq!(s["uidValidityObserved"], true);
        assert_eq!(s["from"], "ann@example.test");
        assert_eq!(s["fromName"], "Ann");
        assert_eq!(s["to"], "b@x.test, c@x.test");
        assert_eq!(s["subject"], "مرحبا");
        assert_eq!(s["unread"], true);
        assert_eq!(s["flagged"], true);
        assert_eq!(s["receivedAt"], "2025-12-16T00:00:00.000Z");

        let raw = "From: a@x.test\r\nTo: b@x.test\r\nSubject: Hi\r\nContent-Type: text/html\r\n\r\n<p>Hello <b>there</b></p><img src=\"https://t.example/p.png\" alt=\"logo\">";
        let d = detail(&row, raw.as_bytes(), 7, true);
        assert!(d["body"].as_str().unwrap().contains("Hello there"));
        assert_eq!(d["hasRemoteImages"], true);
        assert_eq!(d["remoteImages"][0]["src"], "https://t.example/p.png");
        assert_eq!(d["remoteImages"][0]["alt"], "logo");
        let hidden = detail(&row, raw.as_bytes(), 7, false);
        assert!(hidden.get("remoteImages").is_none());
    }

    #[test]
    fn a_message_in_an_old_arabic_encoding_is_read_and_its_files_come_whole() {
        let mut raw = b"From: a@x.test\nContent-Type: multipart/mixed; boundary=b\n\n--b\nContent-Type: text/plain; charset=windows-1256\nContent-Transfer-Encoding: 8bit\n\n".to_vec();
        raw.extend([0xe3, 0xd1, 0xcd, 0xc8, 0xc7]);
        raw.extend(b"\n--b\nContent-Type: application/pdf\nContent-Disposition: attachment; filename*=UTF-8''%D9%85%D9%84%D9%81.pdf\nContent-Transfer-Encoding: base64\n\nAAEC/v8=\n--b\nContent-Type: text/plain\nContent-Disposition: attachment\nContent-Transfer-Encoding: 8bit\n\n");
        raw.extend([0xe3, 0x0a, 0xff]);
        raw.extend(b"\n--b--\n");
        let said = [b"text=".as_slice(), &raw, b"\n"].concat();
        assert_eq!(flow_text(&said), Some(raw.as_slice()));
        assert_eq!(flow_text(b""), None);

        let view = detail(json!({"uid":4}).as_object().unwrap(), &raw, 9, false);
        assert_eq!(view["body"].as_str().unwrap().trim(), "مرحبا");
        let files = attachment_list(&raw, "عمل/A&B", 4, 9);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["filename"], "ملف.pdf");
        assert_eq!(files[0]["contentType"], "application/pdf");
        assert_eq!(files[0]["sizeBytes"], 5);
        assert_eq!(
            files[0]["downloadPath"],
            "/api/webmail/attachment-download/4-9-0?folder=%D8%B9%D9%85%D9%84%2FA%26B"
        );
        assert_eq!(files[1]["filename"], "attachment");
        let message = MessageParser::new().parse(&raw).unwrap();
        let held: Vec<_> = message
            .attachments()
            .map(|p| p.decoded().into_owned())
            .collect();
        assert_eq!(held, [vec![0, 1, 2, 0xfe, 0xff], vec![0xe3, 0x0a, 0xff]]);
    }

    #[test]
    fn read_receipts_are_opt_in_and_tied_to_the_authenticated_sender() {
        let mut body =
            json!({"to":"b@y.test", "cc":"c@y.test", "bcc":"hidden@z.test", "text":"Hello"});
        let id = "0123456789abcdef0123456789abcdef@x.test";
        let emit = |body: &Value| {
            let out = outgoing(body, true).unwrap();
            String::from_utf8(build(&out, "Ann", "a@x.test", Some("replies@y.test"), id).unwrap())
                .unwrap()
        };
        assert!(!emit(&body).contains("Disposition-Notification-To"));
        body["requestReadReceipt"] = json!(false);
        assert!(!emit(&body).contains("Disposition-Notification-To"));
        body["requestReadReceipt"] = json!(true);
        let raw = emit(&body);
        let fields: Vec<_> = raw
            .lines()
            .filter(|l| l.starts_with("Disposition-Notification-To:"))
            .collect();
        assert_eq!(fields.len(), 1);
        assert!(fields[0].contains("a@x.test"));
        assert!(!fields[0].contains("replies@y.test"));
        assert!(!raw.contains("hidden@z.test"));
        let row = json!({"uid":2,"hdr":raw});
        assert_eq!(
            summary(row.as_object().unwrap(), 1).unwrap()["readReceiptRequested"],
            true
        );
        assert_eq!(
            detail(row.as_object().unwrap(), raw.as_bytes(), 1, false)["readReceiptRequested"],
            true
        );
        assert!(matches_sent(&raw, "a@x.test", "b@y.test", id));
        assert!(!matches_sent(
            &raw.replace(fields[0], "Disposition-Notification-To: <other@x.test>"),
            "a@x.test",
            "b@y.test",
            id
        ));
        assert!(matches_sent(&raw, "a@x.test", "c@y.test", id));
        assert!(!matches_sent(&raw, "a@x.test", "hidden@z.test", id));
        assert!(!matches_sent(&raw, "d@x.test", "b@y.test", id));
        assert!(!matches_sent(
            &raw,
            "a@x.test",
            "b@y.test",
            "different@x.test"
        ));
        assert!(!matches_sent(
            &raw.replace("Disposition-Notification-To:", "X-Other:"),
            "a@x.test",
            "b@y.test",
            id
        ));
        for invalid in [json!("other@x.test"), json!(1), json!(null)] {
            body["requestReadReceipt"] = invalid;
            assert!(outgoing(&body, true).is_err());
            assert!(outgoing(&body, false).is_err());
        }
    }

    #[test]
    fn inbox_checks_only_a_bounded_batch_of_small_unread_reports() {
        let headers = "Content-Type: multipart/report; report-type=disposition-notification; boundary=report\r\n";
        let raw = format!(
            "{headers}\r\n--report\r\nContent-Type: text/plain\r\n\r\nNotice\r\n--report\r\nContent-Type: message/disposition-notification\r\n\r\nFinal-Recipient: rfc822; b@y.test\r\nOriginal-Message-ID: <a@x.test>\r\nDisposition: manual-action/MDN-sent-manually; displayed\r\n--report--\r\n"
        );
        let mut list: Vec<_> = (1..=8)
            .map(|uid| {
                let row = json!({"uid":uid,"hdr":headers,"size.virtual":raw.len()});
                summary(row.as_object().unwrap(), 5).unwrap()
            })
            .collect();
        list[0]["unread"] = json!(false);
        list[1]["sizeBytes"] = json!(65537);
        list[2]["receiptCandidate"] = json!(false);
        assert_eq!(receipt_candidates(&list), [4, 5, 6, 7]);
        let rows = [
            json!({"uid":4,"text":raw}),
            json!({"uid":5,"text":"Subject: displayed\r\n\r\nfake"}),
        ]
        .map(|r| r.as_object().unwrap().clone());
        attach_receipts(&mut list, &rows);
        assert_eq!(list[3]["readReceipt"]["recipient"], "b@y.test");
        assert!(list[4].get("readReceipt").is_none());
        let view = detail(&rows[0], raw.as_bytes(), 5, false);
        assert_eq!(view["receiptCandidate"], true);
        assert_eq!(view["readReceipt"]["originalMessageId"], "a@x.test");
        assert!(view["readReceipt"].get("matchesSent").is_none());
    }

    #[test]
    fn built_messages_keep_bcc_out_of_the_headers() {
        let out = outgoing(
            &json!({
                "to": "b@y.test", "cc": "", "bcc": "hidden@z.test", "subject": "Hi",
                "text": "Body", "html": "<p onclick=\"x()\">Hi<script>bad()</script></p>",
                "attachments": [{ "filename": "a.txt", "contentType": "text/plain", "contentBase64": "aGVsbG8=" }],
            }),
            true,
        )
        .unwrap();
        assert_eq!(out.bcc, ["hidden@z.test"]);
        let raw =
            String::from_utf8(build(&out, "Ann", "a@x.test", None, "id1@x.test").unwrap()).unwrap();
        assert!(!raw.to_ascii_lowercase().contains("hidden@z.test"));
        assert!(!raw.contains("\r\nBcc:"));
        assert!(raw.contains("Message-ID: <id1@x.test>"));
        assert!(!raw.contains("script"));
        assert!(!raw.contains("onclick"));
        assert!(raw.contains("a.txt"));
        assert!(outgoing(&json!({ "to": "-oQ/tmp@x.test" }), true).is_err());
        assert!(
            outgoing(
                &json!({ "to": "b@y.test", "subject": "Hi\r\nBcc: x@evil.test" }),
                true
            )
            .is_err()
        );
        assert!(outgoing(&json!({ "to": "" }), true).is_err());
    }

    #[test]
    fn replies_quote_the_message_and_leave_the_mailbox_out() {
        let message = json!({
            "from": "ann@x.test", "to": "me@x.test, bob@x.test", "cc": "carl@x.test",
            "subject": "Plan", "body": "line one\nline two", "receivedAt": "2026-12-16T10:00:00.000Z",
        });
        let all = compose_from(&message, "reply-all", "me@x.test", None);
        assert_eq!(all["to"], "ann@x.test, bob@x.test");
        assert_eq!(all["cc"], "carl@x.test");
        assert_eq!(all["subject"], "Re: Plan");
        assert!(all["body"].as_str().unwrap().contains("> line two"));
        let fwd = compose_from(&message, "forward", "me@x.test", None);
        assert_eq!(fwd["to"], "");
        assert_eq!(fwd["subject"], "Fwd: Plan");
        let reply = compose_from(&message, "reply", "me@x.test", Some("list@x.test"));
        assert_eq!(reply["to"], "list@x.test");
    }

    #[test]
    fn quota_rows_read_storage_in_kibibytes() {
        let rows: Vec<Map<String, Value>> = serde_json::from_value(json!([
            { "root": "User quota", "type": "STORAGE", "value": "2048", "limit": "10240", "percent": "20" },
            { "root": "User quota", "type": "MESSAGE", "value": "12", "limit": "-", "percent": "0" },
        ]))
        .unwrap();
        let q = quota_view(&rows);
        assert_eq!(q["state"], "read");
        assert_eq!(q["usedBytes"], 2048 * 1024);
        assert_eq!(q["limitBytes"], 10240 * 1024);
        assert_eq!(q["messages"]["used"], 12);
        assert_eq!(q["messages"]["limit"], Value::Null);
        assert_eq!(quota_view(&[])["state"], "no-storage-limit");
    }

    #[test]
    fn a_quota_usage_dovecot_did_not_report_is_not_read_as_zero() {
        let rows: Vec<Map<String, Value>> = serde_json::from_value(json!([
            { "root": "User quota", "type": "STORAGE", "value": "-", "limit": "10240" },
        ]))
        .unwrap();
        assert_eq!(quota_view(&rows), json!({ "state": "unavailable" }));
        let rows: Vec<Map<String, Value>> = serde_json::from_value(json!([
            { "root": "User quota", "type": "STORAGE", "value": "2048", "limit": "-" },
            { "root": "User quota", "type": "MESSAGE", "value": "", "limit": "-" },
        ]))
        .unwrap();
        let q = quota_view(&rows);
        assert_eq!(q["usedBytes"], 2048 * 1024);
        assert_eq!(q["messages"], Value::Null);
        let nameless: Vec<Map<String, Value>> =
            serde_json::from_value(json!([{ "value": "1" }])).unwrap();
        assert_eq!(quota_view(&nameless)["state"], "not-advertised");
    }

    #[test]
    fn remote_images_only_admits_public_https_without_credentials() {
        let html = r#"
            <img src="https://cdn.example.com/pic.png?a=1&amp;b=2" alt="ok">
            <img src="http://cdn.example.com/insecure.png" alt="http">
            <img src="https://127.0.0.1:2083/api/auth/me" alt="loopback">
            <img src="https://panel.example.com:2096/api/webmail/inbox/1" alt="panel-port">
            <img src="https://panel.example.com:2087/api/server/health" alt="whm-port">
            <img data-src="https://tracker.example.com/pixel.png" src="cid:inline" alt="datasrc">
            <img src="https://10.0.0.5/internal.png" alt="private">
            <img src="https://localhost/secret.png" alt="localhost">
            <img src="https://user:pass@cdn.example.com/cred.png" alt="cred">
            <img src="https://[::1]/v6loop.png" alt="v6loop">
        "#;
        let imgs = remote_images(html);
        assert_eq!(imgs.len(), 1, "{imgs:?}");
        assert_eq!(imgs[0]["src"], "https://cdn.example.com/pic.png?a=1&b=2");
        assert_eq!(imgs[0]["alt"], "ok");

        let huge = format!("path/to\\{}.pdf", "م".repeat(3000));
        let raw = format!(
            "From: a@x.test\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"{huge}\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAEC\r\n"
        );
        let list = attachment_list(raw.as_bytes(), "INBOX", 1, 1);
        let fname = list[0]["filename"].as_str().unwrap();
        assert!(fname.len() <= 255, "len={}", fname.len());
        assert!(fname.ends_with(".pdf"), "{fname}");
        assert!(!fname.contains('/') && !fname.contains('\\'), "{fname}");
        assert!(crate::share_links::attachment(fname).len() <= 1024);
    }
}
