use crate::client::Db;
use crate::errors::{
    SqliteResultExt, fail_conflict, fail_precondition, fail_service_unavailable, fail_validation,
};
use crate::repos::util::clamp_limit;
use crate::validation::{
    assert_id_or_null, assert_ip, assert_iso_date, canonicalize_json, clean_string, format_iso_ms,
    now_iso, parse_iso_ms, redact_inline_secrets, redact_secrets, sha256_hex,
    validate_non_empty_path,
};
use crate::{
    AuditChainVerificationResult, AuditFileRecord, AuditRepository, AuditRotationResult,
    NewAuditEntry,
};
use regex::Regex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use xpanel_core::{AuditOutcome, GENESIS_AUDIT_HASH, Result};

const MAX_DETAIL_BYTES: usize = 64 * 1024;
const ACTOR_MAX: usize = 128;
const TARGET_MAX: usize = 480;
const AUDIT_MUTEX_TIMEOUT_MS: u64 = 15_000;
const AUDIT_MUTEX_RETRY_MS: u64 = 5;

static ACTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_.:-]{0,127}$").unwrap());
static SHA256_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static AUDIT_PROCESS_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableAuditEntry {
    pub id: String,
    pub at: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    pub action: String,
    pub target: String,
    pub detail: BTreeMap<String, serde_json::Value>,
    pub outcome: AuditOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_uid: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditWriteOptions {
    pub audit_log_file_path: Option<PathBuf>,
    pub require_durable_file: bool,
    pub fail_closed: bool,
    pub allow_spool_on_index_failure: bool,
}

impl AuditWriteOptions {
    pub fn with_file(path: impl Into<PathBuf>) -> Self {
        Self {
            audit_log_file_path: Some(path.into()),
            require_durable_file: false,
            fail_closed: true,
            allow_spool_on_index_failure: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainAnchor {
    pub schema_version: u32,
    pub rotated_at: String,
    pub archive_path: String,
    pub last_seq: u64,
    pub last_entry_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditChainStatus {
    Verified,
    Broken,
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainSummary {
    pub status: AuditChainStatus,
    pub entries_verified: u64,
    pub total_entries: u64,
    pub last_seq: Option<u64>,
    pub broken_at_seq: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub limit: Option<usize>,
    pub before_id: Option<i64>,
    pub actor: Option<String>,
    pub target: Option<String>,
    pub action: Option<String>,
    pub outcome: Option<AuditOutcome>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub mentions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneOperationalResult {
    pub metrics_deleted: usize,
    pub login_attempts_deleted: usize,
    pub jobs_deleted: usize,
    pub audit_deleted: usize,
}

pub fn strip_internal_audit_meta(
    detail: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    let mut copy = detail.clone();
    copy.remove("_auditEventUid");
    copy.remove("_auditEntryHash");
    copy.remove("_auditPrevHash");
    copy.remove("_auditSeq");
    copy.remove("_dbEntryHash");
    copy.remove("_dbPrevHash");
    copy.remove("_dbSeq");
    copy
}

#[allow(clippy::too_many_arguments)]
pub fn compute_audit_entry_hash(
    seq: u64,
    event_uid: &str,
    at: &str,
    actor: &str,
    principal_id: Option<&str>,
    ip: Option<&str>,
    action: &str,
    target: &str,
    detail: &BTreeMap<String, serde_json::Value>,
    outcome: AuditOutcome,
    prev_hash: &str,
) -> String {
    let clean_detail = strip_internal_audit_meta(detail);
    let detail_obj: serde_json::Map<String, serde_json::Value> = clean_detail
        .into_iter()
        .map(|(k, v)| (k, canonicalize_json(&v)))
        .collect();

    let mut payload = serde_json::Map::new();
    payload.insert(
        "action".to_string(),
        serde_json::Value::String(action.to_string()),
    );
    payload.insert(
        "actor".to_string(),
        serde_json::Value::String(actor.to_string()),
    );
    payload.insert("at".to_string(), serde_json::Value::String(at.to_string()));
    payload.insert("detail".to_string(), serde_json::Value::Object(detail_obj));
    payload.insert(
        "eventUid".to_string(),
        serde_json::Value::String(event_uid.to_string()),
    );
    payload.insert(
        "ip".to_string(),
        ip.map(|s| serde_json::Value::String(s.to_string()))
            .unwrap_or(serde_json::Value::Null),
    );
    payload.insert(
        "outcome".to_string(),
        serde_json::to_value(outcome).unwrap_or(serde_json::Value::String("ok".to_string())),
    );
    payload.insert(
        "prevHash".to_string(),
        serde_json::Value::String(prev_hash.to_string()),
    );
    payload.insert(
        "principalId".to_string(),
        principal_id
            .map(|s| serde_json::Value::String(s.to_string()))
            .unwrap_or(serde_json::Value::Null),
    );
    payload.insert("seq".to_string(), serde_json::json!(seq));
    payload.insert(
        "target".to_string(),
        serde_json::Value::String(target.to_string()),
    );

    let json = serde_json::to_string(&serde_json::Value::Object(payload)).unwrap_or_default();
    sha256_hex(json.as_bytes())
}

fn anchor_path_for(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.anchor.json", path.display()))
}

fn quarantine_path_for(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.quarantine", path.display()))
}

fn assert_regular_audit_file(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() || meta.file_type().is_symlink() || meta.nlink() != 1 {
                return Err(fail_precondition(
                    "audit files must be regular files without link aliases",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(fail_precondition(format!("cannot stat audit file: {e}"))),
    }
}

struct InitDirCleanup(Option<PathBuf>);

impl Drop for InitDirCleanup {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

struct AuditFileGuard {
    flock_file: Option<File>,
    flock_path: PathBuf,
    flock_dev: u64,
    flock_ino: u64,
    sqlite_conn: Option<Connection>,
    sqlite_path: PathBuf,
    sqlite_dev: u64,
    sqlite_ino: u64,
    sqlite_held: bool,
    parent_gid: u32,
}

impl AuditFileGuard {
    fn open_regular_flock_file(flock_path: &Path) -> Result<(File, u64, u64)> {
        for attempt in 0..2 {
            let file = match std::fs::symlink_metadata(flock_path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
                        return Err(fail_conflict(
                            "audit flock mutex has unsafe type or link count",
                        ));
                    }
                    OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(flock_path)
                        .map_err(|e| {
                            fail_service_unavailable(format!(
                                "failed to open audit flock mutex {}: {e}",
                                flock_path.display()
                            ))
                        })?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create_new(true)
                        .mode(0o660)
                        .open(flock_path)
                    {
                        Ok(created) => created,
                        Err(err)
                            if err.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 =>
                        {
                            continue;
                        }
                        Err(err) => {
                            return Err(fail_service_unavailable(format!(
                                "failed to create audit flock mutex {}: {err}",
                                flock_path.display()
                            )));
                        }
                    }
                }
                Err(e) => {
                    return Err(fail_service_unavailable(format!(
                        "failed to inspect audit flock mutex {}: {e}",
                        flock_path.display()
                    )));
                }
            };

            let lstat = std::fs::symlink_metadata(flock_path).map_err(|e| {
                fail_conflict(format!(
                    "audit flock mutex {} disappeared during open: {e}",
                    flock_path.display()
                ))
            })?;
            let fstat = file.metadata().map_err(|e| {
                fail_service_unavailable(format!("failed to stat audit flock mutex: {e}"))
            })?;
            if lstat.file_type().is_symlink()
                || !lstat.is_file()
                || lstat.nlink() != 1
                || lstat.dev() != fstat.dev()
                || lstat.ino() != fstat.ino()
            {
                return Err(fail_conflict(
                    "audit flock mutex inode changed or has link aliases",
                ));
            }
            return Ok((file, fstat.dev(), fstat.ino()));
        }

        Err(fail_conflict(
            "audit flock mutex raced during creation; stopped-writer inspection required",
        ))
    }

    fn assert_sqlite_mutex_inode(
        sqlite_path: &Path,
        expected_dev: u64,
        expected_ino: u64,
        parent_gid: u32,
    ) -> Result<()> {
        let current = std::fs::symlink_metadata(sqlite_path).map_err(|e| {
            fail_conflict(format!(
                "state writer mutex {} disappeared or became unreadable: {e}",
                sqlite_path.display()
            ))
        })?;
        if !current.is_file()
            || current.file_type().is_symlink()
            || current.nlink() != 1
            || current.dev() != expected_dev
            || current.ino() != expected_ino
            || (current.mode() & 0o777) != 0o660
            || current.gid() != parent_gid
        {
            return Err(fail_conflict(
                "state writer mutex inode changed; stopped-writer inspection is required",
            ));
        }
        Ok(())
    }

    fn open_sqlite_mutex(
        sqlite_path: &Path,
        parent_gid: u32,
        start: std::time::Instant,
        timeout: std::time::Duration,
        retry: std::time::Duration,
    ) -> Result<(Connection, u64, u64)> {
        let init_dir = PathBuf::from(format!("{}-init", sqlite_path.display()));
        loop {
            match std::fs::symlink_metadata(sqlite_path) {
                Ok(info) => {
                    let init_exists = match std::fs::symlink_metadata(&init_dir) {
                        Ok(_) => true,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                        Err(e) => {
                            return Err(fail_service_unavailable(format!(
                                "cannot inspect audit mutex init dir: {e}"
                            )));
                        }
                    };
                    if !init_exists {
                        if !info.is_file()
                            || info.file_type().is_symlink()
                            || info.nlink() != 1
                            || (info.mode() & 0o777) != 0o660
                            || info.gid() != parent_gid
                        {
                            return Err(fail_validation(
                                "state writer mutex has unsafe type, links, mode or group",
                            ));
                        }
                        let conn = Connection::open_with_flags(
                            sqlite_path,
                            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                        )
                        .map_db()?;
                        let after = std::fs::symlink_metadata(sqlite_path).map_err(|e| {
                            fail_conflict(format!("state writer mutex disappeared: {e}"))
                        })?;
                        if after.dev() != info.dev() || after.ino() != info.ino() {
                            return Err(fail_conflict(
                                "state writer mutex inode changed during open",
                            ));
                        }
                        return Ok((conn, info.dev(), info.ino()));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let owns_init = match DirBuilder::new().mode(0o700).create(&init_dir) {
                        Ok(()) => true,
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
                        Err(err) => {
                            return Err(fail_service_unavailable(format!(
                                "cannot create audit mutex init dir: {err}"
                            )));
                        }
                    };
                    if owns_init {
                        let _cleanup = InitDirCleanup(Some(init_dir.clone()));
                        match std::fs::symlink_metadata(sqlite_path) {
                            Ok(appeared) => {
                                if !appeared.is_file()
                                    || appeared.file_type().is_symlink()
                                    || appeared.nlink() != 1
                                    || (appeared.mode() & 0o777) != 0o660
                                    || appeared.gid() != parent_gid
                                {
                                    return Err(fail_validation(
                                        "state writer mutex has unsafe type, links, mode or group",
                                    ));
                                }
                                let conn = Connection::open_with_flags(
                                    sqlite_path,
                                    OpenFlags::SQLITE_OPEN_READ_WRITE
                                        | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                                )
                                .map_db()?;
                                return Ok((conn, appeared.dev(), appeared.ino()));
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                let conn = Connection::open_with_flags(
                                    sqlite_path,
                                    OpenFlags::SQLITE_OPEN_READ_WRITE
                                        | OpenFlags::SQLITE_OPEN_CREATE
                                        | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                                )
                                .map_db()?;
                                let created =
                                    std::fs::symlink_metadata(sqlite_path).map_err(|e| {
                                        fail_validation(format!(
                                            "new state writer mutex inode is invalid: {e}"
                                        ))
                                    })?;
                                if !created.is_file()
                                    || created.file_type().is_symlink()
                                    || created.nlink() != 1
                                {
                                    return Err(fail_validation(
                                        "new state writer mutex inode is invalid",
                                    ));
                                }
                                if created.gid() != parent_gid {
                                    chown(sqlite_path, None, Some(parent_gid)).map_err(|e| {
                                        fail_service_unavailable(format!(
                                            "failed to set audit mutex gid: {e}"
                                        ))
                                    })?;
                                }
                                std::fs::set_permissions(
                                    sqlite_path,
                                    Permissions::from_mode(0o660),
                                )
                                .map_err(|e| {
                                    fail_service_unavailable(format!(
                                        "failed to chmod audit mutex: {e}"
                                    ))
                                })?;
                                let verified =
                                    std::fs::symlink_metadata(sqlite_path).map_err(|e| {
                                        fail_validation(format!(
                                            "new state writer mutex vanished: {e}"
                                        ))
                                    })?;
                                if !verified.is_file()
                                    || verified.file_type().is_symlink()
                                    || verified.nlink() != 1
                                    || (verified.mode() & 0o777) != 0o660
                                    || verified.gid() != parent_gid
                                {
                                    return Err(fail_validation(
                                        "state writer mutex has unsafe type, links, mode or group",
                                    ));
                                }
                                return Ok((conn, verified.dev(), verified.ino()));
                            }
                            Err(err) => {
                                return Err(fail_service_unavailable(format!(
                                    "cannot inspect audit writer mutex: {err}"
                                )));
                            }
                        }
                    }
                }
                Err(e) => {
                    return Err(fail_service_unavailable(format!(
                        "cannot inspect audit writer mutex: {e}"
                    )));
                }
            }

            if start.elapsed() >= timeout {
                return Err(fail_conflict(
                    "state writer mutex initialization requires stopped-writer inspection",
                ));
            }
            std::thread::sleep(retry);
        }
    }

    fn acquire(canon_parent: &Path, name_str: &str) -> Result<Self> {
        let name_hash = sha256_hex(name_str.as_bytes());
        let flock_path = canon_parent.join(format!(".audit-{name_hash}.lock"));
        let sqlite_path = canon_parent.join(format!(".audit-{name_hash}.mutex.sqlite"));
        let parent_meta = std::fs::symlink_metadata(canon_parent).map_err(|e| {
            fail_precondition(format!("cannot stat canonical audit directory: {e}"))
        })?;
        let parent_gid = parent_meta.gid();

        let timeout = std::time::Duration::from_millis(AUDIT_MUTEX_TIMEOUT_MS);
        let retry = std::time::Duration::from_millis(AUDIT_MUTEX_RETRY_MS);
        let start = std::time::Instant::now();

        let (flock_file, flock_dev, flock_ino) = Self::open_regular_flock_file(&flock_path)?;
        loop {
            match flock_file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed() >= timeout {
                        return Err(fail_conflict(
                            "timed out waiting for audit file OS flock mutex",
                        ));
                    }
                    std::thread::sleep(retry);
                }
                Err(TryLockError::Error(e)) => {
                    return Err(fail_service_unavailable(format!(
                        "audit file flock failed on {}: {e}",
                        flock_path.display()
                    )));
                }
            }
        }

        let mut guard = Self {
            flock_file: Some(flock_file),
            flock_path,
            flock_dev,
            flock_ino,
            sqlite_conn: None,
            sqlite_path: sqlite_path.clone(),
            sqlite_dev: 0,
            sqlite_ino: 0,
            sqlite_held: false,
            parent_gid,
        };
        guard.assert_flock_stable()?;

        let (conn, sqlite_dev, sqlite_ino) =
            Self::open_sqlite_mutex(&sqlite_path, parent_gid, start, timeout, retry)?;
        guard.sqlite_dev = sqlite_dev;
        guard.sqlite_ino = sqlite_ino;
        conn.execute_batch("PRAGMA busy_timeout = 0;").map_db()?;

        loop {
            Self::assert_sqlite_mutex_inode(&sqlite_path, sqlite_dev, sqlite_ino, parent_gid)?;
            match conn.execute_batch("BEGIN IMMEDIATE;") {
                Ok(()) => {
                    guard.sqlite_held = true;
                    break;
                }
                Err(rusqlite::Error::SqliteFailure(ffi_err, _))
                    if ffi_err.code == rusqlite::ErrorCode::DatabaseBusy
                        || ffi_err.code == rusqlite::ErrorCode::DatabaseLocked =>
                {
                    if start.elapsed() >= timeout {
                        return Err(fail_conflict(
                            "timed out waiting for the state writer OS mutex",
                        ));
                    }
                    std::thread::sleep(retry);
                }
                Err(err) => return Err(err).map_db(),
            }
        }
        guard.sqlite_conn = Some(conn);
        guard.assert_stable()?;
        Ok(guard)
    }

    fn assert_flock_stable(&self) -> Result<()> {
        let meta = std::fs::symlink_metadata(&self.flock_path).map_err(|e| {
            fail_conflict(format!(
                "audit flock mutex {} disappeared or became unreadable: {e}",
                self.flock_path.display()
            ))
        })?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.dev() != self.flock_dev
            || meta.ino() != self.flock_ino
        {
            return Err(fail_conflict(
                "audit flock mutex inode changed; stopped-writer inspection is required",
            ));
        }
        Ok(())
    }

    fn assert_stable(&self) -> Result<()> {
        self.assert_flock_stable()?;
        Self::assert_sqlite_mutex_inode(
            &self.sqlite_path,
            self.sqlite_dev,
            self.sqlite_ino,
            self.parent_gid,
        )?;
        Ok(())
    }

    fn unlock_inner(&mut self) -> Result<()> {
        if let Some(conn) = self.sqlite_conn.take() {
            if self.sqlite_held {
                let _ = conn.execute_batch("ROLLBACK;");
                self.sqlite_held = false;
            }
            drop(conn);
        }
        if let Some(file) = self.flock_file.take() {
            file.unlock().map_err(|e| {
                fail_service_unavailable(format!(
                    "failed to unlock audit flock mutex {}: {e}",
                    self.flock_path.display()
                ))
            })?;
        }
        Ok(())
    }

    fn release(mut self) -> Result<()> {
        let stability = self.assert_stable();
        let unlock_res = self.unlock_inner();
        stability?;
        unlock_res
    }
}

impl Drop for AuditFileGuard {
    fn drop(&mut self) {
        let _ = self.unlock_inner();
    }
}

fn acquire_process_lock_arc(canonical: &Path) -> Result<Arc<Mutex<()>>> {
    let mut map = AUDIT_PROCESS_LOCKS
        .lock()
        .map_err(|_| fail_precondition("audit process lock map poisoned"))?;
    Ok(map
        .entry(canonical.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone())
}

fn with_audit_file_guard<T, F>(path: &Path, operation: F) -> Result<T>
where
    F: FnOnce(&Path) -> Result<T>,
{
    let raw = path
        .to_str()
        .ok_or_else(|| fail_validation("audit file path must be valid UTF-8"))?;
    validate_non_empty_path(raw, "auditLogFilePath")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| fail_validation("audit file path missing file name"))?;
    let name_str = name
        .to_str()
        .ok_or_else(|| fail_validation("audit file name must be valid UTF-8"))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| fail_service_unavailable(format!("failed to create audit dir: {e}")))?;
    let canon_parent = std::fs::canonicalize(parent)
        .map_err(|e| fail_precondition(format!("cannot canonicalize audit dir: {e}")))?;
    let canonical = canon_parent.join(name);

    let process_lock = acquire_process_lock_arc(&canonical)?;
    let _process_guard = process_lock
        .lock()
        .map_err(|_| fail_precondition("audit file mutex poisoned"))?;
    let guard = AuditFileGuard::acquire(&canon_parent, name_str)?;

    assert_regular_audit_file(&canonical)?;
    assert_regular_audit_file(&anchor_path_for(&canonical))?;
    assert_regular_audit_file(&quarantine_path_for(&canonical))?;

    let result = operation(&canonical)?;
    guard.release()?;
    Ok(result)
}

fn read_anchor_if_exists(audit_log_path: &Path) -> Result<Option<AuditChainAnchor>> {
    let anchor_path = anchor_path_for(audit_log_path);
    match std::fs::read_to_string(&anchor_path) {
        Ok(raw) => {
            let parsed: AuditChainAnchor = serde_json::from_str(&raw)
                .map_err(|_| fail_precondition("audit anchor file is malformed JSON"))?;
            if SHA256_RE.is_match(&parsed.last_entry_hash) {
                Ok(Some(parsed))
            } else {
                Ok(None)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fail_service_unavailable(format!(
            "cannot read audit anchor: {e}"
        ))),
    }
}

fn read_last_chain_tip(audit_log_path: &Path) -> Result<(u64, String)> {
    let content = match std::fs::read_to_string(audit_log_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(fail_service_unavailable(format!(
                "cannot read audit log: {e}"
            )));
        }
    };
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        if let Some(anchor) = read_anchor_if_exists(audit_log_path)? {
            return Ok((anchor.last_seq, anchor.last_entry_hash));
        }
        return Ok((0, GENESIS_AUDIT_HASH.to_string()));
    }
    let last_line = lines[lines.len() - 1];
    let parsed: serde_json::Value = serde_json::from_str(last_line).map_err(|_| {
        fail_precondition(
            "audit log contains a corrupt or truncated tail line; run verifyAuditChain to recover",
        )
    })?;
    let seq = parsed.get("seq").and_then(|v| v.as_u64());
    let entry_hash = parsed.get("entryHash").and_then(|v| v.as_str());
    match (seq, entry_hash) {
        (Some(s), Some(h)) if SHA256_RE.is_match(h) => Ok((s, h.to_string())),
        _ => Err(fail_precondition(
            "audit log tail entry is missing hash-chain metadata",
        )),
    }
}

fn fsync_write_line(file_path: &Path, line: &str) -> Result<()> {
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| fail_service_unavailable(format!("durable audit mkdir failed: {e}")))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(file_path)
        .map_err(|e| fail_service_unavailable(format!("durable audit open failed: {e}")))?;
    file.write_all(line.as_bytes())
        .map_err(|e| fail_service_unavailable(format!("durable audit write failed: {e}")))?;
    file.sync_all()
        .map_err(|e| fail_service_unavailable(format!("durable audit fsync failed: {e}")))?;
    Ok(())
}

fn fsync_write_full_file(file_path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| fail_service_unavailable(format!("durable audit mkdir failed: {e}")))?;
    }
    let tmp_path = PathBuf::from(format!("{}.{}.tmp", file_path.display(), Uuid::new_v4()));
    {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| {
                fail_service_unavailable(format!("durable audit temp open failed: {e}"))
            })?;
        file.write_all(content.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            fail_service_unavailable(format!("durable audit temp write failed: {e}"))
        })?;
        file.sync_all().map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            fail_service_unavailable(format!("durable audit temp fsync failed: {e}"))
        })?;
    }
    std::fs::rename(&tmp_path, file_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        fail_service_unavailable(format!("durable audit rename failed: {e}"))
    })?;
    Ok(())
}

