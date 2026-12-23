//! Debian's package locks, as other programs hold them: read, never taken.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The locks a package step needs. None of them exists on a dnf system, whose dnf waits by itself
/// for another dnf.
pub(super) struct PackageLocks {
    pub(super) paths: Vec<PathBuf>,
    /// How long a step waits for them.
    pub(super) limit: Duration,
    pub(super) poll: Duration,
}

impl Default for PackageLocks {
    fn default() -> Self {
        Self {
            paths: [
                "/var/lib/dpkg/lock-frontend",
                "/var/lib/dpkg/lock",
                "/var/lib/apt/lists/lock",
                "/var/cache/apt/archives/lock",
            ]
            .map(PathBuf::from)
            .to_vec(),
            limit: Duration::from_secs(600),
            poll: Duration::from_secs(1),
        }
    }
}

pub(super) struct Holder {
    pub(super) program: String,
    pub(super) pid: i32,
    pub(super) lock: String,
}

impl PackageLocks {
    /// The first of the locks another program holds, with that program.
    pub(super) fn holder(&self) -> Option<Holder> {
        self.paths.iter().find_map(|path| {
            let pid = locked_by(path)?;
            let program = std::fs::read_to_string(format!("/proc/{pid}/comm"));
            Some(Holder {
                program: program.map_or_else(|_| "unknown".to_owned(), |p| p.trim().to_owned()),
                pid,
                lock: path.display().to_string(),
            })
        })
    }
}

/// The process that holds the record lock apt and dpkg take on `path`.
fn locked_by(path: &Path) -> Option<i32> {
    let file = File::open(path).ok()?;
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    // F_GETLK only asks who would block this lock.
    let asked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) } == 0;
    (asked && lock.l_type != libc::F_UNLCK as libc::c_short).then_some(lock.l_pid)
}
