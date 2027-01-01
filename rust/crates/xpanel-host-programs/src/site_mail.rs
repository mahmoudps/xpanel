//! `xpanel-sendmail` is `/usr/sbin/sendmail` for every program that runs as a hosting account.
//! Such a program holds no way to new privileges, which Postfix's own sendmail needs. This one
//! hands the message, as a sealed file in memory, to a service of the server (`--serve`, started
//! by its socket and gone when nothing is sent). The service takes the account from the kernel,
//! becomes it and runs the server's sendmail: the message carries the account's user ID as if the
//! account had sent it itself.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, IoSlice, IoSliceMut, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, SealFlag, fcntl};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::memfd::{MFdFlags, memfd_create};
use nix::sys::socket::sockopt::{PeerCredentials, ReceiveTimeout, SendTimeout};
use nix::sys::socket::{
    AddressFamily, ControlMessage, ControlMessageOwned, MsgFlags, SockFlag, SockType, UnixAddr,
    accept4, connect, getsockopt, recvmsg, send, sendmsg, setsockopt, socket,
};
use nix::sys::time::TimeVal;
use nix::unistd::{Uid, User};
use xpanel_os::account_config::ACCOUNTS_ROOT;
use xpanel_state::validate::{MAX_ACCOUNT_UID, MIN_ACCOUNT_UID};

use crate::sendmail::{SENDMAIL_PATH, wait_for};

/// In the folder of the PHP pools' sockets, which SELinux already lets the web server's programs
/// open.
pub const SOCKET: &str = "/run/xpanel-fpm/sendmail.sock";
const POSTFIX_MAIN: &str = "/etc/postfix/main.cf";
/// Postfix's own limit when its settings name none (postconf(5)).
const DEFAULT_SIZE_LIMIT: u64 = 10_240_000;

// The exit codes of sysexits.h that sendmail uses.
const USAGE: u8 = 64;
const UNAVAILABLE: u8 = 69;
const TEMPFAIL: u8 = 75;
const NOPERM: u8 = 77;

/// Messages given to the mail server at once, and of these an account's.
const WORKERS: usize = 8;
const ACTIVE_PER_ACCOUNT: usize = 2;
/// Messages that wait for their turn: an account's, and all.
const WAITING_PER_ACCOUNT: usize = 256;
const WAITING: usize = 1024;
const MAX_ARGUMENTS: usize = 64 * 1024;
const MAX_ANSWER: usize = 4096;
/// The most files one packet can bring (`SCM_MAX_FD`): each one is taken and closed.
const MAX_FILES: usize = 253;
/// A caller that connected and says nothing.
const SILENCE: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(30);
const DELIVERY: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(30);
/// For a place in the socket's own line.
const CONNECT: Duration = Duration::from_secs(10);
/// Longer than silence, wait and delivery together, so no message is sent after its program heard "try again".
const ANSWER: Duration = Duration::from_secs(70);

