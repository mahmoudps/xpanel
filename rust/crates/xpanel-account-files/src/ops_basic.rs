use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use nix::dir::{Dir, Type};
use nix::errno::Errno;
use nix::fcntl::{AtFlags, Flock, FlockArg, OFlag, RenameFlags};
use nix::sys::stat::{FileStat, Mode, fchmod, fstat, fstatat, mkdirat};
use nix::unistd::{UnlinkatFlags, fsync, getpid, syncfs, unlinkat};
use serde_json::Value;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{
    FileBytes, FileEntry, FileEntryKind, FileText, FolderView, MAX_BINARY_BYTES, MAX_COPY_BYTES,
};

use crate::error::{HelperError, HelperResult};
use crate::path::{
    StagingGuard, XP_MAX_TREE_DEPTH, assert_safe_rel_path, file_entry_value, format_iso8601_utc,
    generate_random_hex, open_confined_dir, rel_path_within, split_rel_path, sweep_stale_staging,
};
use crate::syscall::{is_dir_mode, is_lnk_mode, is_reg_mode, xp_openat2, xp_renameat2};

pub const XP_COPY_LIMIT_MESSAGE: &str = "copy exceeds the entry or 128 MiB size limit";

pub fn skipped_tree_name(name: &str) -> bool {
    name == "." || name == ".." || name.starts_with(".xpanel-tmp-")
}

pub fn require_managed_entry(st: &FileStat, uid: u32) -> HelperResult<()> {
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "entry owner UID does not match account UID",
        ));
    }
    if is_lnk_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::ELOOP,
            "symbolic links cannot be moved or copied",
        ));
    }
    if is_reg_mode(st.st_mode) && st.st_nlink > 1 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EMLINK,
            "hardlinked files cannot be moved or copied",
        ));
    }
    if !is_reg_mode(st.st_mode) && !is_dir_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "special files cannot be moved or copied",
        ));
    }
    Ok(())
}

pub fn respond_entry_at(dir_fd: BorrowedFd<'_>, name: &str, rel_path: &str) -> HelperResult<Value> {
    let st = fstatat(dir_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(|e| {
        HelperError::new(
            ErrorCode::ServiceUnavailable,
            e as i32,
            "result entry could not be read; outcome requires inspection",
        )
    })?;
    if !is_reg_mode(st.st_mode) && !is_dir_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::ServiceUnavailable,
            libc::EAGAIN,
            "result entry changed during the operation; outcome requires inspection",
        ));
    }
    let is_dir = is_dir_mode(st.st_mode);
    file_entry_value(
        name,
        rel_path,
        if is_dir {
            FileEntryKind::Directory
        } else {
            FileEntryKind::File
        },
        if is_dir { 0 } else { st.st_size.max(0) as u64 },
        st.st_mode,
        st.st_mtime,
        st.st_mtime_nsec,
    )
}

#[derive(Debug, Clone)]
pub struct CopyBudget {
    pub entries: u64,
    pub bytes: u64,
    pub max_entries: u64,
    pub max_bytes: u64,
    pub limit_message: &'static str,
}

impl CopyBudget {
    pub fn add(&mut self, entries: u64, bytes: u64) -> bool {
        let Some(next_entries) = self.entries.checked_add(entries) else {
            return false;
        };
        let Some(next_bytes) = self.bytes.checked_add(bytes) else {
            return false;
        };
        self.entries = next_entries;
        self.bytes = next_bytes;
        self.entries <= self.max_entries && self.bytes <= self.max_bytes
    }
}

pub fn scan_copy_source(
    parent_fd: BorrowedFd<'_>,
    name: &str,
    uid: u32,
    depth: usize,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the copy limit",
        ));
    }
    let st = fstatat(parent_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|e| HelperError::from_nix(e, "fstatat copy source failed"))?;
    require_managed_entry(&st, uid)?;
    let add_bytes = if is_reg_mode(st.st_mode) {
        if st.st_size < 0 {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::EFBIG,
                budget.limit_message,
            ));
        }
        st.st_size as u64
    } else {
        0
    };
    if !budget.add(1, add_bytes) {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            budget.limit_message,
        ));
    }
    if is_reg_mode(st.st_mode) {
        return Ok(());
    }
    let fd = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 copy source directory failed"))?;
    let scan_fd = fd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup copy source failed"))?;
    let mut dir = Dir::from_fd(scan_fd)
        .map_err(|e| HelperError::from_nix(e, "fdopendir copy source failed"))?;
    for entry_res in dir.iter() {
        let entry =
            entry_res.map_err(|e| HelperError::from_nix(e, "readdir copy source failed"))?;
        let child_name = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
            HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "directory entry name is not valid UTF-8",
            )
        })?;
        if !skipped_tree_name(child_name) {
            scan_copy_source(fd.as_fd(), child_name, uid, depth + 1, budget)?;
        }
    }
    Ok(())
}

