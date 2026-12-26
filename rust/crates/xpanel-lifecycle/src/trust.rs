//! Root-owned directory/file trust pinning (`O_NOFOLLOW`, ancestor validation,
//! SHA-256 verification) and atomic file replacement primitives.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::error::{LifecycleError, Result};

const MAX_PATH_BYTES: usize = 4096;
const MAX_TRUSTED_FILE_BYTES: u64 = 512 * 1024 * 1024;
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pinned root-owned file or directory descriptor with verified `(dev, ino)` identity.
#[derive(Debug)]
pub struct Pin {
    pub path: PathBuf,
    pub file: File,
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub size: u64,
    pub sha256: Option<String>,
}

impl Pin {
    /// Re-verify that the pinned descriptor still matches the path's `lstat` identity
    /// and continues to satisfy root-only ownership and write-bit invariants.
    pub fn verify(&self) -> Result<()> {
        self.verify_with_allowed_gid(None)
    }

    /// Re-verify that the pinned descriptor still matches the path's `lstat` identity,
    /// allowing regular files owned by `root:<gid>` (with group-read-only `0o640`-class mode)
    /// when `allowed_gid == Some(gid)`.
    pub fn verify_with_allowed_gid(&self, allowed_gid: Option<u32>) -> Result<()> {
        let fd_meta = self.file.metadata().map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_PIN_STAT_FAILED",
                format!(
                    "failed to inspect pinned descriptor {}: {err}",
                    self.path.display()
                ),
            )
        })?;
        let named_meta = fs::symlink_metadata(&self.path).map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_PIN_LSTAT_FAILED",
                format!(
                    "failed to inspect pinned path {}: {err}",
                    self.path.display()
                ),
            )
        })?;

        if named_meta.file_type().is_symlink() {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PIN_SYMLINK",
                format!("pinned path {} became a symbolic link", self.path.display()),
            ));
        }

        if fd_meta.dev() != self.dev
            || fd_meta.ino() != self.ino
            || named_meta.dev() != self.dev
            || named_meta.ino() != self.ino
        {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PIN_DRIFT",
                format!("pinned inode identity changed at {}", self.path.display()),
            ));
        }

        let fd_mode = fd_meta.mode() & 0o7777;
        let named_mode = named_meta.mode() & 0o7777;
        if fd_mode != self.mode || named_mode != self.mode {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PIN_MODE_DRIFT",
                format!("pinned mode changed at {}", self.path.display()),
            ));
        }

        if fd_meta.is_dir() {
            if !named_meta.is_dir()
                || fd_meta.uid() != 0
                || named_meta.uid() != 0
                || (fd_mode & 0o022) != 0
                || (named_mode & 0o022) != 0
            {
                return Err(LifecycleError::prerequisite(
                    "TRUSTED_PARENT_DRIFT",
                    format!(
                        "pinned directory {} lost root-only write protection",
                        self.path.display()
                    ),
                ));
            }
            return Ok(());
        }

        if fd_meta.is_file() {
            let fd_fields = FileStatFields::from_metadata(&fd_meta, false);
            let named_fields =
                FileStatFields::from_metadata(&named_meta, named_meta.file_type().is_symlink());
            validate_trusted_file_fields(
                &self.path,
                &fd_fields,
                self.size,
                allowed_gid,
                "TRUSTED_FILE_CHANGED",
            )?;
            validate_trusted_file_fields(
                &self.path,
                &named_fields,
                self.size,
                allowed_gid,
                "TRUSTED_FILE_CHANGED",
            )?;
            if fd_fields.gid != named_fields.gid
                || fd_fields.len != self.size
                || named_fields.len != self.size
            {
                return Err(LifecycleError::prerequisite(
                    "TRUSTED_FILE_CHANGED",
                    format!(
                        "pinned regular file {} failed integrity verification",
                        self.path.display()
                    ),
                ));
            }
            return Ok(());
        }

        Err(LifecycleError::prerequisite(
            "TRUSTED_PIN_INVALID_TYPE",
            format!(
                "pinned path {} is neither a regular file nor a directory",
                self.path.display()
            ),
        ))
    }
}

