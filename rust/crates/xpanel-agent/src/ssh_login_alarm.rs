//! SSH login alarm: while the server's `loginAlarm` switch is on, each Accepted sign-in in the SSH
//! daemon's journal is an `ssh-login` alert event. The journal cursor of the last read entry is
//! saved server state, so a sign-in is read once, and turning the switch on starts at the present
//! instead of replaying history.

use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;

use crate::error::xpanel_err;
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};

/// Extended state: the journal cursor of the last read entry. The switch lives in server.json.
pub const SSH_ALARM_FILE: &str = "security/ssh-login-alarm.json";
pub const SSH_LOGIN_LINES: usize = 2000;
/// The executor cuts output at this size, so a read that reaches it is incomplete.
const JOURNAL_BOUND: usize = crate::executor::DEFAULT_MAX_OUTPUT_BYTES;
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

#[derive(Debug, Clone, PartialEq, Eq)]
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
pub fn logins_argv(unit: &str, cursor: Option<&str>) -> Vec<String> {
    let mut argv: Vec<String> = [
        "/usr/bin/journalctl",
        "--unit",
        unit,
        "--no-pager",
        "--output=json",
        "--output-fields=MESSAGE,_SYSTEMD_UNIT,_UID,_COMM,_EXE",
    ]
    .map(str::to_owned)
    .to_vec();
    match cursor {
        None => argv.push("--lines=1".to_owned()),
        Some(c) => argv.extend([
            "--after-cursor".to_owned(),
            c.to_owned(),
            format!("--lines={SSH_LOGIN_LINES}"),
        ]),
    }
    argv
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

/// Accepted logins in journal order, plus the cursor to read after them.
pub fn parse_logins(stdout: &str, unit: &str) -> Result<LoginRead> {
    if stdout.len() >= JOURNAL_BOUND {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "SSH journal response exceeds its bound",
        ));
    }
    static ACCEPTED: OnceLock<Regex> = OnceLock::new();
    let accepted = regex(
        &ACCEPTED,
        r"^Accepted ([a-zA-Z0-9@/_-]{1,64}) for (\S{1,64}) from ([0-9a-fA-F:.]+) port ([0-9]{1,5})(?: ssh2)?(?:: .*)?$",
    );
    let mut read = LoginRead {
        cursor: None,
        items: vec![],
    };
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let entry: Value = serde_json::from_str(line).map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "SSH journal output is not structured JSON",
            )
        })?;
        let Some(cursor) = entry["__CURSOR"].as_str().filter(|c| is_journal_cursor(c)) else {
            continue;
        };
        read.cursor = Some(cursor.to_owned());
        let (Some(message), Some(micros)) = (
            entry["MESSAGE"].as_str(),
            entry["__REALTIME_TIMESTAMP"].as_str(),
        ) else {
            continue;
        };
        if !trusted(&entry, unit)
            || message.chars().count() > 2048
            || message.chars().any(unsafe_char)
            || !(10..=20).contains(&micros.len())
            || !micros.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Some(m) = accepted.captures(message) else {
            continue;
        };
        let (Ok(address), Ok(port), Ok(micros)) = (
            m[3].parse::<IpAddr>(),
            m[4].parse::<u16>(),
            micros.parse::<i128>(),
        ) else {
            continue;
        };
        let Ok(at) = OffsetDateTime::from_unix_timestamp_nanos(micros / 1000 * 1_000_000) else {
            continue;
        };
        read.items.push(SshLogin {
            id: cursor.to_owned(),
            at: iso_millis(at),
            address: address.to_string(),
            port,
            username: m[2].to_owned(),
            method: m[1].to_owned(),
        });
    }
    Ok(read)
}

