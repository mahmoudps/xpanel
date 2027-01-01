use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bzip2::bufread::BzDecoder;
use bzip2::write::BzEncoder;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, RenameFlags};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::sys::stat::{FileStat, Mode, fchmod, fstat, futimens};
use nix::sys::time::TimeSpec;
use nix::unistd::{UnlinkatFlags, Whence, fsync, getegid, geteuid, getpid, lseek, syncfs};
use serde_json::Value;
use tar::{Builder as TarBuilder, EntryType as TarEntryType, Header as TarHeader};
use time::OffsetDateTime;
use xpanel_core::ErrorCode;
use xpanel_core::file_names::{on_disk, shown, text};
use xpanel_core::protocol::{ArchiveExtraction, HelperProgress, MAX_ARCHIVE_BYTES};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

use crate::error::{HelperError, HelperResult};
use crate::ops_basic::{
    CopyBudget, require_managed_entry, respond_entry_at, scan_copy_source, skipped_tree_name,
};
use crate::path::{
    StagingGuard, XP_MAX_PATH_BYTES, XP_MAX_TREE_DEPTH, XP_NAME_MAX, assert_safe_rel_path,
    disk_len, generate_random_hex, open_confined_dir, rel_path_within, split_rel_path,
};
use crate::syscall::{
    entry_name, fstatat, is_dir_mode, is_reg_mode, mkdirat, unlinkat, xp_openat2, xp_renameat2,
};

pub const XP_ARCHIVE_LIMIT_MESSAGE: &str =
    "an archive holds up to 120,000 entries and 2 GiB, and no more than the disk quota";
const XP_ARCHIVE_RATIO_FLOOR: u64 = 16 * 1024 * 1024;
const XP_MAX_ARCHIVE_RATIO: u64 = 250;
const XP_MAX_ZIP_DIRECTORY_BYTES: u64 = 16 * 1024 * 1024;
/// How many links may stand between a link of an archive and its file.
const XP_MAX_LINK_STEPS: usize = 8;
const XP_MAX_PAX_BYTES: usize = 65536;
const XP_IO_CHUNK: usize = 65536;
/// How often an archive run writes its progress at most.
const XP_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const XP_STOPPED_MESSAGE: &str = "stopped as asked; nothing was written";

/// Set by `SIGUSR1`, which the agent sends when the job of this run is asked to stop.
pub static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::Relaxed);
}

/// Takes `SIGUSR1` as a request to stop before the next whole archive entry, instead of the
/// signal's default end of the process.
pub fn install_stop_handler() {
    let action = SigAction::new(
        SigHandler::Handler(request_stop),
        SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    // SAFETY: the handler only stores into an atomic, which is async-signal-safe.
    let _ = unsafe { sigaction(Signal::SIGUSR1, &action) };
}

/// Writes how far a compress or extract got as one [`HelperProgress`] JSON line at a time (at
/// most every [`XP_PROGRESS_INTERVAL`]) and takes a stop between whole entries. A stopped run
/// answers an error with the reason `stopped`; its staging entry is removed, so nothing is
/// published.
pub struct ArchiveProgress<'a> {
    out: &'a mut dyn Write,
    stop: &'a AtomicBool,
    line: HelperProgress,
    /// A streamed archive's file: the bytes done are its read offset, of its size.
    offset_of: Option<File>,
    last: Option<Instant>,
}

impl<'a> ArchiveProgress<'a> {
    pub fn new(out: &'a mut dyn Write, stop: &'a AtomicBool) -> Self {
        Self {
            out,
            stop,
            line: HelperProgress::default(),
            offset_of: None,
            last: None,
        }
    }

    /// The checks passed and the work begins: the first line, at once. Unknown totals are `None`.
    fn start(&mut self, entries_total: Option<u64>, bytes_total: Option<u64>) {
        self.line.entries_total = entries_total;
        self.line.bytes_total = bytes_total;
        self.emit(true);
    }

