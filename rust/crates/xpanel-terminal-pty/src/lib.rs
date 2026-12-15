//! Framed-stdin (`[type:u8][len:u16 BE][payload]`) pseudo-terminal relay helper
//! (`<cols> <rows> <shell> [args...]`) with `TIOCSWINSZ` resize and 2000ms SIGHUP grace.

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{ForkptyResult, Winsize, forkpty};
use nix::sys::signal::{SigHandler, Signal, killpg, signal};
use nix::sys::termios::Termios;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd;
use std::ffi::{CString, OsString};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};
use xpanel_core::protocol::{
    PTY_HANGUP_GRACE_MS, PTY_MAX_DIMENSION, PTY_MAX_PAYLOAD, PTY_MAX_PENDING, PTY_MIN_DIMENSION,
};

const OUTPUT_BUFFER_BYTES: usize = 16_384;
const POLL_INTERVAL_MS: u16 = 250;
const REAP_POLL_ATTEMPTS: usize = 20;
const REAP_POLL_INTERVAL_MS: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyBridgeConfig {
    pub cols: u16,
    pub rows: u16,
    pub shell: OsString,
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    InvalidArgs,
    ProtocolError,
    SystemError(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameCommand<'a> {
    Input(&'a [u8]),
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecodeResult<'a> {
    NeedMore,
    Frame {
        command: FrameCommand<'a>,
        consumed: usize,
    },
    ProtocolError,
}

pub fn parse_dimension(text: &str) -> Option<u16> {
    let val: u16 = text.parse().ok()?;
    if (PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&val) {
        Some(val)
    } else {
        None
    }
}

pub fn decode_frame(buf: &[u8]) -> FrameDecodeResult<'_> {
    if buf.len() < 3 {
        return FrameDecodeResult::NeedMore;
    }
    let frame_type = buf[0];
    let payload_len = u16::from_be_bytes([buf[1], buf[2]]) as usize;
    if payload_len == 0
        || payload_len > PTY_MAX_PAYLOAD
        || frame_type > 1
        || (frame_type == 1 && payload_len != 4)
    {
        return FrameDecodeResult::ProtocolError;
    }
    let total_len = 3 + payload_len;
    if buf.len() < total_len {
        return FrameDecodeResult::NeedMore;
    }
    if frame_type == 0 {
        FrameDecodeResult::Frame {
            command: FrameCommand::Input(&buf[3..total_len]),
            consumed: total_len,
        }
    } else {
        let cols = u16::from_be_bytes([buf[3], buf[4]]);
        let rows = u16::from_be_bytes([buf[5], buf[6]]);
        if !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&cols)
            || !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&rows)
        {
            return FrameDecodeResult::ProtocolError;
        }
        FrameDecodeResult::Frame {
            command: FrameCommand::Resize { cols, rows },
            consumed: total_len,
        }
    }
}

fn status_to_exit_code(status: WaitStatus) -> i32 {
    match status {
        WaitStatus::Exited(_, code) => code,
        WaitStatus::Signaled(_, sig, _) => 128 + (sig as i32),
        _ => 1,
    }
}

