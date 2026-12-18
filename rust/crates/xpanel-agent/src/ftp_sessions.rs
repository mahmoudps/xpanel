//! FTP Connections: the open pure-ftpd sessions of one account, read from `pure-ftpwho`, and
//! disconnecting them. A session belongs to the account only when its login is exactly one of
//! the account's own logins, and a pid is signalled only when a fresh listing shows it as one of
//! those sessions and `/proc` shows a pure-ftpd process running as the account; the signal goes
//! through a pidfd opened before that check, so a recycled pid is never signalled.

use std::collections::BTreeSet;
use std::future::Future;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::error::{host_gated, xpanel_err};
use crate::executor::CommandResult;

pub const FTP_WHO: &str = "/usr/sbin/pure-ftpwho";
const SESSION_LIMIT: usize = 500;
/// How often, and how long apart, the listing is read again until signalled sessions are gone.
const VERIFY_READS: usize = 10;
const VERIFY_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 200 });

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub pid: u32,
    pub login: String,
    pub seconds: u64,
    pub state: &'static str,
    pub file: Option<String>,
    pub client: String,
}

impl Session {
    fn to_value(&self) -> Value {
        json!({ "pid": self.pid, "login": self.login, "seconds": self.seconds,
                "state": self.state, "file": self.file, "client": self.client })
    }
}

/// pure-ftpwho(8): `-s` prints one shell-friendly line per session, `-H` keeps peer addresses
/// numeric.
pub fn who_argv() -> Vec<String> {
    [FTP_WHO, "-s", "-H"].map(str::to_owned).to_vec()
}

/// Whether `/proc/<pid>/comm` and `status` describe a pure-ftpd process whose every uid is `uid`.
pub fn is_session_process(comm: &str, status: &str, uid: u32) -> bool {
    comm.trim_end() == "pure-ftpd"
        && status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .is_some_and(|ids| {
                let ids: Vec<&str> = ids.split_whitespace().collect();
                ids.len() == 4 && ids.iter().all(|i| i.parse::<u32>() == Ok(uid))
            })
}

/// Sends TERM to `pid` when it is a pure-ftpd session running as `uid`. The pidfd is opened
/// before `/proc` is read, so the signal reaches the process that was checked or, if that one
/// has exited, nothing.
pub fn terminate(pid: u32, uid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw, 0) };
    let Ok(fd) = i32::try_from(fd) else {
        return false;
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: `fd` is a descriptor this call just opened and nothing else owns.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd) };
    let read = |f: &str| std::fs::read_to_string(format!("/proc/{pid}/{f}")).unwrap_or_default();
    if !is_session_process(&read("comm"), &read("status"), uid) {
        return false;
    }
    // SAFETY: pidfd_send_signal takes the open pidfd, a signal, no siginfo and no flags.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    rc == 0
}

fn printable(s: &str) -> bool {
    s.len() <= 1024 && s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// `pid|login|seconds|state|file|peer|local|port|current|total|percent|bandwidth`; a session
/// before login shows `?`. A line that does not parse is skipped: a file name can hold anything,
/// and the process check before a signal, not the listing, decides whose session a pid is.
pub fn parse_who(stdout: &str) -> Vec<Session> {
    let mut sessions = Vec::new();
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 12 {
            continue;
        }
        let Some(pid) = parts[0]
            .parse::<u32>()
            .ok()
            .filter(|p| *p > 1 && !parts[0].starts_with('0'))
        else {
            continue;
        };
        let Some(seconds) = parts[2]
            .parse::<u64>()
            .ok()
            .filter(|_| (1..=12).contains(&parts[2].len()))
        else {
            continue;
        };
        let client = parts[5];
        let good_client = (1..=253).contains(&client.len())
            && client
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:%_-".contains(&b));
        if !printable(parts[1]) || !printable(parts[4]) || !good_client {
            continue;
        }
        if parts[1] == "?" || sessions.len() >= SESSION_LIMIT {
            continue;
        }
        sessions.push(Session {
            pid,
            login: parts[1].to_owned(),
            seconds,
            state: match parts[3] {
                "IDLE" => "idle",
                "DL" => "download",
                "UL" => "upload",
                _ => "active",
            },
            file: (!parts[4].is_empty()).then(|| parts[4].to_owned()),
            client: client.to_owned(),
        });
    }
    sessions
}

