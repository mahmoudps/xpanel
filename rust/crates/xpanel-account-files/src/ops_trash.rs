use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, RenameFlags};
use nix::sys::stat::{Mode, fchmod, fstat};
use nix::unistd::{UnlinkatFlags, fsync};
use serde_json::Value;
use time::OffsetDateTime;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{FileEntryKind, TrashItem};

use crate::error::{HelperError, HelperResult};
use crate::path::{
    StagingGuard, XP_MAX_PATH_BYTES, XP_MAX_TREE_DEPTH, assert_safe_rel_path, file_entry_value,
    format_iso8601_utc, generate_uuid_v4, open_confined_dir, split_rel_path, validate_uuid_v4,
};
use crate::syscall::{
    entry_name, fstatat, is_dir_mode, is_lnk_mode, is_reg_mode, mkdirat, unlinkat, xp_openat2,
    xp_renameat2,
};

/// The record of one trashed item: its path and name, up to four bytes of text for one on the disk.
const XP_MAX_TRASH_META_BYTES: i64 = 5 * XP_MAX_PATH_BYTES as i64;

#[derive(Debug, Clone)]
struct TrashMeta {
    id: String,
    original_path: String,
    name: String,
    size_bytes: u64,
    deleted_at: String,
    deleted_epoch: i64,
}

impl TrashMeta {
    fn into_trash_item(self) -> TrashItem {
        TrashItem {
            id: self.id,
            original_path: self.original_path,
            name: self.name,
            size_bytes: self.size_bytes,
            deleted_at: self.deleted_at,
        }
    }
}

fn open_or_create_trash_dir(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    create_if_missing: bool,
) -> HelperResult<Option<OwnedFd>> {
    if create_if_missing {
        match mkdirat(home_dirfd, ".trash", Mode::from_bits_truncate(0o700)) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(e) => return Err(HelperError::from_nix(e, "mkdirat .trash failed")),
        }
    }
    let fd = match xp_openat2(
        home_dirfd,
        ".trash",
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    ) {
        Ok(fd) => fd,
        Err(Errno::ENOENT) if !create_if_missing => return Ok(None),
        Err(e) => return Err(HelperError::from_nix(e, "openat2 .trash failed")),
    };
    let st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat .trash failed"))?;
    if !is_dir_mode(st.st_mode) || st.st_uid != uid || (st.st_mode & 0o027) != 0 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            ".trash directory ownership or permissions are unsafe",
        ));
    }
    Ok(Some(fd))
}