fn parse_outcome_str(s: &str) -> Result<AuditOutcome> {
    match s {
        "ok" => Ok(AuditOutcome::Ok),
        "denied" => Ok(AuditOutcome::Denied),
        "failed" => Ok(AuditOutcome::Failed),
        _ => Err(fail_validation("audit outcome must be ok|denied|failed")),
    }
}

fn outcome_as_str(o: AuditOutcome) -> &'static str {
    match o {
        AuditOutcome::Ok => "ok",
        AuditOutcome::Denied => "denied",
        AuditOutcome::Failed => "failed",
    }
}

fn row_to_durable_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<DurableAuditEntry> {
    let id: i64 = row.get(0)?;
    let at: String = row.get(1)?;
    let actor: String = row.get(2)?;
    let principal_id: Option<String> = row.get(3)?;
    let ip: Option<String> = row.get(4)?;
    let action: String = row.get(5)?;
    let target: String = row.get(6)?;
    let detail_str: String = row.get(7)?;
    let outcome_str: String = row.get(8)?;

    let parsed: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&detail_str).unwrap_or_default();
    let seq = parsed
        .get("_auditSeq")
        .and_then(|v| v.as_u64())
        .or_else(|| parsed.get("_dbSeq").and_then(|v| v.as_u64()));
    let prev_hash = parsed
        .get("_auditPrevHash")
        .and_then(|v| v.as_str())
        .or_else(|| parsed.get("_dbPrevHash").and_then(|v| v.as_str()))
        .map(str::to_string);
    let entry_hash = parsed
        .get("_auditEntryHash")
        .and_then(|v| v.as_str())
        .or_else(|| parsed.get("_dbEntryHash").and_then(|v| v.as_str()))
        .map(str::to_string);
    let event_uid = parsed
        .get("_auditEventUid")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let outcome = match outcome_str.as_str() {
        "denied" => AuditOutcome::Denied,
        "failed" => AuditOutcome::Failed,
        _ => AuditOutcome::Ok,
    };

    Ok(DurableAuditEntry {
        id: id.to_string(),
        at,
        actor,
        principal_id,
        ip,
        action,
        target,
        detail: strip_internal_audit_meta(&parsed),
        outcome,
        seq,
        prev_hash,
        entry_hash,
        event_uid,
    })
}

