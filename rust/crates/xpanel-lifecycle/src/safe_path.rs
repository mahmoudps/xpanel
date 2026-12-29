//! Paths root works on. Below a folder an account can write, the account can put a link in place
//! of any name at any moment. So a path is opened name by name and then used by descriptor, and a
//! link in such a folder is followed only as far as that account's own folders.

use nix::fcntl::{OFlag, OpenHow, ResolveFlag, openat, openat2, readlinkat};
use nix::sys::stat::{Mode, mkdirat};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown};
use std::path::{Component, Path, PathBuf};

const FIRST_ACCOUNT_ID: u32 = 1000;
/// Old servers number their logins from here; a service that owns a folder is held to it as well.
const FIRST_LOGIN_ID: u32 = 500;
const MAX_LINKS: usize = 40;

/// The path of an open file or folder: whatever its name leads to later, this stays the same one.
pub fn at(open: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", open.as_raw_fd()))
}

/// Whether no account can change the names in this folder.
fn trusted(dir: &Metadata) -> bool {
    dir.uid() < FIRST_LOGIN_ID
        && dir.mode() & 0o002 == 0
        && (dir.mode() & 0o020 == 0 || dir.gid() < FIRST_LOGIN_ID)
}

/// Whether an account owns one of the folders above `path`, and so decides what is there.
pub fn in_account_folder(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .any(|dir| fs::symlink_metadata(dir).is_ok_and(|m| m.uid() >= FIRST_ACCOUNT_ID))
}

fn open_name(dir: &File, name: &OsStr) -> Result<File> {
    let flags = OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    Ok(File::from(openat(dir, name, flags, Mode::empty())?))
}

/// Makes the folder `name`; one in an account's folder belongs to that account.
fn make_name(dir: &File, name: &OsStr) -> Result<File> {
    let above = dir.metadata()?;
    let of_account = above.uid() >= FIRST_ACCOUNT_ID;
    let mode = if of_account { 0o750 } else { 0o777 };
    match mkdirat(dir, name, Mode::from_bits_truncate(mode)) {
        Ok(()) | Err(nix::errno::Errno::EEXIST) => {}
        Err(e) => return Err(e.into()),
    }
    let made = open_name(dir, name)?;
    let meta = made.metadata()?;
    if of_account && meta.is_dir() && meta.uid() != above.uid() {
        chown(at(&made), Some(above.uid()), Some(above.gid()))?;
    }
    Ok(made)
}

/// Opens the folder `path`, and makes what is missing of it when `make` is set.
pub fn folder(path: &Path, make: bool) -> Result<File> {
    let leads_out = || {
        Error::new(
            ErrorKind::PermissionDenied,
            "a link leads out of its folder",
        )
    };
    let names = |path: &Path| -> Vec<OsString> {
        let named = path.components().filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        });
        named.rev().collect()
    };
    if !path.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open("/")?;
    let (mut here, mut above) = (root, Vec::new());
    let (mut left, mut links) = (names(path), 0);
    // The account whose link the way took: the way then has to end in a folder of its own.
    let mut led_by: Option<u32> = None;
    while let Some(name) = left.pop() {
        if name == ".." {
            here = above.pop().unwrap_or(here);
            continue;
        }
        let next = match open_name(&here, &name) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if led_by.is_some_and(|uid| here.metadata().map_or(true, |m| m.uid() != uid)) {
                    return Err(leads_out());
                }
                if !make {
                    return Err(e);
                }
                make_name(&here, &name)?
            }
            opened => opened?,
        };
        let meta = next.metadata()?;
        if meta.is_dir() {
            above.push(std::mem::replace(&mut here, next));
            continue;
        }
        if !meta.is_symlink() {
            return Err(ErrorKind::NotADirectory.into());
        }
        links += 1;
        if links > MAX_LINKS {
            return Err(Error::from_raw_os_error(libc::ELOOP));
        }
        let dir = here.metadata()?;
        if !trusted(&dir) {
            let owner = if dir.uid() >= FIRST_LOGIN_ID {
                dir.uid()
            } else {
                meta.uid()
            };
            if owner < FIRST_LOGIN_ID || led_by.is_some_and(|uid| uid != owner) {
                return Err(leads_out());
            }
            led_by = Some(owner);
        }
        let target = PathBuf::from(readlinkat(&next, "")?);
        if target.is_absolute() && !above.is_empty() {
            here = above.swap_remove(0);
            above.clear();
        }
        left.extend(names(&target));
    }
    if led_by.is_some_and(|uid| here.metadata().map_or(true, |m| m.uid() != uid)) {
        return Err(leads_out());
    }
    Ok(here)
}