fn read_and_validate_trash_meta(
    trash_fd: BorrowedFd<'_>,
    uid: u32,
    id: &str,
) -> HelperResult<TrashMeta> {
    if !validate_uuid_v4(id) {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "corrupted trash identifier in .trash",
        ));
    }
    let meta_name = format!("{id}.meta");
    let item_name = format!("{id}.item");

    let item_st = fstatat(trash_fd, item_name.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|e| HelperError::from_nix(e, "fstatat trash item failed"))?;
    if item_st.st_uid != uid
        || (!is_reg_mode(item_st.st_mode) && !is_dir_mode(item_st.st_mode))
        || (is_reg_mode(item_st.st_mode) && item_st.st_nlink > 1)
    {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "trashed item failed ownership or link-count invariant",
        ));
    }

    let mfd = xp_openat2(trash_fd, &meta_name, OFlag::O_RDONLY | OFlag::O_NOFOLLOW, 0)
        .map_err(|e| HelperError::from_nix(e, "openat2 trash metadata failed"))?;
    let mst = fstat(mfd.as_fd()).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "trash metadata file failed validation",
        )
    })?;
    if !is_reg_mode(mst.st_mode)
        || mst.st_uid != uid
        || mst.st_nlink > 1
        || mst.st_size <= 0
        || mst.st_size > XP_MAX_TRASH_META_BYTES
    {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "trash metadata file failed validation",
        ));
    }
    let mut file = File::from(mfd);
    let mut buf = Vec::with_capacity(mst.st_size as usize);
    (&mut file)
        .take(XP_MAX_TRASH_META_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| {
            HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EIO,
                "reading trash metadata failed",
            )
        })?;
    if buf.is_empty() || buf.len() as i64 > XP_MAX_TRASH_META_BYTES {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "reading trash metadata failed",
        ));
    }

    let root: Value = serde_json::from_slice(&buf).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "corrupted trash metadata JSON",
        )
    })?;
    let Some(obj) = root.as_object() else {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "corrupted trash metadata JSON",
        ));
    };

    let (Some(mid), Some(morig), Some(mname), Some(msize), Some(mdel), Some(mepoch)) = (
        obj.get("id").and_then(Value::as_str),
        obj.get("originalPath").and_then(Value::as_str),
        obj.get("name").and_then(Value::as_str),
        obj.get("sizeBytes").and_then(Value::as_i64),
        obj.get("deletedAt").and_then(Value::as_str),
        obj.get("deletedEpoch").and_then(Value::as_i64),
    ) else {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "missing fields in trash metadata",
        ));
    };

    if mid != id || msize < 0 {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "trash metadata ID mismatch",
        ));
    }
    assert_safe_rel_path(morig, false)?;
    let (_parent_rel, expected_name) = split_rel_path(morig)?;
    if expected_name != mname {
        return Err(HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EINVAL,
            "trash metadata name mismatch",
        ));
    }

    Ok(TrashMeta {
        id: id.to_string(),
        original_path: morig.to_string(),
        name: mname.to_string(),
        size_bytes: msize as u64,
        deleted_at: mdel.to_string(),
        deleted_epoch: mepoch,
    })
}

pub fn op_trash(home_dirfd: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let Some(path) = req.get("path").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "trash requires path",
        ));
    };
    assert_safe_rel_path(path, false)?;

    let (parent_rel, base_name) = split_rel_path(path)?;
    let parent_fd = open_confined_dir(home_dirfd, parent_rel, uid)?;
    let st = fstatat(parent_fd.as_fd(), base_name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|e| HelperError::from_nix(e, "fstatat trash target failed"))?;
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "target owner UID mismatch",
        ));
    }
    if !is_reg_mode(st.st_mode) && !is_dir_mode(st.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "only regular files and directories may be moved to trash",
        ));
    }
    if is_reg_mode(st.st_mode) && st.st_nlink > 1 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EMLINK,
            "hardlinked files cannot be moved to trash",
        ));
    }

    let trash_fd = open_or_create_trash_dir(home_dirfd, uid, true)?
        .expect("create_if_missing=true must return Some(OwnedFd)");

    let id = generate_uuid_v4();
    let now = OffsetDateTime::now_utc();
    let deleted_epoch = now.unix_timestamp();
    let deleted_at = format_iso8601_utc(deleted_epoch, now.nanosecond() as i64);
    let size_bytes = if is_reg_mode(st.st_mode) {
        st.st_size.max(0) as u64
    } else {
        0
    };

    let meta_json = serde_json::json!({
        "id": id,
        "originalPath": path,
        "name": base_name,
        "sizeBytes": size_bytes,
        "deletedAt": deleted_at,
        "deletedEpoch": deleted_epoch,
    });
    let mut meta_bytes = serde_json::to_vec(&meta_json).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize trash metadata",
        )
    })?;
    meta_bytes.push(b'\n');

    let meta_tmp = format!(".xpanel-tmp-{id}.meta");
    let meta_name = format!("{id}.meta");
    let item_name = format!("{id}.item");

    let mfd = xp_openat2(
        trash_fd.as_fd(),
        &meta_tmp,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW,
        0o600,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 trash metadata temp failed"))?;
    let mut meta_guard = StagingGuard::new(trash_fd.as_fd(), meta_tmp.clone());
    {
        let mut mfile = File::from(mfd);
        mfile
            .write_all(&meta_bytes)
            .map_err(|e| HelperError::from_io(&e, "write trash metadata failed"))?;
        mfile
            .sync_all()
            .map_err(|e| HelperError::from_io(&e, "write trash metadata failed"))?;
    }

    xp_renameat2(
        trash_fd.as_fd(),
        &meta_tmp,
        trash_fd.as_fd(),
        &meta_name,
        RenameFlags::RENAME_NOREPLACE,
    )
    .map_err(|e| HelperError::from_nix(e, "publish trash metadata failed"))?;
    meta_guard.disarm();

    if let Err(e) = xp_renameat2(
        parent_fd.as_fd(),
        base_name,
        trash_fd.as_fd(),
        &item_name,
        RenameFlags::RENAME_NOREPLACE,
    ) {
        let _ = unlinkat(
            trash_fd.as_fd(),
            meta_name.as_str(),
            UnlinkatFlags::NoRemoveDir,
        );
        return Err(HelperError::from_nix(e, "move target to trash failed"));
    }

    let _ = fsync(parent_fd.as_fd());
    let _ = fsync(trash_fd.as_fd());

    let tm = TrashItem {
        id,
        original_path: path.to_string(),
        name: base_name.to_string(),
        size_bytes,
        deleted_at,
    };
    serde_json::to_value(tm).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize trash item",
        )
    })
}