type PreparedAuditFields = (
    String,
    String,
    Option<String>,
    Option<String>,
    BTreeMap<String, serde_json::Value>,
    String,
    String,
);

fn prepare_audit_fields(e: &NewAuditEntry) -> Result<PreparedAuditFields> {
    if !ACTION_RE.is_match(&e.action) {
        return Err(fail_validation(
            "audit action must look like account.create",
        ));
    }
    if e.actor.is_empty() {
        return Err(fail_validation("audit actor is required"));
    }
    let detail = strip_internal_audit_meta(&redact_secrets(&e.detail));
    let actor = clean_string(&redact_inline_secrets(&e.actor), ACTOR_MAX);
    let target_prefix: String = e.target.chars().take(TARGET_MAX * 4).collect();
    let target = clean_string(&redact_inline_secrets(&target_prefix), TARGET_MAX);
    let principal_id = assert_id_or_null(e.principal_id.as_deref(), "principalId")?;
    let ip = match e.ip.as_deref() {
        None => None,
        Some(raw) => Some(assert_ip(raw, "ip")?),
    };
    let at = now_iso();
    let event_uid = Uuid::new_v4().to_string();
    Ok((actor, target, principal_id, ip, detail, at, event_uid))
}

/// Inserts a hash-chained audit entry inside an existing SQLite transaction (DB chain mode).
pub fn append_audit_tx(conn: &Connection, entry: &NewAuditEntry) -> Result<DurableAuditEntry> {
    let (actor, target, principal_id, ip, detail, at, event_uid) = prepare_audit_fields(entry)?;

    let tip: Option<(Option<i64>, Option<String>)> = conn
        .query_row(
            "SELECT json_extract(detail, '$._dbSeq') AS seq, json_extract(detail, '$._dbEntryHash') AS hash
             FROM audit_log
             WHERE json_extract(detail, '$._dbSeq') IS NOT NULL
             ORDER BY id DESC
             LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_db()?;

    let prev_seq = tip
        .as_ref()
        .and_then(|(s, _)| *s)
        .filter(|&s| s >= 0)
        .unwrap_or(0) as u64;
    let db_seq = prev_seq + 1;
    let db_prev_hash = tip
        .and_then(|(_, h)| h)
        .filter(|h| SHA256_RE.is_match(h))
        .unwrap_or_else(|| GENESIS_AUDIT_HASH.to_string());

    let db_entry_hash = compute_audit_entry_hash(
        db_seq,
        &event_uid,
        &at,
        &actor,
        principal_id.as_deref(),
        ip.as_deref(),
        &entry.action,
        &target,
        &detail,
        entry.outcome,
        &db_prev_hash,
    );

    let mut chained_detail = detail;
    chained_detail.insert(
        "_auditEventUid".to_string(),
        serde_json::Value::String(event_uid),
    );
    chained_detail.insert("_dbSeq".to_string(), serde_json::json!(db_seq));
    chained_detail.insert(
        "_dbPrevHash".to_string(),
        serde_json::Value::String(db_prev_hash),
    );
    chained_detail.insert(
        "_dbEntryHash".to_string(),
        serde_json::Value::String(db_entry_hash),
    );

    let detail_json = serde_json::to_string(&chained_detail)
        .map_err(|err| fail_validation(format!("cannot serialize audit detail: {err}")))?;
    if detail_json.len() > MAX_DETAIL_BYTES {
        return Err(fail_validation("audit detail too large"));
    }

    conn.query_row(
        "INSERT INTO audit_log (at, actor, principal_id, ip, action, target, detail, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         RETURNING id, at, actor, principal_id, ip, action, target, detail, outcome",
        params![
            at,
            actor,
            principal_id,
            ip,
            entry.action,
            target,
            detail_json,
            outcome_as_str(entry.outcome),
        ],
        row_to_durable_entry,
    )
    .map_db()
}

pub fn append_audit(
    db: &Db,
    entry: &NewAuditEntry,
    opts: &AuditWriteOptions,
) -> Result<DurableAuditEntry> {
    if opts.require_durable_file && opts.audit_log_file_path.is_none() {
        return Err(fail_precondition(
            "durable audit log file path is required for this operation",
        ));
    }

    let Some(raw_path) = opts.audit_log_file_path.as_deref() else {
        return db.transaction(|tx| append_audit_tx(tx, entry));
    };

    let (actor, target, principal_id, ip, detail, at, event_uid) = prepare_audit_fields(entry)?;
    with_audit_file_guard(raw_path, |canonical| {
        let file_result: Result<(u64, String, String)> = (|| {
            let (tip_seq, tip_hash) = read_last_chain_tip(canonical)?;
            let seq = tip_seq + 1;
            let prev_hash = tip_hash;
            let entry_hash = compute_audit_entry_hash(
                seq,
                &event_uid,
                &at,
                &actor,
                principal_id.as_deref(),
                ip.as_deref(),
                &entry.action,
                &target,
                &detail,
                entry.outcome,
                &prev_hash,
            );
            let file_record = AuditFileRecord {
                seq,
                event_uid: event_uid.clone(),
                id: seq.to_string(),
                at: at.clone(),
                actor: actor.clone(),
                principal_id: principal_id.clone(),
                ip: ip.clone(),
                action: entry.action.clone(),
                target: target.clone(),
                detail: detail.clone(),
                outcome: entry.outcome,
                prev_hash: prev_hash.clone(),
                entry_hash: entry_hash.clone(),
            };
            let serialized_line = serde_json::to_string(&file_record)
                .map_err(|err| fail_validation(format!("cannot serialize audit record: {err}")))?;
            if serialized_line.contains('\n') || serialized_line.contains('\r') {
                return Err(fail_validation(
                    "serialized audit line must not contain raw newline characters",
                ));
            }

            let mut check_detail = detail.clone();
            check_detail.insert(
                "_auditEventUid".to_string(),
                serde_json::Value::String(event_uid.clone()),
            );
            check_detail.insert("_auditSeq".to_string(), serde_json::json!(seq));
            check_detail.insert(
                "_auditPrevHash".to_string(),
                serde_json::Value::String(prev_hash.clone()),
            );
            check_detail.insert(
                "_auditEntryHash".to_string(),
                serde_json::Value::String(entry_hash.clone()),
            );
            let check_json = serde_json::to_string(&check_detail)
                .map_err(|err| fail_validation(format!("cannot serialize audit detail: {err}")))?;
            if check_json.len() > MAX_DETAIL_BYTES {
                return Err(fail_validation("audit detail too large"));
            }

            fsync_write_line(canonical, &format!("{serialized_line}\n"))?;
            Ok((seq, prev_hash, entry_hash))
        })();

        let (seq_opt, prev_hash_opt, entry_hash_opt) = match file_result {
            Ok((seq, prev_hash, entry_hash)) => (Some(seq), Some(prev_hash), Some(entry_hash)),
            Err(err) => {
                if err.code == xpanel_core::ErrorCode::Validation || opts.fail_closed {
                    return Err(err);
                }
                (None, None, None)
            }
        };

        let mut db_detail = detail.clone();
        db_detail.insert(
            "_auditEventUid".to_string(),
            serde_json::Value::String(event_uid.clone()),
        );
        if let Some(seq) = seq_opt {
            db_detail.insert("_auditSeq".to_string(), serde_json::json!(seq));
        }
        if let Some(ref prev_hash) = prev_hash_opt {
            db_detail.insert(
                "_auditPrevHash".to_string(),
                serde_json::Value::String(prev_hash.clone()),
            );
        }
        if let Some(ref entry_hash) = entry_hash_opt {
            db_detail.insert(
                "_auditEntryHash".to_string(),
                serde_json::Value::String(entry_hash.clone()),
            );
        }
        let detail_json = serde_json::to_string(&db_detail)
            .map_err(|err| fail_validation(format!("cannot serialize audit detail: {err}")))?;
        if detail_json.len() > MAX_DETAIL_BYTES {
            return Err(fail_validation("audit detail too large"));
        }

        let db_res = db.transaction(|tx| {
            tx.query_row(
                "INSERT INTO audit_log (at, actor, principal_id, ip, action, target, detail, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 RETURNING id, at, actor, principal_id, ip, action, target, detail, outcome",
                params![
                    at,
                    actor,
                    principal_id,
                    ip,
                    entry.action,
                    target,
                    detail_json,
                    outcome_as_str(entry.outcome),
                ],
                row_to_durable_entry,
            )
            .map_db()
        });

        match db_res {
            Ok(rec) => Ok(rec),
            Err(index_err) => {
                if opts.allow_spool_on_index_failure
                    && let (Some(seq), Some(prev_hash), Some(entry_hash)) =
                        (seq_opt, prev_hash_opt, entry_hash_opt)
                {
                    return Ok(DurableAuditEntry {
                        id: seq.to_string(),
                        at,
                        actor,
                        principal_id,
                        ip,
                        action: entry.action.clone(),
                        target,
                        detail,
                        outcome: entry.outcome,
                        seq: Some(seq),
                        prev_hash: Some(prev_hash),
                        entry_hash: Some(entry_hash),
                        event_uid: Some(event_uid),
                    });
                }
                Err(index_err)
            }
        }
    })
}

fn verify_audit_chain_unlocked(
    audit_log_path: &Path,
    archive_paths: &[PathBuf],
    quarantine_truncated_tail: bool,
) -> Result<AuditChainVerificationResult> {
    let mut expected_seq = 0u64;
    let mut expected_prev_hash = GENESIS_AUDIT_HASH.to_string();
    let mut entries_verified = 0u64;
    let mut quarantined_tail: Option<String> = None;

    if archive_paths.is_empty()
        && let Some(anchor) = read_anchor_if_exists(audit_log_path)?
    {
        expected_seq = anchor.last_seq;
        expected_prev_hash = anchor.last_entry_hash;
    }

    let mut all_files: Vec<&Path> = archive_paths.iter().map(PathBuf::as_path).collect();
    all_files.push(audit_log_path);

    for (idx, file_path) in all_files.iter().enumerate() {
        assert_regular_audit_file(file_path)?;
        let is_active_file = idx + 1 == all_files.len();
        let raw = match std::fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(fail_service_unavailable(format!(
                    "cannot read audit file: {e}"
                )));
            }
        };
        if raw.is_empty() {
            continue;
        }

        let ends_with_newline = raw.ends_with('\n');
        let segments: Vec<&str> = raw.split('\n').collect();
        let mut non_empty_lines: Vec<String> = Vec::new();

        for (i, raw_seg) in segments.iter().enumerate() {
            let seg = raw_seg.trim_end_matches('\r');
            if seg.is_empty() {
                continue;
            }
            let is_last = i + 1 == segments.len();
            if is_active_file && is_last && !ends_with_newline && quarantine_truncated_tail {
                if serde_json::from_str::<serde_json::Value>(seg).is_ok() {
                    non_empty_lines.push(seg.to_string());
                } else {
                    quarantined_tail = Some(seg.to_string());
                    fsync_write_line(&quarantine_path_for(audit_log_path), &format!("{seg}\n"))?;
                    let clean_content = if non_empty_lines.is_empty() {
                        String::new()
                    } else {
                        format!("{}\n", non_empty_lines.join("\n"))
                    };
                    fsync_write_full_file(audit_log_path, &clean_content)?;
                }
            } else {
                non_empty_lines.push(seg.to_string());
            }
        }

        for line in non_empty_lines {
            let candidate_seq = expected_seq + 1;
            let parsed: AuditFileRecord = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => {
                    return Ok(AuditChainVerificationResult {
                        valid: false,
                        entries_verified,
                        last_seq: expected_seq,
                        last_entry_hash: expected_prev_hash,
                        tampered_at_seq: Some(candidate_seq),
                        error: Some(format!(
                            "malformed JSON in audit log at sequence {candidate_seq}"
                        )),
                        quarantined_tail,
                    });
                }
            };

            if parsed.seq != candidate_seq {
                return Ok(AuditChainVerificationResult {
                    valid: false,
                    entries_verified,
                    last_seq: expected_seq,
                    last_entry_hash: expected_prev_hash,
                    tampered_at_seq: Some(parsed.seq),
                    error: Some(format!(
                        "sequence gap or reorder detected: expected seq {candidate_seq}, got {}",
                        parsed.seq
                    )),
                    quarantined_tail,
                });
            }

            if parsed.prev_hash != expected_prev_hash {
                return Ok(AuditChainVerificationResult {
                    valid: false,
                    entries_verified,
                    last_seq: expected_seq,
                    last_entry_hash: expected_prev_hash,
                    tampered_at_seq: Some(candidate_seq),
                    error: Some(format!("broken prevHash link at seq {candidate_seq}")),
                    quarantined_tail,
                });
            }

            let recomputed = compute_audit_entry_hash(
                parsed.seq,
                &parsed.event_uid,
                &parsed.at,
                &parsed.actor,
                parsed.principal_id.as_deref(),
                parsed.ip.as_deref(),
                &parsed.action,
                &parsed.target,
                &parsed.detail,
                parsed.outcome,
                &parsed.prev_hash,
            );
            if recomputed != parsed.entry_hash {
                return Ok(AuditChainVerificationResult {
                    valid: false,
                    entries_verified,
                    last_seq: expected_seq,
                    last_entry_hash: expected_prev_hash,
                    tampered_at_seq: Some(candidate_seq),
                    error: Some(format!(
                        "entryHash mismatch at seq {candidate_seq}: content tampered"
                    )),
                    quarantined_tail,
                });
            }

            expected_seq = parsed.seq;
            expected_prev_hash = parsed.entry_hash;
            entries_verified += 1;
        }
    }

    Ok(AuditChainVerificationResult {
        valid: true,
        entries_verified,
        last_seq: expected_seq,
        last_entry_hash: expected_prev_hash,
        tampered_at_seq: None,
        error: None,
        quarantined_tail,
    })
}

