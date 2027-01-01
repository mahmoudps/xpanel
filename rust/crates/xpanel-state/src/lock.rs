//! Cross-process `flock(2)` writer-lease lock, holder metadata (`.lock/owner.json`),
//! write-intent crash recovery journal (`.lock/intent.json`), and `authority.json`
//! fencing-token & monotonic reference allocation.

use crate::atomic::{
    atomic_remove, atomic_write_bytes, atomic_write_json, atomic_write_json_checked,
    claim_state_ownership, confined_state_path, ensure_state_dir, fsync_dir, now_iso_utc,
    parse_iso_utc, read_json_if_exists,
};
use crate::validate::{
    assert_line, conflict, format_short_reference, normalize_reference_kind,
    validate_state_authority, validation,
};
use crate::{AllocatedReferenceRecord, StateAuthorityMetadata, WriterLease, WriterLockHolder};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::kill;
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError, no_room};

pub const AUTHORITY_FILE: &str = "authority.json";
pub const LOCK_DIR: &str = ".lock";
pub const LOCK_OWNER_FILE: &str = "owner.json";
pub const LOCK_INTENT_FILE: &str = "intent.json";
pub const WRITER_MUTEX_FILE: &str = ".writer-mutex.flock";
/// Wire protocol tag shared with `packages/state/src/writer-lock.ts` for TS/Rust coexistence.
const PROTOCOL_FLOCK: &str = "sqlite-v1";

/// What one journal may name; a change of more files is refused before it starts.
const MAX_INTENT_PATHS: usize = 1_000_000;

/// The one mutation that may remove an account in the Trash.
pub(crate) const PURGE_ACCOUNT: &str = "purge-account";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOwnerRecord {
    pub pid: u32,
    pub fencing_token: u64,
    pub acquired_at: String,
    pub lease_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutex_identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteIntentBackup {
    pub rel_path: String,
    pub existed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    /// The permission bits the file had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteIntentRecord {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    pub fencing_token: u64,
    pub base_revision: u64,
    pub created_rel_paths: Vec<String>,
    pub backups: Vec<WriteIntentBackup>,
    pub recorded_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterLockOptions {
    pub acquire_timeout_ms: u64,
    pub retry_interval_ms: u64,
    pub state_gid: Option<u32>,
}

impl Default for WriterLockOptions {
    fn default() -> Self {
        Self {
            acquire_timeout_ms: 15_000,
            retry_interval_ms: 15,
            state_gid: None,
        }
    }
}

pub fn default_authority() -> StateAuthorityMetadata {
    StateAuthorityMetadata {
        committed_lease_id: None,
        revision: 0,
        fencing_token: 0,
        updated_at: "1970-01-01T00:00:00.000Z".to_owned(),
        references: BTreeMap::new(),
        allocated_references: None,
    }
}

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    match kill(Pid::from_raw(pid as i32), None) {
        Ok(()) => true,
        Err(Errno::EPERM) => true,
        Err(_) => false,
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(validation("invalid base64 length in write intent backup"));
    }
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0]).ok_or_else(|| validation("invalid base64 byte"))?;
        let b = val(chunk[1]).ok_or_else(|| validation("invalid base64 byte"))?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        if pad_c && !pad_d {
            return Err(validation("invalid base64 padding"));
        }
        let c = if pad_c {
            0
        } else {
            val(chunk[2]).ok_or_else(|| validation("invalid base64 byte"))?
        };
        let d = if pad_d {
            0
        } else {
            val(chunk[3]).ok_or_else(|| validation("invalid base64 byte"))?
        };
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((triple >> 16) & 0xff) as u8);
        if !pad_c {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if !pad_d {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

struct FlockGuard {
    flock: Option<Flock<File>>,
    mutex_path: PathBuf,
    identity: String,
    expected_dev: u64,
    expected_ino: u64,
}

impl FlockGuard {
    fn acquire(
        mutex_path: &Path,
        timeout_ms: u64,
        retry_ms: u64,
        state_gid: Option<u32>,
    ) -> Result<Self> {
        if let Some(parent) = mutex_path.parent() {
            ensure_state_dir(parent, state_gid)?;
        }

        let created_new = match fs::symlink_metadata(mutex_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
                    return Err(conflict(
                        "state writer mutex has unsafe file type or link count",
                    ));
                }
                false
            }
            Err(e) if e.kind() == ErrorKind::NotFound => true,
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!(
                        "failed to inspect writer mutex {}: {e}",
                        mutex_path.display()
                    ),
                ));
            }
        };

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o660)
            .open(mutex_path)
            .map_err(|e| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to open writer mutex {}: {e}", mutex_path.display()),
                )
            })?;

        if created_new {
            let _ = fs::set_permissions(mutex_path, fs::Permissions::from_mode(0o660));
            claim_state_ownership(mutex_path, state_gid)?;
            if let Some(parent) = mutex_path.parent() {
                let _ = fsync_dir(parent);
            }
        }

        let initial_meta = file.metadata().map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to stat writer mutex: {e}"),
            )
        })?;
        let expected_dev = initial_meta.dev();
        let expected_ino = initial_meta.ino();
        let identity = format!("{expected_dev}:{expected_ino}");

        let start = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        let retry = Duration::from_millis(retry_ms.max(1));

        let flock = loop {
            match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
                Ok(locked) => break locked,
                Err((returned_file, errno))
                    if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN =>
                {
                    if start.elapsed() >= timeout {
                        return Err(conflict(format!(
                            "timed out waiting {timeout_ms}ms for the state writer flock mutex"
                        )));
                    }
                    file = returned_file;
                    thread::sleep(retry);
                }
                Err((_, errno)) => {
                    return Err(XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("flock failed on {}: {errno}", mutex_path.display()),
                    ));
                }
            }
        };

        let guard = Self {
            flock: Some(flock),
            mutex_path: mutex_path.to_path_buf(),
            identity,
            expected_dev,
            expected_ino,
        };
        guard.assert_stable()?;
        Ok(guard)
    }

    fn assert_stable(&self) -> Result<()> {
        let meta = fs::symlink_metadata(&self.mutex_path).map_err(|e| {
            conflict(format!(
                "state writer mutex {} disappeared or became unreadable: {e}",
                self.mutex_path.display()
            ))
        })?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.dev() != self.expected_dev
            || meta.ino() != self.expected_ino
        {
            return Err(conflict(
                "state writer mutex inode changed; stopped-writer inspection is required",
            ));
        }
        Ok(())
    }

    fn release(mut self) -> Result<()> {
        self.assert_stable()?;
        if let Some(flock) = self.flock.take() {
            flock.unlock().map_err(|(_, errno)| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to unlock {}: {errno}", self.mutex_path.display()),
                )
            })?;
        }
        Ok(())
    }
}