/// The answer of a folder that is shown whole stays under this, so its JSON fits the agent's cap.
const BROWSE_WHOLE_BYTES: usize = 3 * 1024 * 1024;
/// The names held to reach a late page of a huge folder; the worker may use 64 MiB in all.
const BROWSE_HELD_BYTES: usize = 36 * 1024 * 1024;
const BROWSE_MAX_PAGE_SIZE: u64 = 100;

/// Calls `each` with every entry a listing shows and the type the folder holds for it, if any.
/// Returns how many it left out because their names are not UTF-8.
fn for_each_listed(
    dir_fd: BorrowedFd<'_>,
    path: &str,
    show_hidden: bool,
    mut each: impl FnMut(&str, Option<Type>) -> HelperResult<()>,
) -> HelperResult<u64> {
    let scan_fd = dir_fd
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup directory failed"))?;
    let mut dir =
        Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "fdopendir failed"))?;
    let mut unlisted = 0;
    for entry_res in dir.iter() {
        let entry = entry_res.map_err(|e| HelperError::from_nix(e, "readdir failed"))?;
        let bytes = entry.file_name().to_bytes();
        let Ok(name) = std::str::from_utf8(bytes) else {
            unlisted += u64::from(show_hidden || !bytes.starts_with(b"."));
            continue;
        };
        if name == "." || name == ".." || (path.is_empty() && name == ".trash") {
            continue;
        }
        if name.starts_with(".xpanel-tmp-") {
            sweep_stale_staging(dir_fd, name);
            continue;
        }
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        each(name, entry.file_type())?;
    }
    Ok(unlisted)
}

/// The entry as a listing shows it; `None` when it is gone or is no file, folder or link.
fn listed_entry(dir_fd: BorrowedFd<'_>, path: &str, name: &str) -> HelperResult<Option<FileEntry>> {
    let st = match fstatat(dir_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::ENOENT) => return Ok(None),
        Err(e) => return Err(HelperError::from_nix(e, "fstatat directory child failed")),
    };
    let kind = if is_reg_mode(st.st_mode) {
        FileEntryKind::File
    } else if is_dir_mode(st.st_mode) {
        FileEntryKind::Directory
    } else if is_lnk_mode(st.st_mode) {
        FileEntryKind::Symlink
    } else {
        return Ok(None);
    };
    Ok(Some(FileEntry {
        name: name.to_string(),
        path: if path.is_empty() {
            name.to_string()
        } else {
            format!("{path}/{name}")
        },
        kind,
        size_bytes: if is_reg_mode(st.st_mode) {
            st.st_size.max(0) as u64
        } else {
            0
        },
        mode: st.st_mode & 0o7777,
        mtime: format_iso8601_utc(st.st_mtime, st.st_mtime_nsec),
    }))
}

fn listing_value(listing: impl serde::Serialize) -> HelperResult<Value> {
    serde_json::to_value(listing).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize list",
        )
    })
}

pub fn op_list(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_list_entries: usize,
) -> HelperResult<Value> {
    let Some(path) = req.get("path").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "list requires a string path",
        ));
    };
    let Some(show_hidden) = req.get("showHidden").and_then(Value::as_bool) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "list requires boolean showHidden",
        ));
    };
    assert_safe_rel_path(path, true)?;

    let dir_fd = open_confined_dir(home_dirfd, path, uid)?;
    let mut items: Vec<FileEntry> = Vec::with_capacity(32);
    for_each_listed(dir_fd.as_fd(), path, show_hidden, |name, _| {
        let Some(entry) = listed_entry(dir_fd.as_fd(), path, name)? else {
            return Ok(());
        };
        if items.len() == max_list_entries {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::E2BIG,
                "directory entry count exceeds maxListEntries",
            ));
        }
        items.push(entry);
        Ok(())
    })?;
    items.sort_by(|a, b| a.name.cmp(&b.name));
    listing_value(items)
}

/// The bytes of `text` in a JSON answer.
fn json_len(text: &str) -> usize {
    let one = |b: u8| match b {
        b'"' | b'\\' => 2,
        0..0x20 => 6,
        _ => 1,
    };
    text.bytes().map(one).sum()
}