#[derive(Debug, Clone, Copy)]
struct FileStatFields {
    is_file: bool,
    is_symlink: bool,
    uid: u32,
    gid: u32,
    nlink: u64,
    mode: u32,
    len: u64,
}

impl FileStatFields {
    fn from_metadata(meta: &fs::Metadata, is_symlink: bool) -> Self {
        Self {
            is_file: meta.is_file(),
            is_symlink,
            uid: meta.uid(),
            gid: meta.gid(),
            nlink: meta.nlink(),
            mode: meta.mode() & 0o7777,
            len: meta.len(),
        }
    }
}

fn validate_trusted_file_fields(
    path: &Path,
    fields: &FileStatFields,
    max_bytes: u64,
    allowed_gid: Option<u32>,
    err_code: &str,
) -> Result<()> {
    let gid_ok = match allowed_gid {
        None => fields.gid == 0,
        Some(gid) => fields.gid == 0 || fields.gid == gid,
    };
    let mode_mask = if fields.gid == 0 { 0o6022 } else { 0o6037 };
    // A program may have several names: a distribution ships some that way, and `perf` links those
    // it saw. The content stays root's to change under each of them.
    let one_name = fields.nlink == 1 || fields.mode & 0o111 != 0;
    if !fields.is_file
        || fields.is_symlink
        || fields.uid != 0
        || !gid_ok
        || !one_name
        || (fields.mode & mode_mask) != 0
        || fields.len > max_bytes
    {
        return Err(LifecycleError::prerequisite(
            err_code,
            format!(
                "file {} must be a root-owned regular file with one name (a program may have more), safe mode, and size <= {max_bytes}",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn validate_canonical_path(path: &Path) -> Result<()> {
    let raw = path.as_os_str().as_bytes();
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.contains(&0)
        || raw.contains(&b'\r')
        || raw.contains(&b'\n')
        || !path.is_absolute()
    {
        return Err(LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!(
                "trusted path must be a bounded canonical absolute path: {}",
                path.display()
            ),
        ));
    }
    for component in path.components() {
        match component {
            Component::RootDir | Component::Normal(_) => {}
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(LifecycleError::usage(
                    "TRUSTED_PATH_REQUIRED",
                    format!(
                        "trusted path must not contain relative or traversal components: {}",
                        path.display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn validate_hex_sha256(digest: &str) -> Result<()> {
    if digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(LifecycleError::usage(
            "TRUSTED_SHA256_INVALID",
            "expected SHA-256 digest must be 64 lowercase hexadecimal characters",
        ))
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn validate_safe_mode(mode: u32) -> Result<u32> {
    if (mode & !0o7777) != 0 || (mode & 0o6022) != 0 {
        return Err(LifecycleError::usage(
            "TRUSTED_MODE_INVALID",
            format!("mode {mode:#o} permits set-ID or group/other write access"),
        ));
    }
    Ok(mode)
}

fn fchown_root(file: &File, path: &Path) -> Result<()> {
    let rc = unsafe { libc::fchown(file.as_raw_fd(), 0, 0) };
    if rc != 0 {
        return Err(LifecycleError::io(
            format!("failed to set root ownership on {}", path.display()),
            std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

/// Syncs a directory descriptor opened with `O_DIRECTORY | O_NOFOLLOW`.
pub fn fsync_dir(dir: &Path) -> Result<()> {
    validate_canonical_path(dir)?;
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_DIR_SYNC_OPEN_FAILED",
                format!(
                    "failed to open directory {} for fsync: {err}",
                    dir.display()
                ),
            )
        })?;
    handle.sync_all().map_err(|err| {
        LifecycleError::io(format!("failed to fsync directory {}", dir.display()), err)
    })
}

/// Verify that `path` and every ancestor directory up to `/` are root-owned and not group/world-writable.
pub fn verify_trusted_dir(path: &Path) -> Result<Vec<Pin>> {
    validate_canonical_path(path)?;

    let mut chain = Vec::new();
    let mut cursor = path.to_path_buf();
    loop {
        chain.push(cursor.clone());
        if cursor == Path::new("/") {
            break;
        }
        match cursor.parent() {
            Some(parent) => cursor = parent.to_path_buf(),
            None => break,
        }
    }
    chain.reverse();

    let mut pins = Vec::with_capacity(chain.len());
    for dir_path in chain {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&dir_path)
            .map_err(|err| {
                LifecycleError::prerequisite(
                    "TRUSTED_DIRECTORY_UNAVAILABLE",
                    format!(
                        "failed to open trusted directory {}: {err}",
                        dir_path.display()
                    ),
                )
            })?;
        let fd_meta = file.metadata().map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_PARENT_DRIFT",
                format!(
                    "failed to stat trusted directory {}: {err}",
                    dir_path.display()
                ),
            )
        })?;
        let named_meta = fs::symlink_metadata(&dir_path).map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_PARENT_DRIFT",
                format!(
                    "failed to lstat trusted directory {}: {err}",
                    dir_path.display()
                ),
            )
        })?;

        let fd_mode = fd_meta.mode() & 0o7777;
        let named_mode = named_meta.mode() & 0o7777;
        if !fd_meta.is_dir()
            || !named_meta.is_dir()
            || named_meta.file_type().is_symlink()
            || fd_meta.uid() != 0
            || named_meta.uid() != 0
            || (fd_mode & 0o022) != 0
            || (named_mode & 0o022) != 0
            || fd_meta.dev() != named_meta.dev()
            || fd_meta.ino() != named_meta.ino()
            || fd_mode != named_mode
        {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PARENT_DRIFT",
                format!(
                    "directory {} must be a root-owned non-symlink directory without group/world write bits",
                    dir_path.display()
                ),
            ));
        }

        pins.push(Pin {
            path: dir_path,
            file,
            dev: fd_meta.dev(),
            ino: fd_meta.ino(),
            mode: fd_mode,
            size: 0,
            sha256: None,
        });

        for pin in &pins {
            pin.verify()?;
        }
    }

    Ok(pins)
}

/// Open, pin, and read a root-owned regular file with `O_NOFOLLOW`, enforcing ownership,
/// one name unless it is a program, `(mode & 0o6022) == 0`, optional exact mode, and optional SHA-256.
pub fn read_trusted_file_bytes(
    path: &Path,
    max_bytes: u64,
    exact_mode: Option<u32>,
    expected_sha256: Option<&str>,
) -> Result<(Pin, Vec<u8>)> {
    verify_trusted_file_with_allowed_gid(path, max_bytes, exact_mode, expected_sha256, None)
}

/// Open, pin, and read a root-owned regular file with `O_NOFOLLOW`, optionally allowing a
/// dedicated service reader GID (`root:<gid>`) with group-read-only mode (`(mode & 0o6037) == 0`).
pub fn verify_trusted_file_with_allowed_gid(
    path: &Path,
    max_bytes: u64,
    exact_mode: Option<u32>,
    expected_sha256: Option<&str>,
    allowed_gid: Option<u32>,
) -> Result<(Pin, Vec<u8>)> {
    validate_canonical_path(path)?;
    if max_bytes > MAX_TRUSTED_FILE_BYTES {
        return Err(LifecycleError::usage(
            "TRUSTED_FILE_OPTIONS_INVALID",
            format!("max_bytes {max_bytes} exceeds ceiling {MAX_TRUSTED_FILE_BYTES}"),
        ));
    }
    if let Some(expected) = expected_sha256 {
        validate_hex_sha256(expected)?;
    }
    if let Some(req_mode) = exact_mode {
        validate_safe_mode(req_mode)?;
    }

    let parent = path.parent().ok_or_else(|| {
        LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!("trusted file {} has no parent directory", path.display()),
        )
    })?;
    let ancestor_pins = verify_trusted_dir(parent)?;

    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            let code = if err.kind() == ErrorKind::NotFound {
                "TRUSTED_FILE_MISSING"
            } else if err.raw_os_error() == Some(libc::ELOOP) {
                "TRUSTED_FILE_SYMLINK"
            } else {
                "TRUSTED_FILE_OPEN_FAILED"
            };
            LifecycleError::prerequisite(
                code,
                format!("failed to open trusted file {}: {err}", path.display()),
            )
        })?;

    let before = file.metadata().map_err(|err| {
        LifecycleError::prerequisite(
            "TRUSTED_FILE_STAT_FAILED",
            format!("failed to stat trusted file {}: {err}", path.display()),
        )
    })?;
    let named = fs::symlink_metadata(path).map_err(|err| {
        LifecycleError::prerequisite(
            "TRUSTED_FILE_STAT_FAILED",
            format!("failed to lstat trusted file {}: {err}", path.display()),
        )
    })?;

    let before_fields = FileStatFields::from_metadata(&before, false);
    let named_fields = FileStatFields::from_metadata(&named, named.file_type().is_symlink());
    validate_trusted_file_fields(
        path,
        &before_fields,
        max_bytes,
        allowed_gid,
        "TRUSTED_FILE_REQUIRED",
    )?;
    validate_trusted_file_fields(
        path,
        &named_fields,
        max_bytes,
        allowed_gid,
        "TRUSTED_FILE_REQUIRED",
    )?;
    if before.dev() != named.dev()
        || before.ino() != named.ino()
        || before_fields.gid != named_fields.gid
        || before_fields.mode != named_fields.mode
    {
        return Err(LifecycleError::prerequisite(
            "TRUSTED_FILE_REQUIRED",
            format!(
                "file {} metadata changed during verification",
                path.display()
            ),
        ));
    }
    let mode = before_fields.mode;

    if let Some(req_mode) = exact_mode
        && mode != (req_mode & 0o7777)
    {
        return Err(LifecycleError::prerequisite(
            "TRUSTED_FILE_MODE",
            format!(
                "file {} has mode {mode:#o}, expected {:#o}",
                path.display(),
                req_mode & 0o7777
            ),
        ));
    }

    let expected_len = usize::try_from(before.len()).map_err(|_| {
        LifecycleError::prerequisite(
            "TRUSTED_FILE_TOO_LARGE",
            format!("file {} size overflows memory bounds", path.display()),
        )
    })?;
    let mut bytes = Vec::with_capacity(expected_len);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|err| {
            LifecycleError::io(
                format!("failed to read trusted file {}", path.display()),
                err,
            )
        })?;
        if n == 0 {
            break;
        }
        let next_len = bytes.len().saturating_add(n);
        if (next_len as u64) > max_bytes || next_len > expected_len {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_FILE_CHANGED",
                format!("trusted file {} grew while reading", path.display()),
            ));
        }
        hasher.update(&buf[..n]);
        bytes.extend_from_slice(&buf[..n]);
    }
    if (bytes.len() as u64) != before.len() {
        return Err(LifecycleError::prerequisite(
            "TRUSTED_FILE_CHANGED",
            format!("trusted file {} shrank while reading", path.display()),
        ));
    }

    file.seek(SeekFrom::Start(0)).map_err(|err| {
        LifecycleError::io(
            format!("failed to rewind trusted file {}", path.display()),
            err,
        )
    })?;

    let digest = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha256
        && !constant_time_eq(digest.as_bytes(), expected.as_bytes())
    {
        return Err(LifecycleError::prerequisite(
            "TRUSTED_FILE_HASH_DRIFT",
            format!("trusted file {} SHA-256 mismatch", path.display()),
        ));
    }

    let pin = Pin {
        path: path.to_path_buf(),
        file,
        dev: before.dev(),
        ino: before.ino(),
        mode,
        size: before.len(),
        sha256: Some(digest),
    };
    for ancestor in &ancestor_pins {
        ancestor.verify()?;
    }
    pin.verify_with_allowed_gid(allowed_gid)?;

    Ok((pin, bytes))
}