/// Cross-process `flock`-backed writer lock for the desired-state root.
#[derive(Debug, Clone)]
pub struct WriterLock {
    state_dir: PathBuf,
    opts: WriterLockOptions,
}

impl WriterLock {
    pub fn new(state_dir: impl Into<PathBuf>, opts: WriterLockOptions) -> Self {
        Self {
            state_dir: state_dir.into(),
            opts,
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn lock_dir_path(&self) -> PathBuf {
        self.state_dir.join(LOCK_DIR)
    }

    pub fn owner_file_path(&self) -> PathBuf {
        self.lock_dir_path().join(LOCK_OWNER_FILE)
    }

    pub fn intent_file_path(&self) -> PathBuf {
        self.lock_dir_path().join(LOCK_INTENT_FILE)
    }

    pub fn authority_file_path(&self) -> PathBuf {
        self.state_dir.join(AUTHORITY_FILE)
    }

    pub fn mutex_file_path(&self) -> PathBuf {
        self.state_dir.join(WRITER_MUTEX_FILE)
    }

    pub fn read_authority(&self) -> Result<StateAuthorityMetadata> {
        match read_json_if_exists::<StateAuthorityMetadata>(&self.authority_file_path())? {
            Some(raw) => validate_state_authority(&raw),
            None => Ok(default_authority()),
        }
    }

    pub fn read_lock_holder(&self) -> Result<Option<WriterLockHolder>> {
        let Some(rec) = read_json_if_exists::<StoredOwnerRecord>(&self.owner_file_path())? else {
            return Ok(None);
        };
        if rec.pid == 0 || rec.fencing_token == 0 || Uuid::parse_str(&rec.lease_id).is_err() {
            return Err(validation("invalid state writer owner metadata"));
        }
        Ok(Some(WriterLockHolder {
            pid: rec.pid,
            fencing_token: rec.fencing_token,
            acquired_at: rec.acquired_at,
            lease_id: rec.lease_id,
        }))
    }

    pub fn assert_fencing_token(
        &self,
        expected_token: u64,
        expected_lease_id: Option<&str>,
    ) -> Result<StateAuthorityMetadata> {
        if expected_token == 0 {
            return Err(validation("fencingToken must be >= 1"));
        }
        let authority = self.read_authority()?;
        let holder = self.read_lock_holder()?;
        let holder_matches = holder.as_ref().is_some_and(|h| {
            h.fencing_token == expected_token && expected_lease_id.is_none_or(|id| h.lease_id == id)
        });
        if authority.fencing_token != expected_token || !holder_matches {
            return Err(conflict(format!(
                "state writer lease is no longer current (expected token {expected_token}, current {})",
                authority.fencing_token
            )));
        }
        Ok(authority)
    }

    /// Acquires the `flock` guard, recovers any orphaned `.lock/` directory left by a crashed
    /// writer, publishes fresh `.lock/owner.json` holder metadata, advances `fencing_token`
    /// in `authority.json`, and returns a `FileWriterLease`.
    pub fn acquire(&self) -> Result<FileWriterLease> {
        self.acquire_with_timeout(self.opts.acquire_timeout_ms)
    }

    pub fn acquire_with_timeout(&self, timeout_ms: u64) -> Result<FileWriterLease> {
        ensure_state_dir(&self.state_dir, self.opts.state_gid)?;
        let guard = FlockGuard::acquire(
            &self.mutex_file_path(),
            timeout_ms,
            self.opts.retry_interval_ms,
            self.opts.state_gid,
        )?;

        self.recover_orphan(&guard)?;

        let current = self.read_authority()?;
        let fencing_token = current
            .fencing_token
            .checked_add(1)
            .ok_or_else(|| conflict("fencingToken overflow"))?;
        let lease_id = Uuid::new_v4().to_string();
        let acquired_at = now_iso_utc();
        let pid = std::process::id();

        let holder = StoredOwnerRecord {
            pid,
            fencing_token,
            acquired_at: acquired_at.clone(),
            lease_id: lease_id.clone(),
            protocol: Some(PROTOCOL_FLOCK.to_owned()),
            mutex_identity: Some(guard.identity.clone()),
        };

        let prepared = self
            .state_dir
            .join(format!(".lock-prepared-{pid}-{lease_id}"));
        fs::create_dir(&prepared).map_err(|e| {
            no_room(&e).unwrap_or_else(|| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!(
                        "failed to create prepared lock dir {}: {e}",
                        prepared.display()
                    ),
                )
            })
        })?;
        let _ = fs::set_permissions(&prepared, fs::Permissions::from_mode(0o750));
        claim_state_ownership(&prepared, self.opts.state_gid)?;

        let owner_res = atomic_write_json(
            &prepared.join(LOCK_OWNER_FILE),
            &holder,
            0o640,
            self.opts.state_gid,
        );
        if let Err(err) = owner_res {
            let _ = fs::remove_dir_all(&prepared);
            return Err(err);
        }

        if let Err(e) = fs::rename(&prepared, self.lock_dir_path()) {
            let _ = fs::remove_dir_all(&prepared);
            return Err(XpanelError::new(
                ErrorCode::Conflict,
                format!("failed to publish writer lock directory: {e}"),
            ));
        }
        let _ = fsync_dir(&self.state_dir);

        let next_auth = StateAuthorityMetadata {
            committed_lease_id: current.committed_lease_id.clone(),
            revision: current.revision,
            fencing_token,
            updated_at: acquired_at.clone(),
            references: current.references.clone(),
            allocated_references: current.allocated_references.clone(),
        };
        if let Err(err) = atomic_write_json(
            &self.authority_file_path(),
            &next_auth,
            0o640,
            self.opts.state_gid,
        ) {
            let _ = fs::remove_dir_all(self.lock_dir_path());
            return Err(err);
        }

        Ok(FileWriterLease {
            lock: self.clone(),
            guard: Some(guard),
            pid,
            fencing_token,
            lease_id,
            acquired_at,
            initial_authority: current,
            committed: false,
            released: false,
        })
    }