pub fn verify_audit_chain(
    audit_log_path: &Path,
    archive_paths: &[PathBuf],
    quarantine_truncated_tail: bool,
) -> Result<AuditChainVerificationResult> {
    with_audit_file_guard(audit_log_path, |canonical| {
        verify_audit_chain_unlocked(canonical, archive_paths, quarantine_truncated_tail)
    })
}

pub fn rotate_audit_log(
    audit_log_path: &Path,
    archive_path: Option<&Path>,
    archive_paths: &[PathBuf],
) -> Result<AuditRotationResult> {
    with_audit_file_guard(audit_log_path, |canonical| {
        let verification = verify_audit_chain_unlocked(canonical, archive_paths, false)?;
        if !verification.valid {
            return Err(fail_precondition(format!(
                "cannot rotate tampered or invalid audit log: {}",
                verification.error.unwrap_or_default()
            )));
        }

        let now = now_iso();
        let safe_ts = now.replace([':', '.'], "-");
        let archive = match archive_path {
            Some(p) => p.to_path_buf(),
            None => PathBuf::from(format!(
                "{}.{}.{}.jsonl",
                canonical.display(),
                verification.last_seq,
                safe_ts
            )),
        };
        let anchor_path = anchor_path_for(canonical);
        if archive == canonical || archive == anchor_path {
            return Err(fail_validation(
                "audit archive must not replace the active log or anchor",
            ));
        }
        if std::fs::symlink_metadata(&archive).is_ok() {
            return Err(fail_conflict("audit archive already exists"));
        }
        if let Some(parent) = archive.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fail_service_unavailable(format!("cannot create archive dir: {e}")))?;
        }

        match std::fs::metadata(canonical) {
            Ok(_) => std::fs::rename(canonical, &archive).map_err(|e| {
                fail_service_unavailable(format!("cannot rename audit log to archive: {e}"))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let f = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&archive)
                    .map_err(|err| {
                        fail_service_unavailable(format!("cannot create empty archive: {err}"))
                    })?;
                f.sync_all().map_err(|err| {
                    fail_service_unavailable(format!("cannot fsync archive: {err}"))
                })?;
            }
            Err(e) => {
                return Err(fail_service_unavailable(format!(
                    "cannot stat audit log: {e}"
                )));
            }
        }

        let archive_str = archive.to_string_lossy().into_owned();
        let anchor = AuditChainAnchor {
            schema_version: 1,
            rotated_at: now,
            archive_path: archive_str.clone(),
            last_seq: verification.last_seq,
            last_entry_hash: verification.last_entry_hash.clone(),
        };
        let anchor_json = serde_json::to_string_pretty(&anchor)
            .map_err(|e| fail_validation(format!("cannot serialize audit anchor: {e}")))?;
        fsync_write_full_file(&anchor_path, &anchor_json)?;
        fsync_write_full_file(canonical, "")?;

        Ok(AuditRotationResult {
            archive_path: archive_str,
            anchor_path: anchor_path.to_string_lossy().into_owned(),
            rotated_entries: verification.entries_verified,
            last_seq: verification.last_seq,
            last_entry_hash: verification.last_entry_hash,
        })
    })
}

