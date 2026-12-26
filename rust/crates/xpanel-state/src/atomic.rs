//! Atomic file-system primitives for the desired-state tree (`paths::STATE_ROOT`).
//!
//! Every write goes to a sibling temporary file created exclusively (`O_CREAT | O_EXCL | O_NOFOLLOW`),
//! enforces the target mode, `fsync`s the file descriptor, runs an optional pre-commit hook (such
//! as fencing-token verification), atomically `rename`s over the target, and `fsync`s the parent
//! directory.

use nix::unistd::{Gid, Uid, chown, geteuid};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result, XpanelError, no_room};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const ISO_MS_FORMAT: &[time::format_description::FormatItem<'static>] = time::macros::format_description!(
    "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
);

/// Returns the current UTC timestamp in ISO-8601 millisecond precision (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn now_iso_utc() -> String {
    format_iso_utc(OffsetDateTime::now_utc())
}

/// Returns the Unix epoch formatted as `1970-01-01T00:00:00.000Z`.
pub fn epoch_iso_utc() -> String {
    format_iso_utc(OffsetDateTime::UNIX_EPOCH)
}

/// Formats a UTC `OffsetDateTime` with millisecond precision.
pub fn format_iso_utc(dt: OffsetDateTime) -> String {
    dt.to_offset(time::UtcOffset::UTC)
        .format(ISO_MS_FORMAT)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned())
}

/// How far a saved time may lie after the clock before it says the clock went back.
pub const CLOCK_SLACK: time::Duration = time::Duration::minutes(10);

/// The time a schedule or a pass saved about itself. One dated after `now` was saved while the
/// clock ran ahead and does not count, so nothing waits for that time to come again.
pub fn saved_time(raw: Option<&str>, now: OffsetDateTime) -> Option<OffsetDateTime> {
    raw.and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .filter(|t| *t <= now + CLOCK_SLACK)
}

/// Parses an ISO-8601 / RFC-3339 date or timestamp and returns canonical UTC `YYYY-MM-DDTHH:MM:SS.sssZ`.
pub fn parse_iso_utc(raw: &str, field: &str) -> Result<String> {
    if raw.len() == 10
        && raw.as_bytes().get(4) == Some(&b'-')
        && raw.as_bytes().get(7) == Some(&b'-')
    {
        let full = format!("{raw}T00:00:00.000Z");
        let parsed = OffsetDateTime::parse(&full, &Rfc3339).map_err(|_| {
            XpanelError::new(
                ErrorCode::Validation,
                format!("invalid {field}: must be an ISO 8601 date"),
            )
        })?;
        return Ok(format_iso_utc(parsed));
    }
    let parsed = OffsetDateTime::parse(raw, &Rfc3339).map_err(|_| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("invalid {field}: must be an ISO 8601 date"),
        )
    })?;
    Ok(format_iso_utc(parsed))
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Looks up `(uid, gid)` for a system user in `/etc/passwd`.
pub fn lookup_passwd_owner(name: &str) -> Option<(u32, u32)> {
    let text = fs::read_to_string("/etc/passwd").ok()?;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(':');
        let user = parts.next()?;
        let _pw = parts.next()?;
        let uid_str = parts.next()?;
        let gid_str = parts.next()?;
        if user != name {
            continue;
        }
        let uid = uid_str.parse::<u32>().ok()?;
        let gid = gid_str.parse::<u32>().ok()?;
        return Some((uid, gid));
    }
    None
}

