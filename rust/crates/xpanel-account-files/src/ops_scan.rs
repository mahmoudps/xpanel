//! `scan-tree` and `check-originals`: confined walks that look for what an intruder left in a
//! website. Both read as the account, never follow a link, leave out what they may not read, and
//! stop after a slice of time with the path to go on from, so a large website never holds a
//! worker for long.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};

use md5::Md5;
use nix::dir::Dir;
use nix::fcntl::{AtFlags, OFlag};
use nix::sys::stat::{FileStat, fstat};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::ErrorCode;
use xpanel_core::file_kinds::{is_picture, is_program, is_setting};
use xpanel_core::protocol::MAX_BINARY_BYTES;

use crate::error::{HelperError, HelperResult};
use crate::harmful::{self, Judgement};
use crate::path::{XP_MAX_TREE_DEPTH, assert_safe_rel_path, open_confined_dir};
use crate::syscall::{entry_name, fstatat, is_dir_mode, is_reg_mode, xp_openat2};

/// The time one call walks before it hands over; the helper as a whole has 15 seconds.
const SLICE: Duration = Duration::from_secs(8);
/// An answer of about this many bytes hands over too: the helper may say four times as much.
const ANSWER: usize = 1 << 20;
/// As many names of a folder as are held at a time; the others are read when these are done.
const NAMES: usize = 10_000;
/// As much of a picture as is searched for a program.
const PICTURE_HEAD: u64 = 64 * 1024;
/// A file that is larger than this, or takes longer to read, gets no digest: together with
/// [`SLICE`] it has to fit into the time of the helper.
const DIGEST_MAX: u64 = 256 << 20;
const DIGEST_TIME: Duration = Duration::from_secs(5);

fn invalid(message: &str) -> HelperError {
    HelperError::new(ErrorCode::Validation, libc::EINVAL, message)
}

fn text<'a>(req: &'a Value, key: &str) -> HelperResult<&'a str> {
    let found = req.get(key).and_then(Value::as_str);
    found.ok_or_else(|| invalid("the scan request is not complete"))
}

/// A folder the walk is in.
struct Folder {
    path: String,
    /// What is left of the names that are held, the next one last.
    names: Vec<String>,
    /// The last of the held names when the folder has more after it.
    more: Option<String>,
}

/// Walks a folder in the order of the names, so that a path tells what is done.
struct Walk<'a> {
    root: BorrowedFd<'a>,
    uid: u32,
    /// Where the call before stopped.
    after: Vec<String>,
    open: Vec<Folder>,
    until: Instant,
    held: usize,
    /// Everything up to this path is done; with a `/` at its end it is a folder just entered.
    at: String,
    /// This call came further than the one before, so it may hand over.
    moved: bool,
    stopped: bool,
    skipped: u64,
}

struct Entry {
    path: String,
    stat: FileStat,
}

impl<'a> Walk<'a> {
    fn new(root: BorrowedFd<'a>, uid: u32, after: &str, held: usize) -> Self {
        let parts = after.split('/').filter(|_| !after.is_empty());
        let mut walk = Self {
            root,
            uid,
            after: parts.map(str::to_owned).collect(),
            open: Vec::new(),
            until: Instant::now() + SLICE,
            held,
            at: after.to_owned(),
            moved: false,
            stopped: false,
            skipped: 0,
        };
        walk.enter(String::new());
        walk
    }

    /// The name to begin with in a folder the call before was in, and whether it is done.
    fn begin(&self, folder: &str) -> Option<(String, bool)> {
        let mut last = self.after.iter();
        let mut parts = folder.split('/').filter(|part| !part.is_empty());
        if !parts.all(|part| last.next().is_some_and(|l| l == part)) {
            return None;
        }
        let name = last.next()?.clone();
        Some((name, last.next().is_none()))
    }

    fn enter(&mut self, path: String) -> bool {
        let Some((names, more)) = self.names(&path, self.begin(&path)) else {
            self.skipped += 1;
            return false;
        };
        self.open.push(Folder { path, names, more });
        true
    }