pub fn op_list_trash(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    max_list_entries: usize,
) -> HelperResult<Value> {
    let Some(trash_fd) = open_or_create_trash_dir(home_dirfd, uid, false)? else {
        return Ok(Value::Array(Vec::new()));
    };
    let scan_fd = trash_fd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup .trash failed"))?;
    let mut dir =
        Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "fdopendir .trash failed"))?;

    let mut items = Vec::new();
    for entry_res in dir.iter() {
        let entry = entry_res.map_err(|e| HelperError::from_nix(e, "readdir .trash failed"))?;
        let dname = entry_name(&entry);
        if dname.len() != 41 || !dname.ends_with(".meta") {
            continue;
        }
        let id = &dname[..36];
        if items.len() + 1 > max_list_entries {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::E2BIG,
                "trash item count exceeds maxListEntries",
            ));
        }
        let tm = read_and_validate_trash_meta(trash_fd.as_fd(), uid, id)?;
        items.push(tm.into_trash_item());
    }

    items.sort_by(|a, b| a.id.cmp(&b.id));
    serde_json::to_value(items).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize trash list",
        )
    })
}

pub fn op_restore(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
    max_dir_mode: i64,
) -> HelperResult<Value> {
    let (Some(trash_id), Some(overwrite)) = (
        req.get("trashId").and_then(Value::as_str),
        req.get("overwrite").and_then(Value::as_bool),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "restore requires trashId and overwrite",
        ));
    };
    if !validate_uuid_v4(trash_id) {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "invalid trash item identifier",
        ));
    }

    let Some(trash_fd) = open_or_create_trash_dir(home_dirfd, uid, false)? else {
        return Err(HelperError::new(
            ErrorCode::NotFound,
            libc::ENOENT,
            "trash item not found",
        ));
    };

    let tm = read_and_validate_trash_meta(trash_fd.as_fd(), uid, trash_id)?;
    let item_name = format!("{trash_id}.item");
    let meta_name = format!("{trash_id}.meta");

    let item_fd = xp_openat2(
        trash_fd.as_fd(),
        &item_name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 trashed item failed"))?;
    let mut item_st = fstat(item_fd.as_fd())
        .map_err(|e| HelperError::from_nix(e, "fstat trashed item failed"))?;
    let is_dir = is_dir_mode(item_st.st_mode);
    let ceiling = if is_dir {
        max_dir_mode as u32
    } else {
        max_file_mode as u32
    };
    let mut safe_mode = (item_st.st_mode & 0o7777) & ceiling;
    if safe_mode == 0 {
        safe_mode = if is_dir { 0o750 } else { 0o640 };
    }
    if (item_st.st_mode & 0o7777) != safe_mode {
        fchmod(item_fd.as_fd(), Mode::from_bits_truncate(safe_mode))
            .map_err(|e| HelperError::from_nix(e, "fchmod trashed item failed"))?;
        if let Ok(updated) = fstat(item_fd.as_fd()) {
            item_st = updated;
        }
    }
    drop(item_fd);

    let (parent_rel, base_name) = split_rel_path(&tm.original_path)?;
    let parent_fd = open_confined_dir(home_dirfd, parent_rel, uid)?;
    match fstatat(parent_fd.as_fd(), base_name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(dest_st) => {
            if is_lnk_mode(dest_st.st_mode)
                || dest_st.st_uid != uid
                || (is_reg_mode(dest_st.st_mode) && dest_st.st_nlink > 1)
            {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::EACCES,
                    "restore destination failed safety check",
                ));
            }
            if !overwrite {
                return Err(HelperError::new(
                    ErrorCode::Conflict,
                    libc::EEXIST,
                    "restore destination already exists",
                ));
            }
        }
        Err(Errno::ENOENT) => {}
        Err(e) => {
            return Err(HelperError::from_nix(
                e,
                "fstatat restore destination failed",
            ));
        }
    }

    let rename_flags = if overwrite {
        RenameFlags::empty()
    } else {
        RenameFlags::RENAME_NOREPLACE
    };
    xp_renameat2(
        trash_fd.as_fd(),
        &item_name,
        parent_fd.as_fd(),
        base_name,
        rename_flags,
    )
    .map_err(|e| HelperError::from_nix(e, "restore renameat2 failed"))?;
    let _ = unlinkat(
        trash_fd.as_fd(),
        meta_name.as_str(),
        UnlinkatFlags::NoRemoveDir,
    );
    let _ = fsync(parent_fd.as_fd());
    let _ = fsync(trash_fd.as_fd());

    file_entry_value(
        base_name,
        &tm.original_path,
        if is_dir {
            FileEntryKind::Directory
        } else {
            FileEntryKind::File
        },
        if is_dir {
            0
        } else {
            item_st.st_size.max(0) as u64
        },
        safe_mode,
        item_st.st_mtime,
        item_st.st_mtime_nsec,
    )
}