/// Open and pin a root-owned regular file with `O_NOFOLLOW`, enforcing ownership, mode, and optional SHA-256.
pub fn verify_trusted_file(
    path: &Path,
    max_bytes: u64,
    exact_mode: Option<u32>,
    expected_sha256: Option<&str>,
) -> Result<Pin> {
    let (pin, _) = read_trusted_file_bytes(path, max_bytes, exact_mode, expected_sha256)?;
    Ok(pin)
}

/// Ensure a directory exists at `path` with exact `mode`, root ownership when running as root,
/// `O_NOFOLLOW` descriptor pinning, and directory + parent `fsync`.
///
/// Existing directories are verified rather than silently repaired.
pub fn ensure_trusted_dir(path: &Path, mode: u32) -> Result<Pin> {
    validate_canonical_path(path)?;
    let mode = validate_safe_mode(mode)?;
    let parent = path.parent().ok_or_else(|| {
        LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!(
                "trusted directory {} has no parent directory",
                path.display()
            ),
        )
    })?;

    let running_as_root = unsafe { libc::geteuid() } == 0;
    let ancestor_pins = if running_as_root {
        Some(verify_trusted_dir(parent)?)
    } else {
        let parent_handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)
            .map_err(|err| {
                LifecycleError::prerequisite(
                    "TRUSTED_PARENT_UNAVAILABLE",
                    format!(
                        "parent directory {} is unavailable: {err}",
                        parent.display()
                    ),
                )
            })?;
        let parent_lstat = fs::symlink_metadata(parent)?;
        if parent_lstat.file_type().is_symlink() || !parent_handle.metadata()?.is_dir() {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PARENT_DRIFT",
                format!(
                    "parent directory {} must not be a symlink",
                    parent.display()
                ),
            ));
        }
        None
    };

    let created = match fs::create_dir(path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
        Err(err) => {
            return Err(LifecycleError::io(
                format!("failed to create directory {}", path.display()),
                err,
            ));
        }
    };

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            LifecycleError::prerequisite(
                "TRUSTED_DIRECTORY_UNAVAILABLE",
                format!("failed to open directory {}: {err}", path.display()),
            )
        })?;

    if created {
        if running_as_root {
            fchown_root(&file, path)?;
        }
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|err| {
                LifecycleError::io(
                    format!("failed to set mode {mode:#o} on {}", path.display()),
                    err,
                )
            })?;
        file.sync_all().map_err(|err| {
            LifecycleError::io(format!("failed to fsync {}", path.display()), err)
        })?;
        fsync_dir(parent)?;
    }

    let fd_meta = file.metadata()?;
    let named_meta = fs::symlink_metadata(path)?;
    let fd_mode = fd_meta.mode() & 0o7777;
    let named_mode = named_meta.mode() & 0o7777;

    if !fd_meta.is_dir()
        || !named_meta.is_dir()
        || named_meta.file_type().is_symlink()
        || fd_meta.dev() != named_meta.dev()
        || fd_meta.ino() != named_meta.ino()
        || fd_mode != mode
        || named_mode != mode
    {
        return Err(LifecycleError::prerequisite(
            "MANAGED_DIRECTORY_UNTRUSTED",
            format!(
                "directory {} failed mode ({fd_mode:#o} vs {mode:#o}) or non-symlink verification",
                path.display()
            ),
        ));
    }

    if running_as_root {
        if fd_meta.uid() != 0
            || fd_meta.gid() != 0
            || named_meta.uid() != 0
            || named_meta.gid() != 0
        {
            return Err(LifecycleError::prerequisite(
                "MANAGED_DIRECTORY_UNTRUSTED",
                format!("directory {} must be owned by root:root", path.display()),
            ));
        }
        if let Some(pins) = &ancestor_pins {
            for pin in pins {
                pin.verify()?;
            }
        }
    } else {
        let euid = unsafe { libc::geteuid() };
        if fd_meta.uid() != 0 && fd_meta.uid() != euid {
            return Err(LifecycleError::prerequisite(
                "MANAGED_DIRECTORY_UNTRUSTED",
                format!(
                    "directory {} has unexpected owner UID {}",
                    path.display(),
                    fd_meta.uid()
                ),
            ));
        }
    }

    Ok(Pin {
        path: path.to_path_buf(),
        file,
        dev: fd_meta.dev(),
        ino: fd_meta.ino(),
        mode: fd_mode,
        size: 0,
        sha256: None,
    })
}