pub fn replay_audit_log_to_index(
    db: &Db,
    audit_log_path: &Path,
    archive_paths: &[PathBuf],
    quarantine_truncated_tail: bool,
) -> Result<(usize, usize, Option<String>)> {
    with_audit_file_guard(audit_log_path, |canonical| {
        let verification =
            verify_audit_chain_unlocked(canonical, archive_paths, quarantine_truncated_tail)?;
        if !verification.valid {
            return Err(fail_precondition(format!(
                "refusing to replay corrupt audit log: {}",
                verification.error.unwrap_or_default()
            )));
        }

        replay_audit_log_to_index_tx(db, canonical, archive_paths, verification.quarantined_tail)
    })
}

fn replay_audit_log_to_index_tx(
    db: &Db,
    canonical: &Path,
    archive_paths: &[PathBuf],
    quarantined_tail: Option<String>,
) -> Result<(usize, usize, Option<String>)> {
    db.transaction(|tx| {
        let mut known_hashes = HashSet::new();
        let mut known_uids = HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT detail FROM audit_log").map_db()?;
            let mut rows = stmt.query([]).map_db()?;
            while let Some(row) = rows.next().map_db()? {
                let raw: String = row.get(0).map_db()?;
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(h) = val.get("_auditEntryHash").and_then(|v| v.as_str()) {
                        known_hashes.insert(h.to_string());
                    }
                    if let Some(u) = val.get("_auditEventUid").and_then(|v| v.as_str()) {
                        known_uids.insert(u.to_string());
                    }
                }
            }
        }

        let mut indexed = 0usize;
        let mut skipped = 0usize;
        let mut all_files: Vec<&Path> = archive_paths.iter().map(PathBuf::as_path).collect();
        all_files.push(canonical);

        for file_path in all_files {
            let raw = match std::fs::read_to_string(file_path) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(fail_service_unavailable(format!(
                        "cannot read audit file: {e}"
                    )));
                }
            };
            for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let rec: AuditFileRecord = serde_json::from_str(line).map_err(|e| {
                    fail_precondition(format!("malformed audit record during replay: {e}"))
                })?;
                if known_hashes.contains(&rec.entry_hash) || known_uids.contains(&rec.event_uid) {
                    skipped += 1;
                    continue;
                }
                let mut db_detail = rec.detail.clone();
                db_detail.insert(
                    "_auditEventUid".to_string(),
                    serde_json::Value::String(rec.event_uid.clone()),
                );
                db_detail.insert("_auditSeq".to_string(), serde_json::json!(rec.seq));
                db_detail.insert(
                    "_auditPrevHash".to_string(),
                    serde_json::Value::String(rec.prev_hash.clone()),
                );
                db_detail.insert(
                    "_auditEntryHash".to_string(),
                    serde_json::Value::String(rec.entry_hash.clone()),
                );
                let detail_json = serde_json::to_string(&db_detail).map_err(|e| {
                    fail_validation(format!("cannot serialize replay audit detail: {e}"))
                })?;
                tx.execute(
                    "INSERT INTO audit_log (at, actor, principal_id, ip, action, target, detail, outcome)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        rec.at,
                        rec.actor,
                        rec.principal_id,
                        rec.ip,
                        rec.action,
                        rec.target,
                        detail_json,
                        outcome_as_str(rec.outcome),
                    ],
                )
                .map_db()?;
                known_hashes.insert(rec.entry_hash);
                known_uids.insert(rec.event_uid);
                indexed += 1;
            }
        }

        Ok((indexed, skipped, quarantined_tail))
    })
}

