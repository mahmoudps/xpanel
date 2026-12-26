use crate::mime::MAX_HEAD;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const SENDMAIL_PATH: &str = "/usr/sbin/sendmail";
const SENDMAIL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy)]
pub enum SendmailInput<'a> {
    Text(&'a str),
    File(&'a Path),
}

pub trait SendmailRunner {
    fn send(&mut self, args: &[String], input: SendmailInput<'_>) -> bool;
}

pub struct SystemSendmail;

impl SendmailRunner for SystemSendmail {
    fn send(&mut self, args: &[String], input: SendmailInput<'_>) -> bool {
        let mut cmd = Command::new(SENDMAIL_PATH);
        cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());

        match input {
            SendmailInput::File(path) => {
                let Ok(file) = File::open(path) else {
                    return false;
                };
                cmd.stdin(Stdio::from(file));
                let Ok(mut child) = cmd.spawn() else {
                    return false;
                };
                wait_with_timeout(&mut child, SENDMAIL_TIMEOUT)
            }
            SendmailInput::Text(text) => {
                cmd.stdin(Stdio::piped());
                let Ok(mut child) = cmd.spawn() else {
                    return false;
                };
                let stdin = child.stdin.take();
                let bytes = text.as_bytes();
                std::thread::scope(|s| {
                    if let Some(mut pipe) = stdin {
                        s.spawn(move || {
                            let _ = pipe.write_all(bytes);
                        });
                    }
                    wait_with_timeout(&mut child, SENDMAIL_TIMEOUT)
                })
            }
        }
    }
}

fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Opens a file of a store in a home. The account can put a pipe there, which would hold the
/// program for ever.
pub fn open_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// The text of such a file, refused above `max` bytes.
pub fn read_text(path: &Path, max: u64) -> io::Result<String> {
    let mut text = String::new();
    open_file(path)?.take(max + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the file is too large",
        ));
    }
    Ok(text)
}

pub fn ensure_dir_700(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path)
}

pub fn write_file_600(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(content)
}

pub fn append_file_600(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(content)
}

pub fn confine_child(base: &Path, child: &str) -> io::Result<PathBuf> {
    if child.is_empty()
        || child == "."
        || child == ".."
        || child.contains('/')
        || child.contains('\\')
        || child.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid child path component",
        ));
    }
    Ok(base.join(child))
}

pub struct SpoolResult {
    pub target: PathBuf,
    pub head: Vec<u8>,
    pub size: u64,
}

/// Spools stdin before deciding, so a large message costs disk it would cost anyway and no memory.
pub fn spool(dir: &Path, id: &str, input: &mut dyn Read, header: &str) -> io::Result<SpoolResult> {
    ensure_dir_700(dir)?;
    let target = confine_child(dir, &format!("{id}.tmp"))?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)?;

    let res = (|| -> io::Result<(Vec<u8>, u64)> {
        out.write_all(format!("{header}: {id}\n").as_bytes())?;
        let mut chunk = vec![0u8; 64 * 1024];
        let mut head = Vec::new();
        let mut size: u64 = 0;
        loop {
            let n = input.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            out.write_all(&chunk[..n])?;
            size += n as u64;
            if head.len() < MAX_HEAD {
                let take = n.min(MAX_HEAD - head.len());
                head.extend_from_slice(&chunk[..take]);
            }
        }
        Ok((head, size))
    })();

    match res {
        Ok((head, size)) => Ok(SpoolResult { target, head, size }),
        Err(err) => {
            drop(out);
            let _ = std::fs::remove_file(&target);
            Err(err)
        }
    }
}
