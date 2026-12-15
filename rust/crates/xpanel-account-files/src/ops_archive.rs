use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use bzip2::bufread::BzDecoder;
use bzip2::write::BzEncoder;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, RenameFlags};
use nix::sys::stat::{FileStat, Mode, fchmod, fstat, fstatat, futimens, mkdirat};
use nix::sys::time::TimeSpec;
use nix::unistd::{UnlinkatFlags, fsync, getegid, geteuid, getpid, syncfs, unlinkat};
use serde_json::Value;
use tar::{Builder as TarBuilder, EntryType as TarEntryType, Header as TarHeader};
use time::OffsetDateTime;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{ArchiveExtraction, MAX_ARCHIVE_BYTES};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

use crate::error::{HelperError, HelperResult};
use crate::ops_basic::{
    CopyBudget, require_managed_entry, respond_entry_at, scan_copy_source, skipped_tree_name,
};
use crate::path::{
    StagingGuard, XP_MAX_PATH_BYTES, XP_MAX_TREE_DEPTH, XP_NAME_MAX, assert_safe_rel_path,
    generate_random_hex, open_confined_dir, rel_path_within, split_rel_path,
};
use crate::syscall::{is_dir_mode, is_reg_mode, xp_openat2, xp_renameat2};

pub const XP_ARCHIVE_LIMIT_MESSAGE: &str =
    "archive exceeds the entry, 512 MiB size or disk quota limit";
const XP_ARCHIVE_RATIO_FLOOR: u64 = 16 * 1024 * 1024;
const XP_MAX_ARCHIVE_RATIO: u64 = 250;
const XP_MAX_ZIP_DIRECTORY_BYTES: u64 = 8 * 1024 * 1024;
const XP_MAX_PAX_BYTES: usize = 65536;
const XP_IO_CHUNK: usize = 65536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    None,
    Gzip,
    Deflate,
    Bzip2,
    Zstd,
}

fn archive_byte_ceiling(archive_quota_bytes: u64) -> u64 {
    if archive_quota_bytes > 0 && archive_quota_bytes < MAX_ARCHIVE_BYTES {
        archive_quota_bytes
    } else {
        MAX_ARCHIVE_BYTES
    }
}

fn archive_format(name: &str) -> Option<(bool, Codec)> {
    const FORMATS: &[(&str, bool, Codec)] = &[
        (".zip", true, Codec::Deflate),
        (".tar", false, Codec::None),
        (".tar.gz", false, Codec::Gzip),
        (".tgz", false, Codec::Gzip),
        (".tar.bz2", false, Codec::Bzip2),
        (".tbz2", false, Codec::Bzip2),
        (".tar.zst", false, Codec::Zstd),
        (".tzst", false, Codec::Zstd),
    ];
    for &(suffix, is_zip, codec) in FORMATS {
        if name.len() > suffix.len()
            && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return Some((is_zip, codec));
        }
    }
    None
}

fn unix_to_zip_datetime(sec: i64) -> ZipDateTime {
    let Ok(dt) = OffsetDateTime::from_unix_timestamp(sec) else {
        return ZipDateTime::DEFAULT;
    };
    if dt.year() < 1980 || dt.year() > 2107 {
        return ZipDateTime::DEFAULT;
    }
    ZipDateTime::from_date_and_time(
        dt.year() as u16,
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
    .unwrap_or(ZipDateTime::DEFAULT)
}

fn zip_datetime_to_unix(dt: ZipDateTime) -> i64 {
    let Ok(month) = time::Month::try_from(dt.month()) else {
        return 0;
    };
    let Ok(date) = time::Date::from_calendar_date(i32::from(dt.year()), month, dt.day()) else {
        return 0;
    };
    let Ok(t) = time::Time::from_hms(dt.hour(), dt.minute(), dt.second()) else {
        return 0;
    };
    time::PrimitiveDateTime::new(date, t)
        .assume_utc()
        .unix_timestamp()
        .max(0)
}

/* --- Compression --- */

enum TarStreamWriter {
    None(File),
    Gzip(GzEncoder<File>),
    Bzip2(BzEncoder<File>),
    Zstd(zstd::stream::write::Encoder<'static, File>),
}

impl Write for TarStreamWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::None(f) => f.write(buf),
            Self::Gzip(w) => w.write(buf),
            Self::Bzip2(w) => w.write(buf),
            Self::Zstd(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::None(f) => f.flush(),
            Self::Gzip(w) => w.flush(),
            Self::Bzip2(w) => w.flush(),
            Self::Zstd(w) => w.flush(),
        }
    }
}

impl TarStreamWriter {
    fn open(codec: Codec, file: File) -> HelperResult<Self> {
        match codec {
            Codec::None => Ok(Self::None(file)),
            Codec::Gzip => Ok(Self::Gzip(GzEncoder::new(
                file,
                flate2::Compression::default(),
            ))),
            Codec::Bzip2 => Ok(Self::Bzip2(BzEncoder::new(
                file,
                bzip2::Compression::best(),
            ))),
            Codec::Zstd => {
                let enc = zstd::stream::write::Encoder::new(file, 3).map_err(|e| {
                    HelperError::from_io(&e, "archive compression initialization failed")
                })?;
                Ok(Self::Zstd(enc))
            }
            Codec::Deflate => Err(HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EINVAL,
                "invalid tar codec",
            )),
        }
    }

    fn finish(self) -> HelperResult<File> {
        match self {
            Self::None(f) => Ok(f),
            Self::Gzip(w) => w
                .finish()
                .map_err(|e| HelperError::from_io(&e, "archive compression failed")),
            Self::Bzip2(w) => w
                .finish()
                .map_err(|e| HelperError::from_io(&e, "archive compression failed")),
            Self::Zstd(w) => w
                .finish()
                .map_err(|e| HelperError::from_io(&e, "archive compression failed")),
        }
    }
}

struct ExactSizeReader<R> {
    inner: R,
    expected: u64,
    read_so_far: u64,
}

impl<R: Read> Read for ExactSizeReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            if self.read_so_far != self.expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "a file changed while it was being archived",
                ));
            }
            return Ok(0);
        }
        self.read_so_far = self
            .read_so_far
            .checked_add(n as u64)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "size overflow"))?;
        if self.read_so_far > self.expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a file changed while it was being archived",
            ));
        }
        Ok(n)
    }
}