    pub fn allocate_reference(
        &self,
        kind: &str,
        entity_id: Option<&str>,
        opts: &crate::MutationOptions,
    ) -> Result<String> {
        let prefix = normalize_reference_kind(kind)?;
        let clean_entity = match entity_id {
            Some(eid) => Some(assert_line(eid, 128, "entityId", false)?),
            None => None,
        };

        let mut lease = self.acquire()?;
        let res = (|| -> Result<String> {
            if let Some(expected_tok) = opts.fencing_token {
                lease.assert_fencing_token(Some(expected_tok))?;
            }
            let current = self.read_authority()?;
            if let Some(expected_rev) = opts.expected_revision
                && current.revision != expected_rev
            {
                return Err(conflict(format!(
                    "revision conflict: expected revision {expected_rev}, current revision is {}",
                    current.revision
                )));
            }
            if let Some(eid) = &clean_entity {
                let key = format!("{prefix}:{eid}");
                if let Some(existing) = current
                    .allocated_references
                    .as_ref()
                    .and_then(|m| m.get(&key))
                {
                    return Ok(existing.r#ref.clone());
                }
            }

            let next_seq = current.references.get(&prefix).copied().unwrap_or(0) + 1;
            let reference = format_short_reference(&prefix, next_seq)?;
            let now = now_iso_utc();
            let mut refs = BTreeMap::new();
            refs.insert(prefix.clone(), next_seq);
            let mut alloc_map = BTreeMap::new();
            if let Some(eid) = clean_entity {
                let key = format!("{prefix}:{eid}");
                alloc_map.insert(
                    key,
                    AllocatedReferenceRecord {
                        r#ref: reference.clone(),
                        kind: prefix,
                        sequence: next_seq,
                        entity_id: Some(eid),
                        allocated_at: now,
                    },
                );
            }
            lease.commit_authority(false, None, refs, alloc_map)?;
            Ok(reference)
        })();
        let rel_res = lease.release();
        match res {
            Ok(val) => {
                rel_res?;
                Ok(val)
            }
            Err(err) => Err(err),
        }
    }

    pub fn get_allocated_reference(&self, kind: &str, entity_id: &str) -> Result<Option<String>> {
        let prefix = normalize_reference_kind(kind)?;
        let clean_id = assert_line(entity_id, 128, "entityId", false)?;
        let auth = self.read_authority()?;
        let key = format!("{prefix}:{clean_id}");
        Ok(auth
            .allocated_references
            .and_then(|m| m.get(&key).map(|r| r.r#ref.clone())))
    }

    fn validated_intent(&self, holder: &StoredOwnerRecord) -> Result<Option<WriteIntentRecord>> {
        let Some(intent) = read_json_if_exists::<WriteIntentRecord>(&self.intent_file_path())?
        else {
            return Ok(None);
        };
        if intent.op.is_empty()
            || intent.op.len() > 256
            || intent.fencing_token != holder.fencing_token
            || parse_iso_utc(&intent.recorded_at, "recordedAt").is_err()
            || intent.created_rel_paths.len() + intent.backups.len() > MAX_INTENT_PATHS
        {
            return Err(validation("invalid state write intent identity"));
        }
        if let Some(lid) = &intent.lease_id
            && (lid != &holder.lease_id || Uuid::parse_str(lid).is_err())
        {
            return Err(validation("invalid state write intent identity"));
        }
        if holder.protocol.as_deref() == Some(PROTOCOL_FLOCK)
            && intent.lease_id.as_deref() != Some(holder.lease_id.as_str())
        {
            return Err(validation("invalid state write intent identity"));
        }

        let mut seen = BTreeSet::new();
        for rel in intent
            .created_rel_paths
            .iter()
            .chain(intent.backups.iter().map(|b| &b.rel_path))
        {
            confined_state_path(&self.state_dir, rel)?;
            if !seen.insert(rel.as_str()) {
                return Err(validation("duplicate recovery path"));
            }
        }
        if seen.iter().any(|rel| {
            rel.match_indices('/')
                .any(|(at, _)| seen.contains(&rel[..at]))
        }) {
            return Err(validation("a recovery path is inside another"));
        }

        for backup in &intent.backups {
            if backup.existed {
                let Some(b64) = &backup.content_base64 else {
                    return Err(validation("missing content for existing recovery backup"));
                };
                let decoded = base64_decode(b64)?;
                if base64_encode(&decoded) != *b64 {
                    return Err(validation("invalid recovery backup encoding"));
                }
                if backup.rel_path.ends_with(".json") {
                    serde_json::from_slice::<serde_json::Value>(&decoded)
                        .map_err(|_| validation("invalid recovery JSON backup"))?;
                }
            } else if backup.content_base64.is_some() {
                return Err(validation("unexpected content for absent recovery backup"));
            }
        }

        Ok(Some(intent))
    }

    fn recover_orphan(&self, guard: &FlockGuard) -> Result<()> {
        guard.assert_stable()?;
        let lock_dir = self.lock_dir_path();
        let info = match fs::symlink_metadata(&lock_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("failed to inspect lock dir {}: {e}", lock_dir.display()),
                ));
            }
        };
        if info.file_type().is_symlink() || !info.is_dir() {
            return Err(validation("state writer lock must be a real directory"));
        }

        let Some(holder) = read_json_if_exists::<StoredOwnerRecord>(&self.owner_file_path())?
        else {
            return Err(conflict(
                "state writer owner is unknown; stopped-writer inspection is required",
            ));
        };

        if holder.protocol.as_deref() == Some(PROTOCOL_FLOCK)
            && holder.mutex_identity.as_deref() != Some(guard.identity.as_str())
        {
            return Err(conflict(
                "orphan owner is bound to another mutex inode; evidence retained",
            ));
        }

        // If a prior non-flock holder left a live PID, fail closed.
        if holder.protocol.as_deref() != Some(PROTOCOL_FLOCK) && is_process_alive(holder.pid) {
            return Err(conflict(
                "prior state writer is alive; coordinated stopped-writer upgrade is required",
            ));
        }

        let authority = self.read_authority()?;
        if let Some(intent) = self.validated_intent(&holder)? {
            if intent.op == "databaseRemoteAccess"
                && let Some(lid) = &intent.lease_id
                && self
                    .state_dir
                    .join(format!(".remote-access-review-{lid}.json"))
                    .exists()
            {
                return Err(conflict(
                    "external account conflict requires stopped-writer review; automatic preimage replay is refused",
                ));
            }
            if authority.fencing_token != intent.fencing_token {
                return Err(validation(
                    "recovery intent epoch does not match state authority",
                ));
            }
            let committed =
                intent.lease_id.is_some() && authority.committed_lease_id == intent.lease_id;
            if !committed && authority.revision != intent.base_revision {
                return Err(validation(
                    "recovery intent commit status is inconsistent; evidence retained",
                ));
            }
            if !committed {
                self.replay_intent_rollback(&intent)?;
            }
            let _ = fs::remove_file(self.intent_file_path());
        } else if holder.fencing_token < authority.fencing_token {
            return Err(validation(
                "orphan owner epoch is older than state authority; evidence retained",
            ));
        } else if holder.fencing_token > authority.fencing_token {
            if holder.fencing_token != authority.fencing_token + 1 {
                return Err(validation("orphan owner epoch is inconsistent"));
            }
            let repaired = StateAuthorityMetadata {
                committed_lease_id: authority.committed_lease_id,
                revision: authority.revision,
                fencing_token: holder.fencing_token,
                updated_at: now_iso_utc(),
                references: authority.references,
                allocated_references: authority.allocated_references,
            };
            atomic_write_json(
                &self.authority_file_path(),
                &repaired,
                0o640,
                self.opts.state_gid,
            )?;
        }

        fs::remove_dir_all(&lock_dir).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to clear recovered lock dir: {e}"),
            )
        })?;
        fsync_dir(&self.state_dir)?;
        Ok(())
    }

    fn replay_intent_rollback(&self, intent: &WriteIntentRecord) -> Result<()> {
        for rel in &intent.created_rel_paths {
            if rel.eq_ignore_ascii_case(crate::paths::UID_ALLOCATOR_FILE) {
                continue;
            }
            let target = confined_state_path(&self.state_dir, rel)?;
            atomic_remove(&target)?;
        }
        for backup in &intent.backups {
            let target = confined_state_path(&self.state_dir, &backup.rel_path)?;
            if !backup.existed {
                atomic_remove(&target)?;
            } else if let Some(b64) = &backup.content_base64 {
                let bytes = base64_decode(b64)?;
                let mode = backup.mode.unwrap_or(0o640);
                // A file the refused write never reached is left alone: its folder may still refuse
                // a write, and the changes of every other account wait for this rollback.
                if holds(&target, &bytes, mode) {
                    continue;
                }
                atomic_write_bytes(&target, &bytes, mode, self.opts.state_gid, None)?;
            }
        }
        Ok(())
    }
}