/// The folder `path` is in, and a path to work with in place of `path`. Its last name may still be
/// a link: rename, remove and `O_NOFOLLOW` do not follow it.
pub fn entry(path: &Path, make: bool) -> Result<(File, PathBuf)> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        let dir = folder(path, make)?;
        let entry = at(&dir).join(".");
        return Ok((dir, entry));
    };
    let dir = folder(parent, make)?;
    let entry = at(&dir).join(name);
    Ok((dir, entry))
}

/// The names in the folder `path`.
pub fn names(path: &Path) -> Result<Vec<OsString>> {
    names_in(&folder(path, false)?)
}

/// The names in an open folder.
pub fn names_in(dir: &File) -> Result<Vec<OsString>> {
    fs::read_dir(at(dir))?
        .map(|e| e.map(|e| e.file_name()))
        .collect()
}

/// The bytes, up to `max`, of `path` that is a regular file itself.
pub fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let (_dir, entry) = entry(path, false)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Opens the regular file of `uid` at `file` below `home`, through no link and with no second name. A pipe in its
/// place is refused at once.
pub fn open_below(home: &Path, file: &Path, uid: u32) -> Result<(File, Metadata)> {
    let home = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(home)?;
    let how = OpenHow::new()
        .flags(OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOCTTY | OFlag::O_CLOEXEC)
        .resolve(
            ResolveFlag::RESOLVE_BENEATH
                | ResolveFlag::RESOLVE_NO_SYMLINKS
                | ResolveFlag::RESOLVE_NO_MAGICLINKS
                | ResolveFlag::RESOLVE_NO_XDEV,
        );
    let file = File::from(openat2(&home, file, how).map_err(not_opened)?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok((file, meta))
}

/// The error of `openat2`, which the kernels of Enterprise Linux 8 got with an update.
fn not_opened(e: nix::errno::Errno) -> Error {
    match e {
        nix::errno::Errno::ENOSYS => Error::new(
            ErrorKind::Unsupported,
            "this kernel cannot open a customer's file safely (openat2 is missing); install the kernel update of the system, restart the server and start again",
        ),
        e => e.into(),
    }
}

/// Sets the mode of `entry` itself, which is no link.
pub fn set_mode(entry: &Path, mode: u32) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(entry)?;
    if file.metadata()?.is_symlink() {
        return Err(Error::from_raw_os_error(libc::ELOOP));
    }
    fs::set_permissions(at(&file), Permissions::from_mode(mode))
}