    /// The next names of a folder, the first one last, and the last of them when there are more.
    fn names(
        &self,
        path: &str,
        begin: Option<(String, bool)>,
    ) -> Option<(Vec<String>, Option<String>)> {
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW;
        let folder = if path.is_empty() {
            xp_openat2(self.root, ".", flags, 0).ok()?
        } else {
            xp_openat2(self.root, path, flags, 0).ok()?
        };
        let mut dir = Dir::from_fd(folder).ok()?;
        let done = |name: &String| {
            let before = |(last, done): &(String, bool)| name < last || (*done && name == last);
            begin.as_ref().is_some_and(before)
        };
        let mut names = Vec::new();
        let mut more = false;
        for entry in dir.iter().filter_map(Result::ok) {
            let name = entry_name(&entry);
            if name == "." || name == ".." || done(&name) {
                continue;
            }
            names.push(name);
            // The first names in order are kept, however many the folder has.
            if names.len() >= 2 * self.held {
                names.sort_unstable();
                names.truncate(self.held);
                more = true;
            }
        }
        names.sort_unstable();
        more |= names.len() > self.held;
        names.truncate(self.held);
        let last = names.last().filter(|_| more).cloned();
        names.reverse();
        Some((names, last))
    }

    /// Hands over to the next call.
    fn stop(&mut self) {
        self.stopped = true;
    }

    /// Where the next call goes on, when there is one.
    fn rest(&self) -> Option<&str> {
        self.stopped.then_some(self.at.as_str())
    }

    fn come_to(&mut self, path: String) {
        self.at = path;
        self.moved = true;
    }

    /// The next regular file of the account; nothing at the end, and when the time is over.
    fn next(&mut self) -> Option<Entry> {
        loop {
            // Nothing is left: there is no next call.
            if self.open.is_empty() {
                return None;
            }
            if self.moved && Instant::now() >= self.until {
                self.stop();
            }
            if self.stopped {
                return None;
            }
            let folder = self.open.last_mut()?;
            let Some(name) = folder.names.pop() else {
                let path = folder.path.clone();
                let more = folder.more.take();
                let next = more.and_then(|last| self.names(&path, Some((last, true))));
                match (next, self.open.last_mut()) {
                    (Some((names, more)), Some(folder)) if !names.is_empty() => {
                        folder.names = names;
                        folder.more = more;
                    }
                    _ => {
                        self.open.pop();
                        self.come_to(path);
                    }
                }
                continue;
            };
            let path = if folder.path.is_empty() {
                name
            } else {
                format!("{}/{name}", folder.path)
            };
            let Ok(stat) = fstatat(self.root, &path, AtFlags::AT_SYMLINK_NOFOLLOW) else {
                self.skipped += 1;
                self.come_to(path);
                continue;
            };
            if is_dir_mode(stat.st_mode) {
                let own = stat.st_uid == self.uid && path.split('/').count() < XP_MAX_TREE_DEPTH;
                if own && self.enter(path.clone()) {
                    // On the way back to where the call before stopped nothing is gained yet.
                    if self.begin(&path).is_none() {
                        self.come_to(path + "/");
                    }
                } else {
                    self.skipped += u64::from(!own);
                    self.come_to(path);
                }
                continue;
            }
            self.come_to(path.clone());
            if is_reg_mode(stat.st_mode) {
                if stat.st_uid == self.uid {
                    return Some(Entry { path, stat });
                }
                self.skipped += 1;
            }
        }
    }

    fn file(&mut self, path: &str) -> Option<File> {
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
        let file = xp_openat2(self.root, path, flags, 0).ok().map(File::from);
        self.skipped += u64::from(file.is_none());
        file
    }