/// Active exclusive `flock` writer lease holding PID/fencing-token/lease metadata.
pub struct FileWriterLease {
    lock: WriterLock,
    guard: Option<FlockGuard>,
    pid: u32,
    fencing_token: u64,
    lease_id: String,
    acquired_at: String,
    initial_authority: StateAuthorityMetadata,
    committed: bool,
    released: bool,
}

impl FileWriterLease {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn acquired_at(&self) -> &str {
        &self.acquired_at
    }

    pub fn initial_authority(&self) -> &StateAuthorityMetadata {
        &self.initial_authority
    }

    pub fn assert_fencing_token(&self, expected: Option<u64>) -> Result<StateAuthorityMetadata> {
        if let Some(guard) = &self.guard {
            guard.assert_stable()?;
        } else {
            return Err(conflict("state writer lease is closed"));
        }
        if self.released {
            return Err(conflict("state writer lease is closed"));
        }
        if let Some(exp) = expected
            && exp != self.fencing_token
        {
            return Err(conflict(format!(
                "fencing token mismatch: expected {exp}, holding {}",
                self.fencing_token
            )));
        }
        self.lock
            .assert_fencing_token(self.fencing_token, Some(&self.lease_id))
    }

    pub fn record_intent(
        &self,
        op: &str,
        created_rel_paths: Vec<String>,
        backup_rel_paths: &[&str],
    ) -> Result<()> {
        self.assert_fencing_token(None)?;
        if self.committed {
            return Err(conflict("cannot journal after authority commit"));
        }
        if self.lock.intent_file_path().exists() {
            return Err(conflict("an uncommitted state journal already exists"));
        }
        if created_rel_paths.len() + backup_rel_paths.len() > MAX_INTENT_PATHS {
            return Err(conflict("the change touches too many state files"));
        }
        // Check under the same writer lease as the mutation, including writes prepared
        // before another request placed the account in the trash.
        let accounts: BTreeSet<_> = created_rel_paths
            .iter()
            .map(String::as_str)
            .chain(backup_rel_paths.iter().copied())
            .filter_map(crate::paths::account_of)
            .collect();
        for name in accounts {
            let rel = crate::paths::account_file(name);
            let path = confined_state_path(self.lock.state_dir(), &rel)?;
            let trash = read_json_if_exists::<serde_json::Value>(&path)?
                .map(|record| record["trash"].clone())
                .unwrap_or_default();
            if op == PURGE_ACCOUNT {
                if trash.is_null() {
                    return Err(conflict("account is not in the trash"));
                }
                if !trash["restoringRevision"].is_null() {
                    return Err(conflict(
                        "a restore of this account is not confirmed; restore it again before deleting it",
                    ));
                }
            } else if !trash.is_null()
                && !(op == "restore-account"
                    && created_rel_paths.is_empty()
                    && backup_rel_paths == [rel.as_str()])
            {
                return Err(conflict(
                    "restore the account from the trash before changing it",
                ));
            }
        }
        let mut backups = Vec::with_capacity(backup_rel_paths.len());
        for rel in backup_rel_paths {
            let full = confined_state_path(self.lock.state_dir(), rel)?;
            match fs::read(&full).and_then(|bytes| Ok((bytes, fs::metadata(&full)?.mode()))) {
                Ok((bytes, mode)) => backups.push(WriteIntentBackup {
                    rel_path: (*rel).to_owned(),
                    existed: true,
                    content_base64: Some(base64_encode(&bytes)),
                    mode: Some(mode & 0o777),
                }),
                Err(e) if e.kind() == ErrorKind::NotFound => backups.push(WriteIntentBackup {
                    rel_path: (*rel).to_owned(),
                    existed: false,
                    content_base64: None,
                    mode: None,
                }),
                Err(e) => {
                    return Err(XpanelError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("failed to read backup preimage {}: {e}", full.display()),
                    ));
                }
            }
        }
        let record = WriteIntentRecord {
            op: op.to_owned(),
            lease_id: Some(self.lease_id.clone()),
            fencing_token: self.fencing_token,
            base_revision: self.initial_authority.revision,
            created_rel_paths,
            backups,
            recorded_at: now_iso_utc(),
        };
        atomic_write_json(
            &self.lock.intent_file_path(),
            &record,
            0o640,
            self.lock.opts.state_gid,
        )
    }

    pub fn rollback_intent(&self) -> Result<()> {
        let authority = self.assert_fencing_token(None)?;
        let Some(intent) = read_json_if_exists::<WriteIntentRecord>(&self.lock.intent_file_path())?
        else {
            return Ok(());
        };
        if self.committed
            || authority.committed_lease_id.as_deref() == Some(self.lease_id.as_str())
            || authority.revision != intent.base_revision
        {
            return Err(conflict(
                "rollback cannot disprove a committed or changed authority",
            ));
        }
        self.lock.replay_intent_rollback(&intent)?;
        let _ = fs::remove_file(self.lock.intent_file_path());
        Ok(())
    }

    pub fn commit_authority(
        &mut self,
        increment_revision: bool,
        explicit_revision: Option<u64>,
        extra_references: BTreeMap<String, u64>,
        extra_allocated_references: BTreeMap<String, AllocatedReferenceRecord>,
    ) -> Result<StateAuthorityMetadata> {
        let latest = self.assert_fencing_token(None)?;
        if self.committed {
            return Err(conflict("state writer lease already committed"));
        }
        let revision = if let Some(rev) = explicit_revision {
            if rev < latest.revision {
                return Err(conflict("explicit revision cannot move backwards"));
            }
            rev
        } else if increment_revision {
            latest
                .revision
                .checked_add(1)
                .ok_or_else(|| conflict("revision overflow"))?
        } else {
            latest.revision
        };

        let mut references = latest.references.clone();
        for (k, v) in extra_references {
            references.insert(k, v);
        }

        let allocated_references =
            if latest.allocated_references.is_some() || !extra_allocated_references.is_empty() {
                let mut merged = latest.allocated_references.unwrap_or_default();
                for (k, v) in extra_allocated_references {
                    merged.insert(k, v);
                }
                Some(merged)
            } else {
                None
            };

        let updated = validate_state_authority(&StateAuthorityMetadata {
            committed_lease_id: Some(self.lease_id.clone()),
            revision,
            fencing_token: self.fencing_token,
            updated_at: now_iso_utc(),
            references,
            allocated_references,
        })?;

        atomic_write_json_checked(
            &self.lock.authority_file_path(),
            &updated,
            0o640,
            self.lock.opts.state_gid,
            || self.assert_fencing_token(None).map(|_| ()),
        )?;

        self.committed = true;
        if self.lock.intent_file_path().exists() {
            let _ = fs::remove_file(self.lock.intent_file_path());
        }
        Ok(updated)
    }

    pub fn write_state_json<T: Serialize + ?Sized>(
        &self,
        file_path: &Path,
        data: &T,
        mode: u32,
    ) -> Result<()> {
        atomic_write_json_checked(file_path, data, mode, self.lock.opts.state_gid, || {
            self.assert_fencing_token(None).map(|_| ())
        })
    }

    pub fn write_state_bytes(&self, file_path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        atomic_write_bytes(
            file_path,
            bytes,
            mode,
            self.lock.opts.state_gid,
            Some(&mut || self.assert_fencing_token(None).map(|_| ())),
        )
    }

    pub fn remove_state_path(&self, target_path: &Path) -> Result<bool> {
        atomic_remove_checked_with_lease(target_path, || {
            self.assert_fencing_token(None).map(|_| ())
        })
    }
}