/// Claims `xpanel` ownership when running as root (or applies `state_gid` if configured).
pub fn claim_state_ownership(target: &Path, state_gid: Option<u32>) -> Result<()> {
    let is_root = geteuid().is_root();
    let owner = if is_root {
        lookup_passwd_owner("xpanel")
    } else {
        None
    };

    let desired_uid = owner.map(|(u, _)| u);
    let desired_gid = state_gid.or_else(|| owner.map(|(_, g)| g));

    if desired_uid.is_none() && desired_gid.is_none() {
        return Ok(());
    }
    if !is_root && desired_gid.is_none() {
        return Ok(());
    }

    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to inspect {}: {e}", target.display()),
            ));
        }
    };

    let needs_uid = desired_uid.is_some_and(|u| meta.uid() != u);
    let needs_gid = desired_gid.is_some_and(|g| meta.gid() != g);
    if !needs_uid && !needs_gid {
        return Ok(());
    }

    let uid_arg = if needs_uid {
        desired_uid.map(Uid::from_raw)
    } else {
        None
    };
    let gid_arg = if needs_gid {
        desired_gid.map(Gid::from_raw)
    } else {
        None
    };

    chown(target, uid_arg, gid_arg).map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("failed to chown {}: {e}", target.display()),
        )
    })
}

/// Ensures every directory level up to `dir` exists (`0o750`) and inherits state ownership.
pub fn ensure_state_dir(dir: &Path, state_gid: Option<u32>) -> Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut cursor = dir.to_path_buf();
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        format!(
                            "state directory path {} is not a real directory",
                            cursor.display()
                        ),
                    ));
                }
                break;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                missing.push(cursor.clone());
                match cursor.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cursor = p.to_path_buf(),
                    _ => break,
                }
            }
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to stat directory {}: {e}", cursor.display()),
                ));
            }
        }
    }

    missing.reverse();
    for level in &missing {
        match fs::create_dir(level) {
            Ok(()) => {
                fs::set_permissions(level, fs::Permissions::from_mode(0o750)).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to chmod directory {}: {e}", level.display()),
                    )
                })?;
                claim_state_ownership(level, state_gid)?;
                if let Some(parent) = level.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fsync_dir(parent)?;
                }
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(level).map_err(|err| {
                    XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to inspect {}: {err}", level.display()),
                    )
                })?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(XpanelError::new(
                        ErrorCode::Conflict,
                        format!(
                            "state directory path {} is not a real directory",
                            level.display()
                        ),
                    ));
                }
            }
            Err(e) => {
                return Err(no_room(&e).unwrap_or_else(|| {
                    XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to create directory {}: {e}", level.display()),
                    )
                }));
            }
        }
    }

    Ok(())
}

/// Syncs a published directory entry via `fsync`.
pub fn fsync_dir(dir: &Path) -> Result<()> {
    let fh = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!(
                    "state directory durability open failed for {}: {e}",
                    dir.display()
                ),
            )
        })?;
    fh.sync_all().map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!(
                "state directory durability sync failed for {}: {e}",
                dir.display()
            ),
        )
    })
}

fn is_transient_io_error(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EPERM) | Some(libc::EACCES) | Some(libc::EBUSY)
    )
}