    /// Up to `most` bytes of a file, or nothing when it cannot be read.
    fn read(&mut self, path: &str, most: u64) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let read = self.file(path)?.take(most).read_to_end(&mut bytes);
        self.skipped += u64::from(read.is_err());
        read.ok().map(|_| bytes)
    }
}

/// The SHA-256 and MD5 of a whole file, read in pieces. They name its content, so that a later
/// step acts on the same file only.
fn digests(file: File) -> Option<[String; 2]> {
    if file.metadata().ok()?.len() > DIGEST_MAX {
        return None;
    }
    let begun = Instant::now();
    let (mut sha256, mut md5) = (Sha256::new(), Md5::new());
    let (mut file, mut piece) = (file.take(DIGEST_MAX), vec![0; 64 * 1024]);
    while begun.elapsed() < DIGEST_TIME {
        let read = file.read(&mut piece).ok()?;
        if read == 0 {
            return Some([hex::encode(sha256.finalize()), hex::encode(md5.finalize())]);
        }
        sha256.update(&piece[..read]);
        md5.update(&piece[..read]);
    }
    None
}

/// What was found and the digests of the file it was found in.
fn judge(walk: &mut Walk<'_>, entry: &Entry) -> Option<(Judgement, [String; 2])> {
    let path = entry.path.as_str();
    let program = is_program(path);
    let most = if program || is_setting(path) {
        MAX_BINARY_BYTES as u64
    } else if is_picture(path) {
        PICTURE_HEAD
    } else {
        return None;
    };
    let source = walk.read(path, most)?;
    let mut found = if program {
        harmful::judge_program(path, &source)
    } else if is_setting(path) {
        harmful::judge_setting(&source)
    } else {
        harmful::judge_picture(&source)
    }?;
    drop(source);
    let digests = digests(walk.file(path)?).unwrap_or_else(|| {
        // Nothing can be done to a file this large by itself.
        found.certain = false;
        Default::default()
    });
    Some((found, digests))
}

fn shown(entry: &Entry, found: &Judgement, [sha256, md5]: &[String; 2]) -> Value {
    json!({
        "path": entry.path,
        "reason": found.reason,
        "certain": found.certain,
        "line": found.line,
        "cuts": found.cuts,
        "whole": found.whole,
        "sha256": sha256,
        "md5": md5,
        "bytes": entry.stat.st_size,
        "mode": entry.stat.st_mode & 0o7777,
        "changedAt": entry.stat.st_ctime,
        "writtenAt": entry.stat.st_mtime,
    })
}

/// The version and language of a WordPress from its `version.php`.
fn wordpress(source: &[u8]) -> Option<(String, String)> {
    let source = String::from_utf8_lossy(source);
    let value = |name: &str| {
        let line = source.lines().find(|l| l.trim_start().starts_with(name))?;
        let value = line.split_once('=')?.1.trim().trim_end_matches(';').trim();
        let value = value.trim_matches(['\'', '"']);
        let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        (!value.is_empty() && value.bytes().all(safe)).then(|| value.to_owned())
    };
    let language = value("$wp_local_package").unwrap_or_else(|| "en_US".to_owned());
    Some((value("$wp_version")?, language))
}

/// Which files a call reads: the ones that changed at or after `since`, and the ones of `also`,
/// which were found before. The time of the change cannot be set back by a program, unlike that
/// of the writing.
struct Wanted {
    since: i64,
    also: BTreeSet<String>,
}

impl Wanted {
    fn of(req: &Value) -> HelperResult<Self> {
        let since = req.get("since").and_then(Value::as_i64);
        let also = req
            .get("also")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        match (since, also) {
            (Some(since), Some(also)) => Ok(Self { since, also }),
            _ => Err(invalid("the scan requires since and also")),
        }
    }

    fn has(&self, entry: &Entry) -> bool {
        entry.stat.st_ctime >= self.since || self.also.contains(&entry.path)
    }
}