/// Writes a setting file (`rel` under the state root) under the writer lease: the pre-image is
/// journalled, so a failed or interrupted write leaves the file as it was. A setting is outside
/// generation snapshots, so the desired-state revision does not move.
pub fn write_setting<T: Serialize + ?Sized>(
    lock: &WriterLock,
    rel: &str,
    value: &T,
    mode: u32,
) -> Result<()> {
    let mut lease = lock.acquire()?;
    write_setting_under(&mut lease, rel, value, mode)?;
    lease.release()
}

/// `write_setting` under a lease the caller already holds for a read-check-write of its own. It
/// commits the lease, so it is the last write under it.
pub fn write_setting_under<T: Serialize + ?Sized>(
    lease: &mut FileWriterLease,
    rel: &str,
    value: &T,
    mode: u32,
) -> Result<()> {
    write_settings_under(lease, &[(rel, value)], mode)
}

/// Journal a batch of settings together. A missing file has an absent pre-image, so recovery
/// removes it and restores all the existing files if any write fails before the commit.
pub fn write_settings_under<T: Serialize + ?Sized>(
    lease: &mut FileWriterLease,
    settings: &[(&str, &T)],
    mode: u32,
) -> Result<()> {
    if settings.is_empty() {
        return Ok(());
    }
    let paths: Vec<_> = settings.iter().map(|(rel, _)| *rel).collect();
    lease.record_intent("write-setting", Vec::new(), &paths)?;
    for (rel, value) in settings {
        let target = confined_state_path(lease.lock.state_dir(), rel)?;
        if let Err(err) = lease.write_state_json(&target, *value, mode) {
            lease.rollback_intent()?;
            return Err(err);
        }
    }
    lease.commit_authority(false, None, BTreeMap::new(), BTreeMap::new())?;
    Ok(())
}