pub fn list_audit(db: &Db, q: &AuditQuery) -> Result<Vec<DurableAuditEntry>> {
    let limit = clamp_limit(q.limit, 100, 1000)?;
    let from = q
        .from
        .as_deref()
        .map(|s| assert_iso_date(s, "from"))
        .transpose()?;
    let to =
        q.to.as_deref()
            .map(|s| assert_iso_date(s, "to"))
            .transpose()?;
    if let (Some(f), Some(t)) = (&from, &to)
        && f > t
    {
        return Err(fail_validation("from must not be later than to"));
    }
    if let Some(b) = q.before_id
        && b <= 0
    {
        return Err(fail_validation("beforeId must be an entry id"));
    }

    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();

    if let Some(before) = q.before_id {
        params.push(Value::Integer(before));
        clauses.push(format!("id < ?{}", params.len()));
    }
    if let Some(ref actor) = q.actor {
        params.push(Value::Text(actor.clone()));
        clauses.push(format!("actor = ?{}", params.len()));
    }
    if let Some(ref target) = q.target {
        params.push(Value::Text(target.clone()));
        clauses.push(format!("target = ?{}", params.len()));
    }
    if let Some(ref action) = q.action {
        params.push(Value::Text(action.clone()));
        clauses.push(format!("action = ?{}", params.len()));
    }
    if let Some(outcome) = q.outcome {
        params.push(Value::Text(outcome_as_str(outcome).to_string()));
        clauses.push(format!("outcome = ?{}", params.len()));
    }
    if let Some(f) = from {
        params.push(Value::Text(f));
        clauses.push(format!("julianday(at) >= julianday(?{})", params.len()));
    }
    if let Some(t) = to {
        params.push(Value::Text(t));
        clauses.push(format!("julianday(at) <= julianday(?{})", params.len()));
    }
    if let Some(ref mentions) = q.mentions
        && !mentions.is_empty()
        && mentions.len() <= 64
    {
        params.push(Value::Text(mentions.clone()));
        let idx1 = params.len();
        params.push(Value::Text(format!("account:{mentions}")));
        let idx2 = params.len();
        params.push(Value::Text(format!("account:{mentions}:")));
        let idx3 = params.len();
        clauses.push(format!(
            "(actor = ?{idx1} OR target = ?{idx2} OR instr(target, ?{idx3}) = 1)"
        ));
    }

    params.push(Value::Integer(limit as i64));
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, at, actor, principal_id, ip, action, target, detail, outcome
         FROM audit_log {where_sql} ORDER BY id DESC LIMIT ?{}",
        params.len()
    );

    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), row_to_durable_entry)
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn verify_audit_log_status(db: &Db) -> Result<AuditChainSummary> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, at, actor, principal_id, ip, action, target, detail, outcome
                 FROM audit_log ORDER BY id ASC",
            )
            .map_db()?;
        let mut rows_iter = stmt.query([]).map_db()?;

        let mut total_entries = 0u64;
        let mut db_expected_seq = 0u64;
        let mut db_expected_prev = GENESIS_AUDIT_HASH.to_string();
        let mut file_expected_seq: Option<u64> = None;
        let mut file_expected_prev: Option<String> = None;
        let mut entries_verified = 0u64;
        let mut unchained_count = 0u64;
        let mut last_seq: Option<u64> = None;
        let mut broken_at_seq: Option<u64> = None;

        while let Some(row) = rows_iter.next().map_db()? {
            total_entries += 1;
            let row_id: i64 = row.get(0).map_db()?;
            let row_id_u64 = u64::try_from(row_id).unwrap_or(0);
            let at: String = row.get(1).map_db()?;
            let actor: String = row.get(2).map_db()?;
            let principal_id: Option<String> = row.get(3).map_db()?;
            let ip: Option<String> = row.get(4).map_db()?;
            let action: String = row.get(5).map_db()?;
            let target: String = row.get(6).map_db()?;
            let detail_str: String = row.get(7).map_db()?;
            let outcome_str: String = row.get(8).map_db()?;

            let Ok(val) = serde_json::from_str::<serde_json::Value>(&detail_str) else {
                broken_at_seq = Some(row_id_u64);
                break;
            };
            let Some(obj) = val.as_object() else {
                broken_at_seq = Some(row_id_u64);
                break;
            };
            let parsed: BTreeMap<String, serde_json::Value> =
                obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();

            let Ok(outcome) = parse_outcome_str(&outcome_str) else {
                broken_at_seq = Some(row_id_u64);
                break;
            };

            let has_db_chain = parsed.contains_key("_dbSeq")
                || parsed.contains_key("_dbPrevHash")
                || parsed.contains_key("_dbEntryHash");
            let has_file_chain = parsed.contains_key("_auditSeq")
                || parsed.contains_key("_auditPrevHash")
                || parsed.contains_key("_auditEntryHash");

            if has_db_chain {
                let seq = parsed.get("_dbSeq").and_then(|v| v.as_u64());
                let prev_hash = parsed.get("_dbPrevHash").and_then(|v| v.as_str());
                let entry_hash = parsed.get("_dbEntryHash").and_then(|v| v.as_str());
                let event_uid = parsed.get("_auditEventUid").and_then(|v| v.as_str());

                let (Some(seq), Some(prev_hash), Some(entry_hash), Some(event_uid)) =
                    (seq, prev_hash, entry_hash, event_uid)
                else {
                    broken_at_seq = Some(seq.unwrap_or(row_id_u64));
                    break;
                };

                if seq != db_expected_seq + 1
                    || prev_hash != db_expected_prev
                    || !SHA256_RE.is_match(entry_hash)
                {
                    broken_at_seq = Some(seq);
                    break;
                }

                let computed = compute_audit_entry_hash(
                    seq,
                    event_uid,
                    &at,
                    &actor,
                    principal_id.as_deref(),
                    ip.as_deref(),
                    &action,
                    &target,
                    &parsed,
                    outcome,
                    prev_hash,
                );
                if computed != entry_hash {
                    broken_at_seq = Some(seq);
                    break;
                }
                db_expected_seq = seq;
                db_expected_prev = entry_hash.to_string();
                entries_verified += 1;
                last_seq = Some(seq);
            } else if has_file_chain {
                let seq = parsed.get("_auditSeq").and_then(|v| v.as_u64());
                let prev_hash = parsed.get("_auditPrevHash").and_then(|v| v.as_str());
                let entry_hash = parsed.get("_auditEntryHash").and_then(|v| v.as_str());
                let event_uid = parsed.get("_auditEventUid").and_then(|v| v.as_str());

                let (Some(seq), Some(prev_hash), Some(entry_hash), Some(event_uid)) =
                    (seq, prev_hash, entry_hash, event_uid)
                else {
                    broken_at_seq = Some(seq.unwrap_or(row_id_u64));
                    break;
                };

                let prev_ok = match &file_expected_prev {
                    None => seq != 1 || prev_hash == GENESIS_AUDIT_HASH,
                    Some(exp) => prev_hash == exp,
                };
                if seq < 1
                    || file_expected_seq.is_some_and(|exp| seq != exp + 1)
                    || !SHA256_RE.is_match(prev_hash)
                    || !prev_ok
                    || !SHA256_RE.is_match(entry_hash)
                {
                    broken_at_seq = Some(seq);
                    break;
                }

                let computed = compute_audit_entry_hash(
                    seq,
                    event_uid,
                    &at,
                    &actor,
                    principal_id.as_deref(),
                    ip.as_deref(),
                    &action,
                    &target,
                    &parsed,
                    outcome,
                    prev_hash,
                );
                if computed != entry_hash {
                    broken_at_seq = Some(seq);
                    break;
                }
                file_expected_seq = Some(seq);
                file_expected_prev = Some(entry_hash.to_string());
                entries_verified += 1;
                last_seq = Some(seq);
            } else {
                unchained_count += 1;
            }
        }

        if total_entries == 0 {
            return Ok(AuditChainSummary {
                status: AuditChainStatus::Verified,
                entries_verified: 0,
                total_entries: 0,
                last_seq: Some(0),
                broken_at_seq: None,
            });
        }

        // Count total remaining rows if we broke early
        if broken_at_seq.is_some() {
            let total: i64 = conn
                .query_row("SELECT count(*) FROM audit_log", [], |r| r.get(0))
                .map_db()?;
            return Ok(AuditChainSummary {
                status: AuditChainStatus::Broken,
                entries_verified,
                total_entries: u64::try_from(total).unwrap_or(total_entries),
                last_seq,
                broken_at_seq,
            });
        }

        let status = if unchained_count > 0 {
            AuditChainStatus::Unverified
        } else {
            AuditChainStatus::Verified
        };
        Ok(AuditChainSummary {
            status,
            entries_verified,
            total_entries,
            last_seq,
            broken_at_seq: None,
        })
    })
}