    fn stop_point(&self) -> HelperResult<()> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(HelperError::with_reason(
                ErrorCode::Conflict,
                libc::ECANCELED,
                "stopped",
                XP_STOPPED_MESSAGE,
            ));
        }
        Ok(())
    }

    /// Begins the entry `item`, unless a stop was asked.
    fn entry(&mut self, item: &str) -> HelperResult<()> {
        self.stop_point()?;
        let current = self.line.item.get_or_insert_with(String::new);
        current.clear();
        current.push_str(&shown(item));
        self.emit(false);
        Ok(())
    }

    fn entry_done(&mut self) {
        self.line.entries += 1;
        self.emit(false);
    }

    fn add_bytes(&mut self, n: u64) {
        self.line.bytes = self.line.bytes.saturating_add(n);
        self.emit(false);
    }

    /// The last line, once the work is published.
    fn finish(&mut self) {
        self.line.item = None;
        self.emit(true);
    }

    fn emit(&mut self, force: bool) {
        let now = Instant::now();
        if !force
            && self
                .last
                .is_some_and(|at| now.duration_since(at) < XP_PROGRESS_INTERVAL)
        {
            return;
        }
        self.last = Some(now);
        if let Some(file) = &self.offset_of
            && let Ok(offset) = lseek(file, 0, Whence::SeekCur)
        {
            self.line.bytes = offset.max(0) as u64;
        }
        if let Ok(mut text) = serde_json::to_vec(&self.line) {
            text.push(b'\n');
            let _ = self.out.write_all(&text);
        }
    }
}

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
            && name.as_bytes()[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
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

struct ExactSizeReader<'p, 'o, R> {
    inner: R,
    expected: u64,
    read_so_far: u64,
    progress: &'p mut ArchiveProgress<'o>,
}

impl<R: Read> Read for ExactSizeReader<'_, '_, R> {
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
        self.progress.add_bytes(n as u64);
        Ok(n)
    }
}

fn open_source_dir_stream(dir_fd: BorrowedFd<'_>) -> HelperResult<Dir> {
    let scan_fd = dir_fd
        .try_clone_to_owned()
        .map_err(|e| HelperError::from_io(&e, "dup archive source folder failed"))?;
    Dir::from_fd(scan_fd).map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))
}

#[allow(clippy::too_many_arguments)]
fn archive_add_zip(
    zw: &mut ZipWriter<File>,
    parent_fd: BorrowedFd<'_>,
    name: &str,
    rel: &str,
    uid: u32,
    depth: usize,
    budget: &mut CopyBudget,
    progress: &mut ArchiveProgress<'_>,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the archive limit",
        ));
    }
    if disk_len(rel) >= XP_MAX_PATH_BYTES {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ENAMETOOLONG,
            "archive entry path is too long",
        ));
    }
    progress.entry(rel)?;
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
        let dir_rel = format!("{rel}/");
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(perms)
            .last_modified_time(zdt);
        // A zip holds its names as UTF-8 only, so a name that is not goes in as the panel's text for
        // it, and `extract_zip` turns that back into the bytes. A tar holds the bytes themselves.
        zw.add_directory(&dir_rel, opts).map_err(|e| {
            HelperError::new(
                ErrorCode::ConfigTestFailed,
                libc::EIO,
                format!("write archive output failed: {e}"),
            )
        })?;
        progress.entry_done();
        let mut dir = open_source_dir_stream(fd.as_fd())?;
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))?;
            let child = entry_name(&entry);
            if skipped_tree_name(&child) {
                continue;
            }
            let child_rel = format!("{rel}/{child}");
            archive_add_zip(
                zw,
                fd.as_fd(),
                &child,
                &child_rel,
                uid,
                depth + 1,
                budget,
                progress,
            )?;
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
        progress.add_bytes(n as u64);
    }
    if total != st.st_size {
        return Err(HelperError::new(
            ErrorCode::Conflict,
            libc::EAGAIN,
            "a file changed while it was being archived",
        ));
    }
    progress.entry_done();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn archive_add_tar(
    builder: &mut TarBuilder<TarStreamWriter>,
    parent_fd: BorrowedFd<'_>,
    name: &str,
    rel: &str,
    uid: u32,
    depth: usize,
    budget: &mut CopyBudget,
    progress: &mut ArchiveProgress<'_>,
) -> HelperResult<()> {
    if depth > XP_MAX_TREE_DEPTH {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ELOOP,
            "directory nesting exceeds the archive limit",
        ));
    }
    if disk_len(rel) >= XP_MAX_PATH_BYTES {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ENAMETOOLONG,
            "archive entry path is too long",
        ));
    }
    progress.entry(rel)?;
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
        let dir_rel = format!("{rel}/");
        header.set_entry_type(TarEntryType::Directory);
        header.set_size(0);
        builder
            .append_data(&mut header, on_disk(&dir_rel), std::io::empty())
            .map_err(|e| HelperError::from_io(&e, "write archive output failed"))?;
        progress.entry_done();

        let mut dir = open_source_dir_stream(fd.as_fd())?;
        for entry_res in dir.iter() {
            let entry = entry_res
                .map_err(|e| HelperError::from_nix(e, "read archive source folder failed"))?;
            let child = entry_name(&entry);
            if skipped_tree_name(&child) {
                continue;
            }
            let child_rel = format!("{rel}/{child}");
            archive_add_tar(
                builder,
                fd.as_fd(),
                &child,
                &child_rel,
                uid,
                depth + 1,
                budget,
                progress,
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
        progress: &mut *progress,
    };
    builder
        .append_data(&mut header, on_disk(rel), reader)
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
    progress.entry_done();
    Ok(())
}

