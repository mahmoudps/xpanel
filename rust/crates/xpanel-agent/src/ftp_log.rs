//! What the FTP server did, read from its journal: the account's monthly transfer report and the
//! last day of activity for xWHM. Pure-FTPd writes the same messages on every supported system,
//! and the journal keeps its rotated files, so one reader serves both. Only records that journald
//! itself ties to the FTP daemon count: SYSLOG_IDENTIFIER is text any local user can set.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use xpanel_core::{ErrorCode, Result};

use crate::compiler::outside_ftp_view;
use crate::error::xpanel_err;
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::ports::now_iso_millis_utc;

const JOURNALCTL: &str = "/usr/bin/journalctl";
const DAEMON: &str = "/usr/sbin/pure-ftpd";
const UNIT: &str = "pure-ftpd.service";
/// Records of one read, newest kept; a longer window is reported as partial.
const MAX_LINES: usize = 20_000;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// All journal reads of one request; the API waits 30 s.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(24);
/// A month is read a week at a time.
const CHUNK: Duration = Duration::days(7);
const MAX_EVENTS: usize = 1000;
pub const KINDS: [&str; 8] = [
    "connect",
    "login",
    "login-failed",
    "upload",
    "download",
    "delete",
    "logout",
    "timeout",
];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("reviewed pattern")
}

/// pure-ftpd logfile(): "(account@client) [LEVEL] text"; the account is "?" before sign-in.
static ENVELOPE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^\(([^\s()]{1,254})@([0-9A-Za-z.:%_-]{1,253})\) \[(INFO|NOTICE|WARNING)\] (.*)$")
});
static LOGIN: LazyLock<Regex> = LazyLock::new(|| re(r"^([^\s()\[\]]{1,254}) is now logged in$"));
static FAILED: LazyLock<Regex> =
    LazyLock::new(|| re(r"^Authentication failed for user \[(.{0,256})\]$"));
static TRANSFER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(/.*) (uploaded|downloaded)  \(([0-9]{1,15}) bytes, [0-9]+\.[0-9]{2}KB/sec\)$")
});
static DELETED: LazyLock<Regex> = LazyLock::new(|| re(r"^Deleted (/.*)$"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub at: String,
    pub kind: &'static str,
    pub client: String,
    pub user: Option<String>,
    pub path: Option<String>,
    pub bytes: Option<u64>,
}

fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The message as text; journald gives one that is not plain UTF-8 as a list of bytes.
fn message(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(bytes) => {
            let bytes: Option<Vec<u8>> = bytes
                .iter()
                .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
                .collect();
            bytes.map(|b| String::from_utf8_lossy(&b).into_owned())
        }
        _ => None,
    }
}

