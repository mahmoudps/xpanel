//! `digest-tree`: a bounded, confined walk of one folder that reports every regular file with
//! its size, mode and SHA-256, the sub-folders, and how many symbolic links it holds. Links are
//! counted and never followed; contents are read only after the listing fits every bound.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::fd::BorrowedFd;

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag};
use nix::sys::stat::{fstat, fstatat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{MAX_BINARY_BYTES, MAX_COPY_BYTES, MAX_LIST_ENTRIES_CEILING};

use crate::error::{HelperError, HelperResult};
use crate::ops_basic::{require_managed_entry, skipped_tree_name};
use crate::path::{XP_MAX_TREE_DEPTH, assert_safe_rel_path, open_confined_dir};
use crate::syscall::{is_dir_mode, is_lnk_mode, is_reg_mode, xp_openat2};

fn bound(req: &Value, key: &str, ceiling: u64) -> HelperResult<u64> {
    req.get(key)
        .and_then(Value::as_u64)
        .filter(|n| (1..=ceiling).contains(n))
        .ok_or_else(|| {
            HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                format!("digest-tree requires {key} in 1..{ceiling}"),
            )
        })
}

fn over_limit() -> HelperError {
    HelperError::new(
        ErrorCode::LimitExceeded,
        libc::E2BIG,
        "the folder exceeds the digest file, folder or size limit",
    )
}

/// The mode a copy of the file receives: the permission bits within `max_file_mode`, or
/// `max_file_mode` itself when none remain (the same rule as the `copy` operation).
fn digest_mode(st_mode: u32, max_file_mode: i64) -> u32 {
    let mode = (st_mode & 0o7777) & (max_file_mode as u32);
    if mode == 0 {
        max_file_mode as u32
    } else {
        mode
    }
}

pub fn op_digest_tree(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
) -> HelperResult<Value> {
    let Some(path) = req.get("path").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "digest-tree requires a string path",
        ));
    };
    assert_safe_rel_path(path, false)?;
    let max_files = bound(req, "maxFiles", MAX_LIST_ENTRIES_CEILING as u64)?;
    let max_directories = bound(req, "maxDirectories", MAX_LIST_ENTRIES_CEILING as u64)?;
    let max_bytes = bound(req, "maxBytes", MAX_COPY_BYTES)?;

    let root = open_confined_dir(home_dirfd, path, uid)?;
    let mut queue: VecDeque<String> = VecDeque::from([String::new()]);
    let mut directories: Vec<String> = Vec::new();
    let mut listed: Vec<(String, u64)> = Vec::new();
    let mut links = 0u64;
    let mut total = 0u64;
    while let Some(dir_rel) = queue.pop_front() {
        let dir_fd = if dir_rel.is_empty() {
            root.as_fd()
                .try_clone_to_owned()
                .map_err(|e| HelperError::from_io(&e, "dup digest root failed"))?
        } else {
            xp_openat2(
                root.as_fd(),
                &dir_rel,
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
                0,
            )
            .map_err(|e| HelperError::from_nix(e, "openat2 digest folder failed"))?
        };
        let scan_fd = dir_fd
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| HelperError::from_io(&e, "dup digest folder failed"))?;
        let mut dir =
            Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "fdopendir failed"))?;
        for entry_res in dir.iter() {
            let entry = entry_res.map_err(|e| HelperError::from_nix(e, "readdir failed"))?;
            let name = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
                HelperError::new(
                    ErrorCode::Validation,
                    libc::EINVAL,
                    "directory entry name is not valid UTF-8",
                )
            })?;
            if skipped_tree_name(name) {
                continue;
            }
            let st = match fstatat(dir_fd.as_fd(), name, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(HelperError::from_nix(e, "fstatat digest entry failed")),
            };
            if is_lnk_mode(st.st_mode) {
                links += 1;
                continue;
            }
            require_managed_entry(&st, uid)?;
            let rel = if dir_rel.is_empty() {
                name.to_owned()
            } else {
                format!("{dir_rel}/{name}")
            };
            if is_dir_mode(st.st_mode) {
                if rel.split('/').count() > XP_MAX_TREE_DEPTH {
                    return Err(over_limit());
                }
                directories.push(rel.clone());
                if directories.len() as u64 > max_directories {
                    return Err(over_limit());
                }
                queue.push_back(rel);
                continue;
            }
            let size = st.st_size.max(0) as u64;
            total = total.saturating_add(size);
            if size > MAX_BINARY_BYTES as u64
                || listed.len() as u64 >= max_files
                || total > max_bytes
            {
                return Err(over_limit());
            }
            listed.push((rel, size));
        }
    }

    let mut files: Vec<Value> = Vec::with_capacity(listed.len());
    for (rel, size) in listed {
        let changed = || {
            HelperError::new(
                ErrorCode::Conflict,
                libc::EAGAIN,
                "a file changed while it was read",
            )
        };
        let fd = xp_openat2(
            root.as_fd(),
            &rel,
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
            0,
        )
        .map_err(|e| HelperError::from_nix(e, "openat2 digest file failed"))?;
        let st = fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat failed"))?;
        if !is_reg_mode(st.st_mode)
            || st.st_uid != uid
            || st.st_nlink > 1
            || st.st_size.max(0) as u64 != size
        {
            return Err(changed());
        }
        let mut hasher = Sha256::new();
        let mut read = 0u64;
        let mut buf = [0u8; 65536];
        let mut file = File::from(fd);
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    read += n as u64;
                    if read > size {
                        return Err(changed());
                    }
                    hasher.update(&buf[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(HelperError::from_io(&e, "read digest file failed")),
            }
        }
        if read != size {
            return Err(changed());
        }
        files.push(json!({
            "path": rel,
            "bytes": size,
            "mode": digest_mode(st.st_mode, max_file_mode),
            "sha256": hex::encode(hasher.finalize()),
        }));
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    directories.sort();
    Ok(json!({ "files": files, "directories": directories, "links": links }))
}