/// The arguments for the server's sendmail, or why they are refused: only those that describe one
/// message on standard input pass, never one that names a file, a queue or another mode.
pub fn arguments<T: AsRef<OsStr>>(args: &[T]) -> Result<Vec<OsString>, String> {
    let owned = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
    let (mut options, mut recipients) = (Vec::new(), Vec::new());
    let mut args = args.iter().map(|a| a.as_ref().as_bytes());
    while let Some(arg) = args.next() {
        if arg == b"--" {
            recipients.extend(args.by_ref().map(owned));
            break;
        }
        let Some(mut flags) = arg.strip_prefix(b"-").filter(|f| !f.is_empty()) else {
            recipients.push(owned(arg));
            continue;
        };
        while let [flag, rest @ ..] = flags {
            flags = rest;
            match flag {
                b't' => options.push("-t".into()),
                b'i' => options.push("-i".into()),
                b'f' | b'r' | b'F' | b'N' | b'V' | b'B' | b'o' => {
                    let name = char::from(*flag);
                    let value = if rest.is_empty() {
                        args.next()
                            .ok_or_else(|| format!("sendmail: option -{name} needs a value"))?
                    } else {
                        rest
                    };
                    flags = &[];
                    match (name, value) {
                        ('o', b"i") => options.push("-i".into()),
                        // How sendmail reports an error or queues: Postfix ignores both.
                        ('o', b"m" | [b'd' | b'e', _]) => {}
                        ('o', _) => return Err(refused(&[&b"-o"[..], value].concat())),
                        ('r', _) => options.extend(["-f".into(), owned(value)]),
                        _ => options.extend([format!("-{name}").into(), owned(value)]),
                    }
                }
                _ => return Err(refused(arg)),
            }
        }
    }
    // Also what `mailq` and `newaliases` come to on Enterprise Linux, where they are this file too.
    if recipients.is_empty() && !options.contains(&OsString::from("-t")) {
        return Err("sendmail: give the recipients as arguments, or in the message with -t".into());
    }
    options.push("--".into());
    options.extend(recipients);
    Ok(options)
}

fn refused(option: &[u8]) -> String {
    format!(
        "sendmail: option {} is not available to a hosting account; give the message on standard input with -t or with its recipients",
        String::from_utf8_lossy(option).escape_debug()
    )
}

/// `message_size_limit` of the mail server: the last line that sets it counts, 0 is no limit.
fn size_limit(main: &str) -> u64 {
    let limit = main
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(name, _)| name.trim_end() == "message_size_limit")
        .filter_map(|(_, value)| value.trim().parse().ok())
        .next_back()
        .unwrap_or(DEFAULT_SIZE_LIMIT);
    if limit == 0 { u64::MAX - 1 } else { limit }
}

/// The exit code of a message and what its program reads on standard error.
type Answer = (u8, Vec<u8>);

fn answer(code: u8, text: &str) -> Answer {
    (code, format!("{text}\n").into_bytes())
}

/// Gives the message in `input` to the service at `at`. It is read whole first, into the
/// account's own memory: a slow program holds no place there.
fn send_message(args: &[OsString], input: &mut dyn Read, at: &Path, limit: u64) -> Answer {
    if let Err(text) = arguments(args) {
        return answer(USAGE, &text);
    }
    let packet: Vec<u8> = args
        .iter()
        .flat_map(|a| [a.as_bytes(), b"\0"])
        .collect::<Vec<_>>()
        .concat();
    if packet.len() > MAX_ARGUMENTS {
        return answer(USAGE, "sendmail: too many arguments");
    }
    if !at.exists() {
        return answer(UNAVAILABLE, "sendmail: this server has no mail server");
    }
    let message = match sealed(input, limit) {
        Ok(Some(message)) => message,
        Ok(None) => return answer(UNAVAILABLE, "sendmail: message file too big"),
        Err(e) => return answer(TEMPFAIL, &format!("sendmail: cannot read the message: {e}")),
    };
    exchange(&packet, &message, at).unwrap_or_else(|e| {
        answer(
            TEMPFAIL,
            &format!("sendmail: the mail service did not answer: {e}"),
        )
    })
}

/// The input as a file in memory nobody can change again; none when it is above `limit`.
fn sealed(input: &mut dyn Read, limit: u64) -> io::Result<Option<File>> {
    let flags = MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING;
    let mut file = File::from(memfd_create("message", flags)?);
    if io::copy(&mut input.take(limit + 1), &mut file)? > limit {
        return Ok(None);
    }
    file.rewind()?;
    fcntl(&file, FcntlArg::F_ADD_SEALS(seals()))?;
    Ok(Some(file))
}

fn seals() -> SealFlag {
    SealFlag::F_SEAL_SEAL | SealFlag::F_SEAL_SHRINK | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_WRITE
}