/// The time and text of one journal record the FTP daemon wrote.
fn record(line: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["_EXE"].as_str() != Some(DAEMON) || v["_SYSTEMD_UNIT"].as_str() != Some(UNIT) {
        return None;
    }
    let micros: i128 = v["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(micros / 1000 * 1_000_000).ok()?;
    Some((
        crate::server_health::iso_millis(at),
        message(&v["MESSAGE"])?,
    ))
}

/// The activity one daemon message describes, or `None` for its other messages.
fn event(at: String, text: &str) -> Option<Event> {
    let c = ENVELOPE.captures(text)?;
    let (level, body) = (&c[3], &c[4]);
    let session = (&c[1] != "?").then(|| c[1].to_owned());
    let mut e = Event {
        at,
        kind: "",
        client: c[2].to_ascii_lowercase(),
        user: session,
        path: None,
        bytes: None,
    };
    if level == "NOTICE" {
        if let Some(t) = TRANSFER.captures(body) {
            e.kind = if &t[2] == "uploaded" {
                "upload"
            } else {
                "download"
            };
            e.path = Some(clip(&outside_ftp_view(&t[1]), 1024));
            e.bytes = t[3].parse().ok();
        } else {
            let deleted = DELETED.captures(body)?;
            e.kind = "delete";
            e.path = Some(clip(&outside_ftp_view(&deleted[1]), 1024));
        }
        return Some(e);
    }
    if level == "WARNING" {
        e.kind = "login-failed";
        e.user = Some(clip(&FAILED.captures(body)?[1], 254));
        return Some(e);
    }
    e.kind = if body.starts_with("New connection from ") {
        "connect"
    } else if let Some(login) = LOGIN.captures(body) {
        e.user = Some(login[1].to_owned());
        "login"
    } else if body == "Logout." {
        "logout"
    } else if body.starts_with("Timeout") {
        "timeout"
    } else {
        return None;
    };
    Some(e)
}

/// systemd.time(7): "YYYY-MM-DD HH:MM:SS UTC" is an absolute time.
fn journal_time(at: OffsetDateTime) -> String {
    let iso = crate::server_health::iso_millis(at);
    format!("{} {} UTC", &iso[..10], &iso[11..19])
}

fn argv(since: OffsetDateTime, until: OffsetDateTime) -> Vec<String> {
    let mut argv: Vec<String> = [
        JOURNALCTL,
        "--system",
        "--no-pager",
        "--quiet",
        "-o",
        "json",
        "--output-fields=MESSAGE,_EXE,_SYSTEMD_UNIT",
    ]
    .map(str::to_owned)
    .into();
    argv.extend([
        "--since".to_owned(),
        journal_time(since),
        "--until".to_owned(),
        journal_time(until),
        "--reverse".to_owned(),
        "-n".to_owned(),
        MAX_LINES.to_string(),
        "-t".to_owned(),
        "pure-ftpd".to_owned(),
    ]);
    argv
}

/// The newest journal record of any service before `at`: whether the journal reaches back to it.
fn reach_argv(at: OffsetDateTime) -> Vec<String> {
    let mut argv: Vec<String> = [
        JOURNALCTL,
        "--system",
        "--no-pager",
        "--quiet",
        "-o",
        "json",
        "--output-fields=_EXE",
        "-n",
        "1",
        "--until",
    ]
    .map(str::to_owned)
    .into();
    argv.push(journal_time(at));
    argv
}

async fn run(argv: &[String], deadline: Instant) -> Option<CommandResult> {
    let left = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    if left == 0 {
        return None;
    }
    LinuxHostExecutor::with_limits(left, MAX_OUTPUT_BYTES + 1)
        .run_command(argv)
        .await
        .ok()
}

/// The daemon's records in the window and whether older ones were left out; `None` when the
/// journal cannot be read before `deadline`.
async fn read(
    since: OffsetDateTime,
    until: OffsetDateTime,
    deadline: Instant,
) -> Option<(Vec<(String, String)>, bool)> {
    let out = run(&argv(since, until), deadline).await?;
    if !out.ok || out.stdout.len() > MAX_OUTPUT_BYTES {
        return None;
    }
    let log = crate::journal::oldest_first(&out.stdout);
    let limited = log.lines().count() >= MAX_LINES;
    Some((log.lines().filter_map(record).collect(), limited))
}

fn events(records: Vec<(String, String)>) -> impl Iterator<Item = Event> {
    records
        .into_iter()
        .filter_map(|(at, text)| event(at, &text))
}

#[derive(Default, Clone, Copy)]
struct Sum {
    downloads: u64,
    uploads: u64,
    bytes: u64,
}

impl Sum {
    fn add(&mut self, e: &Event) {
        *(if e.kind == "upload" {
            &mut self.uploads
        } else {
            &mut self.downloads
        }) += 1;
        self.bytes = self.bytes.saturating_add(e.bytes.unwrap_or(0));
    }

    fn value(&self) -> Value {
        json!({ "transfers": self.uploads + self.downloads, "downloads": self.downloads,
                "uploads": self.uploads, "bytes": self.bytes })
    }
}

#[derive(Default)]
struct Month {
    total: Sum,
    days: BTreeMap<String, Sum>,
    users: HashMap<String, Sum>,
}

impl Month {
    /// Counts a transfer of one of the account's own logins; every other session is ignored.
    fn add(&mut self, e: &Event, logins: &BTreeSet<String>) {
        let Some(user) = e.user.as_ref().map(|u| u.to_ascii_lowercase()) else {
            return;
        };
        if !matches!(e.kind, "upload" | "download") || !logins.contains(&user) {
            return;
        }
        self.total.add(e);
        self.days.entry(e.at[..10].to_owned()).or_default().add(e);
        self.users.entry(user).or_default().add(e);
    }

    fn view(self, state: &str, month: &str) -> Value {
        let mut users: Vec<(String, Sum)> = self.users.into_iter().collect();
        users.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then_with(|| a.0.cmp(&b.0)));
        let row = |key: &str, name: String, sum: &Sum| {
            let mut row = sum.value();
            row[key] = json!(name);
            row
        };
        json!({
            "state": state,
            "month": month,
            "observedAt": now_iso_millis_utc(),
            "totals": self.total.value(),
            "days": self.days.into_iter().map(|(d, s)| row("day", d, &s)).collect::<Vec<_>>(),
            "users": users.into_iter().map(|(u, s)| row("user", u, &s)).collect::<Vec<_>>(),
        })
    }
}

/// The first instant of `month` and of the month after it, for a month not after `now`.
fn month_bounds(month: &str, now: OffsetDateTime) -> Result<(OffsetDateTime, OffsetDateTime)> {
    let start = OffsetDateTime::parse(&format!("{month}-01T00:00:00Z"), &Rfc3339)
        .ok()
        .filter(|start| month.len() == 7 && *start <= now)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "month must be this month or an earlier one, as YYYY-MM",
            )
        })?;
    let next = (start + Duration::days(31))
        .replace_day(1)
        .map_err(|_| xpanel_err(ErrorCode::Validation, "month is out of range"))?;
    Ok((start, next.min(now)))
}