fn remove_tree_at(
    parent_fd: BorrowedFd<'_>,
    name: &str,
    uid: u32,
    depth: usize,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting in trash exceeds limit",
        ));
    }
    let st = match fstatat(parent_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => {
            return Err(HelperError::from_nix(
                e,
                "fstatat during trash removal failed",
            ));
        }
    };
    if st.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "refusing to delete entry owned by another UID",
        ));
    }
    if !is_dir_mode(st.st_mode) {
        match unlinkat(parent_fd, name, UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => return Ok(()),
            Err(e) => return Err(HelperError::from_nix(e, "unlinkat trash file failed")),
        }
    }
    let sub_fd = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "openat2 trash subdirectory failed"))?;
    // Nothing leaves a folder its owner may not write in; some site programs close theirs.
    if st.st_mode & 0o200 == 0 {
        fchmod(sub_fd.as_fd(), Mode::S_IRWXU).map_err(|e| {
            HelperError::from_nix(e, "a read-only trash folder could not be opened")
        })?;
    }
    let scan_fd = sub_fd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup trash subdirectory failed"))?;
    let mut dir = Dir::from_fd(scan_fd)
        .map_err(|e| HelperError::from_nix(e, "fdopendir trash subdirectory failed"))?;
    const DIR_BATCH_CAP: usize = 128;
    let mut batch = Vec::with_capacity(DIR_BATCH_CAP);
    loop {
        batch.clear();
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "readdir trash subdirectory failed"))?;
            let child = entry_name(&entry);
            if child == "." || child == ".." {
                continue;
            }
            batch.push(child);
            if batch.len() >= DIR_BATCH_CAP {
                break;
            }
        }
        if batch.is_empty() {
            break;
        }
        for child in &batch {
            remove_tree_at(sub_fd.as_fd(), child.as_str(), uid, depth + 1)?;
        }
    }
    drop(dir);
    drop(sub_fd);
    match unlinkat(parent_fd, name, UnlinkatFlags::RemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => Ok(()),
        Err(e) => Err(HelperError::from_nix(e, "unlinkat trash directory failed")),
    }
}