/// A folder of any size as a page shows it, folders first and then by name: whole, or the page asked
/// for when it holds more than one answer carries. A search covers all of it and is always paged.
pub fn op_browse(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_list_entries: usize,
) -> HelperResult<Value> {
    let number = |key: &str| req.get(key).and_then(Value::as_u64);
    let (Some(path), Some(show_hidden), Some(search), Some(page), Some(page_size)) = (
        req.get("path").and_then(Value::as_str),
        req.get("showHidden").and_then(Value::as_bool),
        req.get("search").and_then(Value::as_str),
        number("page").filter(|page| *page > 0),
        number("pageSize").filter(|size| (1..=BROWSE_MAX_PAGE_SIZE).contains(size)),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "browse requires path, showHidden, search, a page from 1 and a pageSize of 1 to 100",
        ));
    };
    assert_safe_rel_path(path, true)?;
    let search = search.to_lowercase();
    let page_end = usize::try_from(page.saturating_mul(page_size)).unwrap_or(usize::MAX);
    let keep = page_end.max(max_list_entries);
    let path_len = json_len(path);

    let dir_fd = open_confined_dir(home_dirfd, path, uid)?;
    // The first `keep` matches in the order shown. The greatest is on top, so it is the one that goes.
    let mut first: BinaryHeap<(bool, Box<str>)> = BinaryHeap::new();
    let (mut count, mut answer_bytes, mut total, mut held_bytes) = (0usize, 0usize, 0usize, 0usize);
    let unlisted = for_each_listed(dir_fd.as_fd(), path, show_hidden, |name, kind| {
        let folder = match kind {
            Some(Type::Directory) => true,
            Some(Type::File | Type::Symlink) => false,
            Some(_) => return Ok(()),
            // Some filesystems keep no type in the folder.
            None => match listed_entry(dir_fd.as_fd(), path, name)? {
                Some(entry) => entry.kind == FileEntryKind::Directory,
                None => return Ok(()),
            },
        };
        count += 1;
        answer_bytes += 2 * json_len(name) + path_len + 128;
        if !search.is_empty() && !name.to_lowercase().contains(&search) {
            return Ok(());
        }
        total += 1;
        held_bytes += name.len() + 40;
        first.push((!folder, name.into()));
        if first.len() > keep
            && let Some((_, last)) = first.pop()
        {
            held_bytes -= last.len() + 40;
        }
        if held_bytes > BROWSE_HELD_BYTES {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::E2BIG,
                "this page is too far into a very large folder; search for a name instead",
            ));
        }
        Ok(())
    })?;

    let paged = !search.is_empty() || count > max_list_entries || answer_bytes > BROWSE_WHOLE_BYTES;
    let mut shown = first.into_sorted_vec();
    if paged {
        let size = page_size as usize;
        // The last page stands in for one that is gone, as after a deletion.
        let last_page = total.saturating_sub(1) / size;
        let start = (page_end / size - 1).min(last_page) * size;
        shown = shown.into_iter().skip(start).take(size).collect();
    }
    let mut entries = Vec::with_capacity(shown.len());
    for (_, name) in &shown {
        entries.extend(listed_entry(dir_fd.as_fd(), path, name)?);
    }
    listing_value(FolderView {
        entries,
        total: total as u64,
        paged,
        unlisted,
    })
}

pub fn op_read(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_edit_bytes: usize,
) -> HelperResult<Value> {
    let Some(path) = req.get("path").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "read requires a string path",
        ));
    };
    assert_safe_rel_path(path, false)?;

    let fd = xp_openat2(
        home_dirfd,
        path,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 read failed"))?;
    let st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat read failed"))?;
    if !is_reg_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "only regular files can be read",
        ));
    }
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "file owner UID does not match account UID",
        ));
    }
    if st.st_nlink > 1 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EMLINK,
            "hardlinked files are forbidden",
        ));
    }
    if st.st_size < 0 || (st.st_size as u64) > (max_edit_bytes as u64) {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "file exceeds the 1 MiB editor limit",
        ));
    }

    let mut file = File::from(fd);
    let mut buf = Vec::with_capacity((st.st_size as usize).min(max_edit_bytes));
    let mut limited = (&mut file).take((max_edit_bytes + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| HelperError::from_io(&e, "read failed"))?;
    if buf.len() > max_edit_bytes {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "file exceeds the 1 MiB editor limit",
        ));
    }

    let content = String::from_utf8(buf).map_err(|_| {
        HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "file content is not valid UTF-8 text",
        )
    })?;
    let size_bytes = content.len() as u64;
    let payload = FileText {
        path: path.to_string(),
        content,
        size_bytes,
        mtime: format_iso8601_utc(st.st_mtime, st.st_mtime_nsec),
    };
    serde_json::to_value(payload).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize file text",
        )
    })
}

struct WriteCondition<'a> {
    exists: bool,
    expected_content: &'a str,
    expected_mtime: &'a str,
    remove: bool,
}