/// `path` is the website's folder and `after` the `next` of the call before, empty at the start.
pub fn op_scan_tree(home: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let path = text(req, "path")?;
    assert_safe_rel_path(path, false)?;
    let wanted = Wanted::of(req)?;
    let root = open_confined_dir(home, path, uid)?;
    let mut walk = Walk::new(root.as_fd(), uid, text(req, "after")?, NAMES);
    let (mut files, mut read, mut said) = (0u64, 0u64, 0);
    let (mut found, mut installs) = (Vec::new(), Vec::new());
    while let Some(entry) = walk.next() {
        files += 1;
        if entry.path.ends_with("wp-includes/version.php")
            && let Some(source) = walk.read(&entry.path, PICTURE_HEAD)
            && let Some((version, language)) = wordpress(&source)
        {
            let folder = entry.path.trim_end_matches("wp-includes/version.php");
            let install = json!({ "path": folder.trim_end_matches('/'), "version": version,
                "language": language });
            said += install.to_string().len();
            installs.push(install);
        }
        if wanted.has(&entry) {
            read += 1;
            if let Some((judgement, digests)) = judge(&mut walk, &entry) {
                let file = shown(&entry, &judgement, &digests);
                said += file.to_string().len();
                found.push(file);
            }
        }
        if said >= ANSWER {
            walk.stop();
        }
    }
    Ok(
        json!({ "files": files, "read": read, "skipped": walk.skipped, "found": found,
        "wordpress": installs, "next": walk.rest() }),
    )
}

/// `path` is the website's folder and `files` what to read in it. A file that is gone, or no longer
/// a regular one of the account, is passed over; so is a name no file may have, for whoever wrote
/// it must not keep the files beside it from being read.
pub fn op_scan_files(home: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let path = text(req, "path")?;
    assert_safe_rel_path(path, false)?;
    let files: Vec<String> = req
        .get("files")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| invalid("the scan requires files"))?;
    let root = open_confined_dir(home, path, uid)?;
    let mut reader = Walk::new(root.as_fd(), uid, "", 1);
    let (mut read, mut said) = (0u64, 0);
    let mut found = Vec::new();
    for path in files {
        if read > 0 && (Instant::now() >= reader.until || said >= ANSWER) {
            break;
        }
        read += 1;
        if assert_safe_rel_path(&path, false).is_err() {
            continue;
        }
        // The file as it is opened: no folder on the way to it may be a link.
        let Some(stat) = reader.file(&path).and_then(|f| fstat(f.as_fd()).ok()) else {
            continue;
        };
        if !is_reg_mode(stat.st_mode) || stat.st_uid != uid {
            continue;
        }
        let entry = Entry { path, stat };
        if let Some((judgement, digests)) = judge(&mut reader, &entry) {
            let file = shown(&entry, &judgement, &digests);
            said += file.to_string().len();
            found.push(file);
        }
    }
    Ok(json!({ "read": read, "found": found }))
}

/// The digest of one file, for a change that has to meet the file as it was judged.
pub fn op_digest(home: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let path = text(req, "path")?;
    assert_safe_rel_path(path, false)?;
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
    let file = xp_openat2(home, path, flags, 0);
    let file = File::from(file.map_err(|e| HelperError::from_nix(e, "openat2 digest failed"))?);
    let stat = fstat(file.as_fd()).map_err(|e| HelperError::from_nix(e, "fstat digest failed"))?;
    if !is_reg_mode(stat.st_mode) || stat.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "only the account's own regular files are compared",
        ));
    }
    let [sha256, _] = digests(file).ok_or_else(|| {
        HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "this file is too large to be compared",
        )
    })?;
    Ok(json!({ "path": path, "sha256": sha256, "bytes": stat.st_size }))
}