/// The transfers of the account's own logins in one month. `partial` when the journal starts
/// after the month (or the account) did, or a week holds more records than one read returns.
pub async fn monthly_report(
    logins: &BTreeSet<String>,
    created_at: &str,
    month: Option<&str>,
) -> Result<Value> {
    let now = OffsetDateTime::now_utc();
    let this_month = crate::server_health::iso_millis(now)[..7].to_owned();
    let month = month.unwrap_or(&this_month);
    let (start, end) = month_bounds(month, now)?;
    let mut sums = Month::default();
    let (mut whole, mut any) = (true, false);
    let deadline = Instant::now() + BUDGET;
    let mut from = start;
    while from < end {
        let until = (from + CHUNK).min(end);
        match read(from, until, deadline).await {
            Some((records, limited)) => {
                any = true;
                whole &= !limited;
                events(records).for_each(|e| sums.add(&e, logins));
            }
            None => whole = false,
        }
        from = until;
    }
    if !any {
        return Ok(Month::default().view("unavailable", month));
    }
    let needed = OffsetDateTime::parse(created_at, &Rfc3339).map_or(start, |c| c.max(start));
    if whole {
        whole = run(&reach_argv(needed), deadline)
            .await
            .is_some_and(|r| r.ok && !r.stdout.trim().is_empty());
    }
    Ok(sums.view(if whole { "read" } else { "partial" }, month))
}

/// Pure-FTPd activity of the last 24 hours, newest first, for the server administrator.
pub async fn activity(kind: Option<&str>) -> Result<Value> {
    if kind.is_some_and(|k| !KINDS.contains(&k)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "unsupported FTP event kind",
        ));
    }
    let now = OffsetDateTime::now_utc();
    let Some((records, limited)) =
        read(now - Duration::days(1), now, Instant::now() + BUDGET).await
    else {
        return Ok(json!({
            "scope": "server", "state": "unavailable", "reason": "journal_unavailable",
            "observedAt": now_iso_millis_utc(), "events": [], "summary": {},
        }));
    };
    Ok(activity_view(events(records).collect(), limited, kind))
}

fn activity_view(events: Vec<Event>, limited: bool, kind: Option<&str>) -> Value {
    let count = |k: &str| events.iter().filter(|e| e.kind == k).count();
    let summary = json!({
        "events": events.len(), "logins": count("login"), "failedLogins": count("login-failed"),
        "uploads": count("upload"), "downloads": count("download"),
        "bytesTransferred": events.iter().filter_map(|e| e.bytes).sum::<u64>(),
    });
    let matched: Vec<&Event> = events
        .iter()
        .rev()
        .filter(|e| kind.is_none_or(|k| e.kind == k))
        .collect();
    json!({
        "scope": "server", "state": "read", "observedAt": now_iso_millis_utc(),
        "lineLimitReached": limited, "matched": matched.len(),
        "omittedEvents": matched.len().saturating_sub(MAX_EVENTS), "summary": summary,
        "events": matched.iter().take(MAX_EVENTS).map(|e| json!({
            "at": e.at, "kind": e.kind, "client": e.client, "user": e.user, "path": e.path,
            "bytes": e.bytes,
        })).collect::<Vec<_>>(),
    })
}