fn check_write_preimage(
    parent_fd: BorrowedFd<'_>,
    base_name: &str,
    uid: u32,
    condition: &WriteCondition<'_>,
    exists: bool,
    before: Option<&FileStat>,
) -> HelperResult<()> {
    if exists != condition.exists {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EAGAIN,
            "file preimage changed; reread before writing",
        ));
    }
    if !exists {
        return Ok(());
    }
    let before = before.expect("existing FileStat must be present when exists is true");
    let fd = xp_openat2(
        parent_fd,
        base_name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 checked preimage failed"))?;
    let opened =
        fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat checked preimage failed"))?;
    let opened_mtime = format_iso8601_utc(opened.st_mtime, opened.st_mtime_nsec);
    if !is_reg_mode(opened.st_mode)
        || opened.st_uid != uid
        || opened.st_nlink != 1
        || opened.st_dev != before.st_dev
        || opened.st_ino != before.st_ino
        || opened.st_size < 0
        || (opened.st_size as usize) != condition.expected_content.len()
        || opened_mtime != condition.expected_mtime
    {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EAGAIN,
            "file preimage identity changed",
        ));
    }

    let mut file = File::from(fd);
    let expected_len = condition.expected_content.len();
    let mut bytes = Vec::with_capacity(expected_len);
    let mut limited = (&mut file).take((expected_len + 1) as u64);
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| HelperError::from_io(&e, "read checked preimage failed"))?;

    let after = fstat(file.as_fd()).ok();
    let named = fstatat(parent_fd, base_name, AtFlags::AT_SYMLINK_NOFOLLOW).ok();
    let matches =
        bytes.len() == expected_len && bytes.as_slice() == condition.expected_content.as_bytes();
    let unchanged = match (after, named) {
        (Some(after), Some(named)) => {
            matches
                && after.st_dev == opened.st_dev
                && after.st_ino == opened.st_ino
                && after.st_size == opened.st_size
                && after.st_mtime == opened.st_mtime
                && after.st_mtime_nsec == opened.st_mtime_nsec
                && after.st_ctime == opened.st_ctime
                && after.st_ctime_nsec == opened.st_ctime_nsec
                && named.st_dev == opened.st_dev
                && named.st_ino == opened.st_ino
                && named.st_size == opened.st_size
                && named.st_mtime == opened.st_mtime
                && named.st_mtime_nsec == opened.st_mtime_nsec
        }
        _ => false,
    };
    if !unchanged {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EAGAIN,
            "file preimage changed during comparison",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn publish_regular_bytes(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    path: &str,
    bytes: &[u8],
    overwrite: bool,
    mode: i64,
    max_file_mode: i64,
    condition: Option<&WriteCondition<'_>>,
) -> HelperResult<Value> {
    assert_safe_rel_path(path, false)?;
    if mode <= 0 || mode > max_file_mode || (mode & !max_file_mode) != 0 {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "regular file mode must not exceed 0640",
        ));
    }
    let (parent_rel, base_name) = split_rel_path(path)?;
    let parent_fd = open_confined_dir(home_dirfd, parent_rel, uid)?;
    let locked_parent =
        Flock::lock(parent_fd, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| {
            if e == Errno::EWOULDBLOCK || e == Errno::EAGAIN {
                HelperError::new(
                    ErrorCode::Conflict,
                    e as i32,
                    "file publication directory is busy",
                )
            } else {
                HelperError::from_nix(e, "lock file publication directory failed")
            }
        })?;
    let pfd = locked_parent.as_fd();

    let mut existing_st: Option<FileStat> = None;
    let mut target_exists = false;
    match fstatat(pfd, base_name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(st) => {
            target_exists = true;
            if is_lnk_mode(st.st_mode) {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::ELOOP,
                    "refusing to overwrite symbolic link",
                ));
            }
            if is_dir_mode(st.st_mode) {
                return Err(HelperError::new(
                    ErrorCode::Conflict,
                    libc::EISDIR,
                    "target path is a directory",
                ));
            }
            if !is_reg_mode(st.st_mode) {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::EACCES,
                    "target path is a special file",
                ));
            }
            if st.st_uid != uid {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::EACCES,
                    "existing file owner UID mismatch",
                ));
            }
            if st.st_nlink > 1 {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::EMLINK,
                    "refusing to overwrite hardlinked file",
                ));
            }
            if !overwrite {
                return Err(HelperError::new(
                    ErrorCode::Conflict,
                    libc::EEXIST,
                    "target file already exists",
                ));
            }
            existing_st = Some(st);
        }
        Err(Errno::ENOENT) => {}
        Err(e) => return Err(HelperError::from_nix(e, "fstatat target failed")),
    }

    if let Some(cond) = condition {
        check_write_preimage(
            pfd,
            base_name,
            uid,
            cond,
            target_exists,
            existing_st.as_ref(),
        )?;
        if cond.remove {
            if target_exists {
                unlinkat(pfd, base_name, UnlinkatFlags::NoRemoveDir)
                    .map_err(|e| HelperError::from_nix(e, "checked unlink failed"))?;
            }
            if let Err(e) = fsync(pfd) {
                return Err(HelperError::new(
                    ErrorCode::ServiceUnavailable,
                    e as i32,
                    "checked removal outcome requires inspection",
                ));
            }
            return Ok(Value::Null);
        }
    }

    // A checked write changes a file's text, never who may read it.
    let mode = match (condition, existing_st.as_ref()) {
        (Some(_), Some(st)) => i64::from(st.st_mode & 0o777),
        _ => mode,
    };
    let tmp_name = format!(
        ".xpanel-tmp-{}-{}",
        getpid().as_raw(),
        generate_random_hex()
    );
    let tmp_fd = xp_openat2(
        pfd,
        &tmp_name,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW,
        mode as u32,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 temporary file failed"))?;
    let mut guard = StagingGuard::new(pfd, tmp_name.clone());

    let final_st = {
        let mut tmp_file = File::from(tmp_fd);
        tmp_file
            .write_all(bytes)
            .map_err(|e| HelperError::from_io(&e, "write temporary file failed"))?;
        fchmod(
            tmp_file.as_fd(),
            Mode::from_bits_truncate(mode as libc::mode_t),
        )
        .map_err(|e| HelperError::from_nix(e, "fchmod temporary file failed"))?;
        tmp_file
            .sync_all()
            .map_err(|e| HelperError::from_io(&e, "fsync temporary file failed"))?;
        fstat(tmp_file.as_fd())
            .map_err(|e| HelperError::from_nix(e, "fstat temporary file failed"))?
    };

    if let Some(cond) = condition {
        let changed = match fstatat(pfd, base_name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(guarded) => {
                if !cond.exists {
                    true
                } else if let Some(prev) = existing_st.as_ref() {
                    guarded.st_dev != prev.st_dev
                        || guarded.st_ino != prev.st_ino
                        || guarded.st_size != prev.st_size
                        || guarded.st_mtime != prev.st_mtime
                        || guarded.st_mtime_nsec != prev.st_mtime_nsec
                        || guarded.st_ctime != prev.st_ctime
                        || guarded.st_ctime_nsec != prev.st_ctime_nsec
                } else {
                    true
                }
            }
            Err(Errno::ENOENT) => cond.exists,
            Err(_) => true,
        };
        if changed {
            return Err(HelperError::new(
                ErrorCode::Conflict,
                libc::EAGAIN,
                "checked file changed before publication",
            ));
        }
    }

    let rename_flags = if !overwrite || condition.is_some_and(|c| !c.exists) {
        RenameFlags::RENAME_NOREPLACE
    } else {
        RenameFlags::empty()
    };
    xp_renameat2(pfd, &tmp_name, pfd, base_name, rename_flags)
        .map_err(|e| HelperError::from_nix(e, "renameat2 publish failed"))?;
    guard.disarm();

    if let Err(e) = fsync(pfd)
        && condition.is_some()
    {
        return Err(HelperError::new(
            ErrorCode::ServiceUnavailable,
            e as i32,
            "checked publication outcome requires inspection",
        ));
    }

    file_entry_value(
        base_name,
        path,
        FileEntryKind::File,
        bytes.len() as u64,
        mode as u32,
        final_st.st_mtime,
        final_st.st_mtime_nsec,
    )
}