/// Removes a setting file or folder (`rel` under the state root) under the writer lease.
pub fn remove_setting(lock: &WriterLock, rel: &str) -> Result<()> {
    let target = confined_state_path(lock.state_dir(), rel)?;
    if fs::symlink_metadata(&target).is_err() {
        return Ok(());
    }
    let mut lease = lock.acquire()?;
    let mut backups = Vec::new();
    collect_files(lock.state_dir(), &target, &mut backups)?;
    let refs: Vec<&str> = backups.iter().map(String::as_str).collect();
    lease.record_intent("remove-setting", Vec::new(), &refs)?;
    if let Err(err) = lease.remove_state_path(&target) {
        let _ = lease.rollback_intent();
        return Err(err);
    }
    lease.commit_authority(false, None, BTreeMap::new(), BTreeMap::new())?;
    lease.release()
}

/// The files under `path` (or `path` itself), relative to `root`, for a journal pre-image.
fn collect_files(root: &Path, path: &Path, out: &mut Vec<String>) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to inspect {}: {e}", path.display()),
            ));
        }
    };
    if meta.is_dir() {
        let entries = fs::read_dir(path).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to list {}: {e}", path.display()),
            )
        })?;
        for entry in entries.flatten() {
            collect_files(root, &entry.path(), out)?;
        }
    } else if let Ok(rel) = path.strip_prefix(root) {
        out.push(rel.to_string_lossy().into_owned());
    }
    Ok(())
}

