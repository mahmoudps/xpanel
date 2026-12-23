//! Runs the installer and passes its words on. It belongs to the setup service, not to a browser or
//! a terminal, so closing either does not end it.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::time::{MissedTickBehavior, interval};

const LOG: &str = "/var/log/xpanel-setup.log";
/// A line longer than this is cut: no line of the installer comes near it.
const LONGEST_LINE: usize = 4096;

/// Starts `argv` and hands over its output in small groups of lines until it ends.
pub async fn run(
    argv: &[String],
    mut lines: impl FnMut(Vec<String>),
) -> std::io::Result<ExitStatus> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::other("an empty command"))?;
    let (reader, writer) = std::io::pipe()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = command.spawn()?;
    // The command holds the pipe's write ends: kept, the output would never end.
    drop(command);
    let mut output = pipe::Receiver::from_owned_fd(OwnedFd::from(reader))?;
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(LOG)
        .ok();
    let mut splitter = Splitter::default();
    let mut ready: Vec<String> = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut beat = interval(Duration::from_millis(150));
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut status = None;
    loop {
        tokio::select! {
            read = output.read(&mut buffer) => match read {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let fresh = splitter.take(&buffer[..n]);
                    if let Some(log) = &mut log {
                        for line in &fresh { let _ = writeln!(log, "{line}"); }
                    }
                    ready.extend(fresh);
                }
            },
            _ = beat.tick() => if !ready.is_empty() { lines(std::mem::take(&mut ready)); },
            ended = child.wait(), if status.is_none() => {
                status = Some(ended?);
                // A daemon the installer started may keep the pipe open: what is written is read, then it is let go.
                while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(300), output.read(&mut buffer)).await {
                    if n == 0 { break; }
                    ready.extend(splitter.take(&buffer[..n]));
                }
                break;
            }
        }
    }
    ready.extend(splitter.rest());
    if !ready.is_empty() {
        lines(ready);
    }
    match status {
        Some(status) => Ok(status),
        None => child.wait().await,
    }
}

/// Cuts output into plain lines: a carriage return starts one over, colours and control characters go.
#[derive(Default)]
struct Splitter {
    held: Vec<u8>,
}

impl Splitter {
    fn take(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for byte in bytes {
            match byte {
                b'\n' | b'\r' => out.extend(self.rest()),
                _ if self.held.len() < LONGEST_LINE => self.held.push(*byte),
                _ => {}
            }
        }
        out
    }

    fn rest(&mut self) -> Option<String> {
        let line = plain(&String::from_utf8_lossy(&std::mem::take(&mut self.held)));
        (!line.trim().is_empty()).then_some(line)
    }
}

fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for end in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&end) {
                        break;
                    }
                }
            }
        } else if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_becomes_plain_lines_wherever_it_is_cut() {
        let mut splitter = Splitter::default();
        let mut lines = splitter.take(b"one\n\x1b[31mtw");
        lines.extend(splitter.take(b"o\x1b[0m\r\n\n10%\r20%\rthree\tx\x07"));
        lines.extend(splitter.rest());
        assert_eq!(lines, ["one", "two", "10%", "20%", "three x"]);
        assert!(splitter.take(&[b'a'; 9000]).is_empty());
        assert_eq!(splitter.rest().unwrap().len(), LONGEST_LINE);
    }

    #[tokio::test]
    async fn a_command_gives_both_its_outputs_and_its_status() {
        let argv = ["sh", "-c", "echo out; echo err >&2; exit 4"].map(str::to_owned);
        let mut seen = Vec::new();
        let status = run(&argv, |lines| seen.extend(lines)).await.unwrap();
        assert_eq!(status.code(), Some(4));
        assert_eq!(seen, ["out", "err"]);
    }

    #[tokio::test]
    async fn a_daemon_that_keeps_the_output_open_does_not_hold_the_end() {
        let argv = ["sh", "-c", "sleep 30 & echo started"].map(str::to_owned);
        let mut seen = Vec::new();
        let ended = tokio::time::timeout(
            Duration::from_secs(5),
            run(&argv, |lines| seen.extend(lines)),
        );
        assert!(ended.await.unwrap().unwrap().success());
        assert_eq!(seen, ["started"]);
    }
}