pub fn op_write(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_edit_bytes: usize,
    max_file_mode: i64,
) -> HelperResult<Value> {
    let (Some(path), Some(content), Some(overwrite), Some(mode)) = (
        req.get("path").and_then(Value::as_str),
        req.get("content").and_then(Value::as_str),
        req.get("overwrite").and_then(Value::as_bool),
        req.get("mode").and_then(Value::as_i64),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "write requires path, content, overwrite, and mode",
        ));
    };
    if content.len() > max_edit_bytes {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "content exceeds the 1 MiB editor limit",
        ));
    }
    publish_regular_bytes(
        home_dirfd,
        uid,
        path,
        content.as_bytes(),
        overwrite,
        mode,
        max_file_mode,
        None,
    )
}

pub fn op_write_checked(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_edit_bytes: usize,
    max_file_mode: i64,
) -> HelperResult<Value> {
    let (
        Some(path),
        Some(content),
        Some(expected_content),
        Some(expected_exists),
        Some(expected_mtime),
        Some(remove),
        Some(mode),
    ) = (
        req.get("path").and_then(Value::as_str),
        req.get("content").and_then(Value::as_str),
        req.get("expectedContent").and_then(Value::as_str),
        req.get("expectedExists").and_then(Value::as_bool),
        req.get("expectedMtime").and_then(Value::as_str),
        req.get("remove").and_then(Value::as_bool),
        req.get("mode").and_then(Value::as_i64),
    )
    else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "write-checked requires the exact preimage and replacement",
        ));
    };
    if (!expected_exists && (!expected_content.is_empty() || !expected_mtime.is_empty()))
        || expected_mtime.len() >= 32
        || expected_mtime.bytes().any(|b| b == 0)
        || (expected_exists && expected_mtime.is_empty())
        || (remove && !content.is_empty())
    {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "checked replacement and preimage must be valid UTF-8 text",
        ));
    }
    if content.len() > max_edit_bytes || expected_content.len() > max_edit_bytes {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "checked text exceeds the editor limit",
        ));
    }
    let condition = WriteCondition {
        exists: expected_exists,
        expected_content,
        expected_mtime,
        remove,
    };
    publish_regular_bytes(
        home_dirfd,
        uid,
        path,
        content.as_bytes(),
        true,
        mode,
        max_file_mode,
        Some(&condition),
    )
}