fn cleanup_temp_file(tmp_path: &Path, expected_dev: u64, expected_ino: u64) {
    if let Ok(meta) = fs::symlink_metadata(tmp_path)
        && meta.is_file()
        && !meta.file_type().is_symlink()
        && meta.dev() == expected_dev
        && meta.ino() == expected_ino
    {
        let _ = fs::remove_file(tmp_path);
    }
}

/// Atomically write `contents` to `target` using an exclusive sibling temporary file,
/// `fsync`, `rename`, and parent directory `fsync`.
pub fn write_atomic_file(target: &Path, contents: &[u8], mode: u32) -> Result<()> {
    validate_canonical_path(target)?;
    let mode = validate_safe_mode(mode)?;

    let parent = target.parent().ok_or_else(|| {
        LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!("target {} has no parent directory", target.display()),
        )
    })?;
    let base_name = target.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
        LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!("target {} has invalid UTF-8 file name", target.display()),
        )
    })?;

    let running_as_root = unsafe { libc::geteuid() } == 0;
    let ancestor_pins = if running_as_root {
        Some(verify_trusted_dir(parent)?)
    } else {
        let parent_fd = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)
            .map_err(|err| {
                LifecycleError::prerequisite(
                    "TRUSTED_PARENT_UNAVAILABLE",
                    format!("parent directory {} unavailable: {err}", parent.display()),
                )
            })?;
        let parent_named = fs::symlink_metadata(parent)?;
        if parent_named.file_type().is_symlink() || !parent_fd.metadata()?.is_dir() {
            return Err(LifecycleError::prerequisite(
                "TRUSTED_PARENT_DRIFT",
                format!(
                    "parent directory {} must not be a symlink",
                    parent.display()
                ),
            ));
        }
        None
    };

    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(LifecycleError::prerequisite(
                    "TRUSTED_TARGET_NOT_REGULAR",
                    format!(
                        "refusing atomic overwrite of non-regular path {}",
                        target.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(LifecycleError::io(
                format!("failed to inspect target {}", target.display()),
                err,
            ));
        }
    }

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let tmp_name = format!(".{base_name}.lifecycle-{}-{seq}.tmp", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let mut tmp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(mode)
        .open(&tmp_path)
        .map_err(|err| {
            LifecycleError::io(
                format!(
                    "failed to create exclusive temp file {}",
                    tmp_path.display()
                ),
                err,
            )
        })?;

    let tmp_meta = match tmp_file.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path);
            return Err(LifecycleError::io(
                format!("failed to stat temp file {}", tmp_path.display()),
                err,
            ));
        }
    };
    let tmp_dev = tmp_meta.dev();
    let tmp_ino = tmp_meta.ino();

    let write_outcome = (|| -> Result<()> {
        if running_as_root {
            fchown_root(&tmp_file, &tmp_path)?;
        }
        tmp_file
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|err| {
                LifecycleError::io(
                    format!("failed to set mode {mode:#o} on {}", tmp_path.display()),
                    err,
                )
            })?;
        tmp_file.write_all(contents).map_err(|err| {
            LifecycleError::io(
                format!("failed to write temp file {}", tmp_path.display()),
                err,
            )
        })?;
        tmp_file.flush().map_err(|err| {
            LifecycleError::io(
                format!("failed to flush temp file {}", tmp_path.display()),
                err,
            )
        })?;
        tmp_file.sync_all().map_err(|err| {
            LifecycleError::io(
                format!("failed to fsync temp file {}", tmp_path.display()),
                err,
            )
        })?;
        Ok(())
    })();

    drop(tmp_file);

    if let Err(err) = write_outcome {
        cleanup_temp_file(&tmp_path, tmp_dev, tmp_ino);
        return Err(err);
    }

    if let Some(pins) = &ancestor_pins {
        for pin in pins {
            if let Err(err) = pin.verify() {
                cleanup_temp_file(&tmp_path, tmp_dev, tmp_ino);
                return Err(err);
            }
        }
    }

    if let Ok(meta) = fs::symlink_metadata(target)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        cleanup_temp_file(&tmp_path, tmp_dev, tmp_ino);
        return Err(LifecycleError::prerequisite(
            "TRUSTED_TARGET_NOT_REGULAR",
            format!(
                "target {} changed to non-regular path before commit",
                target.display()
            ),
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        cleanup_temp_file(&tmp_path, tmp_dev, tmp_ino);
        return Err(LifecycleError::io(
            format!(
                "failed to atomically rename {} to {}",
                tmp_path.display(),
                target.display()
            ),
            err,
        ));
    }

    fsync_dir(parent)?;
    Ok(())
}