fn open_source_dir_stream(dir_fd: BorrowedFd<'_>) -> HelperResult<Dir> {
    let scan_fd = dir_fd
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup archive source folder failed"))?;
    Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))
}

fn archive_add_zip(
    zw: &mut ZipWriter<File>,
    parent_fd: BorrowedFd<'_>,
    name: &str,
    rel: &str,
    uid: u32,
    depth: usize,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the archive limit",
        ));
    }
    let fd = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "open archive source failed"))?;
    let st =
        fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "inspect archive source failed"))?;
    require_managed_entry(&st, uid)?;
    let add_bytes = if is_reg_mode(st.st_mode) {
        st.st_size.max(0) as u64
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

    let zdt = unix_to_zip_datetime(st.st_mtime);
    let perms = (st.st_mode & 0o777) as u32;

    if is_dir_mode(st.st_mode) {
        if rel.len() + 1 > XP_MAX_PATH_BYTES {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::ENAMETOOLONG,
                "archive entry path is too long",
            ));
        }
        let dir_rel = format!("{rel}/");
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(perms)
            .last_modified_time(zdt);
        zw.add_directory(&dir_rel, opts).map_err(|e| {
            HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EIO,
                format!("write archive output failed: {e}"),
            )
        })?;
        let mut dir = open_source_dir_stream(fd.as_fd())?;
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))?;
            let child = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
                HelperError::new(
                    ErrorCode::Validation,
                    libc::EINVAL,
                    "archive source entry name is not valid UTF-8",
                )
            })?;
            if skipped_tree_name(child) {
                continue;
            }
            if rel.len() + 1 + child.len() > XP_MAX_PATH_BYTES {
                return Err(HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::ENAMETOOLONG,
                    "archive entry path is too long",
                ));
            }
            let child_rel = format!("{rel}/{child}");
            archive_add_zip(zw, fd.as_fd(), child, &child_rel, uid, depth + 1, budget)?;
        }
        return Ok(());
    }

    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(perms)
        .last_modified_time(zdt);
    zw.start_file(rel, opts).map_err(|e| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            format!("write archive output failed: {e}"),
        )
    })?;

    let mut file = File::from(fd);
    let mut buf = [0u8; XP_IO_CHUNK];
    let mut total: i64 = 0;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(HelperError::from_io(&e, "read archive source failed")),
        };
        if (n as i64) > st.st_size - total {
            return Err(HelperError::new(
                ErrorCode::Conflict,
                libc::EAGAIN,
                "a file changed while it was being archived",
            ));
        }
        total += n as i64;
        zw.write_all(&buf[..n]).map_err(|e| {
            HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EIO,
                format!("write archive output failed: {e}"),
            )
        })?;
    }
    if total != st.st_size {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EAGAIN,
            "a file changed while it was being archived",
        ));
    }
    Ok(())
}

fn archive_add_tar(
    builder: &mut TarBuilder<TarStreamWriter>,
    parent_fd: BorrowedFd<'_>,
    name: &str,
    rel: &str,
    uid: u32,
    depth: usize,
    budget: &mut CopyBudget,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the archive limit",
        ));
    }
    let fd = xp_openat2(
        parent_fd,
        name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "open archive source failed"))?;
    let st =
        fstat(fd.as_fd()).map_err(|e| HelperError::from_nix(e, "inspect archive source failed"))?;
    require_managed_entry(&st, uid)?;
    let add_bytes = if is_reg_mode(st.st_mode) {
        st.st_size.max(0) as u64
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

    let mut header = TarHeader::new_gnu();
    header.set_mode((st.st_mode & 0o777) as u32);
    header.set_uid(u64::from(geteuid().as_raw()));
    header.set_gid(u64::from(getegid().as_raw()));
    header.set_mtime(st.st_mtime.max(0) as u64);

    if is_dir_mode(st.st_mode) {
        if rel.len() + 1 > XP_MAX_PATH_BYTES {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::ENAMETOOLONG,
                "archive entry path is too long",
            ));
        }
        let dir_rel = format!("{rel}/");
        header.set_entry_type(TarEntryType::Directory);
        header.set_size(0);
        builder
            .append_data(&mut header, Path::new(&dir_rel), std::io::empty())
            .map_err(|e| HelperError::from_io(&e, "write archive output failed"))?;

        let mut dir = open_source_dir_stream(fd.as_fd())?;
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))?;
            let child = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
                HelperError::new(
                    ErrorCode::Validation,
                    libc::EINVAL,
                    "archive source entry name is not valid UTF-8",
                )
            })?;
            if skipped_tree_name(child) {
                continue;
            }
            if rel.len() + 1 + child.len() > XP_MAX_PATH_BYTES {
                return Err(HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::ENAMETOOLONG,
                    "archive entry path is too long",
                ));
            }
            let child_rel = format!("{rel}/{child}");
            archive_add_tar(
                builder,
                fd.as_fd(),
                child,
                &child_rel,
                uid,
                depth + 1,
                budget,
            )?;
        }
        return Ok(());
    }

    let expected_size = st.st_size.max(0) as u64;
    header.set_entry_type(TarEntryType::Regular);
    header.set_size(expected_size);
    let reader = ExactSizeReader {
        inner: File::from(fd),
        expected: expected_size,
        read_so_far: 0,
    };
    builder
        .append_data(&mut header, Path::new(rel), reader)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidData {
                HelperError::new(
                    ErrorCode::Conflict,
                    libc::EAGAIN,
                    "a file changed while it was being archived",
                )
            } else {
                HelperError::from_io(&e, "write archive output failed")
            }
        })?;
    Ok(())
}