pub fn op_put_bytes(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
) -> HelperResult<Value> {
    let (Some(path), Some(encoded), Some(overwrite), Some(mode)) = (
        req.get("path").and_then(Value::as_str),
        req.get("contentBase64").and_then(Value::as_str),
        req.get("overwrite").and_then(Value::as_bool),
        req.get("mode").and_then(Value::as_i64),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "put-bytes requires path, contentBase64, overwrite, and mode",
        ));
    };
    let max_b64_len = MAX_BINARY_BYTES.div_ceil(3) * 4;
    if encoded.len() > max_b64_len || !encoded.len().is_multiple_of(4) {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "binary content must be canonical base64 within 2 MiB",
        ));
    }
    let bytes = BASE64_STANDARD.decode(encoded.as_bytes()).map_err(|_| {
        HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "binary content must be canonical base64 within 2 MiB",
        )
    })?;
    if bytes.len() > MAX_BINARY_BYTES {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "binary content must be canonical base64 within 2 MiB",
        ));
    }
    publish_regular_bytes(
        home_dirfd,
        uid,
        path,
        &bytes,
        overwrite,
        mode,
        max_file_mode,
        None,
    )
}

pub fn op_get_bytes(home_dirfd: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let Some(path) = req.get("path").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "get-bytes requires a string path",
        ));
    };
    assert_safe_rel_path(path, false)?;

    let fd = xp_openat2(
        home_dirfd,
        path,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 read failed"))?;
    let st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat read failed"))?;
    if !is_reg_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "only regular files can be read",
        ));
    }
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "file owner UID does not match account UID",
        ));
    }
    if st.st_nlink > 1 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EMLINK,
            "hardlinked files are forbidden",
        ));
    }
    if st.st_size < 0 || (st.st_size as u64) > (MAX_BINARY_BYTES as u64) {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "file exceeds the 2 MiB download limit",
        ));
    }

    let mut file = File::from(fd);
    let mut buf = Vec::with_capacity(st.st_size as usize);
    let mut limited = (&mut file).take((MAX_BINARY_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| HelperError::from_io(&e, "read failed"))?;
    if buf.len() > MAX_BINARY_BYTES {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "file exceeds the 2 MiB download limit",
        ));
    }

    let payload = FileBytes {
        path: path.to_string(),
        content_base64: BASE64_STANDARD.encode(&buf),
        size_bytes: buf.len() as u64,
        mtime: format_iso8601_utc(st.st_mtime, st.st_mtime_nsec),
    };
    serde_json::to_value(payload).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize file bytes",
        )
    })
}

pub fn op_mkdir(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_dir_mode: i64,
) -> HelperResult<Value> {
    let (Some(path), Some(mode)) = (
        req.get("path").and_then(Value::as_str),
        req.get("mode").and_then(Value::as_i64),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "mkdir requires path and mode",
        ));
    };
    assert_safe_rel_path(path, false)?;
    if mode <= 0 || mode > max_dir_mode || (mode & !max_dir_mode) != 0 {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "directory mode must not exceed 0750",
        ));
    }
    let (parent_rel, base_name) = split_rel_path(path)?;
    let parent_fd = open_confined_dir(home_dirfd, parent_rel, uid)?;
    mkdirat(
        parent_fd.as_fd(),
        base_name,
        Mode::from_bits_truncate(mode as libc::mode_t),
    )
    .map_err(|e| HelperError::from_nix(e, "mkdirat failed"))?;
    let new_fd = xp_openat2(
        parent_fd.as_fd(),
        base_name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 created directory failed"))?;
    fchmod(
        new_fd.as_fd(),
        Mode::from_bits_truncate(mode as libc::mode_t),
    )
    .map_err(|e| HelperError::from_nix(e, "fchmod directory failed"))?;
    let st = fstat(new_fd.as_fd())
        .map_err(|e| HelperError::from_nix(e, "fstat created directory failed"))?;
    drop(new_fd);
    let _ = fsync(parent_fd.as_fd());
    file_entry_value(
        base_name,
        path,
        FileEntryKind::Directory,
        0,
        mode as u32,
        st.st_mtime,
        st.st_mtime_nsec,
    )
}

