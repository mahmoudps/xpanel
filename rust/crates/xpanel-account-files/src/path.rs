use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag};
use nix::sys::stat::{Mode, fchmod, fstat};
use nix::unistd::UnlinkatFlags;
use time::OffsetDateTime;
use uuid::Uuid;
use xpanel_core::ErrorCode;
use xpanel_core::file_names::{on_disk, text};
use xpanel_core::protocol::{FileEntry, FileEntryKind};

use crate::error::{HelperError, HelperResult};
use crate::syscall::{entry_name, fstatat, is_dir_mode, is_lnk_mode, unlinkat, xp_openat2};

pub const XP_MAX_PATH_BYTES: usize = 4096;
pub const XP_MAX_TREE_DEPTH: usize = 32;
pub const XP_NAME_MAX: usize = 255;
pub const XP_STALE_STAGING_SECONDS: i64 = 3600;

/// The length of a name or path on the disk, where the kernel's limits apply.
pub fn disk_len(path: &str) -> usize {
    on_disk(path).as_os_str().len()
}

pub fn assert_safe_rel_path(path: &str, allow_empty: bool) -> HelperResult<()> {
    if disk_len(path) > XP_MAX_PATH_BYTES {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "invalid account-relative path",
        ));
    }
    if path.is_empty() {
        if allow_empty {
            return Ok(());
        }
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "path is required",
        ));
    }
    let bytes = path.as_bytes();
    if bytes[0] == b'/' || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "path must be relative to the account home",
        ));
    }
    for &b in bytes {
        if b < 0x20 || b == 0x7f || b == b'\\' {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EACCES,
                if b == b'\\' {
                    "a file whose name has a backslash is changed over SFTP or in the terminal"
                } else {
                    "path must be relative to the account home"
                },
            ));
        }
    }
    // A second spelling of a name would pass the checks that compare two paths.
    if text(on_disk(path).as_os_str().as_bytes()) != path {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "invalid account-relative path",
        ));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EACCES,
                "path traversal outside the account home is forbidden",
            ));
        }
    }
    if path == ".trash" || path.starts_with(".trash/") {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "trash contents are accessible only through trash operations",
        ));
    }
    Ok(())
}

pub fn split_rel_path(path: &str) -> HelperResult<(&str, &str)> {
    match path.rfind('/') {
        None => {
            if disk_len(path) > XP_NAME_MAX {
                return Err(HelperError::new(
                    ErrorCode::Validation,
                    libc::ENAMETOOLONG,
                    "file name exceeds NAME_MAX",
                ));
            }
            Ok((".", path))
        }
        Some(idx) => {
            let parent = &path[..idx];
            let name = &path[idx + 1..];
            if parent.is_empty()
                || disk_len(parent) > XP_MAX_PATH_BYTES
                || name.is_empty()
                || disk_len(name) > XP_NAME_MAX
            {
                return Err(HelperError::new(
                    ErrorCode::Validation,
                    libc::EINVAL,
                    "invalid path segment length",
                ));
            }
            Ok((parent, name))
        }
    }
}

pub fn rel_path_within(candidate: &str, base: &str) -> bool {
    if let Some(rest) = candidate.strip_prefix(base) {
        rest.is_empty() || rest.starts_with('/')
    } else {
        false
    }
}

pub fn open_confined_dir(
    home_dirfd: BorrowedFd<'_>,
    rel_dir: &str,
    expected_uid: u32,
) -> HelperResult<OwnedFd> {
    let fd = if rel_dir.is_empty() || rel_dir == "." {
        home_dirfd
            .try_clone_to_owned()
            .map_err(|e| HelperError::from_io(&e, "dup home_dirfd failed"))?
    } else {
        match xp_openat2(
            home_dirfd,
            rel_dir,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
            0,
        ) {
            Ok(fd) => fd,
            Err(mut err) => {
                if err == Errno::ENOTDIR
                    && let Ok(lst) = fstatat(home_dirfd, rel_dir, AtFlags::AT_SYMLINK_NOFOLLOW)
                    && is_lnk_mode(lst.st_mode)
                {
                    err = Errno::ELOOP;
                }
                return Err(HelperError::from_nix(err, "openat2 directory failed"));
            }
        }
    };

    let st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat directory failed"))?;
    if !is_dir_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::NotFound,
            libc::ENOTDIR,
            "target path is not a directory",
        ));
    }
    if st.st_uid != expected_uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "directory owner UID does not match account UID",
        ));
    }
    Ok(fd)
}