pub fn op_compress(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
    max_list_entries: usize,
    archive_quota_bytes: u64,
) -> HelperResult<Value> {
    let Some(paths_arr) = req.get("paths").and_then(Value::as_array) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "compress requires paths and destination",
        ));
    };
    let Some(destination) = req.get("destination").and_then(Value::as_str) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "compress requires paths and destination",
        ));
    };
    if paths_arr.is_empty() {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "compress requires paths and destination",
        ));
    }
    if paths_arr.len() > max_list_entries {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            XP_ARCHIVE_LIMIT_MESSAGE,
        ));
    }
    assert_safe_rel_path(destination, false)?;
    let Some((is_zip, codec)) = archive_format(destination) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "archive name must end in .zip, .tar, .tar.gz, .tgz, .tar.bz2, .tbz2, .tar.zst or .tzst",
        ));
    };

    let mut src_parent = String::new();
    let mut names: Vec<String> = Vec::with_capacity(paths_arr.len());
    for (i, item) in paths_arr.iter().enumerate() {
        let Some(p) = item.as_str() else {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "compress paths must be strings",
            ));
        };
        assert_safe_rel_path(p, false)?;
        if rel_path_within(destination, p) {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "destination must not be the source or inside it",
            ));
        }
        let (parent, name) = split_rel_path(p)?;
        if i == 0 {
            src_parent = parent.to_string();
        } else if parent != src_parent {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "compressed items must share one folder",
            ));
        }
        names.push(name.to_string());
    }
    names.sort();
    for pair in names.windows(2) {
        if pair[0] == pair[1] {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "compressed items must be distinct",
            ));
        }
    }

    let (dst_parent, dst_name) = split_rel_path(destination)?;
    let src_fd = open_confined_dir(home_dirfd, &src_parent, uid)?;
    let dst_fd = open_confined_dir(home_dirfd, dst_parent, uid)?;

    match fstatat(dst_fd.as_fd(), dst_name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(_) => {
            return Err(HelperError::new(
                ErrorCode::Conflict,
                libc::EEXIST,
                "archive destination already exists",
            ));
        }
        Err(Errno::ENOENT) => {}
        Err(e) => {
            return Err(HelperError::from_nix(
                e,
                "fstatat archive destination failed",
            ));
        }
    }

    let max_bytes = archive_byte_ceiling(archive_quota_bytes);
    let mut scanned = CopyBudget {
        entries: 0,
        bytes: 0,
        max_entries: max_list_entries as u64,
        max_bytes,
        limit_message: XP_ARCHIVE_LIMIT_MESSAGE,
    };
    for name in &names {
        scan_copy_source(src_fd.as_fd(), name, uid, 0, &mut scanned)?;
    }

    let staging_name = format!(
        ".xpanel-tmp-{}-{}",
        getpid().as_raw(),
        generate_random_hex()
    );
    let staging_fd = xp_openat2(
        dst_fd.as_fd(),
        &staging_name,
        OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW,
        0o600,
    )
    .map_err(|e| HelperError::from_nix(e, "create archive staging entry failed"))?;
    let mut guard = StagingGuard::new(dst_fd.as_fd(), staging_name.clone());

    let mut budget = CopyBudget {
        entries: 0,
        bytes: 0,
        max_entries: max_list_entries as u64,
        max_bytes,
        limit_message: XP_ARCHIVE_LIMIT_MESSAGE,
    };

    let out_file = File::from(staging_fd);
    let finished_file = if is_zip {
        let mut zw = ZipWriter::new(out_file);
        for name in &names {
            archive_add_zip(&mut zw, src_fd.as_fd(), name, name, uid, 0, &mut budget)?;
        }
        zw.finish().map_err(|e| {
            HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EIO,
                format!("write archive output failed: {e}"),
            )
        })?
    } else {
        let stream_writer = TarStreamWriter::open(codec, out_file)?;
        let mut builder = TarBuilder::new(stream_writer);
        for name in &names {
            archive_add_tar(
                &mut builder,
                src_fd.as_fd(),
                name,
                name,
                uid,
                0,
                &mut budget,
            )?;
        }
        let stream_writer = builder
            .into_inner()
            .map_err(|e| HelperError::from_io(&e, "write archive output failed"))?;
        stream_writer.finish()?
    };

    let archive_mode = (max_file_mode & 0o640) as libc::mode_t;
    fchmod(
        finished_file.as_fd(),
        Mode::from_bits_truncate(archive_mode),
    )
    .map_err(|e| HelperError::from_nix(e, "set archive mode failed"))?;
    finished_file
        .sync_all()
        .map_err(|e| HelperError::from_io(&e, "fsync archive failed"))?;
    drop(finished_file);

    xp_renameat2(
        dst_fd.as_fd(),
        &staging_name,
        dst_fd.as_fd(),
        dst_name,
        RenameFlags::RENAME_NOREPLACE,
    )
    .map_err(|e| HelperError::from_nix(e, "publish archive failed"))?;
    guard.disarm();
    let _ = fsync(dst_fd.as_fd());
    respond_entry_at(dst_fd.as_fd(), dst_name, destination)
}

/* --- Extraction --- */

fn archive_malformed() -> HelperError {
    HelperError::new(
        ErrorCode::Validation,
        libc::EINVAL,
        "archive is malformed, truncated or corrupt",
    )
}

struct MultiGzipReader {
    decoder: Option<GzDecoder<BufReader<File>>>,
}

impl MultiGzipReader {
    fn new(file: File) -> Self {
        Self {
            decoder: Some(GzDecoder::new(BufReader::with_capacity(XP_IO_CHUNK, file))),
        }
    }
}

impl Read for MultiGzipReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let Some(dec) = self.decoder.as_mut() else {
                return Ok(0);
            };
            match dec.read(buf) {
                Ok(0) => {
                    let dec = self.decoder.take().expect("decoder must be Some");
                    let mut inner = dec.into_inner();
                    let next = inner.fill_buf()?;
                    if next.first() == Some(&0x1f) {
                        self.decoder = Some(GzDecoder::new(inner));
                        continue;
                    }
                    return Ok(0);
                }
                Ok(n) => return Ok(n),
                Err(e) => return Err(e),
            }
        }
    }
}

struct MultiBzip2Reader {
    decoder: Option<BzDecoder<BufReader<File>>>,
}

impl MultiBzip2Reader {
    fn new(file: File) -> Self {
        Self {
            decoder: Some(BzDecoder::new(BufReader::with_capacity(XP_IO_CHUNK, file))),
        }
    }
}

impl Read for MultiBzip2Reader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let Some(dec) = self.decoder.as_mut() else {
                return Ok(0);
            };
            match dec.read(buf) {
                Ok(0) => {
                    let dec = self.decoder.take().expect("decoder must be Some");
                    let mut inner = dec.into_inner();
                    let next = inner.fill_buf()?;
                    if next.first() == Some(&b'B') {
                        self.decoder = Some(BzDecoder::new(inner));
                        continue;
                    }
                    return Ok(0);
                }
                Ok(n) => return Ok(n),
                Err(e) => return Err(e),
            }
        }
    }
}