pub fn op_chmod(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
    max_dir_mode: i64,
) -> HelperResult<Value> {
    let (Some(path), Some(mode)) = (
        req.get("path").and_then(Value::as_str),
        req.get("mode").and_then(Value::as_i64),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "chmod requires path and mode",
        ));
    };
    assert_safe_rel_path(path, false)?;
    let (_parent_rel, base_name) = split_rel_path(path)?;
    let fd = xp_openat2(
        home_dirfd,
        path,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 chmod target failed"))?;
    let mut st =
        fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat chmod target failed"))?;
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "target owner UID mismatch",
        ));
    }
    let kind = if is_reg_mode(st.st_mode) {
        if st.st_nlink > 1 {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EMLINK,
                "hardlinked files are forbidden",
            ));
        }
        if mode <= 0 || mode > max_file_mode || (mode & !max_file_mode) != 0 {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "regular file mode must not exceed 0640",
            ));
        }
        FileEntryKind::File
    } else if is_dir_mode(st.st_mode) {
        if mode <= 0 || mode > max_dir_mode || (mode & !max_dir_mode) != 0 {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "directory mode must not exceed 0750",
            ));
        }
        FileEntryKind::Directory
    } else {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "cannot chmod special file or symlink",
        ));
    };

    fchmod(fd.as_fd(), Mode::from_bits_truncate(mode as libc::mode_t))
        .map_err(|e| HelperError::from_nix(e, "fchmod failed"))?;
    st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat after fchmod failed"))?;
    file_entry_value(
        base_name,
        path,
        kind,
        if is_dir_mode(st.st_mode) {
            0
        } else {
            st.st_size.max(0) as u64
        },
        mode as u32,
        st.st_mtime,
        st.st_mtime_nsec,
    )
}

fn read_source_and_destination<'a>(req: &'a Value, op: &str) -> HelperResult<(&'a str, &'a str)> {
    let (Some(path), Some(destination)) = (
        req.get("path").and_then(Value::as_str),
        req.get("destination").and_then(Value::as_str),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            format!("{op} requires path and destination"),
        ));
    };
    assert_safe_rel_path(path, false)?;
    assert_safe_rel_path(destination, false)?;
    if rel_path_within(destination, path) {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "destination must not be the source or inside it",
        ));
    }
    Ok((path, destination))
}

pub fn op_move(home_dirfd: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let (path, destination) = read_source_and_destination(req, "move")?;
    let (src_parent, src_name) = split_rel_path(path)?;
    let (dst_parent, dst_name) = split_rel_path(destination)?;

    let src_fd = open_confined_dir(home_dirfd, src_parent, uid)?;
    let dst_fd = open_confined_dir(home_dirfd, dst_parent, uid)?;
    let st = fstatat(src_fd.as_fd(), src_name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|e| HelperError::from_nix(e, "fstatat move source failed"))?;
    require_managed_entry(&st, uid)?;
    xp_renameat2(
        src_fd.as_fd(),
        src_name,
        dst_fd.as_fd(),
        dst_name,
        RenameFlags::RENAME_NOREPLACE,
    )
    .map_err(|e| match e {
        // XFS moves nothing into a folder with its own project quota.
        Errno::EXDEV => HelperError::new(
            ErrorCode::PreconditionFailed,
            libc::EXDEV,
            "this site has its own disk limit; copy the files into it instead of moving them",
        ),
        _ => HelperError::from_nix(e, "renameat2 move failed"),
    })?;
    let _ = fsync(src_fd.as_fd());
    let _ = fsync(dst_fd.as_fd());
    respond_entry_at(dst_fd.as_fd(), dst_name, destination)
}