pub fn format_iso8601_utc(sec: i64, nsec: i64) -> String {
    let dt = OffsetDateTime::from_unix_timestamp(sec).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let year = if dt.year() > 0 {
        (dt.year() as u32) % 10_000
    } else {
        1970
    };
    let month = dt.month() as u8;
    let day = dt.day();
    let hour = dt.hour();
    let minute = dt.minute();
    let second = dt.second();
    let ms = if nsec >= 0 {
        (nsec / 1_000_000) % 1000
    } else {
        0
    };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

pub fn validate_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if i == 8 || i == 13 || i == 18 || i == 23 {
            if c != b'-' {
                return false;
            }
            continue;
        }
        if i == 14 {
            if c != b'4' {
                return false;
            }
            continue;
        }
        if i == 19 {
            if !matches!(c, b'8' | b'9' | b'a' | b'b' | b'A' | b'B') {
                return false;
            }
            continue;
        }
        if !c.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub fn generate_uuid_v4() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

pub fn generate_random_hex() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    let mut out = String::with_capacity(16);
    for &b in &bytes[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn file_entry_value(
    name: &str,
    rel_path: &str,
    kind: FileEntryKind,
    size_bytes: u64,
    mode: u32,
    mtime_sec: i64,
    mtime_nsec: i64,
) -> HelperResult<serde_json::Value> {
    let entry = FileEntry {
        name: name.to_string(),
        path: rel_path.to_string(),
        kind,
        size_bytes,
        mode: mode & 0o7777,
        mtime: format_iso8601_utc(mtime_sec, mtime_nsec),
    };
    serde_json::to_value(entry).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize file entry",
        )
    })
}

pub fn discard_tree_at(parent_fd: BorrowedFd<'_>, name: &str, depth: usize) {
    if depth > XP_MAX_TREE_DEPTH + 1 {
        return;
    }
    match unlinkat(parent_fd, name, UnlinkatFlags::NoRemoveDir) {
        Ok(()) => return,
        Err(Errno::EISDIR) => {}
        Err(_) => return,
    }
    let Ok(fd) = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    ) else {
        return;
    };
    let _ = fchmod(fd.as_fd(), Mode::from_bits_truncate(0o700));
    let Ok(scan_fd) = fd.as_fd().try_clone_to_owned() else {
        return;
    };
    let Ok(mut dir) = Dir::from_fd(scan_fd) else {
        return;
    };
    for entry_res in dir.iter() {
        let Ok(entry) = entry_res else {
            break;
        };
        let child = entry_name(&entry);
        if child != "." && child != ".." {
            discard_tree_at(fd.as_fd(), &child, depth + 1);
        }
    }
    drop(dir);
    drop(fd);
    let _ = unlinkat(parent_fd, name, UnlinkatFlags::RemoveDir);
}

pub fn sweep_stale_staging(parent_fd: BorrowedFd<'_>, name: &str) {
    let Ok(st) = fstatat(parent_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) else {
        return;
    };
    let now_sec = OffsetDateTime::now_utc().unix_timestamp();
    if now_sec - st.st_mtime >= XP_STALE_STAGING_SECONDS {
        discard_tree_at(parent_fd, name, 0);
    }
}

pub struct StagingGuard<'a> {
    parent_fd: BorrowedFd<'a>,
    pub name: String,
    active: bool,
}

impl<'a> StagingGuard<'a> {
    pub fn new(parent_fd: BorrowedFd<'a>, name: String) -> Self {
        Self {
            parent_fd,
            name,
            active: true,
        }
    }

    pub fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            discard_tree_at(self.parent_fd, &self.name, 0);
        }
    }
}