/// Whether the regular file already has this content and mode.
fn holds(path: &Path, content: &[u8], mode: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o777 == mode & 0o777)
        && fs::read(path).is_ok_and(|now| now == content)
}

fn atomic_remove_checked_with_lease<F>(target: &Path, check: F) -> Result<bool>
where
    F: FnMut() -> Result<()>,
{
    crate::atomic::atomic_remove_checked(target, check)
}

impl WriterLease for FileWriterLease {
    fn fencing_token(&self) -> u64 {
        self.fencing_token
    }

    fn lease_id(&self) -> &str {
        &self.lease_id
    }

    fn assert_stable(&self) -> Result<()> {
        self.assert_fencing_token(None).map(|_| ())
    }

    fn release(mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        let check_res = self.assert_fencing_token(None);
        if check_res.is_ok() && !self.lock.intent_file_path().exists() {
            let _ = fs::remove_dir_all(self.lock.lock_dir_path());
            let _ = fsync_dir(self.lock.state_dir());
        }
        self.released = true;
        if let Some(guard) = self.guard.take() {
            guard.release()?;
        }
        check_res.map(|_| ())
    }
}

impl Drop for FileWriterLease {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            if !self.lock.intent_file_path().exists() {
                let _ = fs::remove_dir_all(self.lock.lock_dir_path());
            }
            if let Some(guard) = self.guard.take() {
                let _ = guard.release();
            }
        }
    }
}