enum CodecStream {
    Plain(BufReader<File>),
    Gzip(Box<MultiGzipReader>),
    Bzip2(Box<MultiBzip2Reader>),
    Zstd(Box<zstd::stream::read::Decoder<'static, BufReader<File>>>),
}

impl CodecStream {
    fn open(codec: Codec, file: File) -> HelperResult<Self> {
        match codec {
            Codec::None => Ok(Self::Plain(BufReader::with_capacity(XP_IO_CHUNK, file))),
            Codec::Gzip => Ok(Self::Gzip(Box::new(MultiGzipReader::new(file)))),
            Codec::Bzip2 => Ok(Self::Bzip2(Box::new(MultiBzip2Reader::new(file)))),
            Codec::Zstd => {
                let mut dec = zstd::stream::read::Decoder::new(file).map_err(|_| {
                    HelperError::with_reason(
                        ErrorCode::PreconditionFailed,
                        libc::ENOSYS,
                        "archive_format_unavailable",
                        "the library for this archive format is not available on this server",
                    )
                })?;
                dec.window_log_max(24).map_err(|_| {
                    HelperError::with_reason(
                        ErrorCode::PreconditionFailed,
                        libc::ENOSYS,
                        "archive_format_unavailable",
                        "the library for this archive format is not available on this server",
                    )
                })?;
                Ok(Self::Zstd(Box::new(dec)))
            }
            Codec::Deflate => Err(archive_malformed()),
        }
    }
}

impl Read for CodecStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(r) => r.read(buf),
            Self::Gzip(r) => r.read(buf),
            Self::Bzip2(r) => r.read(buf),
            Self::Zstd(r) => r.read(buf),
        }
    }
}

struct RatioReader {
    inner: CodecStream,
    produced: u64,
    ratio_base: u64,
}

impl RatioReader {
    fn new(inner: CodecStream, ratio_base: u64) -> Self {
        Self {
            inner,
            produced: 0,
            ratio_base,
        }
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> HelperResult<usize> {
        loop {
            match self.inner.read(buf) {
                Ok(n) => {
                    self.produced = self.produced.saturating_add(n as u64);
                    if self.ratio_base > 0
                        && self.produced > XP_ARCHIVE_RATIO_FLOOR
                        && (self.produced / XP_MAX_ARCHIVE_RATIO) > self.ratio_base
                    {
                        return Err(HelperError::new(
                            ErrorCode::LimitExceeded,
                            libc::EFBIG,
                            "archive expands beyond the decompression ratio limit",
                        ));
                    }
                    return Ok(n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(archive_malformed()),
            }
        }
    }

    fn read_full(&mut self, buf: &mut [u8]) -> HelperResult<usize> {
        let mut got = 0;
        while got < buf.len() {
            let step = self.read_chunk(&mut buf[got..])?;
            if step == 0 {
                break;
            }
            got += step;
        }
        Ok(got)
    }

    fn skip_exact(&mut self, mut n: u64) -> HelperResult<()> {
        let mut scratch = [0u8; XP_IO_CHUNK];
        while n > 0 {
            let step = (n.min(scratch.len() as u64)) as usize;
            if self.read_full(&mut scratch[..step])? != step {
                return Err(archive_malformed());
            }
            n -= step as u64;
        }
        Ok(())
    }
}

struct ExtractState {
    root_fd: OwnedFd,
    cached_parent: String,
    cached_parent_fd: Option<OwnedFd>,
    entries: u64,
    bytes: u64,
    max_entries: u64,
    max_bytes: u64,
}

impl ExtractState {
    fn new(root_fd: OwnedFd, max_entries: u64, max_bytes: u64) -> Self {
        Self {
            root_fd,
            cached_parent: String::new(),
            cached_parent_fd: None,
            entries: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn count(&mut self, declared_bytes: u64) -> HelperResult<()> {
        self.entries += 1;
        if self.entries > self.max_entries
            || declared_bytes > self.max_bytes.saturating_sub(self.bytes)
        {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::EFBIG,
                XP_ARCHIVE_LIMIT_MESSAGE,
            ));
        }
        Ok(())
    }

    fn ensure_parent(&mut self, path: &str) -> HelperResult<(BorrowedFd<'_>, String)> {
        let (parent_rel, leaf) = match path.rfind('/') {
            Some(idx) => (&path[..idx], &path[idx + 1..]),
            None => ("", path),
        };
        if self.cached_parent_fd.is_none() || self.cached_parent != parent_rel {
            self.cached_parent_fd = None;
            let mut cur = self
                .root_fd
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| HelperError::from_io(&e, "dup extraction root failed"))?;
            if !parent_rel.is_empty() {
                for seg in parent_rel.split('/') {
                    match mkdirat(cur.as_fd(), seg, Mode::from_bits_truncate(0o750)) {
                        Ok(()) | Err(Errno::EEXIST) => {}
                        Err(e) => {
                            return Err(HelperError::from_nix(e, "create archive folder failed"));
                        }
                    }
                    let next = xp_openat2(
                        cur.as_fd(),
                        seg,
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
                        0,
                    )
                    .map_err(|e| {
                        if e == Errno::ENOTDIR {
                            HelperError::new(
                                ErrorCode::Conflict,
                                libc::ENOTDIR,
                                "archive uses one name for both a file and a folder",
                            )
                        } else {
                            HelperError::from_nix(e, "open archive folder failed")
                        }
                    })?;
                    cur = next;
                }
            }
            self.cached_parent = parent_rel.to_string();
            self.cached_parent_fd = Some(cur);
        }
        let fd = self
            .cached_parent_fd
            .as_ref()
            .expect("cached_parent_fd must be Some")
            .as_fd();
        Ok((fd, leaf.to_string()))
    }

    fn extract_dir(&mut self, path: &str, mode: u32) -> HelperResult<()> {
        self.count(0)?;
        let (parent, leaf) = self.ensure_parent(path)?;
        let safe_mode = Mode::from_bits_truncate((mode & 0o750) | 0o700);
        match mkdirat(parent, leaf.as_str(), safe_mode) {
            Ok(()) => Ok(()),
            Err(Errno::EEXIST) => {
                let st =
                    fstatat(parent, leaf.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW).map_err(|_| {
                        HelperError::new(
                            ErrorCode::Conflict,
                            libc::EEXIST,
                            "archive uses one name for both a file and a folder",
                        )
                    })?;
                if !is_dir_mode(st.st_mode) {
                    return Err(HelperError::new(
                        ErrorCode::Conflict,
                        libc::EEXIST,
                        "archive uses one name for both a file and a folder",
                    ));
                }
                Ok(())
            }
            Err(e) => Err(HelperError::from_nix(e, "create archive folder failed")),
        }
    }

    fn extract_file_open(&mut self, path: &str, declared_bytes: u64) -> HelperResult<File> {
        self.count(declared_bytes)?;
        let (parent, leaf) = self.ensure_parent(path)?;
        let fd = xp_openat2(
            parent,
            &leaf,
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW,
            0o600,
        )
        .map_err(|e| {
            if e == Errno::EEXIST {
                HelperError::new(
                    ErrorCode::Conflict,
                    libc::EEXIST,
                    "archive contains the same entry twice",
                )
            } else {
                HelperError::from_nix(e, "create archive file failed")
            }
        })?;
        Ok(File::from(fd))
    }

    fn extract_write(&mut self, file: &mut File, data: &[u8]) -> HelperResult<()> {
        let len = data.len() as u64;
        if len > self.max_bytes.saturating_sub(self.bytes) {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::EFBIG,
                XP_ARCHIVE_LIMIT_MESSAGE,
            ));
        }
        self.bytes += len;
        file.write_all(data)
            .map_err(|e| HelperError::from_io(&e, "write archive output failed"))
    }
}