/// The account's FTP logins: its own user, its FTP service users and the anonymous login of
/// each of its domains, compared without case.
pub fn account_logins(
    username: &str,
    ftp_users: &[String],
    domains: &[String],
) -> BTreeSet<String> {
    std::iter::once(username.to_owned())
        .chain(ftp_users.iter().cloned())
        .chain(domains.iter().map(|d| format!("anonymous@{d}")))
        .map(|l| l.to_ascii_lowercase())
        .collect()
}

/// The account's sessions from a fresh listing, or `None` when the listing cannot be read.
async fn own_sessions<R, F>(run: &R, logins: &BTreeSet<String>) -> Option<Vec<Session>>
where
    R: Fn(Vec<String>) -> F,
    F: Future<Output = Result<CommandResult>>,
{
    let out = run(who_argv()).await.ok().filter(|r| r.ok)?;
    let mut all = parse_who(&out.stdout);
    all.retain(|s| logins.contains(&s.login.to_ascii_lowercase()));
    Some(all)
}

/// The FTP Connections view: `state` is `read` with the account's sessions, or `unavailable`.
pub async fn read<R, F>(run: &R, present: bool, logins: &BTreeSet<String>, now: &str) -> Value
where
    R: Fn(Vec<String>) -> F,
    F: Future<Output = Result<CommandResult>>,
{
    let sessions = if present {
        own_sessions(run, logins).await
    } else {
        None
    };
    json!({
        "state": if sessions.is_some() { "read" } else { "unavailable" },
        "reason": if present { Value::Null } else { json!("pure-ftpwho is not installed") },
        "observedAt": now,
        "sessions": sessions.unwrap_or_default().iter().map(Session::to_value).collect::<Vec<_>>(),
    })
}

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = xpanel_err(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

/// `target` is a session pid or `"all"`.
pub fn parse_target(body: &Value) -> Result<Option<u32>> {
    let fields = body.as_object().map(|o| o.len());
    match (fields, body.get("target")) {
        (Some(1), Some(Value::String(s))) if s == "all" => Ok(None),
        (Some(1), Some(Value::Number(n))) => n
            .as_u64()
            .filter(|p| *p > 1 && *p <= u64::from(u32::MAX))
            .map(|p| Some(p as u32))
            .ok_or_else(|| unchanged(ErrorCode::Validation, "target must be a session pid or all")),
        _ => Err(unchanged(
            ErrorCode::Validation,
            "target must be a session pid or all",
        )),
    }
}

/// Signals the account's chosen sessions with TERM through `signal` (`terminate` with the
/// account's uid), then reads the listing again until they are gone. Only sessions the fresh
/// listing shows for this account are offered to `signal`.
pub async fn disconnect<R, F, S>(
    run: &R,
    signal: &S,
    present: bool,
    logins: &BTreeSet<String>,
    target: Option<u32>,
) -> Result<Value>
where
    R: Fn(Vec<String>) -> F,
    F: Future<Output = Result<CommandResult>>,
    S: Fn(u32) -> bool,
{
    if !present {
        return Err(host_gated(
            "pure-ftpwho is not installed, so FTP sessions cannot be read or disconnected",
        ));
    }
    let Some(sessions) = own_sessions(run, logins).await else {
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            "FTP sessions could not be read; nothing was disconnected",
        ));
    };
    let pids: Vec<u32> = sessions
        .iter()
        .map(|s| s.pid)
        .filter(|p| target.is_none_or(|t| t == *p))
        .collect();
    if target.is_some() && pids.is_empty() {
        return Err(unchanged(
            ErrorCode::NotFound,
            "this FTP session is no longer open",
        ));
    }
    let mut signalled = Vec::new();
    for pid in &pids {
        if signal(*pid) {
            signalled.push(*pid);
        }
    }
    let mut remaining = signalled.clone();
    for attempt in 0..VERIFY_READS {
        if remaining.is_empty() {
            break;
        }
        if attempt > 0 {
            tokio::time::sleep(VERIFY_PAUSE).await;
        }
        if let Some(now) = own_sessions(run, logins).await {
            remaining.retain(|p| now.iter().any(|s| s.pid == *p));
        }
    }
    if signalled.len() != pids.len() || !remaining.is_empty() {
        let mut e = xpanel_err(
            ErrorCode::ServiceUnavailable,
            "an FTP session could not be disconnected; read the sessions again",
        );
        e.detail
            .insert("stateChanged".to_owned(), json!(!signalled.is_empty()));
        e.detail
            .insert("verificationRequired".to_owned(), json!(true));
        e.detail.insert(
            "disconnected".to_owned(),
            json!(signalled.len() - remaining.len()),
        );
        return Err(e);
    }
    Ok(json!({ "disconnected": pids.len(), "pids": pids }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const WHO: &str = "4101|alice|12|IDLE||192.0.2.5|192.0.2.1|21|0|0|0|0\n\
                       4102|deploy@alice.example.test|3|DL|site.zip|2001:db8::5|192.0.2.1|21|10|20|50|9\n\
                       4103|bob|7|UL|x|192.0.2.9|192.0.2.1|21|0|0|0|0\n\
                       4104|?|1|IDLE||192.0.2.7|192.0.2.1|21|0|0|0|0\n";

    fn logins() -> BTreeSet<String> {
        account_logins(
            "alice",
            &["Deploy@alice.example.test".to_owned()],
            &["alice.example.test".to_owned()],
        )
    }

    fn ok(stdout: &str) -> CommandResult {
        CommandResult {
            ok: true,
            code: 0,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        }
    }

    /// A host whose listing drops each pid once it was signalled; `stuck` pids never exit.
    struct Host {
        listing: RefCell<String>,
        kills: RefCell<Vec<u32>>,
        stuck: Vec<u32>,
    }

    impl Host {
        fn new(stuck: &[u32]) -> Self {
            Self {
                listing: RefCell::new(WHO.to_owned()),
                kills: RefCell::default(),
                stuck: stuck.to_vec(),
            }
        }
        fn run(&self, argv: Vec<String>) -> std::future::Ready<Result<CommandResult>> {
            assert_eq!(argv, who_argv());
            std::future::ready(Ok(ok(&self.listing.borrow())))
        }
        fn signal(&self, pid: u32) -> bool {
            self.kills.borrow_mut().push(pid);
            if !self.stuck.contains(&pid) {
                let kept: Vec<String> = self
                    .listing
                    .borrow()
                    .lines()
                    .filter(|l| !l.starts_with(&format!("{pid}|")))
                    .map(|l| format!("{l}\n"))
                    .collect();
                *self.listing.borrow_mut() = kept.concat();
            }
            true
        }
        fn kills(&self) -> Vec<u32> {
            self.kills.borrow().clone()
        }
    }

    #[test]
    fn the_listing_is_parsed_strictly_and_filtered_to_own_logins() {
        let all = parse_who(WHO);
        assert_eq!(all.len(), 3, "the pre-login session is skipped");
        assert_eq!(all[1].state, "download");
        assert_eq!(all[1].file.as_deref(), Some("site.zip"));
        // A row that does not parse is skipped; the rest of the listing still reads.
        for bad in [
            "1|alice|1|IDLE",
            "abc|alice|1|IDLE||h|h|21|0|0|0|0",
            "9|a\x01|1|IDLE||h|h|21|0|0|0|0",
        ] {
            let rows = parse_who(&format!("{bad}\n{WHO}"));
            assert_eq!(rows, all, "{bad}");
        }
        let own: Vec<String> = all
            .iter()
            .filter(|s| logins().contains(&s.login.to_ascii_lowercase()))
            .map(|s| s.login.clone())
            .collect();
        assert_eq!(own, ["alice", "deploy@alice.example.test"]);
        assert_eq!(who_argv(), ["/usr/sbin/pure-ftpwho", "-s", "-H"]);
    }

    #[test]
    fn only_a_pure_ftpd_process_of_the_account_uid_is_a_session() {
        let status =
            |uids: &str| format!("Name:\tpure-ftpd\nUid:\t{uids}\nGid:\t2001\t2001\t2001\t2001\n");
        assert!(is_session_process(
            "pure-ftpd\n",
            &status("2001\t2001\t2001\t2001"),
            2001
        ));
        assert!(!is_session_process(
            "pure-ftpd\n",
            &status("2002\t2002\t2002\t2002"),
            2001
        ));
        assert!(!is_session_process(
            "pure-ftpd\n",
            &status("0\t2001\t2001\t2001"),
            2001
        ));
        assert!(!is_session_process(
            "sshd\n",
            &status("2001\t2001\t2001\t2001"),
            2001
        ));
        assert!(!is_session_process("pure-ftpd\n", "", 2001));
        // A pid that is not one of this process tree's pure-ftpd sessions is never signalled.
        assert!(!terminate(std::process::id(), 2001));
        assert!(!terminate(u32::MAX, 2001));
    }

    #[test]
    fn the_target_is_a_pid_or_all_and_nothing_else() {
        assert_eq!(parse_target(&json!({ "target": "all" })).unwrap(), None);
        assert_eq!(
            parse_target(&json!({ "target": 4101 })).unwrap(),
            Some(4101)
        );
        for bad in [
            json!({ "target": 1 }),
            json!({ "target": "4101" }),
            json!({ "target": -3 }),
            json!({ "target": 4101, "pid": 1 }),
            json!({}),
        ] {
            assert_eq!(parse_target(&bad).unwrap_err().code, ErrorCode::Validation);
        }
    }

    #[tokio::test]
    async fn only_own_sessions_are_signalled_and_their_exit_is_read_back() {
        let host = Host::new(&[]);
        let run = |a| host.run(a);
        let signal = |p| host.signal(p);
        let out = disconnect(&run, &signal, true, &logins(), None)
            .await
            .unwrap();
        assert_eq!(out, json!({ "disconnected": 2, "pids": [4101, 4102] }));
        assert_eq!(host.kills(), [4101, 4102]);
        assert!(host.listing.borrow().starts_with("4103|bob"));

        let host = Host::new(&[]);
        let run = |a| host.run(a);
        let signal = |p| host.signal(p);
        let err = disconnect(&run, &signal, true, &logins(), Some(4103))
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::NotFound,
            "bob's session is not alice's"
        );
        assert!(host.kills().is_empty());
    }

    #[tokio::test]
    async fn a_session_that_stays_open_and_a_missing_tool_are_reported() {
        let host = Host::new(&[4102]);
        let run = |a| host.run(a);
        let signal = |p| host.signal(p);
        let err = disconnect(&run, &signal, true, &logins(), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        assert_eq!(err.detail["disconnected"], json!(1));
        assert_eq!(err.detail["verificationRequired"], json!(true));

        // A session the process check refuses is not signalled and is reported.
        let host = Host::new(&[]);
        let run = |a| host.run(a);
        let err = disconnect(&run, &|_| false, true, &logins(), Some(4101))
            .await
            .unwrap_err();
        assert_eq!(err.detail["stateChanged"], json!(false));
        assert_eq!(err.detail["disconnected"], json!(0));

        let err = disconnect(&run, &signal, false, &logins(), None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::EngineUnavailable);
        assert_eq!(err.detail["reason"], json!("host_gated"));
        let view = read(&run, false, &logins(), "2026-12-16T00:00:00Z").await;
        assert_eq!(view["state"], json!("unavailable"));
    }
}