fn rename_with_retry(source: &Path, target: &Path) -> std::io::Result<()> {
    for attempt in 0..6u64 {
        match fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && is_transient_io_error(&e) => {
                thread::sleep(Duration::from_millis(5 * (attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn remove_owned_tmp(tmp_path: &Path, expected_dev: u64, expected_ino: u64) {
    if let Ok(meta) = fs::symlink_metadata(tmp_path)
        && meta.is_file()
        && !meta.file_type().is_symlink()
        && meta.dev() == expected_dev
        && meta.ino() == expected_ino
    {
        let _ = fs::remove_file(tmp_path);
    }
}

/// Atomically writes `bytes` to `file_path` via sibling temp file + `fsync` + `rename` + `fsync_dir`.
pub fn atomic_write_bytes(
    file_path: &Path,
    bytes: &[u8],
    mode: u32,
    state_gid: Option<u32>,
    before_commit: Option<&mut dyn FnMut() -> Result<()>>,
) -> Result<()> {
    let dir = file_path.parent().ok_or_else(|| {
        XpanelError::new(
            ErrorCode::Validation,
            format!(
                "target path {} has no parent directory",
                file_path.display()
            ),
        )
    })?;
    if file_path.file_name().and_then(|s| s.to_str()).is_none() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("target path {} has invalid file name", file_path.display()),
        ));
    }

    ensure_state_dir(dir, state_gid)?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    // Without the file's own name, which may be as long as a name can be.
    let tmp_name = format!(".{}-{seq}.tmp", std::process::id());
    let tmp_path = dir.join(tmp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(mode)
        .open(&tmp_path)
        .map_err(|e| {
            no_room(&e).unwrap_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to create temp file {}: {e}", tmp_path.display()),
                )
            })
        })?;

    let meta = file.metadata().map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("failed to stat temp file {}: {e}", tmp_path.display()),
        )
    })?;
    let dev = meta.dev();
    let ino = meta.ino();

    let write_res = (|| -> Result<()> {
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|e| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to chmod temp file {}: {e}", tmp_path.display()),
                )
            })?;
        file.write_all(bytes).map_err(|e| {
            no_room(&e).unwrap_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to write temp file {}: {e}", tmp_path.display()),
                )
            })
        })?;
        file.sync_all().map_err(|e| {
            no_room(&e).unwrap_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to fsync temp file {}: {e}", tmp_path.display()),
                )
            })
        })?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = write_res {
        remove_owned_tmp(&tmp_path, dev, ino);
        return Err(err);
    }

    let commit_res = (|| -> Result<()> {
        if let Some(hook) = before_commit {
            hook()?;
        }
        claim_state_ownership(&tmp_path, state_gid)?;
        rename_with_retry(&tmp_path, file_path).map_err(|e| {
            no_room(&e).unwrap_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!(
                        "failed to rename {} -> {}: {e}",
                        tmp_path.display(),
                        file_path.display()
                    ),
                )
            })
        })?;
        Ok(())
    })();

    if let Err(err) = commit_res {
        remove_owned_tmp(&tmp_path, dev, ino);
        return Err(err);
    }

    claim_state_ownership(file_path, state_gid)?;
    fsync_dir(dir)?;
    Ok(())
}

/// Serializes `value` as pretty 2-space JSON with trailing newline and writes atomically.
pub fn atomic_write_json<T: Serialize + ?Sized>(
    file_path: &Path,
    value: &T,
    mode: u32,
    state_gid: Option<u32>,
) -> Result<()> {
    let mut payload = serde_json::to_string_pretty(value).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!(
                "failed to serialize state JSON for {}: {e}",
                file_path.display()
            ),
        )
    })?;
    payload.push('\n');
    atomic_write_bytes(file_path, payload.as_bytes(), mode, state_gid, None)
}

/// Serializes `value` as pretty 2-space JSON with trailing newline, invokes `before_commit` after
/// temp file `fsync` and immediately before atomic `rename`.
pub fn atomic_write_json_checked<T: Serialize + ?Sized, F>(
    file_path: &Path,
    value: &T,
    mode: u32,
    state_gid: Option<u32>,
    mut before_commit: F,
) -> Result<()>
where
    F: FnMut() -> Result<()>,
{
    let mut payload = serde_json::to_string_pretty(value).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!(
                "failed to serialize state JSON for {}: {e}",
                file_path.display()
            ),
        )
    })?;
    payload.push('\n');
    atomic_write_bytes(
        file_path,
        payload.as_bytes(),
        mode,
        state_gid,
        Some(&mut before_commit),
    )
}

/// Reads raw UTF-8 text from `file_path`, returning `Ok(None)` when absent.
pub fn read_text_if_exists(file_path: &Path) -> Result<Option<String>> {
    for attempt in 0..5u64 {
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(file_path)
        {
            Ok(mut fh) => {
                let mut raw = String::new();
                fh.read_to_string(&mut raw).map_err(|e| {
                    XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to read {}: {e}", file_path.display()),
                    )
                })?;
                return Ok(Some(raw));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) if attempt < 4 && is_transient_io_error(&e) => {
                thread::sleep(Duration::from_millis(4 * (attempt + 1)));
            }
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to open {}: {e}", file_path.display()),
                ));
            }
        }
    }
    unreachable!()
}