fn extract_file_close(file: File, mode: u32, mtime_sec: i64) -> HelperResult<()> {
    fchmod(
        file.as_fd(),
        Mode::from_bits_truncate(((mode & 0o640) | 0o600) as libc::mode_t),
    )
    .map_err(|e| HelperError::from_nix(e, "set archive file mode failed"))?;
    let ts = TimeSpec::new(mtime_sec.max(0) as libc::time_t, 0);
    let _ = futimens(file.as_fd(), &ts, &ts);
    Ok(())
}

fn archive_entry_name(raw: &[u8]) -> HelperResult<Option<(String, bool)>> {
    if raw.contains(&0) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "archive entry name contains a NUL byte",
        ));
    }
    let mut s = std::str::from_utf8(raw).map_err(|_| {
        HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "invalid account-relative path",
        )
    })?;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    let mut is_dir = false;
    while let Some(rest) = s.strip_suffix('/') {
        s = rest;
        is_dir = true;
    }
    if s.is_empty() || s == "." {
        return Ok(None);
    }
    if s.len() > XP_MAX_PATH_BYTES {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ENAMETOOLONG,
            "archive entry path is too long",
        ));
    }
    assert_safe_rel_path(s, false)?;
    let mut depth = 0usize;
    for segment in s.split('/') {
        if segment.len() > XP_NAME_MAX {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::ENAMETOOLONG,
                "archive entry name segment exceeds NAME_MAX",
            ));
        }
        if segment.starts_with(".xpanel-tmp-") {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EACCES,
                "archive entry uses a reserved staging name",
            ));
        }
        depth += 1;
        if depth > XP_MAX_TREE_DEPTH {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::ELOOP,
                "archive entry nesting exceeds the depth limit",
            ));
        }
    }
    Ok(Some((s.to_string(), is_dir)))
}

/* --- Tar extraction --- */

fn tar_number(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|&b| (b & 0x80) != 0) {
        return None;
    }
    let mut i = 0;
    while i < field.len() && field[i] == b' ' {
        i += 1;
    }
    let mut value: u64 = 0;
    while i < field.len() && field[i] >= b'0' && field[i] <= b'7' {
        value = value
            .checked_mul(8)?
            .checked_add(u64::from(field[i] - b'0'))?;
        i += 1;
    }
    for &b in &field[i..] {
        if b != b' ' && b != 0 {
            return None;
        }
    }
    Some(value)
}

fn tar_checksum_ok(h: &[u8; 512]) -> bool {
    let Some(stored) = tar_number(&h[148..156]) else {
        return false;
    };
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &byte) in h.iter().enumerate() {
        let c = if (148..156).contains(&i) { b' ' } else { byte };
        unsigned_sum += u64::from(c);
        signed_sum += i64::from(c as i8);
    }
    stored == unsigned_sum || (signed_sum >= 0 && stored == signed_sum as u64)
}

fn tar_parse_pax(
    data: &[u8],
    override_path: &mut Option<Vec<u8>>,
    override_size: &mut Option<u64>,
) -> HelperResult<()> {
    let mut pos = 0usize;
    while pos < data.len() {
        let mut i = pos;
        let mut record: usize = 0;
        while i < data.len() && data[i].is_ascii_digit() {
            record = record
                .saturating_mul(10)
                .saturating_add(usize::from(data[i] - b'0'));
            if record > data.len() {
                return Err(archive_malformed());
            }
            i += 1;
        }
        if i >= data.len()
            || data[i] != b' '
            || record == 0
            || record > data.len() - pos
            || data[pos + record - 1] != b'\n'
        {
            return Err(archive_malformed());
        }
        let kv = &data[i + 1..pos + record - 1];
        let Some(eq_pos) = kv.iter().position(|&b| b == b'=') else {
            return Err(archive_malformed());
        };
        let key = &kv[..eq_pos];
        let value = &kv[eq_pos + 1..];
        if key == b"path" {
            if value.len() > XP_MAX_PATH_BYTES {
                return Err(HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::ENAMETOOLONG,
                    "archive entry path is too long",
                ));
            }
            if value.contains(&0) {
                return Err(HelperError::new(
                    ErrorCode::Forbidden,
                    libc::EACCES,
                    "archive entry name contains a NUL byte",
                ));
            }
            *override_path = Some(value.to_vec());
        } else if key == b"size" {
            if value.is_empty() || value.len() > 18 || !value.iter().all(|b| b.is_ascii_digit()) {
                return Err(archive_malformed());
            }
            let s = std::str::from_utf8(value).map_err(|_| archive_malformed())?;
            let parsed: u64 = s.parse().map_err(|_| archive_malformed())?;
            *override_size = Some(parsed);
        } else if key.starts_with(b"GNU.sparse.") {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "archive contains a sparse file, which is not supported",
            ));
        }
        pos += record;
    }
    Ok(())
}

