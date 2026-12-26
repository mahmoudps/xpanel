//! Room kept on the disk of the panel's state, so a full disk still leaves an administrator a
//! panel that takes a sign-in, opens the alert and frees space.

use std::io;
use std::path::Path;

use nix::fcntl::{FallocateFlags, fallocate};

/// The size of the file that holds the room.
const ROOM: u64 = 32 * 1024 * 1024;
const FILE: &str = "disk-room";

/// Gives the room back when the disk is full, and holds it again once the disk has space.
/// `true` when it was given back now.
pub fn tick(state_dir: &Path, free: u64) -> io::Result<bool> {
    let file = state_dir.join(FILE);
    if free < ROOM / 2 {
        return match std::fs::remove_file(&file) {
            Ok(()) => {
                // The blocks are free for the others once the removal itself is on the disk.
                std::fs::File::open(state_dir)?.sync_all()?;
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
    }
    if spare(free) && !file.exists() {
        let held = std::fs::File::create_new(&file).and_then(|f| {
            fallocate(&f, FallocateFlags::empty(), 0, ROOM as libc::off_t).map_err(io::Error::from)
        });
        if held.is_err() {
            let _ = std::fs::remove_file(&file);
        }
        held?;
    }
    Ok(false)
}

/// Whether the disk has so much space that taking the room does not matter.
pub fn spare(free: u64) -> bool {
    free >= 8 * ROOM
}

/// The bytes a program without root's reserve can still write on the disk of `dir`.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let fs = nix::sys::statvfs::statvfs(dir)?;
    Ok(fs.blocks_available() * fs.fragment_size())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn the_room_is_given_back_on_a_full_disk_and_held_again_with_space() {
        let dir = crate::test_dir::TestDir::new("xpanel-disk-room");
        let file = dir.join(FILE);
        assert!(!tick(&dir, 8 * ROOM).unwrap());
        // Real blocks, not a hole.
        assert!(file.metadata().unwrap().blocks() * 512 >= ROOM);
        // It stays while the disk fills, and goes once.
        assert!(!tick(&dir, ROOM).unwrap());
        assert!(file.exists());
        assert!(tick(&dir, 0).unwrap());
        assert!(!file.exists());
        assert!(!tick(&dir, 0).unwrap());
        // What was given back alone does not take it again.
        assert!(!tick(&dir, 2 * ROOM).unwrap());
        assert!(!file.exists());
    }
}