fn exchange(packet: &[u8], message: &File, at: &Path) -> io::Result<Answer> {
    let service = socket(
        AddressFamily::Unix,
        SockType::SeqPacket,
        SockFlag::SOCK_CLOEXEC,
        None,
    )?;
    setsockopt(&service, SendTimeout, &timeval(CONNECT))?;
    setsockopt(&service, ReceiveTimeout, &timeval(ANSWER))?;
    connect(service.as_raw_fd(), &UnixAddr::new(at)?)?;
    let files = [message.as_raw_fd()];
    sendmsg::<()>(
        service.as_raw_fd(),
        &[IoSlice::new(packet)],
        &[ControlMessage::ScmRights(&files)],
        MsgFlags::MSG_NOSIGNAL,
        None,
    )?;
    let mut reply = vec![0; MAX_ANSWER + 1];
    let length = nix::sys::socket::recv(service.as_raw_fd(), &mut reply, MsgFlags::empty())?;
    reply.truncate(length);
    if reply.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let text = reply.split_off(1);
    Ok((reply[0], text))
}

fn timeval(time: Duration) -> TimeVal {
    TimeVal::new(time.as_secs().cast_signed(), 0)
}

/// The messages that wait: each account's in their order, and the accounts in turn.
struct Waiting<T> {
    accounts: VecDeque<Line<T>>,
}

struct Line<T> {
    uid: u32,
    active: usize,
    items: VecDeque<T>,
}

impl<T> Waiting<T> {
    fn new() -> Self {
        Self {
            accounts: VecDeque::new(),
        }
    }

    /// Returns the message that has no place: this one when its account has too many, else, when
    /// all places are taken, the newest of the account that holds the most.
    fn push(&mut self, uid: u32, item: T) -> Option<T> {
        let own = match self.accounts.iter().position(|l| l.uid == uid) {
            Some(own) => own,
            None => {
                self.accounts.push_back(Line {
                    uid,
                    active: 0,
                    items: VecDeque::new(),
                });
                self.accounts.len() - 1
            }
        };
        if self.accounts[own].items.len() >= WAITING_PER_ACCOUNT {
            return Some(item);
        }
        self.accounts[own].items.push_back(item);
        if self.accounts.iter().map(|l| l.items.len()).sum::<usize>() <= WAITING {
            return None;
        }
        let most = self.accounts.iter_mut().max_by_key(|l| l.items.len());
        most.and_then(|l| l.items.pop_back())
    }

    fn next(&mut self) -> Option<(u32, T)> {
        let ready = |l: &Line<T>| l.active < ACTIVE_PER_ACCOUNT && !l.items.is_empty();
        let at = self.accounts.iter().position(ready)?;
        let mut line = self.accounts.remove(at)?;
        let item = line.items.pop_front()?;
        line.active += 1;
        let uid = line.uid;
        self.accounts.push_back(line);
        Some((uid, item))
    }

    fn done(&mut self, uid: u32) {
        if let Some(line) = self.accounts.iter_mut().find(|l| l.uid == uid) {
            line.active -= 1;
        }
        self.accounts
            .retain(|l| l.active > 0 || !l.items.is_empty());
    }

    fn is_empty(&self) -> bool {
        self.accounts.iter().all(|l| l.items.is_empty())
    }