/// Reads and parses a JSON file, returning `Ok(None)` when absent.
pub fn read_json_if_exists<T: DeserializeOwned>(file_path: &Path) -> Result<Option<T>> {
    let Some(raw) = read_text_if_exists(file_path)? else {
        return Ok(None);
    };
    serde_json::from_str::<T>(&raw).map(Some).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("corrupt state file {}: {e}", file_path.display()),
        )
    })
}

/// Reads a JSON file into a dynamic `serde_json::Value`, returning `Ok(None)` when absent.
pub fn read_json_value_if_exists(file_path: &Path) -> Result<Option<serde_json::Value>> {
    read_json_if_exists::<serde_json::Value>(file_path)
}

/// Removes a file or directory recursively and `fsync`s the parent directory.
pub fn atomic_remove(target_path: &Path) -> Result<bool> {
    atomic_remove_checked(target_path, || Ok(()))
}

/// Removes a file or directory recursively after running `before_commit`, then `fsync`s the parent directory.
pub fn atomic_remove_checked<F>(target_path: &Path, mut before_commit: F) -> Result<bool>
where
    F: FnMut() -> Result<()>,
{
    let meta = match fs::symlink_metadata(target_path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to inspect {}: {e}", target_path.display()),
            ));
        }
    };
    before_commit()?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(target_path).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to remove directory {}: {e}", target_path.display()),
            )
        })?;
    } else {
        fs::remove_file(target_path).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to remove file {}: {e}", target_path.display()),
            )
        })?;
    }
    if let Some(parent) = target_path.parent()
        && parent.exists()
    {
        fsync_dir(parent)?;
    }
    Ok(true)
}

/// Lists non-hidden `.json` files in `dir` in deterministic lexical order (`[]` if missing).
pub fn list_json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to list directory {}: {e}", dir.display()),
            ));
        }
    };
    let mut files = Vec::new();
    for item in entries {
        let entry = item.map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed reading directory entry in {}: {e}", dir.display()),
            )
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with('.') && name_str.ends_with(".json") {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Lists non-hidden subdirectories in `dir` in deterministic lexical order (`[]` if missing).
pub fn list_subdirs(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to list directory {}: {e}", dir.display()),
            ));
        }
    };
    let mut dirs = Vec::new();
    for item in entries {
        let entry = item.map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed reading directory entry in {}: {e}", dir.display()),
            )
        })?;
        let ft = entry.file_type().map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to stat entry in {}: {e}", dir.display()),
            )
        })?;
        let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if ft.is_dir() && !ft.is_symlink() && !name_str.starts_with('.') {
            dirs.push(name_str);
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// Resolves a relative path inside `root` without allowing traversal (`..`, absolute, NUL, or symlinks).
pub fn confined_state_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    if rel_path.is_empty()
        || rel_path.len() > 4096
        || rel_path.starts_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('\0')
        || rel_path.contains(':')
        || rel_path.contains('~')
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "invalid state relative path",
        ));
    }

    let candidate = Path::new(rel_path);
    let mut parts: Vec<String> = Vec::new();
    for comp in candidate.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    XpanelError::new(ErrorCode::Validation, "non-UTF-8 state path segment")
                })?;
                if s.is_empty()
                    || s == "."
                    || s == ".."
                    || s.starts_with('.')
                    || s.ends_with(' ')
                    || s.ends_with('.')
                {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "protected or noncanonical state path",
                    ));
                }
                parts.push(s.to_owned());
            }
            _ => {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "state relative path must only contain normal segments",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "state relative path must not be empty",
        ));
    }

    let mut cur = root.to_path_buf();
    for (idx, part) in parts.iter().enumerate() {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || (idx + 1 < parts.len() && !meta.is_dir()) {
                    return Err(XpanelError::new(
                        ErrorCode::Validation,
                        "state path crosses a symbolic link or non-directory",
                    ));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to inspect {}: {e}", cur.display()),
                ));
            }
        }
    }

    Ok(cur)
}