/// Writes the archive `destination` of `paths` (one folder's items). The checks and the scan of
/// the sources come first; the first progress line follows them, and a stop is taken between
/// entries and before the archive is published under its name.
pub fn op_compress(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_file_mode: i64,
    max_entries: usize,
    archive_quota_bytes: u64,
    progress: &mut ArchiveProgress<'_>,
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
    if paths_arr.len() > max_entries {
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
        max_entries: max_entries as u64,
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
    progress.start(Some(scanned.entries), Some(scanned.bytes));

    let mut budget = CopyBudget {
        entries: 0,
        bytes: 0,
        max_entries: max_entries as u64,
        max_bytes,
        limit_message: XP_ARCHIVE_LIMIT_MESSAGE,
    };

    let out_file = File::from(staging_fd);
    let finished_file = if is_zip {
        let mut zw = ZipWriter::new(out_file);
        for name in &names {
            archive_add_zip(
                &mut zw,
                src_fd.as_fd(),
                name,
                name,
                uid,
                0,
                &mut budget,
                progress,
            )?;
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
                progress,
            )?;
        }
        let stream_writer = builder
            .into_inner()
            .map_err(|e| HelperError::from_io(&e, "write archive output failed"))?;
        stream_writer.finish()?
    };
    progress.stop_point()?;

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
    progress.finish();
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

    /// Writes each link to a file beside it as a file of its own with the same content: no link
    /// reaches the disk, so none can lead out of the folder. One may name another.
    fn copy_links(&mut self, mut links: Vec<(String, String)>) -> HelperResult<()> {
        for _ in 0..XP_MAX_LINK_STEPS {
            let mut later = Vec::new();
            for (path, target) in links {
                let (parent, leaf) = self.ensure_parent(&target)?;
                match xp_openat2(
                    parent,
                    &leaf,
                    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
                    0,
                ) {
                    Ok(fd) => self.copy_file(File::from(fd), &path)?,
                    Err(Errno::ENOENT) => later.push((path, target)),
                    Err(e) => return Err(HelperError::from_nix(e, "open archive file failed")),
                }
            }
            links = later;
        }
        if links.is_empty() {
            Ok(())
        } else {
            Err(link_refused())
        }
    }

    fn copy_file(&mut self, mut from: File, path: &str) -> HelperResult<()> {
        let st =
            fstat(from.as_fd()).map_err(|e| HelperError::from_nix(e, "inspect file failed"))?;
        if !is_reg_mode(st.st_mode) {
            return Err(link_refused());
        }
        let mut out = self.extract_file_open(path, st.st_size as u64)?;
        let mut buf = [0u8; XP_IO_CHUNK];
        loop {
            let got = from
                .read(&mut buf)
                .map_err(|e| HelperError::from_io(&e, "read archive output failed"))?;
            if got == 0 {
                return extract_file_close(out, st.st_mode, st.st_mtime);
            }
            self.extract_write(&mut out, &buf[..got])?;
        }
    }
}