    fn is_idle(&self) -> bool {
        self.is_empty() && self.accounts.iter().all(|l| l.active == 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Account {
    name: String,
    uid: u32,
    gid: u32,
}

/// The hosting account of `uid`: xPanel gives each one a folder under its name.
fn hosting_account(uid: u32, accounts: &Path) -> Option<Account> {
    if !(MIN_ACCOUNT_UID..=MAX_ACCOUNT_UID).contains(&uid) {
        return None;
    }
    let user = User::from_uid(Uid::from_raw(uid)).ok()??;
    accounts.join(&user.name).is_dir().then(|| Account {
        gid: user.gid.as_raw(),
        name: user.name,
        uid,
    })
}

struct Caller {
    socket: OwnedFd,
    account: Account,
    since: Instant,
}

/// What the wait for a caller ended with.
enum Arrival {
    Account(Caller),
    /// A caller that is no hosting account, or one that went away.
    Other,
    /// The idle time passed.
    Nobody,
}

struct Service {
    sendmail: PathBuf,
    account: Box<dyn Fn(u32) -> Option<Account> + Sync>,
    idle: Duration,
    delivery: Duration,
}

impl Service {
    /// Answers callers until none came for a while, or until `current` says this program is not
    /// the one of the running release. The socket starts it again.
    fn run(&self, listener: &OwnedFd, current: impl Fn() -> bool) -> io::Result<()> {
        let shared = (Mutex::new((Waiting::new(), true)), Condvar::new());
        let (state, changed) = &shared;
        std::thread::scope(|threads| {
            for _ in 0..WORKERS {
                threads.spawn(|| self.work(&shared));
            }
            let ended = loop {
                match self.accept(listener) {
                    Ok(Arrival::Account(caller)) => {
                        let uid = caller.account.uid;
                        let left = state.lock().unwrap().0.push(uid, caller);
                        changed.notify_all();
                        if let Some(caller) = left {
                            reply(&caller.socket, &busy());
                            note(
                                &caller.account,
                                "sends more messages at once than wait here",
                            );
                        }
                    }
                    Ok(Arrival::Nobody) if state.lock().unwrap().0.is_idle() => break Ok(()),
                    Ok(Arrival::Nobody | Arrival::Other) => {}
                    Err(e) => break Err(e),
                }
                if !current() {
                    break Ok(());
                }
            };
            state.lock().unwrap().1 = false;
            changed.notify_all();
            ended
        })
    }

    /// Waits for the next caller and answers one that is no hosting account.
    fn accept(&self, listener: &OwnedFd) -> io::Result<Arrival> {
        let mut ready = [PollFd::new(
            std::os::fd::AsFd::as_fd(listener),
            PollFlags::POLLIN,
        )];
        let idle = u16::try_from(self.idle.as_millis()).unwrap_or(u16::MAX);
        if poll(&mut ready, idle)? == 0 {
            return Ok(Arrival::Nobody);
        }
        let socket = match accept4(listener, SockFlag::SOCK_CLOEXEC) {
            Ok(socket) => socket,
            Err(nix::errno::Errno::ECONNABORTED | nix::errno::Errno::EINTR) => {
                return Ok(Arrival::Other);
            }
            Err(e) => return Err(e.into()),
        };
        let caller = getsockopt(&socket, PeerCredentials).ok();
        let Some(account) = caller.and_then(|c| (self.account)(c.uid())) else {
            reply(
                &socket,
                &answer(
                    NOPERM,
                    "sendmail: only a hosting account sends mail this way",
                ),
            );
            return Ok(Arrival::Other);
        };
        Ok(Arrival::Account(Caller {
            socket,
            account,
            since: Instant::now(),
        }))
    }

    fn work(&self, (state, changed): &(Mutex<(Waiting<Caller>, bool)>, Condvar)) {
        let mut held = state.lock().unwrap();
        loop {
            let Some((uid, caller)) = held.0.next() else {
                if !held.1 && held.0.is_empty() {
                    return;
                }
                held = changed.wait(held).unwrap();
                continue;
            };
            drop(held);
            if caller.since.elapsed() > WAIT {
                reply(&caller.socket, &busy());
                note(
                    &caller.account,
                    "sends more messages than the mail server takes in time",
                );
            } else if let Some((args, message)) = request(&caller.socket) {
                let told = match arguments(&args) {
                    Ok(args) => self.deliver(&args, message, &caller.account),
                    Err(text) => answer(USAGE, &text),
                };
                reply(&caller.socket, &told);
            }
            drop(caller);
            held = state.lock().unwrap();
            held.0.done(uid);
            changed.notify_all();
        }
    }

    /// Runs the server's sendmail as the account.
    fn deliver(&self, args: &[OsString], message: File, account: &Account) -> Answer {
        let spawned = Command::new(&self.sendmail)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .current_dir("/")
            .uid(account.uid)
            .gid(account.gid)
            .process_group(0)
            .stdin(message)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return answer(UNAVAILABLE, "sendmail: this server has no mail server");
            }
            Err(e) => return answer(TEMPFAIL, &format!("sendmail: cannot start: {e}")),
        };
        let Some(status) = wait_for(&mut child, self.delivery) else {
            end_group(&mut child, account);
            note(
                account,
                "sent a message the mail server did not take in time",
            );
            return answer(
                TEMPFAIL,
                "sendmail: the mail server did not take the message in time",
            );
        };
        let mut text = Vec::new();
        if let Some(errors) = child.stderr.take() {
            let _ = errors.take(MAX_ANSWER as u64).read_to_end(&mut text);
        }
        let code = status.code().and_then(|c| u8::try_from(c).ok());
        (code.unwrap_or(TEMPFAIL), text)
    }
}

/// Ends sendmail and what it started, as the account: this service may not signal another user's
/// programs.
fn end_group(child: &mut Child, account: &Account) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .uid(account.uid)
        .gid(account.gid)
        .status();
    let _ = child.wait();
}