/// The daemon's own lines of the last 24 hours, as text.
pub async fn raw() -> Result<String> {
    let now = OffsetDateTime::now_utc();
    let (records, _) = read(now - Duration::days(1), now, Instant::now() + BUDGET)
        .await
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the FTP server's journal could not be read",
            )
        })?;
    Ok(records
        .iter()
        .map(|(at, text)| format!("{at} {text}\n"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(micros: u64, exe: &str, message: Value) -> String {
        json!({
            "__REALTIME_TIMESTAMP": micros.to_string(), "MESSAGE": message, "_EXE": exe,
            "_SYSTEMD_UNIT": UNIT,
        })
        .to_string()
    }

    fn at(text: &str) -> Option<Event> {
        event("2026-12-18T10:00:00.000Z".into(), text)
    }

    #[test]
    fn daemon_messages_become_events() {
        let e = at(
            "(shop@203.0.113.7) [NOTICE] /home/shop//a (1).zip uploaded  (2048 bytes, 99.50KB/sec)",
        )
        .unwrap();
        assert_eq!((e.kind, e.bytes), ("upload", Some(2048)));
        assert_eq!(e.user.as_deref(), Some("shop"));
        assert_eq!(e.path.as_deref(), Some("/home/shop//a (1).zip"));
        // A login of one folder works in a view of the home; the activity names the home.
        for (seen, path) in [
            ("/run/xpanelftp/rw/home/shop/up//a", "/home/shop/up//a"),
            (
                "/run/xpanelftp/ro/srv+my-sites/shop/b",
                "/srv/my-sites/shop/b",
            ),
        ] {
            let e = at(&format!("(shop@h) [NOTICE] Deleted {seen}")).unwrap();
            assert_eq!(e.path.as_deref(), Some(path));
        }
        let kind = |t: &str| at(t).map(|e| (e.kind, e.user.unwrap_or_default()));
        assert_eq!(
            kind("(?@2001:db8::1) [INFO] New connection from 2001:db8::1"),
            Some(("connect", String::new()))
        );
        assert_eq!(
            kind("(?@203.0.113.7) [WARNING] Authentication failed for user [root]"),
            Some(("login-failed", "root".into()))
        );
        assert_eq!(
            kind("(?@203.0.113.7) [INFO] shop is now logged in"),
            Some(("login", "shop".into()))
        );
        assert_eq!(
            kind("(shop@203.0.113.7) [INFO] Logout."),
            Some(("logout", "shop".into()))
        );
        assert_eq!(kind("(shop@203.0.113.7) [NOTICE] Can't open it"), None);
        // A file name cannot pass for another transfer: the size is the one at the end.
        let e = at("(shop@h) [NOTICE] /x uploaded  (9 bytes, 1.00KB/sec) downloaded  (1 bytes, 1.00KB/sec)")
            .unwrap();
        assert_eq!((e.kind, e.bytes), ("download", Some(1)));
    }

    #[test]
    fn only_records_of_the_daemon_are_read() {
        let text = json!("(shop@h) [INFO] Logout.");
        let (time, _) = record(&line(1_797_588_000_000_000, DAEMON, text.clone())).unwrap();
        assert_eq!(time, "2026-12-18T10:00:00.000Z");
        assert_eq!(record(&line(1, "/usr/bin/logger", text)), None);
        let bytes = json!(
            "(shop@h) caf\u{e9}"
                .chars()
                .map(|c| c as u32)
                .collect::<Vec<_>>()
        );
        let (_, text) = record(&line(1, DAEMON, bytes)).unwrap();
        assert_eq!(text, "(shop@h) caf\u{fffd}");
    }

    #[test]
    fn the_month_counts_only_the_accounts_logins() {
        let logins: BTreeSet<String> = ["alice", "web@alice.test"].map(str::to_owned).into();
        let transfer = |at: &str, user: &str, kind, bytes| Event {
            at: at.into(),
            kind,
            client: "h".into(),
            user: Some(user.into()),
            path: None,
            bytes: Some(bytes),
        };
        let mut m = Month::default();
        for e in [
            transfer("2026-12-01T01:00:00.000Z", "alice", "upload", 10),
            transfer("2026-12-01T02:00:00.000Z", "Web@alice.test", "download", 50),
            transfer("2026-12-02T02:00:00.000Z", "bob", "upload", 999),
            transfer("2026-12-02T02:00:00.000Z", "alice", "login", 0),
        ] {
            m.add(&e, &logins);
        }
        let v = m.view("read", "2026-12");
        assert_eq!(
            v["totals"],
            json!({ "transfers": 2, "downloads": 1, "uploads": 1, "bytes": 60 })
        );
        assert_eq!(v["days"].as_array().unwrap().len(), 1);
        assert_eq!(v["days"][0]["day"], "2026-12-01");
        assert_eq!(v["users"][0]["user"], "web@alice.test");
    }

    #[test]
    fn a_month_ends_at_the_next_one_or_now() {
        let now = OffsetDateTime::parse("2026-12-20T08:00:00Z", &Rfc3339).unwrap();
        let (start, end) = month_bounds("2026-11", now).unwrap();
        assert_eq!(journal_time(start), "2026-11-01 00:00:00 UTC");
        assert_eq!(journal_time(end), "2026-12-01 00:00:00 UTC");
        assert_eq!(month_bounds("2026-12", now).unwrap().1, now);
        for bad in ["2027-01", "2026-13", "2026-1", "", "2026-12-01"] {
            assert!(month_bounds(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn activity_counts_everything_and_lists_the_kind_asked_for() {
        let of = |kind, bytes| Event {
            at: String::new(),
            kind,
            client: "h".into(),
            user: None,
            path: None,
            bytes,
        };
        let v = activity_view(
            vec![
                of("login", None),
                of("upload", Some(7)),
                of("login-failed", None),
            ],
            false,
            Some("upload"),
        );
        assert_eq!(v["summary"]["events"], 3);
        assert_eq!(v["summary"]["failedLogins"], 1);
        assert_eq!(v["summary"]["bytesTransferred"], 7);
        assert_eq!(v["events"].as_array().unwrap().len(), 1);
    }
}
