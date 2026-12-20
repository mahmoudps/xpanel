//! One local standalone account archive, streamed to a discard sink. This checks
//! readability and member paths, not application consistency or recoverability.
use crate::{
    backups::{ArchiveLink, Compression, archive_link},
    error::xpanel_err_detail,
    ports::is_valid_username,
    routes::AgentAppState,
};
use flate2::bufread::GzDecoder;
use nix::{
    dir::Dir,
    fcntl::{AtFlags, OFlag, openat},
    sys::stat::{Mode, fstat, fstatat},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Component, Path},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use xpanel_core::{ErrorCode, XpanelError};

const MAX_NAMES: usize = 4096;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MAX_STREAM: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MEMBERS: usize = 200_000;
// The kernel's PATH_MAX, plus the terminator GNU tar stores with a long name.
const MAX_LONG_NAME: u64 = 4097;
const TIME_LIMIT: Duration = Duration::from_secs(60);
static READER: Semaphore = Semaphore::const_new(1);

fn unavailable() -> XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        "operation unavailable",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("archive_unverified")),
        ],
    )
}

pub(crate) async fn verify(state: &AgentAppState) -> xpanel_core::Result<Value> {
    let permit = READER.try_acquire().map_err(|_| unavailable())?;
    let root = state.backup_root.clone();
    let deadline = Instant::now() + TIME_LIMIT;
    // Keep the permit in the worker even if the request times out during a filesystem read.
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (file, compression) = select(&root, deadline)?;
        let before = fstat(&file)?;
        let input = BufReader::new((&file).take(MAX_ARCHIVE + 1));
        let result = check(input, compression, deadline, MAX_STREAM)?;
        let after = fstat(&file)?;
        if before.st_size != after.st_size
            || before.st_ctime != after.st_ctime
            || before.st_ctime_nsec != after.st_ctime_nsec
            || after.st_nlink != 1
        {
            return Err(invalid());
        }
        Ok(result)
    });
    tokio::time::timeout(TIME_LIMIT, task)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn directory_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW
}

fn private_directory(dir: &Dir) -> io::Result<()> {
    let stat = fstat(dir)?;
    if stat.st_uid != 0 || stat.st_mode & 0o077 != 0 {
        return Err(invalid());
    }
    Ok(())
}

fn eligible(username: &str, file: &str) -> Option<(String, Compression)> {
    if !is_valid_username(username) || archive_link(username, file)? != ArchiveLink::Standalone {
        return None;
    }
    let compression = Compression::of(file)?;
    let stamp = file
        .strip_prefix(&format!("xpanel-backup-{username}-"))?
        .get(..16)?;
    Some((stamp.to_owned(), compression))
}