fn busy() -> Answer {
    answer(TEMPFAIL, "sendmail: too many messages wait; try again")
}

fn reply(socket: &OwnedFd, (code, text): &Answer) {
    let flags = MsgFlags::MSG_NOSIGNAL | MsgFlags::MSG_DONTWAIT;
    let _ = send(socket.as_raw_fd(), &[&[*code][..], text].concat(), flags);
}

/// One line for each account in the life of this program: the log says who, not each time.
fn note(account: &Account, what: &str) {
    static SAID: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap();
    if said.get_or_insert_default().insert(account.uid) {
        eprintln!(
            "The account {} {what}; its program was told to try again.",
            account.name
        );
    }
}

/// The arguments and the message of a caller; none when it says nothing in time or anything but
/// one sealed file, which nobody can hold back or change while sendmail reads it.
fn request(socket: &OwnedFd) -> Option<(Vec<OsString>, File)> {
    setsockopt(socket, ReceiveTimeout, &timeval(SILENCE)).ok()?;
    let mut packet = vec![0; MAX_ARGUMENTS + 1];
    let mut control = nix::cmsg_space!([RawFd; MAX_FILES]);
    let (length, files) = {
        let mut parts = [IoSliceMut::new(&mut packet)];
        let flags = MsgFlags::MSG_CMSG_CLOEXEC;
        let got = recvmsg::<()>(socket.as_raw_fd(), &mut parts, Some(&mut control), flags).ok()?;
        let mut files = Vec::new();
        for part in got.cmsgs().ok()? {
            if let ControlMessageOwned::ScmRights(raw) = part {
                // SAFETY: the kernel just gave this process these descriptors and nothing else
                // holds them.
                files.extend(
                    raw.into_iter()
                        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) }),
                );
            }
        }
        (got.bytes, files)
    };
    let [file] = <[OwnedFd; 1]>::try_from(files).ok()?;
    let kept = SealFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GET_SEALS).ok()?);
    if length > MAX_ARGUMENTS || !kept.contains(seals()) {
        return None;
    }
    let args = packet[..length].split_inclusive(|b| *b == 0);
    let args = args.map(|a| OsString::from_vec(a.strip_suffix(b"\0").unwrap_or(a).to_vec()));
    Some((args.collect(), File::from(file)))
}