fn link_refused() -> HelperError {
    HelperError::new(
        ErrorCode::Forbidden,
        libc::ELOOP,
        "archive contains a link; links are not extracted",
    )
}

/// Whether the target of a link is the bare name of something in the link's own folder.
fn names_a_neighbour(target: &[u8]) -> bool {
    !matches!(target, b"" | b"." | b"..") && !target.contains(&b'/') && target.len() <= XP_NAME_MAX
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
    let name = text(raw);
    let mut s = name.as_str();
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
    if disk_len(s) > XP_MAX_PATH_BYTES {
        return Err(HelperError::new(
            ErrorCode::LimitExceeded,
            libc::ENAMETOOLONG,
            "archive entry path is too long",
        ));
    }
    assert_safe_rel_path(s, false)?;
    let mut depth = 0usize;
    for segment in s.split('/') {
        if disk_len(segment) > XP_NAME_MAX {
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
    override_link: &mut Option<Vec<u8>>,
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
        if key == b"path" || key == b"linkpath" {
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
            if key == b"path" {
                *override_path = Some(value.to_vec());
            } else {
                *override_link = Some(value.to_vec());
            }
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

fn extract_tar(
    x: &mut ExtractState,
    r: &mut RatioReader,
    first: &[u8; 512],
    progress: &mut ArchiveProgress<'_>,
) -> HelperResult<()> {
    let mut h = [0u8; 512];
    let mut use_first = true;
    let mut override_path: Option<Vec<u8>> = None;
    let mut override_link: Option<Vec<u8>> = None;
    let mut links: Vec<(String, String)> = Vec::new();
    let mut override_size: Option<u64> = None;
    let mut buf = [0u8; XP_IO_CHUNK];

    loop {
        if use_first {
            h.copy_from_slice(first);
            use_first = false;
        } else {
            let n = r.read_full(&mut h)?;
            if n == 0 {
                return x.copy_links(links);
            }
            if n != 512 {
                return Err(archive_malformed());
            }
        }
        if h.iter().all(|&b| b == 0) {
            let n = r.read_full(&mut h)?;
            if n == 0 || (n == 512 && h.iter().all(|&b| b == 0)) {
                return x.copy_links(links);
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
        let kind = h[156];

        if matches!(kind, b'x' | b'L' | b'K') {
            let meta_pad = (512 - (raw_size % 512)) % 512;
            let max_hdr = if kind == b'x' {
                XP_MAX_PAX_BYTES as u64
            } else {
                (XP_MAX_PATH_BYTES + 1) as u64
            };
            if raw_size > max_hdr {
                return Err(HelperError::new(
                    ErrorCode::LimitExceeded,
                    libc::E2BIG,
                    "archive entry header is too large",
                ));
            }
            let mut data = vec![0u8; raw_size as usize];
            if r.read_full(&mut data)? != data.len() {
                return Err(archive_malformed());
            }
            r.skip_exact(meta_pad)?;
            if kind == b'x' {
                tar_parse_pax(
                    &data,
                    &mut override_path,
                    &mut override_link,
                    &mut override_size,
                )?;
            } else {
                let name = Some(cstr_prefix(&data).to_vec());
                if kind == b'L' {
                    override_path = name;
                } else {
                    override_link = name;
                }
            }
            continue;
        }
        if kind == b'g' {
            let meta_pad = (512 - (raw_size % 512)) % 512;
            r.skip_exact(raw_size + meta_pad)?;
            continue;
        }
        let size = override_size.take().unwrap_or(raw_size);
        let pad = (512 - (size % 512)) % 512;
        let target = override_link
            .take()
            .unwrap_or_else(|| cstr_prefix(&h[157..257]).to_vec());
        if kind == b'1' || (kind == b'2' && !names_a_neighbour(&target)) {
            return Err(link_refused());
        }
        if kind == b'3' || kind == b'4' || kind == b'6' {
            return Err(HelperError::new(
                ErrorCode::Forbidden,
                libc::EACCES,
                "archive contains a device or FIFO entry",
            ));
        }
        if !matches!(kind, b'0' | 0 | b'7' | b'5' | b'2') {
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
            progress.entry_done();
            continue;
        };
        progress.entry(&path)?;
        if kind == b'2' {
            let (folder, _) = split_rel_path(&path)?;
            let target = text(&target);
            let target = if folder.is_empty() {
                target
            } else {
                format!("{folder}/{target}")
            };
            x.count(0)?;
            links.push((path, target));
            r.skip_exact(size + pad)?;
            progress.entry_done();
            continue;
        }
        if kind == b'5' || trailing_slash {
            x.extract_dir(&path, mode_u64 as u32)?;
            r.skip_exact(size + pad)?;
            progress.entry_done();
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
            progress.emit(false);
        }
        r.skip_exact(pad)?;
        extract_file_close(out, mode_u64 as u32, mtime_sec)?;
        progress.entry_done();
    }
}

/* --- Zip extraction --- */

fn extract_zip(
    x: &mut ExtractState,
    mut file: File,
    archive_size: u64,
    progress: &mut ArchiveProgress<'_>,
) -> HelperResult<()> {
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
                    return Err(link_refused());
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
        // The bytes of a name `archive_add_zip` wrote as text; other programs write theirs as they are.
        let raw_name = match std::str::from_utf8(entry.name_raw()) {
            Ok(name) => on_disk(name).into_os_string().into_vec(),
            Err(_) => entry.name_raw().to_vec(),
        };
        entry_meta.push((raw_name, is_dir, mode, usize_val, mtime));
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

    progress.start(Some(entry_meta.len() as u64), Some(declared_total));
    let mut buf = [0u8; XP_IO_CHUNK];
    for (i, (raw_name, is_dir, mode, expected_size, mtime)) in entry_meta.into_iter().enumerate() {
        let Some((path, trailing_slash)) = archive_entry_name(&raw_name)? else {
            progress.entry_done();
            continue;
        };
        progress.entry(&path)?;
        if is_dir || trailing_slash {
            x.extract_dir(&path, mode)?;
            progress.entry_done();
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
            progress.add_bytes(n as u64);
        }
        if total != expected_size {
            return Err(archive_malformed());
        }
        extract_file_close(out, mode, mtime)?;
        progress.entry_done();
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
    progress: &mut ArchiveProgress<'_>,
) -> HelperResult<()> {
    let mut base_name: Option<&str> = None;
    for suffix in [".gz", ".bz2", ".zst"] {
        if archive_name.len() > suffix.len()
            && archive_name.as_bytes()[archive_name.len() - suffix.len()..]
                .eq_ignore_ascii_case(suffix.as_bytes())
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
    let Some((path, is_dir)) = archive_entry_name(on_disk(name).as_os_str().as_bytes())? else {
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
    progress.entry(&path)?;
    let mut out = x.extract_file_open(&path, 0)?;
    x.extract_write(&mut out, first)?;
    let mut buf = [0u8; XP_IO_CHUNK];
    loop {
        let n = r.read_chunk(&mut buf)?;
        if n == 0 {
            break;
        }
        x.extract_write(&mut out, &buf[..n])?;
        progress.emit(false);
    }
    extract_file_close(out, 0o640, mtime_sec)?;
    progress.entry_done();
    Ok(())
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
        let name = entry_name(&entry);
        if name == "." || name == ".." {
            continue;
        }
        match fstatat(dest_fd, &name, AtFlags::AT_SYMLINK_NOFOLLOW) {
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
            let name = entry_name(&entry);
            if name == "." || name == ".." {
                continue;
            }
            batch.push(name);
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

/// Extracts the archive `path` into `destination` through a staging folder. The checks of the
/// archive and the destination (and a zip's whole directory) come first; the first progress line
/// follows them, and a stop is taken between entries and before anything is published.
pub fn op_extract(
    home_dirfd: BorrowedFd<'_>,
    uid: u32,
    req: &Value,
    max_entries: usize,
    archive_quota_bytes: u64,
    progress: &mut ArchiveProgress<'_>,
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
        max_entries as u64,
        archive_byte_ceiling(archive_quota_bytes),
    );

    if head[0] == b'P'
        && head[1] == b'K'
        && ((head[2] == 3 && head[3] == 4) || (head[2] == 5 && head[3] == 6))
    {
        extract_zip(&mut state, archive_file, archive_size, progress)?;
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
        // A dup shares the file offset: how much of the streamed archive has been read.
        progress.offset_of = archive_file.try_clone().ok();
        let stream = CodecStream::open(codec, archive_file)?;
        let mut r = RatioReader::new(stream, ratio_base);
        let mut first = [0u8; 512];
        let n = r.read_full(&mut first)?;
        if n == 512 && tar_checksum_ok(&first) {
            progress.start(None, Some(archive_size));
            extract_tar(&mut state, &mut r, &first, progress)?;
        } else if codec == Codec::None {
            return Err(HelperError::new(
                ErrorCode::Validation,
                libc::EINVAL,
                "the file is not a supported archive",
            ));
        } else {
            progress.start(Some(1), Some(archive_size));
            extract_single(
                &mut state,
                &mut r,
                archive_name,
                &first[..n],
                ast.st_mtime,
                progress,
            )?;
        }
    }
    progress.stop_point()?;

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
    progress.finish();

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use xpanel_core::protocol::{MAX_ARCHIVE_ENTRIES, MAX_FILE_MODE};

    /// A temporary account home owned by the test user.
    struct Home {
        root: PathBuf,
        fd: File,
        uid: u32,
    }

    impl Home {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("xp-archive-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(root.join("site/assets")).expect("create home");
            std::fs::write(root.join("site/index.html"), vec![b'x'; 3000]).expect("write");
            std::fs::write(root.join("site/assets/app.js"), vec![b'y'; 70_000]).expect("write");
            let fd = File::open(&root).expect("open home");
            let uid = std::fs::metadata(&root).expect("home metadata").uid();
            Self { root, fd, uid }
        }

        fn compress(
            &self,
            destination: &str,
            stop: bool,
        ) -> (HelperResult<Value>, Vec<HelperProgress>) {
            let stop = AtomicBool::new(stop);
            let mut out = Vec::new();
            let res = op_compress(
                self.fd.as_fd(),
                self.uid,
                &serde_json::json!({ "paths": ["site"], "destination": destination }),
                i64::from(MAX_FILE_MODE),
                MAX_ARCHIVE_ENTRIES,
                0,
                &mut ArchiveProgress::new(&mut out, &stop),
            );
            (res, lines(&out))
        }

        fn extract(
            &self,
            path: &str,
            destination: &str,
            stop: bool,
        ) -> (HelperResult<Value>, Vec<HelperProgress>) {
            let stop = AtomicBool::new(stop);
            let mut out = Vec::new();
            let res = op_extract(
                self.fd.as_fd(),
                self.uid,
                &serde_json::json!({ "path": path, "destination": destination }),
                MAX_ARCHIVE_ENTRIES,
                0,
                &mut ArchiveProgress::new(&mut out, &stop),
            );
            (res, lines(&out))
        }

        /// The names in the home's top folder.
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.root)
                .expect("read home")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn lines(out: &[u8]) -> Vec<HelperProgress> {
        out.split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).expect("a progress line"))
            .collect()
    }

    fn reason(res: HelperResult<Value>) -> Option<String> {
        res.expect_err("the run ends early").into_payload().reason
    }

    #[test]
    fn compress_reports_entries_and_bytes_of_the_scanned_totals() {
        let home = Home::new();
        let (res, progress) = home.compress("site.tar.gz", false);
        res.expect("compress");
        let first = progress.first().expect("a first line");
        assert_eq!((first.entries, first.bytes), (0, 0));
        assert_eq!(
            first.entries_total,
            Some(4),
            "site, its folder and two files"
        );
        assert_eq!(first.bytes_total, Some(73_000));
        let last = progress.last().expect("a last line");
        assert_eq!((last.entries, last.bytes), (4, 73_000));
        assert_eq!(last.item, None);
        assert_eq!(home.names(), ["site", "site.tar.gz"]);
    }

    #[test]
    fn a_refused_compress_reports_nothing() {
        let home = Home::new();
        let (res, progress) = home.compress("site", false);
        assert!(res.is_err(), "a name without an archive suffix is refused");
        assert!(progress.is_empty(), "no line before the checks pass");
    }

    #[test]
    fn a_stopped_compress_leaves_no_archive_behind() {
        let home = Home::new();
        let (res, progress) = home.compress("site.zip", true);
        assert_eq!(reason(res).as_deref(), Some("stopped"));
        assert_eq!(progress.len(), 1, "the checks passed, then the run stopped");
        assert_eq!(progress[0].entries, 0);
        assert_eq!(home.names(), ["site"], "no archive and no staging file");
    }

    #[test]
    fn a_link_to_a_file_beside_it_becomes_a_file_and_any_other_is_refused() {
        let long = "n".repeat(120);
        let pack = |home: &Home, format: &str, links: &str| {
            let script = format!(
                "cd \"$0/site/assets\" && {links} && cd ../.. && tar -czf site.tar.gz --format={format} site && rm -r site"
            );
            let out = std::process::Command::new("/bin/bash")
                .args(["-ec", &script])
                .arg(&home.root)
                .output()
                .expect("tar");
            assert!(out.status.success(), "{out:?}");
        };
        for format in ["gnu", "pax"] {
            let home = Home::new();
            // The first one is packed before the file it leads to, by way of the last.
            pack(
                &home,
                format,
                &format!("echo long > {long}.js && ln -s z.js 0.js && ln -s {long}.js z.js"),
            );
            home.extract("site.tar.gz", "out", false)
                .0
                .expect("extract");
            for name in ["0.js", "z.js"] {
                let path = home.root.join("out/site/assets").join(name);
                assert!(std::fs::symlink_metadata(&path).expect("there").is_file());
                assert_eq!(std::fs::read(path).expect("read"), b"long\n");
            }
        }
        for links in [
            "ln -s ../index.html up",
            "ln -s /etc/hostname out",
            "ln -s .. folder",
            "ln -s missing nothing",
            "ln -s b a && ln -s a b",
            "mkdir deep && ln -s deep beside",
            "ln app.js hard",
        ] {
            let home = Home::new();
            pack(&home, "gnu", links);
            let refused = home.extract("site.tar.gz", "out", false).0;
            let message = refused.expect_err(links).into_payload().message;
            assert!(
                message.contains("links are not extracted"),
                "{links}: {message}"
            );
            assert_eq!(home.names(), ["site.tar.gz"], "{links}");
        }
    }

    #[test]
    fn extract_reports_a_zip_by_entries_and_a_tar_by_the_archive_read() {
        let home = Home::new();
        home.compress("site.zip", false).0.expect("zip");
        home.compress("site.tar.zst", false).0.expect("tar");

        let (res, progress) = home.extract("site.zip", "from-zip", false);
        assert_eq!(res.expect("extract zip")["entries"], 4);
        assert_eq!(progress[0].entries_total, Some(4));
        assert_eq!(progress[0].bytes_total, Some(73_000));
        let last = progress.last().expect("a last line");
        assert_eq!((last.entries, last.bytes), (4, 73_000));

        let size = std::fs::metadata(home.root.join("site.tar.zst"))
            .expect("tar size")
            .len();
        let (res, progress) = home.extract("site.tar.zst", "from-tar", false);
        assert_eq!(res.expect("extract tar")["entries"], 4);
        assert_eq!(
            progress[0].entries_total, None,
            "a stream has no entry count"
        );
        assert_eq!(progress[0].bytes_total, Some(size));
        let last = progress.last().expect("a last line");
        assert_eq!(last.entries, 4);
        assert!(
            last.bytes > 0 && last.bytes <= size,
            "{} of {size}",
            last.bytes
        );
        assert_eq!(
            std::fs::read(home.root.join("from-tar/site/assets/app.js")).expect("extracted"),
            vec![b'y'; 70_000]
        );
    }

    #[test]
    fn the_files_of_a_large_application_are_extracted() {
        let home = Home::new();
        let mut zip = zip::ZipWriter::new(File::create(home.root.join("app.zip")).unwrap());
        for at in 0..11_000 {
            zip.add_directory(
                format!("app/{at}"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        }
        zip.finish().unwrap();
        let (res, progress) = home.extract("app.zip", "out", false);
        res.expect("extract");
        assert_eq!(progress.last().expect("a last line").entries, 11_000);
        assert!(home.root.join("out/app/10999").is_dir());
    }

    #[test]
    fn a_stopped_extract_publishes_nothing() {
        let home = Home::new();
        home.compress("site.tar.gz", false).0.expect("tar");
        let (res, progress) = home.extract("site.tar.gz", "out", true);
        assert_eq!(reason(res).as_deref(), Some("stopped"));
        assert_eq!(progress.len(), 1);
        assert_eq!(
            home.names(),
            ["site", "site.tar.gz"],
            "no folder and no staging"
        );
    }

    #[test]
    fn pax_size_override_does_not_corrupt_following_gnu_longname_header() {
        fn header_block(name: &[u8], size: usize, kind: u8) -> [u8; 512] {
            let mut b = [0u8; 512];
            let n = name.len().min(100);
            b[..n].copy_from_slice(&name[..n]);
            b[100..107].copy_from_slice(b"0000644");
            b[108..115].copy_from_slice(b"0000000");
            b[116..123].copy_from_slice(b"0000000");
            let sz = format!("{size:011o}");
            b[124..135].copy_from_slice(sz.as_bytes());
            b[136..147].copy_from_slice(b"00000000000");
            b[148..156].fill(b' ');
            b[156] = kind;
            b[257..263].copy_from_slice(b"ustar\0");
            b[263..265].copy_from_slice(b"00");
            let sum: u32 = b.iter().map(|&x| u32::from(x)).sum();
            let ck = format!("{sum:06o}\0 ");
            b[148..156].copy_from_slice(ck.as_bytes());
            b
        }
        fn push_padded(out: &mut Vec<u8>, payload: &[u8]) {
            out.extend_from_slice(payload);
            let pad = (512 - (payload.len() % 512)) % 512;
            out.resize(out.len() + pad, 0);
        }

        let home = Home::new();
        let pax = b"11 size=12\n";
        let long_name = b"nested/hello.txt\0";
        let body = b"hello-world\n";
        let mut tar = Vec::new();
        tar.extend_from_slice(&header_block(b"PaxHeader/x", pax.len(), b'x'));
        push_padded(&mut tar, pax);
        tar.extend_from_slice(&header_block(b"././@LongLink", long_name.len(), b'L'));
        push_padded(&mut tar, long_name);
        tar.extend_from_slice(&header_block(b"ignored.txt", 0, b'0'));
        push_padded(&mut tar, body);
        tar.resize(tar.len() + 1024, 0);
        std::fs::write(home.root.join("combo.tar"), &tar).unwrap();

        let (res, _) = home.extract("combo.tar", "combo-out", false);
        assert_eq!(res.expect("extract pax+gnu")["entries"], 1);
        assert_eq!(
            std::fs::read(home.root.join("combo-out/nested/hello.txt")).unwrap(),
            body
        );
    }
}