pub fn prune_expired_operational_records(
    db: &Db,
    now: Option<&str>,
    metrics_retention_days: i64,
    login_attempts_retention_days: i64,
    finished_jobs_retention_days: i64,
) -> Result<PruneOperationalResult> {
    let now_dt = match now {
        Some(s) => parse_iso_ms(s, "now")?,
        None => OffsetDateTime::now_utc(),
    };
    let metrics_cutoff = format_iso_ms(now_dt - Duration::days(metrics_retention_days));
    let login_cutoff = format_iso_ms(now_dt - Duration::days(login_attempts_retention_days));
    let jobs_cutoff = format_iso_ms(now_dt - Duration::days(finished_jobs_retention_days));

    db.transaction(|tx| {
        let metrics_deleted = tx
            .execute(
                "DELETE FROM metrics_history WHERE at < ?1",
                params![metrics_cutoff],
            )
            .map_db()?;
        let login_attempts_deleted = tx
            .execute(
                "DELETE FROM login_attempts WHERE at < ?1",
                params![login_cutoff],
            )
            .map_db()?;

        let lease_exists: Option<String> = tx
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'job_runtime_leases'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;

        let jobs_deleted = if lease_exists.is_some() {
            tx.execute(
                "DELETE FROM jobs
                 WHERE status IN ('succeeded', 'failed', 'cancelled')
                   AND finished_at IS NOT NULL
                   AND finished_at < ?1
                   AND id NOT IN (SELECT job_id FROM job_runtime_leases WHERE needs_attention = 1)
                   AND NOT EXISTS (SELECT 1 FROM reconcile_operations o WHERE o.job_id = jobs.id)
                   AND NOT EXISTS (SELECT 1 FROM legacy_reference_repairs r WHERE r.job_id = jobs.id AND r.state = 'awaiting_intent')",
                params![jobs_cutoff],
            )
            .map_db()?
        } else {
            tx.execute(
                "DELETE FROM jobs
                 WHERE status IN ('succeeded', 'failed', 'cancelled')
                   AND finished_at IS NOT NULL
                   AND finished_at < ?1",
                params![jobs_cutoff],
            )
            .map_db()?
        };

        Ok(PruneOperationalResult {
            metrics_deleted,
            login_attempts_deleted,
            jobs_deleted,
            audit_deleted: 0,
        })
    })
}

impl AuditRepository for Db {
    fn append_audit(
        &self,
        entry: &NewAuditEntry,
        audit_log_path: Option<&Path>,
    ) -> Result<AuditFileRecord> {
        let opts = match audit_log_path {
            Some(p) => AuditWriteOptions::with_file(p),
            None => AuditWriteOptions::default(),
        };
        let durable = append_audit(self, entry, &opts)?;
        Ok(AuditFileRecord {
            seq: durable.seq.unwrap_or(0),
            event_uid: durable.event_uid.unwrap_or_default(),
            id: durable.id,
            at: durable.at,
            actor: durable.actor,
            principal_id: durable.principal_id,
            ip: durable.ip,
            action: durable.action,
            target: durable.target,
            detail: durable.detail,
            outcome: durable.outcome,
            prev_hash: durable.prev_hash.unwrap_or_default(),
            entry_hash: durable.entry_hash.unwrap_or_default(),
        })
    }

    fn verify_audit_chain(
        &self,
        audit_log_path: &Path,
        quarantine_truncated_tail: bool,
    ) -> Result<AuditChainVerificationResult> {
        verify_audit_chain(audit_log_path, &[], quarantine_truncated_tail)
    }
}