/// `xpanel-sendmail --serve`: the socket systemd listens on is descriptor 3.
fn serve(program: &Path) -> io::Result<()> {
    if std::env::var("LISTEN_FDS").as_deref() != Ok("1") {
        return Err(io::Error::other("this service is started by its socket"));
    }
    // SAFETY: systemd passes the listening socket as descriptor 3 and nothing else holds it.
    let listener = unsafe { OwnedFd::from_raw_fd(3) };
    fcntl(&listener, FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC))?;
    let own = std::env::current_exe()?;
    let service = Service {
        sendmail: SENDMAIL_PATH.into(),
        account: Box::new(|uid| hosting_account(uid, Path::new(ACCOUNTS_ROOT))),
        idle: IDLE,
        delivery: DELIVERY,
    };
    service.run(&listener, || {
        fs::canonicalize(program).is_ok_and(|p| p == own)
    })
}

pub fn cli_main() -> i32 {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    let args: Vec<OsString> = args.collect();
    if args == ["--serve"] {
        return match serve(Path::new(&program)) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("xpanel-sendmail: {e}");
                1
            }
        };
    }
    let serves: Option<fn() -> io::Result<()>> = match args.as_slice() {
        [one] if one == "--footers" => Some(crate::footer::serve),
        [one] if one == "--mail-tls" => Some(crate::mail_tls::serve),
        _ => None,
    };
    if let Some(serve) = serves {
        return match serve() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("xpanel-sendmail: {e}");
                1
            }
        };
    }
    let limit = size_limit(&fs::read_to_string(POSTFIX_MAIN).unwrap_or_default());
    let (code, text) = send_message(&args, &mut io::stdin().lock(), Path::new(SOCKET), limit);
    let _ = io::stderr().write_all(&text);
    code.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{Backlog, bind, listen};
    use std::os::unix::fs::PermissionsExt;

    fn parsed(args: &[&str]) -> Result<Vec<String>, String> {
        let words = |a: Vec<OsString>| a.into_iter().map(|a| a.into_string().unwrap()).collect();
        arguments(args).map(words)
    }

    #[test]
    fn the_arguments_of_one_message_pass_in_one_form() {
        for (given, passed) in [
            (&["-t", "-i"][..], &["-t", "-i", "--"][..]),
            (
                &["-t", "-i", "-fbob@bob.example"],
                &["-t", "-i", "-f", "bob@bob.example", "--"],
            ),
            (
                &["-tifbob@bob.example"],
                &["-t", "-i", "-f", "bob@bob.example", "--"],
            ),
            (&["-oi", "-oem", "-odb", "-om", "-t"], &["-i", "-t", "--"]),
            (
                &["-r", "bob@bob.example", "-F", "Bob B", "a@a.example"],
                &["-f", "bob@bob.example", "-F", "Bob B", "--", "a@a.example"],
            ),
            (&["-f", "", "a@a.example"], &["-f", "", "--", "a@a.example"]),
            (
                &["-B8BITMIME", "-N", "never", "-Vid", "a@a.example"],
                &[
                    "-B",
                    "8BITMIME",
                    "-N",
                    "never",
                    "-V",
                    "id",
                    "--",
                    "a@a.example",
                ],
            ),
            // A value or a recipient that looks like an option stays what it is.
            (
                &["-f", "-C/tmp/x", "--", "-C/tmp/x"],
                &["-f", "-C/tmp/x", "--", "-C/tmp/x"],
            ),
            (&["a@a.example", "-i"], &["-i", "--", "a@a.example"]),
        ] {
            assert_eq!(parsed(given).unwrap(), passed, "{given:?}");
        }
    }

    #[test]
    fn any_other_argument_is_refused_by_name() {
        for given in [
            "-C/tmp",
            "-C",
            "-O",
            "-OQueueDirectory=/tmp",
            "-bs",
            "-bp",
            "-bm",
            "-bd",
            "-q",
            "-qf",
            "-I",
            "-v",
            "-oA/tmp/aliases",
            "-oQ/tmp",
            "-oee1",
            "-X/tmp/log",
            "--serve",
            "-tC/tmp",
            "-h1",
            "-x",
        ] {
            let text = parsed(&["-t", given]).unwrap_err();
            assert!(text.contains(given) && text.contains("-t"), "{text}");
        }
        for given in ["-f", "-tf", "-o"] {
            assert!(parsed(&[given]).unwrap_err().contains("needs a value"));
        }
        assert!(!parsed(&["-\n"]).unwrap_err().contains('\n'));
        for given in [&[][..], &["-i"], &["-f", "bob@bob.example", "--"]] {
            assert!(parsed(given).unwrap_err().contains("recipients"));
        }
    }

    #[test]
    fn the_size_limit_is_the_mail_servers() {
        assert_eq!(size_limit(""), 10_240_000);
        assert_eq!(
            size_limit("#message_size_limit = 5\nmessage_size_limit = 7\nx = 1\n"),
            7
        );
        assert_eq!(
            size_limit("message_size_limit=7\nmessage_size_limit = 26214400\n"),
            26_214_400
        );
        assert_eq!(size_limit("message_size_limit = 0\n"), u64::MAX - 1);
    }

    #[test]
    fn only_the_user_of_an_account_folder_is_an_account() {
        let dir = tempdir("accounts");
        let own = Uid::current().as_raw();
        for uid in [0, 1, own.min(1000), 19_999, 60_001, u32::MAX] {
            assert_eq!(hosting_account(uid, &dir), None, "{uid}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_busy_account_leaves_the_others_their_turn() {
        let mut w = Waiting::new();
        for n in 0..200 {
            assert_eq!(w.push(1, n), None);
        }
        assert_eq!(w.push(2, 1000), None);
        assert_eq!((w.next(), w.next()), (Some((1, 0)), Some((2, 1000))));
        assert_eq!(
            (w.next(), w.next()),
            (Some((1, 1)), None),
            "two at once for one account"
        );
        w.done(1);
        assert_eq!(w.next(), Some((1, 2)));
        assert!(!w.is_empty() && !w.is_idle());
    }

    #[test]
    fn a_full_line_refuses_the_account_that_fills_it() {
        let mut w = Waiting::new();
        for n in 0..WAITING_PER_ACCOUNT {
            assert_eq!(w.push(1, n), None);
        }
        assert_eq!(w.push(1, 9999), Some(9999));
        for uid in 2..=4 {
            for n in 0..WAITING_PER_ACCOUNT {
                assert_eq!(w.push(uid, n), None);
            }
        }
        // All places are taken: an account with none waiting gets one from the fullest.
        assert_eq!(w.push(5, 7), Some(WAITING_PER_ACCOUNT - 1));
        assert!((0..5).any(|_| w.next() == Some((5, 7))));
    }

    fn tempdir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xpanel-site-mail-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs `test` against the service with `script` as the server's sendmail; the first
    /// `strangers` callers are no accounts.
    fn with_service(name: &str, script: &str, strangers: u32, test: impl FnOnce(&Path, &Path)) {
        let dir = tempdir(name);
        let sendmail = dir.join("sendmail");
        fs::write(
            &sendmail,
            format!("#!/bin/sh\ncd {}\n{script}\n", dir.display()),
        )
        .unwrap();
        fs::set_permissions(&sendmail, fs::Permissions::from_mode(0o755)).unwrap();
        let at = dir.join("sendmail.sock");
        let listener = socket(
            AddressFamily::Unix,
            SockType::SeqPacket,
            SockFlag::SOCK_CLOEXEC,
            None,
        )
        .unwrap();
        bind(listener.as_raw_fd(), &UnixAddr::new(&at).unwrap()).unwrap();
        listen(&listener, Backlog::new(64).unwrap()).unwrap();
        let callers = std::sync::atomic::AtomicU32::new(0);
        let service = Service {
            sendmail,
            account: Box::new(move |uid| {
                let caller = callers.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (caller >= strangers).then(|| Account {
                    name: "bob".into(),
                    uid,
                    gid: nix::unistd::Gid::current().as_raw(),
                })
            }),
            idle: Duration::from_secs(1),
            delivery: Duration::from_secs(1),
        };
        std::thread::scope(|s| {
            let served = s.spawn(|| service.run(&listener, || true));
            test(&at, &dir);
            served.join().unwrap().unwrap();
        });
        fs::remove_dir_all(dir).unwrap();
    }

    fn send_to(at: &Path, args: &[&str], message: &[u8]) -> (u8, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (code, text) = send_message(&args, &mut &message[..], at, 1_000_000);
        (code, String::from_utf8(text).unwrap())
    }

    #[test]
    fn the_message_and_its_arguments_reach_sendmail_and_its_answer_the_program() {
        let script =
            "printf '%s|' \"$@\" > args; cat > message; echo 'sendmail: fatal: no' >&2; exit 65";
        with_service("whole", script, 0, |at, dir| {
            let message = [b"To: a@a.example\n\n".to_vec(), vec![b'x'; 900_000]].concat();
            let told = send_to(at, &["-t", "-fbob@bob.example"], &message);
            assert_eq!(told, (65, "sendmail: fatal: no\n".into()));
            assert_eq!(fs::read(dir.join("message")).unwrap(), message);
            assert_eq!(
                fs::read_to_string(dir.join("args")).unwrap(),
                "-t|-f|bob@bob.example|--|"
            );
        });
    }

    #[test]
    fn what_cannot_be_sent_never_reaches_sendmail() {
        with_service("refused", "touch ran", 0, |at, dir| {
            assert_eq!(send_to(at, &["-bs"], b"").0, USAGE);
            let (code, text) = send_to(at, &["-t"], &vec![b'x'; 1_000_001]);
            assert_eq!(
                (code, &*text),
                (UNAVAILABLE, "sendmail: message file too big\n")
            );
            // A caller that skips this client: a refused option, then an open file for a message.
            let sealed = sealed(&mut &b"x"[..], 9).unwrap().unwrap();
            assert_eq!(exchange(b"-C/tmp\0", &sealed, at).unwrap().0, USAGE);
            let open = File::open(dir.join("sendmail")).unwrap();
            assert!(exchange(b"-t\0", &open, at).is_err());
            assert!(!dir.join("ran").exists());
        });
        assert_eq!(
            send_to(Path::new("/nonexistent/x.sock"), &["-t"], b"").0,
            UNAVAILABLE
        );
    }

    #[test]
    fn a_program_of_no_account_is_refused_and_the_next_message_is_sent() {
        with_service("stranger", "touch ran", 6, |at, dir| {
            for _ in 0..6 {
                // The answer comes before the message is read, so its sending can fail instead.
                assert!(matches!(send_to(at, &["-t"], b"x").0, NOPERM | TEMPFAIL));
            }
            assert!(!dir.join("ran").exists());
            assert_eq!(send_to(at, &["-t"], b"x").0, 0);
            assert!(dir.join("ran").exists());
        });
    }

    #[test]
    fn a_mail_server_that_hangs_ends_with_try_again() {
        with_service("hangs", "sleep 60 & echo $! > pid; wait", 0, |at, dir| {
            let started = Instant::now();
            let in_time = || started.elapsed() < Duration::from_secs(10);
            assert_eq!(send_to(at, &["-t"], b"x").0, TEMPFAIL);
            assert!(in_time());
            let pid = fs::read_to_string(dir.join("pid")).unwrap();
            // A killed process needs a moment to end on a busy machine.
            loop {
                let state =
                    fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
                if state.is_empty() || state.contains(") Z ") {
                    break;
                }
                assert!(in_time(), "{state}");
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}