/// Remove a file, socket, or symlink if it exists, then `fsync` its parent directory.
/// Refuses directories so recursive deletion is never performed implicitly.
pub fn remove_atomic_if_exists(path: &Path) -> Result<bool> {
    validate_canonical_path(path)?;
    let parent = path.parent().ok_or_else(|| {
        LifecycleError::usage(
            "TRUSTED_PATH_REQUIRED",
            format!("path {} has no parent directory", path.display()),
        )
    })?;

    let running_as_root = unsafe { libc::geteuid() } == 0;
    if running_as_root {
        verify_trusted_dir(parent)?;
    }

    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(LifecycleError::io(
                format!("failed to inspect {}", path.display()),
                err,
            ));
        }
    };

    if meta.is_dir() && !meta.file_type().is_symlink() {
        return Err(LifecycleError::prerequisite(
            "TRUSTED_REMOVE_DIRECTORY_REFUSED",
            format!(
                "refusing to remove directory via file removal primitive: {}",
                path.display()
            ),
        ));
    }

    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(LifecycleError::io(
                format!("failed to remove {}", path.display()),
                err,
            ));
        }
    }

    fsync_dir(parent)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verify_trusted_dir_accepts_root_and_rejects_world_writable_tmp() {
        let pins = verify_trusted_dir(Path::new("/")).expect("root directory should be trusted");
        assert_eq!(pins.len(), 1);
        pins[0].verify().expect("root pin verifies");

        let guard = crate::test_dir::TestDir::new("xpanel-trust-test-tmp-reject");
        let err = verify_trusted_dir(&guard).expect_err("/tmp temp dir must not pass root trust");
        assert_eq!(err.code(), "TRUSTED_PARENT_DRIFT");
    }

    #[test]
    fn verify_trusted_dir_rejects_relative_and_traversal_paths() {
        assert_eq!(
            verify_trusted_dir(Path::new("relative/path"))
                .expect_err("relative path rejected")
                .code(),
            "TRUSTED_PATH_REQUIRED"
        );
        assert_eq!(
            verify_trusted_dir(Path::new("/etc/../etc"))
                .expect_err("parent traversal rejected")
                .code(),
            "TRUSTED_PATH_REQUIRED"
        );
    }

    #[test]
    fn write_atomic_file_and_remove_atomic_if_exists_work_cleanly() {
        let guard = crate::test_dir::TestDir::new("xpanel-trust-test-atomic");
        let target = guard.join("sample.conf");

        write_atomic_file(&target, b"first\n", 0o600).expect("initial atomic write");
        assert_eq!(fs::read(&target).unwrap(), b"first\n");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);

        write_atomic_file(&target, b"second\n", 0o644).expect("atomic overwrite");
        assert_eq!(fs::read(&target).unwrap(), b"second\n");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o644);

        let leftover_tmp = fs::read_dir(&guard)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
        assert!(!leftover_tmp, "no temp files left behind");

        assert!(remove_atomic_if_exists(&target).expect("remove existing file"));
        assert!(!remove_atomic_if_exists(&target).expect("absent file returns false"));
    }

    #[test]
    fn write_atomic_file_rejects_unsafe_mode_and_symlink_target() {
        let guard = crate::test_dir::TestDir::new("xpanel-trust-test-symlink");
        let real_file = guard.join("real");
        let link_file = guard.join("link");
        write_atomic_file(&real_file, b"ok", 0o600).unwrap();
        symlink(&real_file, &link_file).unwrap();

        let err_mode = write_atomic_file(&real_file, b"bad", 0o666).unwrap_err();
        assert_eq!(err_mode.code(), "TRUSTED_MODE_INVALID");

        let err_link = write_atomic_file(&link_file, b"bad", 0o600).unwrap_err();
        assert_eq!(err_link.code(), "TRUSTED_TARGET_NOT_REGULAR");
    }

    #[test]
    fn ensure_trusted_dir_creates_exact_mode_and_rejects_symlinks() {
        let guard = crate::test_dir::TestDir::new("xpanel-trust-test-dir");
        let dir = guard.join("private");
        let pin = ensure_trusted_dir(&dir, 0o700).expect("create trusted dir");
        assert_eq!(pin.mode, 0o700);

        // Existing directory with matching mode succeeds.
        let pin2 = ensure_trusted_dir(&dir, 0o700).expect("verify existing dir");
        assert_eq!(pin2.ino, pin.ino);

        // Existing directory with mismatched mode fails.
        let err_mode = ensure_trusted_dir(&dir, 0o750).expect_err("mismatched mode fails");
        assert_eq!(err_mode.code(), "MANAGED_DIRECTORY_UNTRUSTED");

        // Unsafe mode rejected.
        let err_unsafe = ensure_trusted_dir(&guard.join("bad"), 0o777).unwrap_err();
        assert_eq!(err_unsafe.code(), "TRUSTED_MODE_INVALID");
    }

    #[test]
    fn a_program_may_have_several_names_and_a_settings_file_only_one() {
        let check = |mode, nlink| {
            let fields = FileStatFields {
                is_file: true,
                is_symlink: false,
                uid: 0,
                gid: 0,
                nlink,
                mode,
                len: 64,
            };
            validate_trusted_file_fields(Path::new("/usr/sbin/nginx"), &fields, 1024, None, "X")
        };
        assert!(check(0o755, 1).is_ok() && check(0o755, 2).is_ok());
        assert!(check(0o644, 1).is_ok() && check(0o644, 2).is_err());
        assert!(check(0o600, 2).is_err());
        assert!(check(0o775, 2).is_err(), "the group may change this one");
    }

    #[test]
    fn allowed_gid_accepts_group_read_only_0640_and_rejects_default_or_unsafe_modes() {
        let secret = Path::new("/etc/xpanel/ingress.secret");
        let base = FileStatFields {
            is_file: true,
            is_symlink: false,
            uid: 0,
            gid: 998,
            nlink: 1,
            mode: 0o640,
            len: 64,
        };

        // Non-zero GID fails by default (allowed_gid == None).
        let default_err =
            validate_trusted_file_fields(secret, &base, 1024, None, "TRUSTED_FILE_REQUIRED")
                .unwrap_err();
        assert_eq!(default_err.code(), "TRUSTED_FILE_REQUIRED");

        // Mismatched allowed_gid fails.
        let wrong_gid_err =
            validate_trusted_file_fields(secret, &base, 1024, Some(999), "TRUSTED_FILE_REQUIRED")
                .unwrap_err();
        assert_eq!(wrong_gid_err.code(), "TRUSTED_FILE_REQUIRED");

        // Matching allowed_gid with 0o640 succeeds.
        validate_trusted_file_fields(secret, &base, 1024, Some(998), "TRUSTED_FILE_REQUIRED")
            .expect("root:<allowed_gid> 0o640 should succeed");

        // Unsafe modes (0o660 group-write, 0o644 world-read, 0o650 group-exec) fail when gid != 0.
        for bad_mode in [0o660, 0o644, 0o650] {
            let bad = FileStatFields {
                mode: bad_mode,
                ..base
            };
            let err = validate_trusted_file_fields(
                secret,
                &bad,
                1024,
                Some(998),
                "TRUSTED_FILE_REQUIRED",
            )
            .unwrap_err();
            assert_eq!(
                err.code(),
                "TRUSTED_FILE_REQUIRED",
                "mode {bad_mode:#o} must be rejected when gid != 0"
            );
        }

        // Root-owned gid == 0 with 0o644 continues to succeed with default allowed_gid == None.
        let root_public = FileStatFields {
            gid: 0,
            mode: 0o644,
            ..base
        };
        validate_trusted_file_fields(
            Path::new("/etc/xpanel/release-keys.json"),
            &root_public,
            1024,
            None,
            "TRUSTED_FILE_REQUIRED",
        )
        .expect("root:root 0o644 remains valid under default gid == 0 check");
    }
}