fn cstr_prefix(slice: &[u8]) -> &[u8] {
    match slice.iter().position(|&b| b == 0) {
        Some(idx) => &slice[..idx],
        None => slice,
    }
}

fn extract_tar(x: &mut ExtractState, r: &mut RatioReader, first: &[u8; 512]) -> HelperResult<()> {
    let mut h = [0u8; 512];
    let mut use_first = true;
    let mut override_path: Option<Vec<u8>> = None;
    let mut override_size: Option<u64> = None;
    let mut buf = [0u8; XP_IO_CHUNK];

    loop {
        if use_first {
            h.copy_from_slice(first);
            use_first = false;
        } else {
            let n = r.read_full(&mut h)?;
            if n == 0 {
                return Ok(());
            }
            if n != 512 {
                return Err(archive_malformed());
            }
        }
        if h.iter().all(|&b| b == 0) {
            let n = r.read_full(&mut h)?;
            if n == 0 || (n == 512 && h.iter().all(|&b| b == 0)) {
                return Ok(());
            }
            return Err(archive_malformed());
        }
        if !tar_checksum_ok(&h) {
            return Err(archive_malformed());
        }
        let Some(raw_size) = tar_number(&h[124..136]) else {
            return Err(archive_malformed());
        };
        let Some(mode_u64) = tar_number(&h[100..108]) else {
            return Err(archive_malformed());
        };
        let mtime_sec = tar_number(&h[136..148]).unwrap_or(0) as i64;
        let size = override_size.unwrap_or(raw_size);
        let pad = (512 - (size % 512)) % 512;
        let kind = h[156];

        if kind == b'x' || kind == b'L' {
            let max_hdr = if kind == b'x' {
                XP_MAX_PAX_BYTES as u64
            } else {
                (XP_MAX_PATH_BYTES + 1) as u64
            };
            if size > max_hdr {
                return Err(HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::E2BIG,
                    "archive entry header is too large",
                ));
            }
            let mut data = vec![0u8; size as usize];
            if r.read_full(&mut data)? != data.len() {
                return Err(archive_malformed());
            }
            r.skip_exact(pad)?;
            if kind == b'x' {
                tar_parse_pax(&data, &mut override_path, &mut override_size)?;
            } else {
                let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                override_path = Some(data[..end].to_vec());
            }
            continue;
        }
        if kind == b'g' || kind == b'K' {
            r.skip_exact(size + pad)?;
            continue;
        }
        if kind == b'1' || kind == b'2' {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::ELOOP,
                "archive contains a link; links are not extracted",
            ));
        }
        if kind == b'3' || kind == b'4' || kind == b'6' {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EACCES,
                "archive contains a device or FIFO entry",
            ));
        }
        if !matches!(kind, b'0' | 0 | b'7' | b'5') {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "archive contains an unsupported entry type",
            ));
        }

        let raw_name = if let Some(ov) = override_path.take() {
            ov
        } else {
            let base = cstr_prefix(&h[..100]);
            let prefix = cstr_prefix(&h[345..500]);
            if &h[257..263] == b"ustar\0" && !prefix.is_empty() {
                let mut full = Vec::with_capacity(prefix.len() + 1 + base.len());
                full.extend_from_slice(prefix);
                full.push(b'/');
                full.extend_from_slice(base);
                full
            } else {
                base.to_vec()
            }
        };
        override_size = None;

        let Some((path, trailing_slash)) = archive_entry_name(&raw_name)? else {
            r.skip_exact(size + pad)?;
            continue;
        };
        if kind == b'5' || trailing_slash {
            x.extract_dir(&path, mode_u64 as u32)?;
            r.skip_exact(size + pad)?;
            continue;
        }
        let mut out = x.extract_file_open(&path, size)?;
        let mut left = size;
        while left > 0 {
            let step = (left.min(buf.len() as u64)) as usize;
            let got = r.read_chunk(&mut buf[..step])?;
            if got == 0 {
                return Err(archive_malformed());
            }
            x.extract_write(&mut out, &buf[..got])?;
            left -= got as u64;
        }
        r.skip_exact(pad)?;
        extract_file_close(out, mode_u64 as u32, mtime_sec)?;
    }
}

/* --- Zip extraction --- */

