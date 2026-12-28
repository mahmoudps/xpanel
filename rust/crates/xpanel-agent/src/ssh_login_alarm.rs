//! SSH login alarm: while the server's `loginAlarm` switch is on, each Accepted sign-in in the SSH
//! daemon's journal is an `ssh-login` alert event. The journal cursor of the last read entry is
//! saved server state, so a sign-in is read once, and turning the switch on starts at the present
//! instead of replaying history.

use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use crate::error::xpanel_err;
use crate::journal::{End, Journal, RUN_TIME};
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};

/// Extended state: the journal cursor of the last read entry. The switch lives in server.json.
pub const SSH_ALARM_FILE: &str = "security/ssh-login-alarm.json";
/// The most sign-ins of one read; the next one goes on behind them.
const MAX_LOGINS: usize = 2000;
const SSHD_EXES: [&str; 4] = [
    "/usr/sbin/sshd",
    "/usr/sbin/sshd-session",
    "/usr/lib/openssh/sshd-session",
    "/usr/libexec/openssh/sshd-session",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshLogin {
    /// The journal cursor of the entry, which names its notice.
    pub id: String,
    pub at: String,
    pub address: String,
    pub port: u16,
    pub username: String,
    pub method: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LoginRead {
    /// The cursor of the last entry read, trusted or not; `None` when nothing was read.
    pub cursor: Option<String>,
    pub items: Vec<SshLogin>,
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

/// journalctl(1) cursor: serial, sequence, boot, monotonic, realtime and hash fields, in hex.
pub fn is_journal_cursor(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    regex(
        &RE,
        "^s=[0-9a-f]{32};i=[0-9a-f]{1,16};b=[0-9a-f]{32};m=[0-9a-f]{1,16};t=[0-9a-f]{1,16};x=[0-9a-f]{1,16}$",
    )
    .is_match(value)
}

/// The last entry only with no cursor, so a new alarm starts at the present.
fn logins_args(unit: &str, cursor: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--unit",
        unit,
        "--no-pager",
        "--output=json",
        "--output-fields=MESSAGE,_SYSTEMD_UNIT,_UID,_COMM,_EXE",
    ]
    .map(str::to_owned)
    .to_vec();
    match cursor {
        None => args.push("--lines=1".to_owned()),
        Some(c) => args.extend(["--after-cursor".to_owned(), c.to_owned()]),
    }
    args
}

/// Only the root sshd of this unit can write these fields; a user's own logger cannot.
fn trusted(entry: &Value, unit: &str) -> bool {
    entry["_UID"] == "0"
        && entry["_SYSTEMD_UNIT"] == unit
        && matches!(entry["_COMM"].as_str(), Some("sshd" | "sshd-session"))
        && entry["_EXE"]
            .as_str()
            .is_some_and(|e| SSHD_EXES.contains(&e))
}

fn unsafe_char(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

impl LoginRead {
    /// One journal entry: its cursor, and the sign-in it tells of.
    fn line(&mut self, line: &str, unit: &str) {
        static ACCEPTED: OnceLock<Regex> = OnceLock::new();
        let accepted = regex(
            &ACCEPTED,
            r"^Accepted ([a-zA-Z0-9@/_-]{1,64}) for (\S{1,64}) from ([0-9a-fA-F:.]+) port ([0-9]{1,5})(?: ssh2)?(?:: .*)?$",
        );
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(cursor) = entry["__CURSOR"].as_str().filter(|c| is_journal_cursor(c)) else {
            return;
        };
        self.cursor = Some(cursor.to_owned());
        let (Some(message), Some(micros)) = (
            entry["MESSAGE"].as_str(),
            entry["__REALTIME_TIMESTAMP"].as_str(),
        ) else {
            return;
        };
        if !trusted(&entry, unit)
            || message.chars().count() > 2048
            || message.chars().any(unsafe_char)
            || !(10..=20).contains(&micros.len())
            || !micros.bytes().all(|b| b.is_ascii_digit())
        {
            return;
        }
        let Some(m) = accepted.captures(message) else {
            return;
        };
        let (Ok(address), Ok(port), Ok(micros)) = (
            m[3].parse::<IpAddr>(),
            m[4].parse::<u16>(),
            micros.parse::<i128>(),
        ) else {
            return;
        };
        let Ok(at) = OffsetDateTime::from_unix_timestamp_nanos(micros / 1000 * 1_000_000) else {
            return;
        };
        self.items.push(SshLogin {
            id: cursor.to_owned(),
            at: iso_millis(at),
            address: address.to_string(),
            port,
            username: m[2].to_owned(),
            method: m[1].to_owned(),
        });
    }
}

/// New sign-ins after the saved cursor and the cursor to save once they are recorded. While the
/// switch is off the cursor is dropped, so turning it on again starts at the present instead of
/// replaying the sign-ins made meanwhile; the first read only finds the cursor. A failed journal
/// read keeps the cursor and fails; one that ends early goes on behind its last entry next time.
async fn read_new_logins(
    server_dir: &Path,
    enabled: bool,
    unit: &str,
    journal: &Journal<'_>,
) -> Result<(Vec<SshLogin>, Option<String>)> {
    let state_path = server_dir.join(SSH_ALARM_FILE);
    if !enabled {
        return match std::fs::remove_file(&state_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(xpanel_err(
                ErrorCode::EngineUnavailable,
                format!("the SSH alarm cursor could not be dropped: {e}"),
            )),
            _ => Ok((vec![], None)),
        };
    }
    let saved: Option<Value> = read_json_if_exists(&state_path).ok().flatten();
    let cursor = saved
        .as_ref()
        .and_then(|v| v["cursor"].as_str())
        .filter(|c| is_journal_cursor(c))
        .map(str::to_owned);
    let deadline = Instant::now() + RUN_TIME;
    let mut read = LoginRead::default();
    let mut take = |line: &str| {
        let more = read.items.len() < MAX_LOGINS && Instant::now() < deadline;
        if more {
            read.line(line, unit);
        }
        more
    };
    let end = journal
        .each(logins_args(unit, cursor.as_deref()), &mut take)
        .await;
    // What was read before a fault is read: the next run goes on behind it.
    if matches!(end, End::Failed(_)) && read.cursor.is_none() {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "the SSH journal could not be read",
        ));
    }
    let logins = if cursor.is_some() { read.items } else { vec![] };
    Ok((
        logins,
        read.cursor.filter(|next| Some(next) != cursor.as_ref()),
    ))
}

pub fn save_cursor(server_dir: &Path, cursor: &str) -> Result<()> {
    atomic_write_json(
        &server_dir.join(SSH_ALARM_FILE),
        &json!({ "cursor": cursor }),
        0o600,
    )
}

/// Whether the SSH page's login alarm is on.
pub fn alarm_on(st: &crate::routes::AgentAppState) -> Result<bool> {
    Ok(st
        .store
        .get_server_settings()?
        .and_then(|s| s.ssh)
        .is_some_and(|ssh| ssh["loginAlarm"] == true))
}

/// Reads the SSH unit's journal on the host.
pub async fn read_host_logins(
    st: &crate::routes::AgentAppState,
    server_dir: &Path,
    enabled: bool,
) -> Result<(Vec<SshLogin>, Option<String>)> {
    let journal = Journal::new(&st.executor);
    read_new_logins(server_dir, enabled, crate::host_ops::ssh_unit(), &journal).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: &str = "ssh.service";

    fn cursor(i: u32) -> String {
        format!(
            "s={};i={i:x};b={};m=1f;t=5f0a1b2c3d4e5;x=abc",
            "a".repeat(32),
            "b".repeat(32)
        )
    }

    fn entry(i: u32, message: &str) -> Value {
        json!({
            "__CURSOR": cursor(i), "__REALTIME_TIMESTAMP": "1797379200123456", "MESSAGE": message,
            "_SYSTEMD_UNIT": UNIT, "_UID": "0", "_COMM": "sshd-session",
            "_EXE": "/usr/lib/openssh/sshd-session",
        })
    }

    fn lines(entries: &[Value]) -> String {
        entries.iter().map(|e| e.to_string() + "\n").collect()
    }

    const LOGIN: &str =
        "Accepted publickey for root from 203.0.113.9 port 51022 ssh2: ED25519 SHA256:abc";

    fn parse(log: &str) -> LoginRead {
        let mut read = LoginRead::default();
        log.lines().for_each(|line| read.line(line, UNIT));
        read
    }

    #[test]
    fn journal_parser_keeps_only_trusted_accepted_logins_and_the_last_cursor() {
        let mut forged = entry(
            2,
            "Accepted password for root from 198.51.100.1 port 1 ssh2",
        );
        forged["_UID"] = json!("1000");
        let mut other_unit = entry(3, LOGIN);
        other_unit["_SYSTEMD_UNIT"] = json!("user@1000.service");
        let mut other_exe = entry(4, LOGIN);
        other_exe["_EXE"] = json!("/home/u/sshd");
        let bad_ip = entry(5, "Accepted password for root from 999.1.1.1 port 22 ssh2");
        let bidi = entry(
            6,
            "Accepted password for ro\u{202e}ot from 203.0.113.1 port 22",
        );
        let failed = entry(7, "Failed password for root from 203.0.113.1 port 22 ssh2");
        let read = parse(&lines(&[
            entry(1, LOGIN),
            forged,
            other_unit,
            other_exe,
            bad_ip,
            bidi,
            failed,
        ]));
        assert_eq!(read.cursor.as_deref(), Some(cursor(7).as_str()));
        assert_eq!(
            read.items,
            [SshLogin {
                id: cursor(1),
                at: "2026-12-16T00:00:00.123Z".to_owned(),
                address: "203.0.113.9".to_owned(),
                port: 51022,
                username: "root".to_owned(),
                method: "publickey".to_owned(),
            }]
        );
        let mut sbin = entry(8, LOGIN);
        sbin["_EXE"] = json!("/usr/sbin/sshd-session");
        assert_eq!(parse(&lines(&[sbin])).items.len(), 1);
    }

    #[test]
    fn only_a_whole_entry_with_a_journal_cursor_is_read() {
        let mut bad = entry(1, LOGIN);
        bad["__CURSOR"] = json!("s=x;i=1");
        assert_eq!(parse(&lines(&[bad])), LoginRead::default());
        assert_eq!(parse("{\"__CURSOR\":\"s="), LoginRead::default());
        assert!(is_journal_cursor(&cursor(1)));
        assert!(!is_journal_cursor(&(cursor(1) + "\n")));
        assert_eq!(logins_args(UNIT, None)[5..], ["--lines=1".to_owned()]);
        assert_eq!(
            logins_args(UNIT, Some(&cursor(1)))[5..],
            ["--after-cursor".to_owned(), cursor(1)]
        );
    }

    async fn read(
        dir: &Path,
        enabled: bool,
        journal: &str,
    ) -> Result<(Vec<SshLogin>, Option<String>)> {
        let executor = crate::executor::LinuxHostExecutor::default();
        let file = dir.join("journal");
        std::fs::write(&file, journal).unwrap();
        read_new_logins(dir, enabled, UNIT, &Journal::of_file(&executor, &file)).await
    }

    #[tokio::test]
    async fn the_first_read_only_finds_the_cursor_then_each_login_is_read_once() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssh-alarm");
        let state = dir.join(SSH_ALARM_FILE);

        assert_eq!(read(&dir, false, "").await.unwrap(), (vec![], None));
        assert!(!state.exists());

        let first = lines(&[entry(1, LOGIN)]);
        let (logins, next) = read(&dir, true, &first).await.unwrap();
        assert!(logins.is_empty(), "no replay of history");
        save_cursor(&dir, &next.unwrap()).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&state).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);

        let (logins, next) = read(&dir, true, &lines(&[entry(2, LOGIN)])).await.unwrap();
        assert_eq!(logins.len(), 1);
        assert_eq!(next, Some(cursor(2)));

        // A failed read keeps the cursor and reports the failure.
        let executor = crate::executor::LinuxHostExecutor::default();
        let missing = Journal::of_file(&executor, &dir.join("missing"));
        assert!(read_new_logins(&dir, true, UNIT, &missing).await.is_err());
        let saved: Value = read_json_if_exists(&state).unwrap().unwrap();
        assert_eq!(saved["cursor"], cursor(1));

        // Off drops the cursor: turning the alarm on again reads only the present entry.
        read(&dir, false, "").await.unwrap();
        assert!(!state.exists());
        let (logins, _) = read(&dir, true, &lines(&[entry(3, LOGIN)])).await.unwrap();
        assert!(logins.is_empty(), "no replay after re-enabling");
    }

    #[tokio::test]
    async fn a_sign_in_behind_any_number_of_refused_ones_is_read_and_a_full_read_goes_on() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssh-alarm-long");
        let refused = |n: u32| entry(n, "Invalid user admin from 198.51.100.7 port 4022");
        let mut journal: Vec<Value> = (2..9_000).map(refused).collect();
        journal.push(entry(9_000, LOGIN));
        save_cursor(&dir, &cursor(1)).unwrap();
        let log = lines(&journal);
        assert!(log.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        let (logins, next) = read(&dir, true, &log).await.unwrap();
        assert_eq!((logins.len(), next), (1, Some(cursor(9_000))));

        let many: Vec<Value> = (1..2_500).map(|n| entry(n, LOGIN)).collect();
        let (logins, next) = read(&dir, true, &lines(&many)).await.unwrap();
        assert_eq!((logins.len(), next), (2_000, Some(cursor(2_000))));
    }
}