fn write_all_fd<Fd: AsFd>(fd: Fd, mut data: &[u8]) -> Result<(), Errno> {
    while !data.is_empty() {
        match unistd::write(fd.as_fd(), data) {
            Ok(0) => return Err(Errno::EIO),
            Ok(written) => data = &data[written..],
            Err(Errno::EINTR) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Executes the `forkpty` + `poll` relay loop; returns the shell exit status (or `128+sig` / `2` on protocol error).
pub fn run_pty_bridge(config: PtyBridgeConfig) -> Result<i32, BridgeError> {
    if !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&config.cols)
        || !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&config.rows)
        || !config.shell.as_bytes().starts_with(b"/")
    {
        return Err(BridgeError::InvalidArgs);
    }

    // Prepare C strings before forkpty so the child executes strictly async-signal-safe calls.
    let shell_cstr = CString::new(config.shell.as_bytes()).map_err(|_| BridgeError::InvalidArgs)?;
    let mut argv_cstrs = Vec::with_capacity(config.args.len().max(1));
    if config.args.is_empty() {
        argv_cstrs.push(shell_cstr.clone());
    } else {
        for arg in &config.args {
            argv_cstrs.push(CString::new(arg.as_bytes()).map_err(|_| BridgeError::InvalidArgs)?);
        }
    }
    let mut argv_ptrs: Vec<*const libc::c_char> = argv_cstrs.iter().map(|s| s.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());

    let size = Winsize {
        ws_row: config.rows,
        ws_col: config.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    let (master, child) = match unsafe { forkpty(&size, None::<&Termios>) } {
        Ok(ForkptyResult::Parent { master, child }) => (master, child),
        Ok(ForkptyResult::Child) => unsafe {
            libc::execv(shell_cstr.as_ptr(), argv_ptrs.as_ptr());
            libc::_exit(127);
        },
        Err(err) => return Err(BridgeError::SystemError(err as i32)),
    };

    let _ = unsafe { signal(Signal::SIGPIPE, SigHandler::SigIgn) };
    let current_flags = fcntl(master.as_fd(), FcntlArg::F_GETFL)
        .map_err(|err| BridgeError::SystemError(err as i32))?;
    let nonblock_flags = OFlag::from_bits_truncate(current_flags) | OFlag::O_NONBLOCK;
    fcntl(master.as_fd(), FcntlArg::F_SETFL(nonblock_flags))
        .map_err(|err| BridgeError::SystemError(err as i32))?;

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();

    let mut frame = [0u8; 3 + PTY_MAX_PAYLOAD];
    let mut frame_length: usize = 0;
    let mut pending = vec![0u8; PTY_MAX_PENDING];
    let mut pending_length: usize = 0;
    let mut output = [0u8; OUTPUT_BUFFER_BYTES];

    let mut input_open = true;
    let mut wait_status: Option<WaitStatus> = None;
    let mut protocol_error = false;
    let mut hangup_at: Option<Instant> = None;
    let hangup_grace = Duration::from_millis(PTY_HANGUP_GRACE_MS);

    loop {
        if wait_status.is_none()
            && let Ok(status) = waitpid(child, Some(WaitPidFlag::WNOHANG))
            && status != WaitStatus::StillAlive
        {
            wait_status = Some(status);
        }

        let master_events = if pending_length > 0 {
            PollFlags::POLLIN | PollFlags::POLLOUT
        } else {
            PollFlags::POLLIN
        };
        // Stop reading input while the shell is not consuming it: the agent feels the backpressure.
        let poll_stdin = input_open && pending_length + frame.len() <= PTY_MAX_PENDING;
        let timeout = if wait_status.is_some() {
            PollTimeout::ZERO
        } else {
            PollTimeout::from(POLL_INTERVAL_MS)
        };

        let (master_revents, stdin_revents) = {
            let mut poll_fds = [
                PollFd::new(master.as_fd(), master_events),
                PollFd::new(stdin.as_fd(), PollFlags::POLLIN),
            ];
            let slice = if poll_stdin {
                &mut poll_fds[..2]
            } else {
                &mut poll_fds[..1]
            };
            match poll(slice, timeout) {
                Ok(_) => (
                    poll_fds[0].revents().unwrap_or_else(PollFlags::empty),
                    if poll_stdin {
                        poll_fds[1].revents().unwrap_or_else(PollFlags::empty)
                    } else {
                        PollFlags::empty()
                    },
                ),
                Err(Errno::EINTR) => (PollFlags::empty(), PollFlags::empty()),
                Err(_) => break,
            }
        };

        if master_revents.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR) {
            match unistd::read(master.as_fd(), &mut output) {
                Ok(0) => break,
                Ok(got) => {
                    if write_all_fd(&stdout, &output[..got]).is_err() {
                        break;
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(_) => break,
            }
        } else if wait_status.is_some() {
            break;
        }

        if master_revents.contains(PollFlags::POLLOUT) && pending_length > 0 {
            match unistd::write(master.as_fd(), &pending[..pending_length]) {
                Ok(written) if written > 0 => {
                    pending.copy_within(written..pending_length, 0);
                    pending_length -= written;
                }
                Ok(_) => {}
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(_) => break,
            }
        }

        if stdin_revents.intersects(
            PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL,
        ) {
            match unistd::read(&stdin, &mut frame[frame_length..]) {
                Err(Errno::EINTR) => continue,
                Ok(0) | Err(_) => {
                    input_open = false;
                }
                Ok(got) => {
                    frame_length += got;
                    loop {
                        let consumed = match decode_frame(&frame[..frame_length]) {
                            FrameDecodeResult::NeedMore => break,
                            FrameDecodeResult::ProtocolError => {
                                protocol_error = true;
                                break;
                            }
                            FrameDecodeResult::Frame { command, consumed } => {
                                match command {
                                    FrameCommand::Input(payload) => {
                                        if pending_length + payload.len() > PTY_MAX_PENDING {
                                            protocol_error = true;
                                            break;
                                        }
                                        pending[pending_length..pending_length + payload.len()]
                                            .copy_from_slice(payload);
                                        pending_length += payload.len();
                                    }
                                    FrameCommand::Resize { cols, rows } => {
                                        let next = Winsize {
                                            ws_row: rows,
                                            ws_col: cols,
                                            ws_xpixel: 0,
                                            ws_ypixel: 0,
                                        };
                                        unsafe {
                                            libc::ioctl(
                                                master.as_raw_fd(),
                                                libc::TIOCSWINSZ,
                                                &next,
                                            );
                                        }
                                    }
                                }
                                consumed
                            }
                        };
                        frame.copy_within(consumed..frame_length, 0);
                        frame_length -= consumed;
                    }
                    if protocol_error {
                        break;
                    }
                }
            }
        }

        if !input_open && pending_length == 0 && wait_status.is_none() && hangup_at.is_none() {
            hangup_at = Some(Instant::now());
            let _ = killpg(child, Signal::SIGHUP);
        }

        if hangup_at.is_some_and(|at| at.elapsed() > hangup_grace) {
            let _ = killpg(child, Signal::SIGKILL);
            break;
        }
    }

    drop(master);

    if wait_status.is_none() {
        let _ = killpg(child, Signal::SIGHUP);
        for _ in 0..REAP_POLL_ATTEMPTS {
            match waitpid(child, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) => {
                    std::thread::sleep(Duration::from_millis(REAP_POLL_INTERVAL_MS));
                }
                Ok(status) => {
                    wait_status = Some(status);
                    break;
                }
                Err(Errno::EINTR) => continue,
                Err(_) => break,
            }
        }
        if wait_status.is_none() {
            match waitpid(child, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) => {
                    let _ = killpg(child, Signal::SIGKILL);
                    loop {
                        match waitpid(child, None) {
                            Ok(WaitStatus::StillAlive) => {}
                            Ok(status) => {
                                wait_status = Some(status);
                                break;
                            }
                            Err(Errno::EINTR) => continue,
                            Err(_) => break,
                        }
                    }
                }
                Ok(status) => wait_status = Some(status),
                Err(_) => {}
            }
        }
    }

    if protocol_error {
        return Err(BridgeError::ProtocolError);
    }

    Ok(wait_status.map(status_to_exit_code).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::unistd::Pid;

    #[test]
    fn parse_dimension_enforces_bounds() {
        assert_eq!(parse_dimension("1"), Some(1));
        assert_eq!(parse_dimension("80"), Some(80));
        assert_eq!(parse_dimension("1000"), Some(1000));
        assert_eq!(parse_dimension("0"), None);
        assert_eq!(parse_dimension("1001"), None);
        assert_eq!(parse_dimension("-1"), None);
        assert_eq!(parse_dimension(""), None);
        assert_eq!(parse_dimension("80x"), None);
        assert_eq!(parse_dimension("abc"), None);
    }

    #[test]
    fn decode_frame_handles_partial_valid_and_protocol_errors() {
        assert_eq!(decode_frame(&[]), FrameDecodeResult::NeedMore);
        assert_eq!(decode_frame(&[0, 0]), FrameDecodeResult::NeedMore);
        assert_eq!(
            decode_frame(&[0, 0, 4, b'l', b's']),
            FrameDecodeResult::NeedMore
        );

        let input = [0, 0, 3, b'l', b's', b'\n', 1, 0];
        assert_eq!(
            decode_frame(&input),
            FrameDecodeResult::Frame {
                command: FrameCommand::Input(b"ls\n"),
                consumed: 6,
            }
        );

        let resize = [1, 0, 4, 0, 120, 0, 40];
        assert_eq!(
            decode_frame(&resize),
            FrameDecodeResult::Frame {
                command: FrameCommand::Resize {
                    cols: 120,
                    rows: 40
                },
                consumed: 7,
            }
        );

        // Zero payload, oversized payload (>4096), unknown type, bad resize length/dimensions.
        assert_eq!(decode_frame(&[0, 0, 0]), FrameDecodeResult::ProtocolError);
        assert_eq!(decode_frame(&[0, 16, 1]), FrameDecodeResult::ProtocolError);
        assert_eq!(
            decode_frame(&[2, 0, 1, 0]),
            FrameDecodeResult::ProtocolError
        );
        assert_eq!(
            decode_frame(&[1, 0, 3, 0, 80, 0]),
            FrameDecodeResult::ProtocolError
        );
        assert_eq!(
            decode_frame(&[1, 0, 4, 0, 0, 0, 24]),
            FrameDecodeResult::ProtocolError
        );
        assert_eq!(
            decode_frame(&[1, 0, 4, 0x03, 0xE9, 0, 24]),
            FrameDecodeResult::ProtocolError
        );
    }

    #[test]
    fn status_to_exit_code_matches_shell_and_signal_conventions() {
        let pid = Pid::from_raw(1234);
        assert_eq!(status_to_exit_code(WaitStatus::Exited(pid, 0)), 0);
        assert_eq!(status_to_exit_code(WaitStatus::Exited(pid, 42)), 42);
        assert_eq!(
            status_to_exit_code(WaitStatus::Signaled(pid, Signal::SIGHUP, false)),
            129
        );
        assert_eq!(
            status_to_exit_code(WaitStatus::Signaled(pid, Signal::SIGKILL, false)),
            137
        );
        assert_eq!(status_to_exit_code(WaitStatus::StillAlive), 1);
    }

    #[test]
    fn run_pty_bridge_rejects_invalid_config_before_fork() {
        let bad_cols = PtyBridgeConfig {
            cols: 0,
            rows: 24,
            shell: OsString::from("/bin/sh"),
            args: vec![OsString::from("/bin/sh")],
        };
        assert_eq!(run_pty_bridge(bad_cols), Err(BridgeError::InvalidArgs));

        let bad_shell = PtyBridgeConfig {
            cols: 80,
            rows: 24,
            shell: OsString::from("bin/sh"),
            args: vec![OsString::from("bin/sh")],
        };
        assert_eq!(run_pty_bridge(bad_shell), Err(BridgeError::InvalidArgs));

        let nul_arg = PtyBridgeConfig {
            cols: 80,
            rows: 24,
            shell: OsString::from("/bin/sh"),
            args: vec![OsString::from("/bin/sh"), OsString::from("a\0b")],
        };
        assert_eq!(run_pty_bridge(nul_arg), Err(BridgeError::InvalidArgs));
    }
}