/// New sign-ins after the saved cursor and the cursor to save once they are recorded. While the
/// switch is off the cursor is dropped, so turning it on again starts at the present instead of
/// replaying the sign-ins made meanwhile; the first read only finds the cursor. A failed journal
/// read keeps the cursor and fails.
pub async fn read_new_logins<F, Fut>(
    server_dir: &Path,
    enabled: bool,
    unit: &str,
    read_journal: F,
) -> Result<(Vec<SshLogin>, Option<String>)>
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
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
    let read = parse_logins(
        &read_journal(logins_argv(unit, cursor.as_deref())).await?,
        unit,
    )?;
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
    let executor = &st.executor;
    let read = |argv: Vec<String>| async move {
        let res = executor.run_command(&argv).await?;
        if res.ok {
            Ok(res.stdout)
        } else {
            Err(xpanel_err(
                ErrorCode::EngineUnavailable,
                "the SSH journal could not be read",
            ))
        }
    };
    read_new_logins(server_dir, enabled, crate::host_ops::ssh_unit(), read).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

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
        let read = parse_logins(
            &lines(&[
                entry(1, LOGIN),
                forged,
                other_unit,
                other_exe,
                bad_ip,
                bidi,
                failed,
            ]),
            UNIT,
        )
        .unwrap();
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
        assert_eq!(parse_logins(&lines(&[sbin]), UNIT).unwrap().items.len(), 1);
    }

    #[test]
    fn journal_parser_checks_the_cursor_format_and_the_bound() {
        let mut bad = entry(1, LOGIN);
        bad["__CURSOR"] = json!("s=x;i=1");
        let read = parse_logins(&lines(&[bad]), UNIT).unwrap();
        assert_eq!(
            read,
            LoginRead {
                cursor: None,
                items: vec![]
            }
        );
        assert!(is_journal_cursor(&cursor(1)));
        assert!(!is_journal_cursor(&(cursor(1) + "\n")));
        assert!(parse_logins("not json\n", UNIT).is_err());
        assert!(parse_logins(&"x".repeat(JOURNAL_BOUND), UNIT).is_err());
        assert_eq!(logins_argv(UNIT, None)[6..], ["--lines=1".to_owned()]);
        assert_eq!(
            logins_argv(UNIT, Some(&cursor(1)))[6..],
            [
                "--after-cursor".to_owned(),
                cursor(1),
                "--lines=2000".to_owned()
            ]
        );
    }

    async fn read(
        dir: &Path,
        enabled: bool,
        journal: &str,
        argvs: &Mutex<Vec<Vec<String>>>,
    ) -> Result<(Vec<SshLogin>, Option<String>)> {
        let read = |argv: Vec<String>| {
            argvs.lock().unwrap().push(argv);
            let out = journal.to_owned();
            async move { Ok(out) }
        };
        read_new_logins(dir, enabled, UNIT, read).await
    }

    #[tokio::test]
    async fn the_first_read_only_finds_the_cursor_then_each_login_is_read_once() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssh-alarm");
        let argvs = Mutex::new(vec![]);
        let state = dir.join(SSH_ALARM_FILE);

        assert_eq!(read(&dir, false, "", &argvs).await.unwrap(), (vec![], None));
        assert!(argvs.lock().unwrap().is_empty() && !state.exists());

        let first = lines(&[entry(1, LOGIN)]);
        let (logins, next) = read(&dir, true, &first, &argvs).await.unwrap();
        assert_eq!(argvs.lock().unwrap()[0][6], "--lines=1");
        assert!(logins.is_empty(), "no replay of history");
        save_cursor(&dir, &next.unwrap()).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&state).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);

        let (logins, next) = read(&dir, true, &lines(&[entry(2, LOGIN)]), &argvs)
            .await
            .unwrap();
        assert_eq!(argvs.lock().unwrap()[1][7], cursor(1));
        assert_eq!(logins.len(), 1);
        assert_eq!(next, Some(cursor(2)));

        // A failed read keeps the cursor and reports the failure.
        let failing = read_new_logins(&dir, true, UNIT, |_| async {
            Err(xpanel_err(
                ErrorCode::EngineUnavailable,
                "the SSH journal could not be read",
            ))
        })
        .await;
        assert!(failing.is_err());
        let saved: Value = read_json_if_exists(&state).unwrap().unwrap();
        assert_eq!(saved["cursor"], cursor(1));

        // Off drops the cursor: turning the alarm on again reads only the present entry.
        read(&dir, false, "", &argvs).await.unwrap();
        assert!(!state.exists());
        let (logins, _) = read(&dir, true, &lines(&[entry(3, LOGIN)]), &argvs)
            .await
            .unwrap();
        assert_eq!(argvs.lock().unwrap().last().unwrap()[6], "--lines=1");
        assert!(logins.is_empty(), "no replay after re-enabling");
    }
}