pub fn op_empty_trash(home_dirfd: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let mut has_retention = false;
    let mut older_than_days: i64 = 0;
    if let Some(v) = req.get("olderThanDays")
        && !v.is_null()
    {
        let Some(days) = v.as_i64() else {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "trash retention days must be in 0..36500",
            ));
        };
        if !(0..=36_500).contains(&days) {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "trash retention days must be in 0..36500",
            ));
        }
        older_than_days = days;
        has_retention = true;
    }

    let Some(trash_fd) = open_or_create_trash_dir(home_dirfd, uid, false)? else {
        return Ok(Value::from(0u64));
    };
    let scan_fd = trash_fd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup .trash failed"))?;
    let mut dir =
        Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "fdopendir .trash failed"))?;

    let now_sec = OffsetDateTime::now_utc().unix_timestamp();
    let cutoff_sec = now_sec - (older_than_days * 86_400);

    let mut removed: u64 = 0;
    for entry_res in dir.iter() {
        let entry = entry_res.map_err(|e| HelperError::from_nix(e, "readdir .trash failed"))?;
        let dname = entry_name(&entry);
        if dname.len() != 41 || !dname.ends_with(".meta") {
            continue;
        }
        let id = &dname[..36];
        let tm = read_and_validate_trash_meta(trash_fd.as_fd(), uid, id)?;
        if has_retention && older_than_days > 0 && tm.deleted_epoch > cutoff_sec {
            continue;
        }
        let item_name = format!("{id}.item");
        let meta_name = format!("{id}.meta");
        remove_tree_at(trash_fd.as_fd(), item_name.as_str(), uid, 0)?;
        match unlinkat(
            trash_fd.as_fd(),
            meta_name.as_str(),
            UnlinkatFlags::NoRemoveDir,
        ) {
            Ok(()) | Err(Errno::ENOENT) => {}
            Err(e) => return Err(HelperError::from_nix(e, "unlinkat trash metadata failed")),
        }
        removed += 1;
    }
    drop(dir);
    let _ = fsync(trash_fd.as_fd());
    Ok(Value::from(removed))
}

pub fn op_purge_trash(home_dirfd: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let (Some(trash_id), Some(expected_path), Some(expected_deleted_at)) = (
        req.get("trashId").and_then(Value::as_str),
        req.get("originalPath").and_then(Value::as_str),
        req.get("deletedAt").and_then(Value::as_str),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "purge-trash requires trashId, originalPath and deletedAt",
        ));
    };
    if !validate_uuid_v4(trash_id) {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "invalid trash item identifier",
        ));
    }

    let Some(trash_fd) = open_or_create_trash_dir(home_dirfd, uid, false)? else {
        return Err(HelperError::new(
            ErrorCode::NotFound,
            libc::ENOENT,
            "trash item not found",
        ));
    };
    let tm = read_and_validate_trash_meta(trash_fd.as_fd(), uid, trash_id)?;
    if tm.original_path != expected_path || tm.deleted_at != expected_deleted_at {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::ESTALE,
            "trash item changed since it was read",
        ));
    }

    let item_name = format!("{trash_id}.item");
    let meta_name = format!("{trash_id}.meta");
    remove_tree_at(trash_fd.as_fd(), &item_name, uid, 0)?;
    match unlinkat(
        trash_fd.as_fd(),
        meta_name.as_str(),
        UnlinkatFlags::NoRemoveDir,
    ) {
        Ok(()) | Err(Errno::ENOENT) => {}
        Err(e) => return Err(HelperError::from_nix(e, "unlinkat trash metadata failed")),
    }
    let _ = fsync(trash_fd.as_fd());
    serde_json::to_value(tm.into_trash_item()).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize trash item",
        )
    })
}
