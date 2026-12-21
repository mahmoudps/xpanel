//! One command that changes the server at a time: `flock` on `/run/xpanel-inplace.lock`. A second
//! one refuses at once; the lock goes with the process, however it ends.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};

use super::model::Host;
use super::system::LOCK_FILE;
use crate::error::{LifecycleError, Result};

pub struct RunLock {
    _held: Flock<fs::File>,
}

pub fn acquire(host: &dyn Host) -> Result<RunLock> {
    let path = host.path(Path::new(LOCK_FILE));
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)
            .map_err(|e| LifecycleError::io(format!("create {}", dir.display()), e))?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| LifecycleError::io(format!("open {LOCK_FILE}"), e))?;
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(held) => Ok(RunLock { _held: held }),
        Err((_, Errno::EWOULDBLOCK)) => Err(LifecycleError::lock_busy(
            "INPLACE_LOCK_BUSY",
            "another in-place command is changing this server",
        )),
        Err((_, errno)) => Err(LifecycleError::io(
            format!("lock {LOCK_FILE}"),
            std::io::Error::from(errno),
        )),
    }
}