fn extract_zip(x: &mut ExtractState, mut file: File, archive_size: u64) -> HelperResult<()> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| archive_malformed())?;
    let mut archive = ZipArchive::new(file).map_err(|e| match e {
        zip::result::ZipError::UnsupportedArchive(msg) if msg.contains("multi-disk") => {
            HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "multi-volume zip archives are not supported",
            )
        }
        _ => archive_malformed(),
    })?;

    let count = archive.len() as u64;
    if count > x.max_entries {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            XP_ARCHIVE_LIMIT_MESSAGE,
        ));
    }
    if archive.has_duplicate_names() {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EEXIST,
            "archive contains the same entry twice",
        ));
    }
    let cd_start = archive.central_directory_start();
    if archive_size.saturating_sub(cd_start) > XP_MAX_ZIP_DIRECTORY_BYTES + 65_557 {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "zip central directory exceeds its size limit",
        ));
    }
    match archive.has_overlapping_entries() {
        Ok(false) => {}
        _ => return Err(archive_malformed()),
    }

    let mut declared_total: u64 = 0;
    let mut entry_meta = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(|_| archive_malformed())?;
        if entry.encrypted() {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "encrypted zip entries are not supported",
            ));
        }
        let method = entry.compression();
        if method != CompressionMethod::Stored && method != CompressionMethod::Deflated {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "zip entry uses an unsupported compression method",
            ));
        }
        let usize_val = entry.size();
        let csize_val = entry.compressed_size();
        if (method == CompressionMethod::Stored && csize_val != usize_val)
            || usize_val > i64::MAX as u64
            || csize_val > archive_size
        {
            return Err(archive_malformed());
        }
        let mut is_dir = entry.name_raw().ends_with(b"/");
        let mut mode = entry.unix_mode().unwrap_or(0);
        if let Some(umode) = entry.unix_mode() {
            let fmt = umode & libc::S_IFMT;
            if fmt != 0 {
                if fmt == libc::S_IFLNK {
                    return Err(HelperError::new(
                        ErrorCode::Forbidden,
                        libc::ELOOP,
                        "archive contains a link; links are not extracted",
                    ));
                }
                if fmt == libc::S_IFDIR {
                    is_dir = true;
                } else if fmt != libc::S_IFREG {
                    return Err(HelperError::new(
                        ErrorCode::Forbidden,
                        libc::EACCES,
                        "archive contains a device or FIFO entry",
                    ));
                }
            }
        } else if (entry.external_attributes() & 0x10) != 0 {
            is_dir = true;
        }
        mode &= 0o7777;
        if mode == 0 {
            mode = if is_dir { 0o750 } else { 0o640 };
        }
        if usize_val > x.max_bytes.saturating_sub(declared_total) {
            return Err(HelperError::new(
                ErrorCode::LimitExceeded,
                libc::EFBIG,
                XP_ARCHIVE_LIMIT_MESSAGE,
            ));
        }
        declared_total += usize_val;
        let mtime = entry.last_modified().map(zip_datetime_to_unix).unwrap_or(0);
        entry_meta.push((entry.name_raw().to_vec(), is_dir, mode, usize_val, mtime));
    }

    if declared_total > XP_ARCHIVE_RATIO_FLOOR
        && declared_total / XP_MAX_ARCHIVE_RATIO > archive_size
    {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::EFBIG,
            "archive expands beyond the decompression ratio limit",
        ));
    }

    let mut buf = [0u8; XP_IO_CHUNK];
    for (i, (raw_name, is_dir, mode, expected_size, mtime)) in entry_meta.into_iter().enumerate() {
        let Some((path, trailing_slash)) = archive_entry_name(&raw_name)? else {
            continue;
        };
        if is_dir || trailing_slash {
            x.extract_dir(&path, mode)?;
            continue;
        }
        let mut out = x.extract_file_open(&path, expected_size)?;
        let mut zf = archive.by_index(i).map_err(|_| archive_malformed())?;
        let mut total: u64 = 0;
        loop {
            let n = match zf.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(archive_malformed()),
            };
            if (n as u64) > expected_size.saturating_sub(total) {
                return Err(archive_malformed());
            }
            total += n as u64;
            x.extract_write(&mut out, &buf[..n])?;
        }
        if total != expected_size {
            return Err(archive_malformed());
        }
        extract_file_close(out, mode, mtime)?;
    }
    Ok(())
}

/* --- Single compressed file extraction (.gz, .bz2, .zst) --- */

fn extract_single(
    x: &mut ExtractState,
    r: &mut RatioReader,
    archive_name: &str,
    first: &[u8],
    mtime_sec: i64,
) -> HelperResult<()> {
    let mut base_name: Option<&str> = None;
    for suffix in [".gz", ".bz2", ".zst"] {
        if archive_name.len() > suffix.len()
            && archive_name[archive_name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            base_name = Some(&archive_name[..archive_name.len() - suffix.len()]);
        }
    }
    let Some(name) = base_name else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "a compressed single file must end in .gz, .bz2 or .zst",
        ));
    };
    let Some((path, is_dir)) = archive_entry_name(name.as_bytes())? else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "the extracted file name is not valid",
        ));
    };
    if is_dir {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "the extracted file name is not valid",
        ));
    }
    let mut out = x.extract_file_open(&path, 0)?;
    x.extract_write(&mut out, first)?;
    let mut buf = [0u8; XP_IO_CHUNK];
    loop {
        let n = r.read_chunk(&mut buf)?;
        if n == 0 {
            break;
        }
        x.extract_write(&mut out, &buf[..n])?;
    }
    extract_file_close(out, 0o640, mtime_sec)
}

fn publish_staged_children(
    staging_fd: BorrowedFd<'_>,
    dest_fd: BorrowedFd<'_>,
) -> HelperResult<()> {
    const DIR_BATCH_CAP: usize = 128;

    let scan_fd = staging_fd
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "read archive staging folder failed"))?;
    let mut dir = Dir::from_fd(scan_fd)
        .map_err(|e| HelperError::from_nix(e, "read archive staging folder failed"))?;
    for entry_res in dir.iter() {
        let entry = entry_res
            .map_err(|e| HelperError::from_nix(e, "read archive staging folder failed"))?;
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = std::str::from_utf8(bytes).map_err(|_| {
            HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "invalid extracted entry name",
            )
        })?;
        match fstatat(dest_fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => {
                return Err(HelperError::new(
                    ErrorCode::Conflict,
                    libc::EEXIST,
                    "an item from the archive already exists in the destination folder",
                ));
            }
            Err(Errno::ENOENT) => {}
            Err(e) => {
                return Err(HelperError::from_nix(
                    e,
                    "inspect destination folder failed",
                ));
            }
        }
    }

    let mut batch = Vec::with_capacity(DIR_BATCH_CAP);
    let mut published_any = false;
    loop {
        batch.clear();
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "read archive staging folder failed"))?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let name = std::str::from_utf8(bytes).map_err(|_| {
                HelperError::new(
                    ErrorCode::Validation,
                    libc::EINVAL,
                    "invalid extracted entry name",
                )
            })?;
            batch.push(name.to_string());
            if batch.len() >= DIR_BATCH_CAP {
                break;
            }
        }
        if batch.is_empty() {
            break;
        }
        for name in &batch {
            if let Err(e) = xp_renameat2(
                staging_fd,
                name.as_str(),
                dest_fd,
                name.as_str(),
                RenameFlags::RENAME_NOREPLACE,
            ) {
                if !published_any {
                    return Err(HelperError::from_nix(e, "publish extracted entry failed"));
                }
                return Err(HelperError::new(
                    ErrorCode::ServiceUnavailable,
                    e as i32,
                    "extraction was partly published; outcome requires inspection",
                ));
            }
            published_any = true;
        }
    }
    Ok(())
}