/// Makes the folder `path` where it is missing, and gives it its owner and mode.
pub fn ensure_dir(path: &Path, mode: u32, uid: u32, gid: u32) -> Result<()> {
    let dir = folder(path, true)?;
    let meta = dir.metadata()?;
    if (meta.uid(), meta.gid()) != (uid, gid) {
        chown(at(&dir), Some(uid), Some(gid))?;
    }
    if meta.mode() & 0o7777 != mode {
        fs::set_permissions(at(&dir), Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// The first name of `path` below `home` where a folder should be and is not: a file, or a link
/// that leads to no folder.
pub fn in_the_way(home: &Path, path: &Path) -> Option<PathBuf> {
    let mut at = home.to_owned();
    for name in path.strip_prefix(home).ok()? {
        at.push(name);
        fs::symlink_metadata(&at).ok()?;
        if !fs::metadata(&at).is_ok_and(|m| m.is_dir()) {
            return Some(at);
        }
    }
    None
}

/// The first name of `path` below `home` that is a link out of the account's folders.
pub fn leads_out(home: &Path, path: &Path) -> Option<PathBuf> {
    let mut at = home.to_owned();
    path.strip_prefix(home).ok()?.iter().find_map(|name| {
        at.push(name);
        folder(&at, false)
            .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
            .then(|| at.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_kernel_without_openat2_is_told_apart_from_a_refused_file() {
        use nix::errno::Errno;
        let old = not_opened(Errno::ENOSYS);
        assert_eq!(old.kind(), ErrorKind::Unsupported);
        assert!(old.to_string().contains("kernel update"));
        assert_eq!(not_opened(Errno::ELOOP).raw_os_error(), Some(libc::ELOOP));
    }

    #[test]
    fn an_accounts_own_plain_file_below_its_home_is_opened_only() {
        let dir = crate::test_dir::TestDir::new("xpanel-open-below");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("docs")).unwrap();
        std::fs::write(home.join("docs/list.txt"), "ready").unwrap();
        std::fs::write(dir.join("other.txt"), "other").unwrap();
        std::os::unix::fs::symlink(dir.join("other.txt"), home.join("docs/link.txt")).unwrap();
        std::fs::hard_link(dir.join("other.txt"), home.join("docs/hard.txt")).unwrap();
        let mode = Mode::from_bits_truncate(0o600);
        nix::unistd::mkfifo(&home.join("docs/pipe"), mode).unwrap();
        let uid = std::fs::metadata(&home).unwrap().uid();
        let open = |file: &str, uid| open_below(&home, Path::new(file), uid);

        assert_eq!(open("docs/list.txt", uid).unwrap().1.len(), 5);
        for refused in [
            "docs",
            "docs/none.txt",
            "docs/link.txt",
            "docs/hard.txt",
            "docs/pipe",
            "../other.txt",
        ] {
            let missing = open(refused, uid).unwrap_err().kind() == std::io::ErrorKind::NotFound;
            assert_eq!(missing, refused == "docs/none.txt", "{refused}");
        }
        assert!(open("docs/list.txt", uid + 1).is_err());
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn a_folder_is_never_changed_through_a_link_out_of_the_account() {
        let home = TestDir::new("xpanel-home");
        // Run by root the home would be root's own, where a link is followed: into the real `/etc`.
        if fs::metadata(&home).unwrap().uid() == 0 {
            chown(&home, Some(FIRST_ACCOUNT_ID), Some(FIRST_ACCOUNT_ID)).unwrap();
        }
        let etc = mode(Path::new("/etc"));
        let me = fs::metadata(&home).unwrap();
        let ensure = |rel: &str| ensure_dir(&home.join(rel), 0o700, me.uid(), me.gid());

        ensure("mail/a.test/info").unwrap();
        assert_eq!(mode(&home.join("mail/a.test/info")), 0o700);
        for (name, target) in [("logs", "/etc"), ("up", "../../etc"), ("tmp", "nowhere")] {
            symlink(target, home.join(name)).unwrap();
        }
        for led in ["logs", "logs/new", "up", "up/new"] {
            let refused = ensure(led).unwrap_err();
            assert_eq!(
                refused.to_string(),
                "a link leads out of its folder",
                "{led}"
            );
        }
        assert!(entry(&home.join("logs/passwd"), false).is_err());
        assert_eq!(mode(Path::new("/etc")), etc);
        fs::write(home.join("site"), "").unwrap();
        assert!(ensure("site/public_html").is_err());
        symlink("loop", home.join("loop")).unwrap();
        assert!(ensure("loop").is_err());
    }

    #[test]
    fn a_link_to_another_folder_of_the_account_and_one_of_the_system_still_lead() {
        let home = TestDir::new("xpanel-home");
        let me = fs::metadata(&home).unwrap();
        fs::create_dir_all(home.join("sites/new")).unwrap();
        symlink("sites/new", home.join("web")).unwrap();
        symlink(home.join("sites"), home.join("all")).unwrap();
        ensure_dir(&home.join("web/a"), 0o711, me.uid(), me.gid()).unwrap();
        ensure_dir(&home.join("all/new/../new"), 0o710, me.uid(), me.gid()).unwrap();
        assert_eq!(mode(&home.join("sites/new/a")), 0o711);
        assert_eq!(mode(&home.join("sites/new")), 0o710);

        // `/bin` or `/var/run` is a link of the system.
        let run = folder(Path::new("/var/run"), false).unwrap();
        let real = fs::metadata("/var/run").unwrap();
        assert_eq!(run.metadata().unwrap().ino(), real.ino());
        assert!(!in_account_folder(Path::new("/var/run/a")));
        assert!(in_account_folder(&home.join("a")));
        assert!(entry(&home.join("none/a"), false).is_err_and(|e| e.kind() == ErrorKind::NotFound));
    }

    #[test]
    fn what_stands_in_the_way_of_a_folder_is_named() {
        let home = TestDir::new("xpanel-home");
        fs::create_dir_all(home.join("web/a")).unwrap();
        fs::write(home.join("web/b"), "").unwrap();
        symlink("nowhere", home.join("web/c")).unwrap();
        symlink("a", home.join("web/d")).unwrap();
        let found = |rel: &str| in_the_way(&home, &home.join(rel));
        assert_eq!(found("web/a/new/public_html"), None);
        assert_eq!(found("web/d/public_html"), None);
        assert_eq!(found("web/b/public_html"), Some(home.join("web/b")));
        assert_eq!(found("web/c"), Some(home.join("web/c")));

        symlink("/usr", home.join("web/e")).unwrap();
        let out = |rel: &str| leads_out(&home, &home.join(rel));
        assert_eq!(out("web/e"), Some(home.join("web/e")));
        assert_eq!(out("web/e/bin"), Some(home.join("web/e")));
        for inside in ["web/a", "web/a/new", "web/b", "web/c", "web/d"] {
            assert_eq!(out(inside), None, "{inside}");
        }
    }
}