/// Compares a folder with the MD5 sums its publisher gives. `sums` holds each file's possible
/// sums, none for a file whose content is not published; `folders` are the ones that hold
/// nothing but those files, "" for the whole folder.
pub fn op_check_originals(home: BorrowedFd<'_>, uid: u32, req: &Value) -> HelperResult<Value> {
    let path = text(req, "path")?;
    assert_safe_rel_path(path, false)?;
    let sums: BTreeMap<String, Vec<String>> = req
        .get("sums")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| invalid("the check requires sums"))?;
    let folders: Vec<String> = req
        .get("folders")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| invalid("the check requires folders"))?;
    let inside = |path: &str| {
        let within = |f: &String| path.starts_with(f) && path[f.len()..].starts_with('/');
        folders.iter().any(|f| f.is_empty() || within(f))
    };
    let wanted = Wanted::of(req)?;
    let root = open_confined_dir(home, path, uid)?;
    let mut walk = Walk::new(root.as_fd(), uid, text(req, "after")?, NAMES);
    let (mut changed, mut unknown) = (Vec::new(), Vec::new());
    let (mut checked, mut said) = (0u64, 0);
    while let Some(entry) = walk.next() {
        let known = sums.get(&entry.path);
        // Only what a server runs can harm it; a log or a note in these folders is no finding.
        let relevant = is_program(&entry.path) || entry.path.ends_with(".js");
        if !relevant || !wanted.has(&entry) || (known.is_none() && !inside(&entry.path)) {
            continue;
        }
        checked += 1;
        let Some(file) = walk.file(&entry.path) else {
            continue;
        };
        // A file too large for a digest is not the published one.
        let [sha256, md5] = digests(file).unwrap_or_default();
        let list = match known {
            Some(sums) if !sums.is_empty() && !sums.contains(&md5) => &mut changed,
            None if is_program(&entry.path) => &mut unknown,
            _ => continue,
        };
        let file = json!({ "path": entry.path, "sha256": sha256,
            "bytes": entry.stat.st_size, "mode": entry.stat.st_mode & 0o7777,
            "changedAt": entry.stat.st_ctime, "writtenAt": entry.stat.st_mtime });
        said += file.to_string().len();
        list.push(file);
        if said >= ANSWER {
            walk.stop();
        }
    }
    Ok(json!({ "checked": checked, "changed": changed, "unknown": unknown, "next": walk.rest() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn a_walk_that_stops_after_every_step_meets_each_file_once() {
        let root = std::env::temp_dir().join(format!("xp-walk-{}", uuid::Uuid::new_v4()));
        let folders = ["a/b", "a/empty", "a/z", "c", "none/none"];
        for folder in folders {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let files = [
            "0", "a/1", "a/2", "a/b/1", "a/b/2", "a/b/3", "a/b/4", "a/b/5", "a/z/1", "b", "c/1",
        ];
        for file in files {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::os::unix::fs::symlink("/etc", root.join("a/link")).unwrap();
        let home = File::open(&root).unwrap();
        let uid = home.metadata().unwrap().uid();
        for held in [1, 2, 100] {
            let (mut seen, mut after, mut calls) = (Vec::new(), String::new(), 0);
            loop {
                let mut walk = Walk::new(home.as_fd(), uid, &after, held);
                walk.until = Instant::now();
                while let Some(entry) = walk.next() {
                    seen.push(entry.path);
                }
                calls += 1;
                match walk.rest() {
                    Some(rest) => {
                        assert_ne!(rest, after, "every call comes further");
                        after = rest.to_owned();
                    }
                    None => break,
                }
            }
            assert_eq!(seen, files, "{held} names at a time");
            assert!(calls > files.len());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_version_file_of_wordpress_gives_version_and_language() {
        let file = b"<?php\n$wp_version = '6.8.1';\n$wp_local_package = 'ar';\n";
        assert_eq!(wordpress(file), Some(("6.8.1".into(), "ar".into())));
        let file = b"<?php\n$wp_version = '6.8.1';\n";
        assert_eq!(wordpress(file), Some(("6.8.1".into(), "en_US".into())));
        assert_eq!(wordpress(b"<?php $wp_version = '../6';"), None);
        assert_eq!(wordpress(b"<?php"), None);
    }
}