pub fn op_extract(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_list_entries: usize,
    archive_quota_bytes: u64,
) -> HelperResult<Value> {
    let (Some(path), Some(destination)) = (
        req.get("path").and_then(Value::as_str),
        req.get("destination").and_then(Value::as_str),
    ) else {
        return Err(HelperError::new(
            ErrorCode::Validation,
            libc::EINVAL,
            "extract requires path and destination",
        ));
    };
    assert_safe_rel_path(path, false)?;
    assert_safe_rel_path(destination, true)?;

    let (archive_parent, archive_name) = split_rel_path(path)?;
    let archive_dir = open_confined_dir(home_dirfd, archive_parent, uid)?;
    let afd = xp_openat2(
        archive_dir.as_fd(),
        archive_name,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "open archive failed"))?;
    let ast: FileStat =
        fstat(afd.as_fd()).map_err(|e| HelperError::from_nix(e, "inspect archive failed"))?;
    if !is_reg_mode(ast.st_mode) {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "only a regular file can be extracted",
        ));
    }
    if ast.st_uid != uid {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EACCES,
            "archive owner UID does not match account UID",
        ));
    }
    if ast.st_nlink > 1 {
        return Err(HelperError::new(
            ErrorCode::Forbidden,
            libc::EMLINK,
            "hardlinked files cannot be extracted",
        ));
    }

    let mut exists = true;
    let mut dest_fd: Option<OwnedFd> = None;
    let stage_parent: OwnedFd;
    let mut dest_name = String::new();

    if destination.is_empty() {
        let fd = open_confined_dir(home_dirfd, "", uid)?;
        stage_parent = fd
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| HelperError::from_io(&e, "dup destination folder failed"))?;
        dest_fd = Some(fd);
    } else {
        let (dest_parent, leaf) = split_rel_path(destination)?;
        dest_name = leaf.to_string();
        let parent_fd = open_confined_dir(home_dirfd, dest_parent, uid)?;
        match fstatat(parent_fd.as_fd(), leaf, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => {
                let fd = open_confined_dir(home_dirfd, destination, uid)?;
                stage_parent = fd
                    .as_fd()
                    .try_clone_to_owned()
                    .map_err(|e| HelperError::from_io(&e, "dup destination folder failed"))?;
                dest_fd = Some(fd);
            }
            Err(Errno::ENOENT) => {
                exists = false;
                stage_parent = parent_fd;
            }
            Err(e) => return Err(HelperError::from_nix(e, "inspect destination failed")),
        }
    }

    let staging_name = format!(
        ".xpanel-tmp-{}-{}",
        getpid().as_raw(),
        generate_random_hex()
    );
    mkdirat(
        stage_parent.as_fd(),
        staging_name.as_str(),
        Mode::from_bits_truncate(0o700),
    )
    .map_err(|e| HelperError::from_nix(e, "create archive staging entry failed"))?;
    let mut guard = StagingGuard::new(stage_parent.as_fd(), staging_name.clone());

    let root = xp_openat2(
        stage_parent.as_fd(),
        &staging_name,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW,
        0,
    )
    .map_err(|e| HelperError::from_nix(e, "open archive staging folder failed"))?;

    let archive_size = ast.st_size.max(0) as u64;
    let mut archive_file = File::from(afd);
    let mut head = [0u8; 4];
    if archive_size >= 4 {
        archive_file
            .read_exact(&mut head)
            .map_err(|_| archive_malformed())?;
        archive_file
            .seek(SeekFrom::Start(0))
            .map_err(|_| archive_malformed())?;
    }

    let mut state = ExtractState::new(
        root,
        max_list_entries as u64,
        archive_byte_ceiling(archive_quota_bytes),
    );

    if head[0] == b'P'
        && head[1] == b'K'
        && ((head[2] == 3 && head[3] == 4) || (head[2] == 5 && head[3] == 6))
    {
        extract_zip(&mut state, archive_file, archive_size)?;
    } else {
        let codec = if head[0] == 0x1f && head[1] == 0x8b {
            Codec::Gzip
        } else if head[0] == b'B' && head[1] == b'Z' && head[2] == b'h' {
            Codec::Bzip2
        } else if head[0] == 0x28 && head[1] == 0xb5 && head[2] == 0x2f && head[3] == 0xfd {
            Codec::Zstd
        } else {
            Codec::None
        };
        let ratio_base = if codec == Codec::None {
            0
        } else {
            archive_size
        };
        let stream = CodecStream::open(codec, archive_file)?;
        let mut r = RatioReader::new(stream, ratio_base);
        let mut first = [0u8; 512];
        let n = r.read_full(&mut first)?;
        if n == 512 && tar_checksum_ok(&first) {
            extract_tar(&mut state, &mut r, &first)?;
        } else if codec == Codec::None {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "the file is not a supported archive",
            ));
        } else {
            extract_single(&mut state, &mut r, archive_name, &first[..n], ast.st_mtime)?;
        }
    }

    // Flush cached parent fd before syncfs & publish.
    state.cached_parent_fd = None;

    syncfs(state.root_fd.as_fd())
        .map_err(|e| HelperError::from_nix(e, "syncfs extraction failed"))?;

    let extracted_entries = state.entries;
    let extracted_bytes = state.bytes;

    if !exists {
        fchmod(state.root_fd.as_fd(), Mode::from_bits_truncate(0o750))
            .map_err(|e| HelperError::from_nix(e, "set extraction folder mode failed"))?;
        drop(state);
        xp_renameat2(
            stage_parent.as_fd(),
            &staging_name,
            stage_parent.as_fd(),
            &dest_name,
            RenameFlags::RENAME_NOREPLACE,
        )
        .map_err(|e| HelperError::from_nix(e, "publish extraction failed"))?;
        guard.disarm();
    } else {
        let dfd = dest_fd
            .as_ref()
            .expect("dest_fd must be Some when exists is true");
        publish_staged_children(state.root_fd.as_fd(), dfd.as_fd())?;
        drop(state);
        guard.disarm();
        let _ = unlinkat(
            stage_parent.as_fd(),
            staging_name.as_str(),
            UnlinkatFlags::RemoveDir,
        );
    }
    let _ = fsync(stage_parent.as_fd());

    let out = ArchiveExtraction {
        destination: destination.to_string(),
        entries: extracted_entries,
        bytes: extracted_bytes,
    };
    serde_json::to_value(out).map_err(|_| {
        HelperError::new(
            ErrorCode::ConfigTestFailed,
            libc::EIO,
            "failed to serialize extraction result",
        )
    })
}