fn copy_regular_fd(
    src: OwnedFd,
    st: &FileStat,
    dst_parent: BorrowedFd<'_>,
    dst_name: &str,
    max_file_mode: i64,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    let mut mode = (st.st_mode & 0o7777) & (max_file_mode as u32);
    if mode == 0 {
        mode = max_file_mode as u32;
    }
    let dst = xp_openat2(
        dst_parent,
        dst_name,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW,
        0o600,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 copy target failed"))?;

    let mut src_file = File::from(src);
    let mut dst_file = File::from(dst);
    let mut buf = [0u8; 65536];
    loop {
        let n = match src_file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(HelperError::from_io(&e, "read copy source failed")),
        };
        if !budget.add(0, n as u64) {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::EFBIG,
                budget.limit_message,
            ));
        }
        dst_file
            .write_all(&buf[..n])
            .map_err(|e| HelperError::from_io(&e, "write copy target failed"))?;
    }
    fchmod(dst_file.as_fd(), Mode::from_bits_truncate(mode))
        .map_err(|e| HelperError::from_nix(e, "fchmod copy target failed"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_directory_fd(
    src: OwnedFd,
    st: &FileStat,
    dst_parent: BorrowedFd<'_>,
    dst_name: &str,
    uid: u32,
    depth: usize,
    max_file_mode: i64,
    max_dir_mode: i64,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    mkdirat(dst_parent, dst_name, Mode::from_bits_truncate(0o700))
        .map_err(|e| HelperError::from_nix(e, "mkdirat copy target failed"))?;
    let dst = xp_openat2(
        dst_parent,
        dst_name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 copy target directory failed"))?;
    let scan_fd = src
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup copy source failed"))?;
    let mut dir = Dir::from_fd(scan_fd)
        .map_err(|e| HelperError::from_nix(e, "fdopendir copy source failed"))?;
    for entry_res in dir.iter() {
        let entry =
            entry_res.map_err(|e| HelperError::from_nix(e, "readdir copy source failed"))?;
        let child_name = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
            HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "directory entry name is not valid UTF-8",
            )
        })?;
        if !skipped_tree_name(child_name) {
            copy_entry_at(
                src.as_fd(),
                child_name,
                dst.as_fd(),
                child_name,
                uid,
                depth + 1,
                max_file_mode,
                max_dir_mode,
                budget,
            )?;
        }
    }
    drop(dir);
    let mut mode = (st.st_mode & 0o7777) & (max_dir_mode as u32);
    if mode == 0 {
        mode = max_dir_mode as u32;
    }
    fchmod(dst.as_fd(), Mode::from_bits_truncate(mode))
        .map_err(|e| HelperError::from_nix(e, "fchmod copy target directory failed"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_entry_at(
    src_parent: BorrowedFd<'_>,
    src_name: &str,
    dst_parent: BorrowedFd<'_>,
    dst_name: &str,
    uid: u32,
    depth: usize,
    max_file_mode: i64,
    max_dir_mode: i64,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the copy limit",
        ));
    }
    let src = xp_openat2(
        src_parent,
        src_name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 copy source failed"))?;
    let st =
        fstat(src.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat copy source failed"))?;
    if st.st_uid != uid
        || !(is_dir_mode(st.st_mode) || (is_reg_mode(st.st_mode) && st.st_nlink == 1))
    {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "copy source changed into an unsupported entry",
        ));
    }
    if !budget.add(1, 0) {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::E2BIG,
            budget.limit_message,
        ));
    }
    if is_dir_mode(st.st_mode) {
        copy_directory_fd(
            src,
            &st,
            dst_parent,
            dst_name,
            uid,
            depth,
            max_file_mode,
            max_dir_mode,
            budget,
        )
    } else {
        copy_regular_fd(src, &st, dst_parent, dst_name, max_file_mode, budget)
    }
}

pub fn op_copy(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
    max_dir_mode: i64,
    max_list_entries: usize,
) -> HelperResult<Value> {
    let (path, destination) = read_source_and_destination(req, "copy")?;
    let (src_parent, src_name) = split_rel_path(path)?;
    let (dst_parent, dst_name) = split_rel_path(destination)?;

    let src_fd = open_confined_dir(home_dirfd, src_parent, uid)?;
    let dst_fd = open_confined_dir(home_dirfd, dst_parent, uid)?;
    match fstatat(dst_fd.as_fd(), dst_name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(_) => {
            return Err(HelperError::new(
                ErrorCode::Conflict,
                libc::EEXIST,
                "copy destination already exists",
            ));
        }
        Err(Errno::ENOENT) => {}
        Err(e) => return Err(HelperError::from_nix(e, "fstatat copy destination failed")),
    }

    let mut scanned = CopyBudget {
        entries: 0,
        bytes: 0,
        max_entries: max_list_entries as u64,
        max_bytes: MAX_COPY_BYTES,
        limit_message: XP_COPY_LIMIT_MESSAGE,
    };
    scan_copy_source(src_fd.as_fd(), src_name, uid, 0, &mut scanned)?;

    let staging_name = format!(
        ".xpanel-tmp-{}-{}",
        getpid().as_raw(),
        generate_random_hex()
    );
    let mut guard = StagingGuard::new(dst_fd.as_fd(), staging_name.clone());

    let mut budget = CopyBudget {
        entries: 0,
        bytes: 0,
        max_entries: max_list_entries as u64,
        max_bytes: MAX_COPY_BYTES,
        limit_message: XP_COPY_LIMIT_MESSAGE,
    };
    copy_entry_at(
        src_fd.as_fd(),
        src_name,
        dst_fd.as_fd(),
        &staging_name,
        uid,
        0,
        max_file_mode,
        max_dir_mode,
        &mut budget,
    )?;

    syncfs(dst_fd.as_fd()).map_err(|e| HelperError::from_nix(e, "syncfs copy failed"))?;
    xp_renameat2(
        dst_fd.as_fd(),
        &staging_name,
        dst_fd.as_fd(),
        dst_name,
        RenameFlags::RENAME_NOREPLACE,
    )
    .map_err(|e| HelperError::from_nix(e, "publish copy failed"))?;
    guard.disarm();
    let _ = fsync(dst_fd.as_fd());
    respond_entry_at(dst_fd.as_fd(), dst_name, destination)
}