// Traverse only directories held open by descriptor. The caller supplies no path,
// account or filename. Skip the control backup and never follow links or open devices.
fn select(root: &Path, deadline: Instant) -> io::Result<(File, Compression)> {
    if !root.is_absolute() || root == Path::new("/") {
        return Err(invalid());
    }
    let mut base = Dir::open("/", directory_flags(), Mode::empty())?;
    for component in root.components().skip(1) {
        let Component::Normal(name) = component else {
            return Err(invalid());
        };
        base = Dir::openat(&base, name, directory_flags(), Mode::empty())?;
    }
    private_directory(&base)?;
    let mut names = 0;
    let mut count = || {
        names += 1;
        if names > MAX_NAMES || Instant::now() >= deadline {
            return Err(invalid());
        }
        Ok(())
    };
    let mut newest: Option<(String, File, Compression)> = None;
    let mut accounts = Dir::openat(&base, ".", directory_flags(), Mode::empty())?;
    for account in accounts.iter() {
        count()?;
        let account = account?;
        let Ok(user) = account.file_name().to_str() else {
            continue;
        };
        if !is_valid_username(user) {
            continue;
        }
        let dir = Dir::openat(&base, user, directory_flags(), Mode::empty())?;
        private_directory(&dir)?;
        let mut files = Dir::openat(&dir, ".", directory_flags(), Mode::empty())?;
        for entry in files.iter() {
            count()?;
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Some((stamp, compression)) = eligible(user, name) else {
                continue;
            };
            if newest.as_ref().is_some_and(|(best, _, _)| *best >= stamp) {
                continue;
            }
            let stat = fstatat(&dir, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
            if stat.st_mode & libc::S_IFMT != libc::S_IFREG
                || stat.st_uid != 0
                || stat.st_mode & 0o077 != 0
                || stat.st_nlink != 1
            {
                return Err(invalid());
            }
            // A larger archive is left to a restore; the newest one within the limit is read.
            if !(1..=MAX_ARCHIVE).contains(&(stat.st_size as u64)) {
                continue;
            }
            let fd = openat(
                &dir,
                name,
                OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
                Mode::empty(),
            )?;
            let opened = fstat(&fd)?;
            if (stat.st_dev, stat.st_ino) != (opened.st_dev, opened.st_ino) {
                return Err(invalid());
            }
            newest = Some((stamp, File::from(fd), compression));
        }
    }
    let (_, file, compression) = newest.ok_or_else(invalid)?;
    Ok((file, compression))
}

fn check<R: BufRead>(
    reader: R,
    compression: Compression,
    deadline: Instant,
    cap: u64,
) -> io::Result<Value> {
    // Reading through EOF checks the checksum. Never silently accept a second stream.
    let (result, mut rest) = match compression {
        Compression::Uncompressed => return stream(reader, deadline, cap),
        Compression::Gzip => {
            let mut decoder = GzDecoder::new(reader);
            (stream(&mut decoder, deadline, cap)?, decoder.into_inner())
        }
        Compression::Zstd => {
            let mut decoder = zstd::Decoder::with_buffer(reader)?.single_frame();
            // The largest window the ordinary levels use: an archive cannot ask for more memory.
            decoder.window_log_max(23)?;
            (stream(&mut decoder, deadline, cap)?, decoder.finish())
        }
    };
    if !rest.fill_buf()?.is_empty() {
        return Err(invalid());
    }
    Ok(result)
}

fn member_path(raw: &[u8], directory: bool) -> io::Result<&[u8]> {
    let path = raw.strip_prefix(b"./").unwrap_or(raw);
    let path = if directory {
        path.strip_suffix(b"/").unwrap_or(path)
    } else {
        path
    };
    if directory && matches!(raw, b"." | b"./") {
        return Ok(b".");
    }
    if path.iter().any(|b| b.is_ascii_control() || *b == b'\\')
        || path
            .split(|b| *b == b'/')
            .any(|p| p.is_empty() || p == b"." || p == b".." || p.len() > 255)
    {
        return Err(invalid());
    }
    Ok(path)
}

#[derive(Clone, Copy, PartialEq)]
enum Member {
    Directory,
    File,
    Link,
}

/// The name a GNU `L` or `K` header carries for the next member: bounded and ended by one zero byte.
fn long_name<R: Read>(entry: &mut tar::Entry<'_, R>) -> io::Result<Vec<u8>> {
    let size = entry.size();
    if !(2..=MAX_LONG_NAME).contains(&size) || *entry.path_bytes() != *b"././@LongLink" {
        return Err(invalid());
    }
    let mut name = vec![0; size as usize];
    entry.read_exact(&mut name)?;
    if name.pop() != Some(0) || name.contains(&0) {
        return Err(invalid());
    }
    Ok(name)
}

fn stream<R: Read>(reader: R, deadline: Instant, cap: u64) -> io::Result<Value> {
    let mut input = reader.take(cap + 1);
    let mut archive = tar::Archive::new(&mut input);
    let mut paths = BTreeMap::new();
    let mut buffer = [0_u8; 32 * 1024];
    let (mut files, mut directories, mut links) = (0, 0, 0);
    let (mut bytes, mut end) = (0_u64, 0_u64);
    let (mut next_path, mut next_target) = (None, None);
    // Raw iteration keeps every extension header here, so none can accumulate inside tar.
    for entry in archive.entries()?.raw(true) {
        if Instant::now() >= deadline || paths.len() >= MAX_MEMBERS {
            return Err(invalid());
        }
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let size = entry.size();
        if size > cap {
            return Err(invalid());
        }
        end = entry.raw_file_position() + size.next_multiple_of(512);
        if end > cap {
            return Err(invalid());
        }
        if kind.is_gnu_longname() || kind.is_gnu_longlink() {
            let name = if kind.is_gnu_longname() {
                &mut next_path
            } else {
                &mut next_target
            };
            if name.replace(long_name(&mut entry)?).is_some() {
                return Err(invalid());
            }
            continue;
        }
        let member = if kind.is_dir() {
            Member::Directory
        } else if kind.is_file() {
            Member::File
        } else if kind.is_symlink() || kind.is_hard_link() {
            Member::Link
        } else {
            return Err(invalid());
        };
        let directory = member == Member::Directory;
        let long_target = next_target.take();
        if member != Member::File && size != 0 || member != Member::Link && long_target.is_some() {
            return Err(invalid());
        }
        let raw = next_path
            .take()
            .unwrap_or_else(|| entry.path_bytes().into_owned());
        let path = member_path(&raw, directory)?;
        if member == Member::Link {
            let target = long_target
                .or_else(|| entry.link_name_bytes().map(|t| t.into_owned()))
                .filter(|t| !t.is_empty() && !t.iter().any(u8::is_ascii_control))
                .ok_or_else(invalid)?;
            // A symbolic link is only text here. A hard link must name a file already read.
            if kind.is_hard_link() && paths.get(member_path(&target, false)?) != Some(&Member::File)
            {
                return Err(invalid());
            }
            links += 1;
        }
        if paths.insert(path.to_vec(), member).is_some() {
            return Err(invalid());
        }
        if directory {
            directories += 1;
        } else if member == Member::File {
            files += 1;
            let mut remaining = size;
            while remaining != 0 {
                if Instant::now() >= deadline {
                    return Err(invalid());
                }
                let n = entry.read(&mut buffer)?;
                if n == 0 {
                    return Err(invalid());
                }
                remaining -= n as u64;
                bytes += n as u64;
            }
        }
    }
    // A long name without its member is a truncated archive.
    if next_path.is_some() || next_target.is_some() {
        return Err(invalid());
    }
    // Neither a file nor a link can also be a parent, in either member order.
    for path in paths.keys() {
        for (i, &byte) in path.iter().enumerate() {
            if byte == b'/'
                && paths
                    .get(&path[..i])
                    .is_some_and(|m| *m != Member::Directory)
            {
                return Err(invalid());
            }
        }
    }
    // tar accepts EOF without a terminator. Require both zero blocks and consume
    // all subsequent padding to check for truncation and trailing hidden members.
    let input = archive.into_inner();
    if files == 0 || cap + 1 - input.limit() != end + 512 {
        return Err(invalid());
    }
    let mut padding = 0;
    loop {
        if Instant::now() >= deadline {
            return Err(invalid());
        }
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().any(|&b| b != 0) {
            return Err(invalid());
        }
        padding += n;
    }
    if input.limit() == 0 || padding < 512 || !padding.is_multiple_of(512) {
        return Err(invalid());
    }
    Ok(
        json!({"archives":1, "files":files, "directories":directories, "links":links, "bytesRead":bytes}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression as Level, write::GzEncoder};
    use std::io::Write;

    fn sample(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for &(name, kind, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::new(kind));
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_size(contents.len() as u64);
            header.set_cksum();
            archive.append(&header, contents).unwrap();
        }
        archive.into_inner().unwrap()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Level::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn inspect(bytes: &[u8], compressed: Compression) -> io::Result<Value> {
        check(bytes, compressed, Instant::now() + TIME_LIMIT, MAX_STREAM)
    }

    #[test]
    fn only_standalone_account_archives_are_eligible() {
        let stamp = "20261217T020000Z";
        for (suffix, compressed) in [
            (".tar", Compression::Uncompressed),
            (".tar.gz", Compression::Gzip),
            ("-000000000001.tar.gz", Compression::Gzip),
            (".tar.zst", Compression::Zstd),
        ] {
            let name = format!("xpanel-backup-example-{stamp}{suffix}");
            assert_eq!(eligible("example", &name), Some((stamp.into(), compressed)));
            assert_eq!(eligible("another", &name), None);
        }
        for suffix in [".tar.part", "-full.tar", "-diff-20261216T020000Z.tar.gz"] {
            assert_eq!(
                eligible("example", &format!("xpanel-backup-example-{stamp}{suffix}")),
                None
            );
        }
        assert!(eligible("_control", "xpanel-control-20261217T020000Z.tar.gz").is_none());
    }

    #[test]
    fn reads_complete_tar_and_gzip_without_disclosing_member_data() {
        let tar = sample(&[
            ("./", b'5', b""),
            ("./private/", b'5', b""),
            ("./private/sample.txt", b'0', b"payload"),
            ("./empty", b'0', b""),
        ]);
        let expected = json!({"archives":1,"files":2,"directories":2,"links":0,"bytesRead":7});
        assert_eq!(inspect(&tar, Compression::Uncompressed).unwrap(), expected);
        assert_eq!(inspect(&gzip(&tar), Compression::Gzip).unwrap(), expected);
        let packed = zstd::encode_all(&tar[..], 3).unwrap();
        assert_eq!(inspect(&packed, Compression::Zstd).unwrap(), expected);
        let cut = &packed[..packed.len() - 1];
        assert!(inspect(cut, Compression::Zstd).is_err());
        let twice = [packed.as_slice(), packed.as_slice()].concat();
        assert!(inspect(&twice, Compression::Zstd).is_err());
        assert!(
            check(
                &tar[..],
                Compression::Uncompressed,
                Instant::now(),
                MAX_STREAM
            )
            .is_err()
        );
        assert!(
            check(
                &gzip(&tar)[..],
                Compression::Gzip,
                Instant::now() + TIME_LIMIT,
                2048
            )
            .is_err()
        );
    }

    #[test]
    fn refuses_ambiguous_paths_links_devices_and_extensions() {
        for name in [
            "/etc/file",
            "../file",
            "./a/../file",
            "./a//file",
            "./a/./file",
            "a\\file",
            "bad\nname",
        ] {
            assert!(inspect(&sample(&[(name, b'0', b"x")]), Compression::Uncompressed).is_err());
        }
        for &kind in b"12346DLKPxgS" {
            let tar = sample(&[("plain", b'0', b"x"), ("special", kind, b"")]);
            assert!(inspect(&tar, Compression::Uncompressed).is_err());
        }
        for paths in [["a", "./a"], ["a", "a/b"], ["./a/b", "a"]] {
            let tar = sample(&[(paths[0], b'0', b""), (paths[1], b'0', b"x")]);
            assert!(inspect(&tar, Compression::Uncompressed).is_err());
        }
        assert!(inspect(&sample(&[("./", b'5', b"")]), Compression::Uncompressed).is_err());
    }

    fn linked(entries: &[(&str, u8, &str, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for &(name, kind, target, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::new(kind));
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.as_mut_bytes()[157..157 + target.len()].copy_from_slice(target.as_bytes());
            header.set_size(contents.len() as u64);
            header.set_cksum();
            archive.append(&header, contents).unwrap();
        }
        archive.into_inner().unwrap()
    }

    #[test]
    fn reads_the_links_and_long_names_gnu_tar_writes() {
        // The same writer as a real backup: a long path, a long link target, both link kinds.
        let home = std::env::temp_dir().join(format!("archive-read-{}", uuid::Uuid::new_v4()));
        let deep = home.join("d".repeat(90)).join("e".repeat(90));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("file"), b"payload").unwrap();
        std::fs::hard_link(deep.join("file"), home.join("z-copy")).unwrap();
        std::os::unix::fs::symlink("/srv/".to_owned() + &"t".repeat(150), home.join("link"))
            .unwrap();
        let out = std::process::Command::new("/usr/bin/tar")
            .args(["--create", "--format=gnu", "--sort=name", "-C"])
            .arg(&home)
            .arg(".")
            .output()
            .unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(out.status.success());
        let expected = json!({"archives":1,"files":1,"directories":3,"links":2,"bytesRead":7});
        assert_eq!(
            inspect(&out.stdout, Compression::Uncompressed).unwrap(),
            expected
        );
        assert_eq!(
            inspect(&gzip(&out.stdout), Compression::Gzip).unwrap(),
            expected
        );
    }

    #[test]
    fn refuses_links_and_long_names_that_do_not_describe_one_member() {
        const LONG: &str = "././@LongLink";
        let file = ("file", b'0', "", &b"x"[..]);
        for entries in [
            // A hard link to nothing, to a later member, to a link or out of the archive.
            vec![file, ("copy", b'1', "missing", b"")],
            vec![("copy", b'1', "file", b""), file],
            vec![file, ("a", b'2', "file", b""), ("b", b'1', "a", b"")],
            vec![file, ("copy", b'1', "../file", b"")],
            // A link with no target or with data, and a member below a link.
            vec![file, ("a", b'2', "", b"")],
            vec![file, ("a", b'2', "file", b"x")],
            vec![file, ("a", b'2', "dir", b""), ("a/b", b'0', "", b"x")],
            // A long name that is repeated, unterminated, unsafe, misplaced or without a member.
            vec![(LONG, b'L', "", b"one\0"), (LONG, b'L', "", b"two\0"), file],
            vec![(LONG, b'L', "", b"one"), file],
            vec![(LONG, b'L', "", b"../one\0"), file],
            vec![(LONG, b'K', "", b"target\0"), file],
            vec![("other", b'L', "", b"one\0"), file],
            vec![file, (LONG, b'L', "", b"one\0")],
        ] {
            assert!(
                inspect(&linked(&entries), Compression::Uncompressed).is_err(),
                "{entries:?}"
            );
        }
        let long = vec![b'a'; MAX_LONG_NAME as usize + 1];
        assert!(
            inspect(
                &linked(&[(LONG, b'L', "", &long), file]),
                Compression::Uncompressed
            )
            .is_err()
        );
        assert!(
            inspect(
                &linked(&[file, ("a", b'2', "file", b"")]),
                Compression::Uncompressed
            )
            .is_ok()
        );
    }

    #[test]
    fn refuses_truncation_invalid_checksums_and_unreviewed_trailing_data() {
        let tar = sample(&[("document", b'0', b"test")]);
        for length in [0, 511, 513, 1024, 1536, tar.len() - 1] {
            assert!(inspect(&tar[..length], Compression::Uncompressed).is_err());
        }
        let mut damaged = tar.clone();
        damaged[0] ^= 1;
        assert!(inspect(&damaged, Compression::Uncompressed).is_err());
        assert!(
            inspect(
                &[tar.as_slice(), tar.as_slice()].concat(),
                Compression::Uncompressed
            )
            .is_err()
        );
        let compressed = gzip(&tar);
        let mut bad_crc = compressed.clone();
        bad_crc[compressed.len() - 8] ^= 1;
        assert!(inspect(&bad_crc, Compression::Gzip).is_err());
        assert!(inspect(&compressed[..compressed.len() - 1], Compression::Gzip).is_err());
        assert!(
            inspect(
                &[compressed.as_slice(), compressed.as_slice()].concat(),
                Compression::Gzip
            )
            .is_err()
        );
    }
}
