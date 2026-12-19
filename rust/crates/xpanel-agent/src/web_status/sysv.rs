//! APR's System V backend stores the requested payload length in a marker
//! and the Apache records in a separate segment (apr/shmem/unix/shm.c).
use super::{HEADER, MAX_SLOTS, PROCESS, SCOREBOARD, WORKER, apr_hash, parent_maps};
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::ptr;

#[derive(Debug, PartialEq, Eq)]
struct Segment {
    key: libc::key_t,
    id: libc::c_int,
    length: usize,
    inode: u64,
    device: u64,
}

impl Segment {
    fn lookup(marker: &Path, owner: u32) -> Option<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(marker)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file()
            || meta.uid() != owner
            || meta.nlink() != 1
            || meta.len() != 8
            || !matches!(meta.mode() & 0o7777, 0o600 | 0o644)
        {
            return None;
        }
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes).ok()?;
        let length = usize::try_from(u64::from_ne_bytes(bytes)).ok()?;
        let rows = length.checked_sub(HEADER)?;
        if !rows.is_multiple_of(PROCESS + WORKER)
            || !(1..=MAX_SLOTS).contains(&(rows / (PROCESS + WORKER)))
        {
            return None;
        }
        // ftok uses the device and inode. Resolve the file we checked, not a second pathname lookup.
        let fd = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        // SAFETY: fd is terminated and the opened file is held for this call.
        let key = unsafe { libc::ftok(fd.as_ptr(), apr_hash() as libc::c_int) };
        if key == -1 || key == libc::IPC_PRIVATE {
            return None;
        }
        // SAFETY: lookup only. Never request creation, write permission or a private segment.
        let id = unsafe { libc::shmget(key, length, 0o400) };
        (id >= 0).then_some(Self {
            key,
            id,
            length,
            inode: meta.ino(),
            device: meta.dev(),
        })
    }

    fn mapped_by(&self, maps: &str, page: usize) -> bool {
        let Some(span) = self.length.checked_next_multiple_of(page) else {
            return false;
        };
        let name = format!("/SYSV{:08x}", self.key as u32);
        let mut matches = maps.lines().filter_map(|line| {
            let mut columns = line.split_ascii_whitespace();
            let range = columns.next()?;
            if columns.next()? != "rw-s" || columns.next()? != "00000000" {
                return None;
            }
            let id = columns.nth(1)?.parse::<i32>().ok()?;
            if id != self.id
                || columns.next()? != name
                || columns.next()? != "(deleted)"
                || columns.next().is_some()
            {
                return None;
            }
            let (lo, hi) = range.split_once('-')?;
            usize::from_str_radix(hi, 16)
                .ok()?
                .checked_sub(usize::from_str_radix(lo, 16).ok()?)
        });
        matches.next() == Some(span) && matches.next().is_none()
    }

    fn authorized(&self, owner: u32, pid: u32) -> bool {
        let mut stat = std::mem::MaybeUninit::<libc::shmid_ds>::uninit();
        // SAFETY: IPC_STAT initializes the structure on success. No segment data is accessed here.
        if unsafe { libc::shmctl(self.id, libc::IPC_STAT, stat.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: shmctl succeeded above.
        let stat = unsafe { stat.assume_init() };
        stat.shm_perm.uid == owner
            && stat.shm_perm.cuid == owner
            && stat.shm_perm.mode == 0o600
            && stat.shm_segsz == self.length
            && stat.shm_nattch > 0
            && u32::try_from(stat.shm_cpid) == Ok(pid)
    }
}

struct Attachment(*const u8);
impl Drop for Attachment {
    fn drop(&mut self) {
        // SAFETY: this guard owns exactly one successful attachment.
        unsafe {
            libc::shmdt(self.0.cast());
        }
    }
}

pub(super) fn read(pid: u32, maps: &str) -> Option<Vec<u8>> {
    snapshot(Path::new(SCOREBOARD), 0, pid, maps)
}

fn snapshot(marker: &Path, owner: u32, pid: u32, maps: &str) -> Option<Vec<u8>> {
    let segment = Segment::lookup(marker, owner)?;
    // SAFETY: sysconf has no pointer arguments.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    if !page.is_power_of_two() || !segment.mapped_by(maps, page) || !segment.authorized(owner, pid)
    {
        return None;
    }
    // SAFETY: let the kernel choose the address, with read-only access to the verified segment.
    let address = unsafe { libc::shmat(segment.id, ptr::null(), libc::SHM_RDONLY) };
    if address == libc::MAP_FAILED {
        return None;
    }
    let attachment = Attachment(address.cast());
    if address.is_null() || !segment.authorized(owner, pid) {
        return None;
    }
    // Workers update these records concurrently. Never borrow the shared mapping as a Rust slice.
    let mut payload = vec![0; segment.length];
    let copy = |payload: &mut [u8], start: usize, length: usize| {
        assert_eq!(payload.len(), segment.length);
        for (i, dst) in payload[start..start + length].iter_mut().enumerate() {
            // SAFETY: the attachment stays live. Its fixed length was checked against the
            // kernel after attaching, and the destination slice has the same bounds.
            *dst = unsafe { attachment.0.wrapping_add(start + i).read_volatile() };
        }
    };
    copy(&mut payload, 0, 12);
    copy(&mut payload, 16, 8);
    let slots = super::prefork_slots(&payload)?;
    let mut active = 0;
    for slot in 0..slots {
        let parent = HEADER + slot * PROCESS;
        copy(&mut payload, parent, 9);
        let record = HEADER + slots * PROCESS + slot * WORKER;
        copy(&mut payload, record + 20, 1);
        copy(&mut payload, record + 32, 16);
        let status = super::worker_status(payload[record + 20])?;
        if u32::from_ne_bytes(super::word(&payload, parent)?) == 0
            || !matches!(status, 'R' | 'W' | 'L' | 'D')
        {
            continue;
        }
        active += 1;
        if status == 'R' || active > super::MAX_ROWS {
            continue;
        }
        copy(&mut payload, record + 64, 8);
        copy(&mut payload, record + 152, 96);
        copy(&mut payload, record + 272, 64);
        // Discard the details if the worker has moved on during the sample.
        let before = payload[record + 20];
        copy(&mut payload, record + 20, 1);
        if before != payload[record + 20] {
            payload[record + 64..record + WORKER].fill(0);
        }
    }
    if Segment::lookup(marker, owner)? != segment
        || !segment.authorized(owner, pid)
        || !segment.mapped_by(&parent_maps(pid)?, page)
    {
        return None;
    }
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_a_single_matching_writable_parent_mapping_identifies_the_scoreboard() {
        let segment = Segment {
            id: 12,
            key: 0x7d010002,
            length: 29008,
            inode: 9,
            device: 1,
        };
        let row = "1000-9000 rw-s 00000000 00:01 12 /SYSV7d010002 (deleted)";
        assert!(segment.mapped_by(row, 4096));
        for other in [
            row.replace("9000", "8000"),
            row.replace("rw-s", "r--s"),
            row.replace("00000000", "00001000"),
            row.replace(" 12 ", " 13 "),
            row.replace("7d010002", "7d010003"),
            row.replace("(deleted)", "other"),
            format!("{row}\n{row}"),
        ] {
            assert!(!segment.mapped_by(&other, 4096));
        }
    }

    struct Fixture(libc::c_int);

    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: this test exclusively created the segment below.
            unsafe {
                libc::shmctl(self.0, libc::IPC_RMID, ptr::null_mut());
            }
        }
    }

    #[test]
    fn a_private_apr_segment_requires_a_matching_marker_owner_size_and_creator() {
        let dir = TestDir::new("xpanel-scoreboard");
        let marker = dir.join("status");
        let size = HEADER + 77 * (PROCESS + WORKER);
        fs::write(&marker, (size as u64).to_ne_bytes()).unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
        let path = CString::new(marker.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: path is a NUL-terminated test path, with the project byte APR derives for this file.
        let key = unsafe { libc::ftok(path.as_ptr(), 0x7d) };
        assert!(!matches!(key, -1 | libc::IPC_PRIVATE));
        // SAFETY: IPC_EXCL prevents opening or replacing a pre-existing segment.
        let id = unsafe { libc::shmget(key, size, libc::IPC_CREAT | libc::IPC_EXCL | 0o600) };
        assert!(id >= 0);
        let fixture = Fixture(id);
        // SAFETY: the synthetic Apache parent writes only to the fixture it just created.
        let raw = unsafe { libc::shmat(fixture.0, ptr::null(), 0) };
        assert_ne!(raw, libc::MAP_FAILED);
        let attachment = Attachment(raw.cast());
        assert!(!raw.is_null());
        // SAFETY: the test segment spans 29008 bytes and is zeroed on creation.
        unsafe {
            raw.cast::<u32>().write(77);
            raw.cast::<u32>().add(1).write(1);
            raw.cast::<u64>().add(2).write(1_000_000);
            raw.cast::<u8>().add(HEADER + 77 * PROCESS + 20).write(2);
            raw.cast::<u8>()
                .add(HEADER + 77 * PROCESS + 152)
                .write(b'X');
        }
        let owner = fs::metadata(&marker).unwrap().uid();
        let pid = std::process::id();
        let maps = parent_maps(pid).unwrap();
        let data = snapshot(&marker, owner, pid, &maps).unwrap();
        assert_eq!(data[HEADER + 77 * PROCESS + 152], 0);
        let report = super::super::parse_apache(&data, 2_000_000, "2.4.62").unwrap();
        assert_eq!(report["scoreboard"], format!("_{}", ".".repeat(76)));
        assert!(snapshot(&marker, owner, pid, "").is_none());
        assert!(snapshot(&marker, owner, pid + 1, &maps).is_none());
        assert!(snapshot(&marker, owner ^ 1, pid, &maps).is_none());
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(snapshot(&marker, owner, pid, &maps).is_none());
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        for n in [
            0,
            u64::MAX,
            HEADER as u64,
            (HEADER + PROCESS + WORKER) as u64,
            size as u64 + 1,
        ] {
            fs::write(&marker, n.to_ne_bytes()).unwrap();
            assert!(snapshot(&marker, owner, pid, &maps).is_none());
        }
        fs::write(&marker, (size as u64).to_ne_bytes()).unwrap();
        drop(attachment);
        assert!(snapshot(&marker, owner, pid, &maps).is_none());
    }
}
