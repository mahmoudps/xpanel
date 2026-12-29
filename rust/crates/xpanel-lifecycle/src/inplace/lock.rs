//! One command that changes the server at a time: `flock` on `/run/xpanel-inplace.lock`. A second
//! one refuses at once; the lock goes with the process, however it ends. Its holder has a
//! temporary folder of its own ([`TEMP_DIR`]), which every program it starts uses and which goes
//! with the lock; what a killed command left there, the next one removes.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};

use super::model::Host;
use super::snapshot;
use super::system::{LOCK_FILE, OWN_TEMP, TEMP_DIR};
use crate::error::{LifecycleError, Result};

pub struct RunLock {
    temp: PathBuf,
    _held: Flock<fs::File>,
}

impl RunLock {
    fn new(host: &dyn Host, held: Flock<fs::File>) -> Result<Self> {
        let lock = RunLock {
            temp: host.path(Path::new(TEMP_DIR)),
            _held: held,
        };
        let made = || {
            lock.empty()
                .and_then(|()| fs::create_dir_all(&lock.temp))
                // As /tmp: the programs' own users write there too, and none removes another's file.
                .and_then(|()| fs::set_permissions(&lock.temp, fs::Permissions::from_mode(0o1777)))
        };
        made()
            .or_else(|e| match e.kind() {
                // A disk that filled in a run leaves the room the run held, and the return needs it.
                ErrorKind::StorageFull => {
                    snapshot::give_reserve(host);
                    made()
                }
                _ => Err(e),
            })
            .map_err(|e| LifecycleError::io(format!("make {TEMP_DIR}"), e))?;
        if host.root() == Path::new("/") {
            OWN_TEMP.store(true, Ordering::Relaxed);
        }
        Ok(lock)
    }

    fn empty(&self) -> std::io::Result<()> {
        match fs::remove_dir_all(&self.temp) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        OWN_TEMP.store(false, Ordering::Relaxed);
        let _ = self.empty();
    }
}

/// Whether a command that changes the server runs now.
pub fn is_held(host: &dyn Host) -> bool {
    fs::File::open(host.path(Path::new(LOCK_FILE))).is_ok_and(|file| {
        let taken = Flock::lock(file, FlockArg::LockSharedNonblock);
        matches!(taken, Err((_, Errno::EWOULDBLOCK)))
    })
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
        Ok(held) => RunLock::new(host, held),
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
