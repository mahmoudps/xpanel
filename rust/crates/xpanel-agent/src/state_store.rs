//! Atomic desired-state JSON store (`xpanel_state::paths::STATE_ROOT`) with `flock` writer
//! serialization, generation snapshots/rollback, and durable operational DB fallback.

use crate::crypto_util::{Sha256, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::ports::{
    AccountRecord, AgentDbPort, BoxFuture, CertificateRecord, ConfigGenerationRecord,
    CronJobRecord, DatabaseRecord, DatabaseUserRecord, DnsZoneRecord, DomainRecord,
    DurableJobRecord, FeatureListRecord, HostMetricsObservation, PlanRecord, PrincipalRecord,
    ResellerRecord, ServerSettingsRecord, ServiceUserRecord, StateSnapshot, UpgradeRecord,
    now_iso_utc,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;
use xpanel_core::{Account, AuditOutcome, ErrorCode, GENESIS_AUDIT_HASH, Result};
use xpanel_db::{AuditFileRecord, NewAuditEntry, OPERATIONAL_SCHEMA_VERSION};
use xpanel_state::paths::{self, Scope, ServerRecord};
use xpanel_state::types::GenerationIdentity;
use xpanel_state::{
    DesiredStateStore, GenerationStatus, MutationOptions, StateAuthorityMetadata, UidAllocation,
    UidAllocatorState, WriterLease,
};

pub struct FileWriterLease {
    file: File,
    fencing_token: u64,
    lease_id: String,
    released: bool,
}

impl WriterLease for FileWriterLease {
    fn fencing_token(&self) -> u64 {
        self.fencing_token
    }

    fn lease_id(&self) -> &str {
        &self.lease_id
    }

    fn assert_stable(&self) -> Result<()> {
        if self.released {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "writer lease has already been released",
            ));
        }
        Ok(())
    }

    fn release(mut self) -> Result<()> {
        if !self.released {
            let rc = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
            self.released = true;
            if rc != 0 {
                return Err(xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "failed to release state writer lock",
                ));
            }
        }
        Ok(())
    }
}

impl Drop for FileWriterLease {
    fn drop(&mut self) {
        if !self.released {
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
            self.released = true;
        }
    }
}

fn resolve_state_owner(path: &Path) -> Option<(u32, u32)> {
    if unsafe { libc::geteuid() } != 0 {
        return None;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.uid() != 0 || meta.gid() != 0)
    {
        return Some((meta.uid(), meta.gid()));
    }
    let mut cursor = path.parent();
    while let Some(dir) = cursor {
        if dir.as_os_str().is_empty() {
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(dir)
            && (meta.uid() != 0 || meta.gid() != 0)
        {
            return Some((meta.uid(), meta.gid()));
        }
        cursor = dir.parent();
    }
    xpanel_state::lookup_passwd_owner("xpanel")
}

fn lchown_path(path: &Path, owner: (u32, u32)) {
    if let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) {
        unsafe {
            libc::lchown(cpath.as_ptr(), owner.0, owner.1);
        }
    }
}

fn ensure_state_dir_with_owner(dir: &Path, owner: Option<(u32, u32)>) -> Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = dir.to_path_buf();
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!(
                            "state directory path {} is not a real directory",
                            cursor.display()
                        ),
                    ));
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(cursor.clone());
                match cursor.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cursor = p.to_path_buf(),
                    _ => break,
                }
            }
            Err(e) => {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("unable to inspect parent dir {}: {e}", cursor.display()),
                ));
            }
        }
    }
    missing.reverse();
    for level in &missing {
        match fs::create_dir(level) {
            Ok(()) => {
                let _ = fs::set_permissions(level, fs::Permissions::from_mode(0o750));
                if let Some(own) = owner {
                    lchown_path(level, own);
                }
                if let Some(parent) = level.parent()
                    && !parent.as_os_str().is_empty()
                    && let Ok(df) = File::open(parent)
                {
                    let _ = df.sync_all();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(level).map_err(|err| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("unable to inspect dir {}: {err}", level.display()),
                    )
                })?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!(
                            "state directory path {} is not a real directory",
                            level.display()
                        ),
                    ));
                }
            }
            Err(e) => {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("unable to create parent dir {}: {e}", level.display()),
                ));
            }
        }
    }
    Ok(())
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    write_state_file(path, bytes, mode, true)
}

/// A secret only root may read: its directory keeps the state owner, the file stays root's, 0600.
pub fn atomic_write_root_only(path: &Path, bytes: &[u8]) -> Result<()> {
    write_state_file(path, bytes, 0o600, false)
}

fn write_state_file(path: &Path, bytes: &[u8], mode: u32, state_owned: bool) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "atomic write requires parent directory",
        )
    })?;
    let target_owner = resolve_state_owner(path);
    ensure_state_dir_with_owner(parent, target_owner)?;
    let tmp = parent.join(format!(".tmp-{}.part", uuid::Uuid::new_v4()));
    {
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(mode);
        let mut f = opts.open(&tmp).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to create temp file {}: {e}", tmp.display()),
            )
        })?;
        if let Err(e) = f
            .set_permissions(fs::Permissions::from_mode(mode))
            .and_then(|_| f.write_all(bytes))
            .and_then(|_| f.sync_all())
        {
            let _ = fs::remove_file(&tmp);
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed writing temp file {}: {e}", tmp.display()),
            ));
        }
    }
    if state_owned && let Some(own) = target_owner {
        lchown_path(&tmp, own);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("failed renaming into {}: {e}", path.display()),
        ));
    }
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T, mode: u32) -> Result<()> {
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| xpanel_err(ErrorCode::Validation, format!("JSON serialize error: {e}")))?;
    let mut bytes = json;
    bytes.push(b'\n');
    atomic_write_bytes(path, &bytes, mode)
}

/// Saves a server setting (`rel` under the state root at `root`) through the writer lease, as
/// the API saves its settings: the pre-image is journalled, so a failed write leaves it as it was.
pub fn write_state_setting<T: serde::Serialize + ?Sized>(
    root: &Path,
    rel: &str,
    value: &T,
    mode: u32,
) -> Result<()> {
    let lock = xpanel_state::WriterLock::new(root, xpanel_state::WriterLockOptions::default());
    xpanel_state::lock::write_setting(&lock, rel, value, mode)
}

pub fn read_json_if_exists<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => {
            let parsed = serde_json::from_slice::<T>(&bytes).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("malformed JSON in {}: {e}", path.display()),
                )
            })?;
            Ok(Some(parsed))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to read {}: {e}", path.display()),
        )),
    }
}

fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.starts_with('.')
        && !segment.contains("..")
        && !segment.contains('/')
        && !segment.contains('\\')
        && !segment.contains('\0')
}

fn list_json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!("state directory {} is not a real directory", dir.display()),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to inspect {}: {e}", dir.display()),
            ));
        }
    }
    let entries = fs::read_dir(dir).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to read directory {}: {e}", dir.display()),
        )
    })?;
    let mut files = Vec::new();
    for item in entries {
        let entry = item.map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to read entry in {}: {e}", dir.display()),
            )
        })?;
        let ft = entry.file_type().map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to inspect entry in {}: {e}", dir.display()),
            )
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !ft.is_symlink()
            && ft.is_file()
            && !name_str.starts_with('.')
            && name_str.ends_with(".json")
        {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

fn list_subdirs(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!("state directory {} is not a real directory", dir.display()),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to inspect {}: {e}", dir.display()),
            ));
        }
    }
    let entries = fs::read_dir(dir).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to read directory {}: {e}", dir.display()),
        )
    })?;
    let mut dirs = Vec::new();
    for item in entries {
        let entry = item.map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to read entry in {}: {e}", dir.display()),
            )
        })?;
        let ft = entry.file_type().map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to inspect entry in {}: {e}", dir.display()),
            )
        })?;
        let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if ft.is_dir() && !ft.is_symlink() && !name_str.starts_with('.') {
            dirs.push((name_str, entry.path()));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(dirs)
}

fn read_collection_dir<T: DeserializeOwned>(dir: &Path) -> Result<Vec<T>> {
    let files = list_json_files(dir)?;
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        if let Some(record) = read_json_if_exists::<T>(&file)? {
            items.push(record);
        }
    }
    Ok(items)
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to remove {}: {e}", path.display()),
        )),
    }
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to remove directory {}: {e}", path.display()),
        )),
    }
}

fn sync_json_dir(dir: &Path, items: &[(String, serde_json::Value)], mode: u32) -> Result<()> {
    let mut expected = BTreeSet::new();
    for (filename, value) in items {
        if !is_safe_segment(filename) || !filename.ends_with(".json") {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("invalid state filename '{filename}'"),
            ));
        }
        expected.insert(filename.clone());
        atomic_write_json(&dir.join(filename), value, mode)?;
    }
    for existing in list_json_files(dir)? {
        if let Some(name) = existing.file_name().and_then(|s| s.to_str())
            && !expected.contains(name)
        {
            remove_file_if_exists(&existing)?;
        }
    }
    Ok(())
}

fn merge_uid_allocator_monotonically(
    current: Option<&UidAllocatorState>,
    target: &UidAllocatorState,
) -> UidAllocatorState {
    let Some(curr) = current else {
        return target.clone();
    };
    let mut by_uid: BTreeMap<u32, UidAllocation> = BTreeMap::new();
    for rec in &curr.allocated {
        by_uid.insert(rec.uid, rec.clone());
    }
    for rec in &target.allocated {
        by_uid.insert(rec.uid, rec.clone());
    }
    UidAllocatorState {
        next_uid: curr.next_uid.max(target.next_uid),
        allocated: by_uid.into_values().collect(),
    }
}

#[derive(Debug, Clone)]
pub struct FileDesiredStateStore {
    root: PathBuf,
    live: bool,
}

impl FileDesiredStateStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            live: false,
        }
    }

    /// The same state without the accounts in the Trash and everything they own, as
    /// `xpanel_state::StateStore::live`: what the views read. What the host renders, protects and
    /// removes is decided on the whole state, which keeps an account in the Trash restorable.
    pub fn live(&self) -> Self {
        Self {
            live: true,
            ..self.clone()
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn acquire_writer_lock(&self) -> Result<FileWriterLease> {
        if self.live {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the view without the Trash is read-only",
            ));
        }
        let owner = resolve_state_owner(&self.root);
        ensure_state_dir_with_owner(&self.root, owner)?;
        let lock_path = self.root.join(".writer-mutex.flock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("unable to open writer lock: {e}"),
                )
            })?;
        if unsafe { libc::geteuid() } == 0
            && let Ok(pmeta) = fs::symlink_metadata(&self.root)
            && (pmeta.uid() != 0 || pmeta.gid() != 0)
        {
            lchown_path(&lock_path, (pmeta.uid(), pmeta.gid()));
            let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o660));
        }
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "failed to acquire exclusive state writer lock",
            ));
        }
        let meta = self
            .read_authority_metadata()
            .unwrap_or(StateAuthorityMetadata {
                committed_lease_id: None,
                revision: 0,
                fencing_token: 0,
                updated_at: now_iso_utc(),
                references: BTreeMap::new(),
                allocated_references: None,
            });
        Ok(FileWriterLease {
            file,
            fencing_token: meta.fencing_token.saturating_add(1),
            lease_id: uuid::Uuid::new_v4().to_string(),
            released: false,
        })
    }

    fn list_account_entries(&self) -> Result<Vec<(PathBuf, AccountRecord)>> {
        let dirs = list_subdirs(&self.root.join(xpanel_state::paths::ACCOUNTS_DIR))?;
        let mut out = Vec::with_capacity(dirs.len());
        for (dir_username, dir_path) in dirs {
            let acc_path = dir_path.join("account.json");
            let Some(acc) = read_json_if_exists::<AccountRecord>(&acc_path)? else {
                continue;
            };
            if acc.account.username != dir_username {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "account directory \"{dir_username}\" does not match account.username \"{}\"",
                        acc.account.username
                    ),
                ));
            }
            if self.live && acc.extra.trash.is_some() {
                continue;
            }
            out.push((dir_path, acc));
        }
        Ok(out)
    }

    /// The backup schedule the panel saved, if any.
    pub fn backup_schedule(&self) -> Result<Option<xpanel_state::BackupSchedule>> {
        read_json_if_exists(&self.root.join("server/backups/schedule.json"))
    }

    fn read_mail_routing(&self) -> Result<Option<serde_json::Value>> {
        let usernames: Vec<String> = self
            .list_account_entries()?
            .into_iter()
            .map(|(_, acc)| acc.account.username)
            .collect();
        Ok(xpanel_state::account_mail::read_of(&self.root, &usernames)?
            .map(|routing| serde_json::to_value(routing).unwrap_or(serde_json::Value::Null)))
    }

    pub fn read_snapshot(&self) -> Result<StateSnapshot> {
        self.snapshot_for_apply(None)
    }

    pub(crate) fn snapshot_for_apply(
        &self,
        restore: Option<&crate::ports::AccountRestore>,
    ) -> Result<StateSnapshot> {
        let authority = self.read_authority_metadata().ok();
        let revision = authority.as_ref().map(|a| a.revision).unwrap_or(0);

        let mut plans: Vec<PlanRecord> = self.read_catalog(paths::plans_dir)?;
        plans.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

        let mut resellers = self.list_resellers()?;
        resellers.sort_by(|a, b| a.username.cmp(&b.username).then_with(|| a.id.cmp(&b.id)));

        let mut feature_lists: Vec<FeatureListRecord> =
            self.read_catalog(paths::feature_lists_dir)?;
        feature_lists.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

        let mut zones: Vec<DnsZoneRecord> = self.read_holdings(paths::zones_dir)?;
        zones.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

        let mut certificates: Vec<CertificateRecord> =
            self.read_holdings(paths::certificates_dir)?;
        certificates.sort_by(|a, b| a.id.cmp(&b.id));

        let account_entries = self.list_account_entries()?;
        let mut accounts = Vec::with_capacity(account_entries.len());
        let mut domains = Vec::new();
        let mut service_users = Vec::new();
        let mut databases = Vec::new();
        let mut database_users = Vec::new();
        let mut cron_jobs = Vec::new();

        for (_, acc) in account_entries {
            let user = acc.account.username.clone();
            accounts.push(acc);
            domains.extend(read_collection_dir::<DomainRecord>(
                &self
                    .root
                    .join(xpanel_state::paths::account_domains_dir(&user)),
            )?);
            service_users.extend(read_collection_dir::<ServiceUserRecord>(
                &self
                    .root
                    .join(xpanel_state::paths::account_users_dir(&user)),
            )?);
            databases.extend(read_collection_dir::<DatabaseRecord>(&self.root.join(
                xpanel_state::paths::account_databases_dir(
                    &user,
                    xpanel_state::paths::DatabaseEngine::Mariadb,
                ),
            ))?);
            databases.extend(read_collection_dir::<DatabaseRecord>(&self.root.join(
                xpanel_state::paths::account_databases_dir(
                    &user,
                    xpanel_state::paths::DatabaseEngine::Postgresql,
                ),
            ))?);
            database_users.extend(self.list_database_users(&user)?);
            if let Some(crons) = read_json_if_exists::<Vec<CronJobRecord>>(
                &self.root.join(xpanel_state::paths::account_cron(&user)),
            )? {
                cron_jobs.extend(crons);
            }
        }

        accounts.sort_by(|a, b| a.account.username.cmp(&b.account.username));
        domains.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        service_users.sort_by(|a, b| a.login.cmp(&b.login).then_with(|| a.id.cmp(&b.id)));
        databases.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        database_users.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        cron_jobs.sort_by(|a, b| a.id.cmp(&b.id));

        let server: Option<crate::ports::ServerRecord> =
            read_json_if_exists(&self.server_record(ServerRecord::Settings))?;
        let firewall: Option<serde_json::Value> =
            read_json_if_exists(&self.server_record(ServerRecord::Firewall))?;
        let ip_pool: Vec<crate::ports::IpPoolEntry> =
            read_json_if_exists(&self.server_record(ServerRecord::IpPool))?.unwrap_or_default();
        let mail_routing = self.read_mail_routing()?;
        let mail_ip_config = read_json_if_exists(&self.server_record(ServerRecord::MailIps))?
            .map(|cfg| xpanel_state::validate::validate_mail_ip_config(&cfg))
            .transpose()?;

        let mut runtimes = BTreeMap::new();
        for acc in &accounts {
            let reg = crate::account_runtime::read_registry(&self.root, &acc.account.username)?;
            if reg != crate::account_runtime::RuntimeRegistry::default() {
                runtimes.insert(acc.account.id.clone(), reg);
            }
        }

        // An interrupted restore never authorizes an ordinary reconcile.
        if let Some(request) = restore {
            let acc = accounts
                .iter_mut()
                .find(|a| a.account.id == request.account_id)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "retained account not found"))?;
            request.project(&mut acc.account.status, &mut acc.extra.trash)?;
        }
        let mut snap = StateSnapshot {
            revision,
            checksum: String::new(),
            accounts,
            plans,
            resellers,
            feature_lists,
            domains,
            service_users,
            databases,
            database_users,
            zones,
            certificates,
            cron_jobs,
            server,
            firewall,
            ip_pool,
            mail_routing,
            mail_ip_config,
            runtimes,
        };
        let serialized = serde_json::to_vec(&snap).unwrap_or_default();
        snap.checksum = sha256_hex(&serialized);
        Ok(snap)
    }

    pub fn get_revision(&self) -> Result<u64> {
        Ok(self
            .read_authority_metadata()
            .map(|m| m.revision)
            .unwrap_or(0))
    }

    pub fn list_account_records(&self) -> Result<Vec<AccountRecord>> {
        Ok(self
            .list_account_entries()?
            .into_iter()
            .map(|(_, acc)| acc)
            .collect())
    }

    pub fn get_account(&self, id: &str) -> Result<Option<AccountRecord>> {
        Ok(self
            .list_account_records()?
            .into_iter()
            .find(|a| a.account.id == id))
    }

    pub fn get_account_by_username(&self, username: &str) -> Result<Option<AccountRecord>> {
        if !is_safe_segment(username) {
            return Ok(None);
        }
        let account_dir = self.root.join(xpanel_state::paths::account_dir(username));
        match fs::symlink_metadata(&account_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Ok(None);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("unable to inspect {}: {e}", account_dir.display()),
                ));
            }
        }
        let Some(acc) = read_json_if_exists::<AccountRecord>(
            &self.root.join(xpanel_state::paths::account_file(username)),
        )?
        else {
            return Ok(None);
        };
        if acc.account.username != username {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!(
                    "account directory \"{username}\" does not match account.username \"{}\"",
                    acc.account.username
                ),
            ));
        }
        Ok(Some(acc).filter(|a| !self.live || a.extra.trash.is_none()))
    }

    pub fn get_plan(&self, id: &str) -> Result<Option<PlanRecord>> {
        let plans: Vec<PlanRecord> = self.read_catalog(paths::plans_dir)?;
        Ok(plans.into_iter().find(|p| p.id == id))
    }

    pub fn get_reseller(&self, id: &str) -> Result<Option<ResellerRecord>> {
        Ok(self.list_resellers()?.into_iter().find(|r| r.id == id))
    }

    pub fn get_feature_list(&self, id: &str) -> Result<Option<FeatureListRecord>> {
        let lists: Vec<FeatureListRecord> = self.read_catalog(paths::feature_lists_dir)?;
        Ok(lists.into_iter().find(|f| f.id == id))
    }

    fn server_record(&self, record: ServerRecord) -> PathBuf {
        self.root.join(paths::server_record(record))
    }

    /// The usernames of the resellers with a folder.
    fn reseller_usernames(&self) -> Result<Vec<String>> {
        Ok(list_subdirs(&self.root.join(paths::RESELLERS_DIR))?
            .into_iter()
            .map(|(username, _)| username)
            .collect())
    }

    fn list_resellers(&self) -> Result<Vec<ResellerRecord>> {
        let mut out = Vec::new();
        for username in self.reseller_usernames()? {
            if let Some(reseller) =
                read_json_if_exists(&self.root.join(paths::reseller_file(&username)))?
            {
                out.push(reseller);
            }
        }
        Ok(out)
    }

    /// Plans or feature lists of root and of every reseller.
    fn read_catalog<T: DeserializeOwned>(&self, dir: fn(Scope) -> String) -> Result<Vec<T>> {
        let mut out = read_collection_dir(&self.root.join(dir(Scope::Server)))?;
        for username in self.reseller_usernames()? {
            out.extend(read_collection_dir(
                &self.root.join(dir(Scope::Reseller(&username))),
            )?);
        }
        Ok(out)
    }

    /// Zones or certificates of the server and of every account.
    fn read_holdings<T: DeserializeOwned>(&self, dir: fn(Scope) -> String) -> Result<Vec<T>> {
        let mut out = read_collection_dir(&self.root.join(dir(Scope::Server)))?;
        for (_, acc) in self.list_account_entries()? {
            let username = acc.account.username;
            out.extend(read_collection_dir(
                &self.root.join(dir(Scope::Account(&username))),
            )?);
        }
        Ok(out)
    }

    pub fn list_domains(&self, account_id: Option<&str>) -> Result<Vec<DomainRecord>> {
        let mut out = Vec::new();
        for (_, acc) in self.list_account_entries()? {
            if let Some(aid) = account_id
                && acc.account.id != aid
            {
                continue;
            }
            for dom in read_collection_dir::<DomainRecord>(&self.root.join(
                xpanel_state::paths::account_domains_dir(&acc.account.username),
            ))? {
                if account_id.is_none_or(|aid| dom.account_id == aid) {
                    out.push(dom);
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub fn get_domain(&self, id: &str) -> Result<Option<DomainRecord>> {
        Ok(self.list_domains(None)?.into_iter().find(|d| d.id == id))
    }

    pub fn get_service_user_by_login(&self, login: &str) -> Result<Option<ServiceUserRecord>> {
        for (_, acc) in self.list_account_entries()? {
            let users: Vec<ServiceUserRecord> = read_collection_dir(&self.root.join(
                xpanel_state::paths::account_users_dir(&acc.account.username),
            ))?;
            if let Some(found) = users
                .into_iter()
                .find(|u| u.login.eq_ignore_ascii_case(login))
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    pub fn list_service_users(&self, account_id: &str) -> Result<Vec<ServiceUserRecord>> {
        let mut out = Vec::new();
        for (_, acc) in self.list_account_entries()? {
            if acc.account.id != account_id {
                continue;
            }
            let users: Vec<ServiceUserRecord> = read_collection_dir(&self.root.join(
                xpanel_state::paths::account_users_dir(&acc.account.username),
            ))?;
            out.extend(users.into_iter().filter(|u| u.account_id == account_id));
        }
        out.sort_by(|a, b| a.login.cmp(&b.login).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub fn list_databases(&self, account_id: &str) -> Result<Vec<DatabaseRecord>> {
        let mut out = Vec::new();
        for (_, acc) in self.list_account_entries()? {
            if acc.account.id != account_id {
                continue;
            }
            let maria: Vec<DatabaseRecord> =
                read_collection_dir(&self.root.join(xpanel_state::paths::account_databases_dir(
                    &acc.account.username,
                    xpanel_state::paths::DatabaseEngine::Mariadb,
                )))?;
            let pg: Vec<DatabaseRecord> =
                read_collection_dir(&self.root.join(xpanel_state::paths::account_databases_dir(
                    &acc.account.username,
                    xpanel_state::paths::DatabaseEngine::Postgresql,
                )))?;
            out.extend(
                maria
                    .into_iter()
                    .chain(pg)
                    .filter(|d| d.account_id == account_id),
            );
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// One account's database users: MariaDB users, then PostgreSQL roles.
    pub fn list_database_users(&self, username: &str) -> Result<Vec<DatabaseUserRecord>> {
        use xpanel_state::paths::DatabaseEngine;
        let mut out = Vec::new();
        for engine in [DatabaseEngine::Mariadb, DatabaseEngine::Postgresql] {
            let dir = xpanel_state::paths::account_database_users_dir(username, engine);
            let mut users: Vec<DatabaseUserRecord> = read_collection_dir(&self.root.join(dir))?;
            for u in &mut users {
                if u.engine.is_empty() && engine == DatabaseEngine::Postgresql {
                    u.engine = "postgresql".to_string();
                }
            }
            out.extend(users);
        }
        Ok(out)
    }

    pub fn list_dns_zones(&self, account_id: Option<&str>) -> Result<Vec<DnsZoneRecord>> {
        let mut zones: Vec<DnsZoneRecord> = self.read_holdings(paths::zones_dir)?;
        if let Some(aid) = account_id {
            zones.retain(|z| z.account_id.as_deref() == Some(aid));
        }
        zones.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Ok(zones)
    }

    pub fn get_server_settings(&self) -> Result<Option<ServerSettingsRecord>> {
        let srv: Option<crate::ports::ServerRecord> =
            read_json_if_exists(&self.server_record(ServerRecord::Settings))?;
        Ok(srv.map(|s| s.settings))
    }

    pub fn save_generation_snapshot(&self, gen_id: u64, snapshot: &StateSnapshot) -> Result<()> {
        let path = self.root.join("generations").join(format!("{gen_id}.json"));
        atomic_write_json(&path, snapshot, 0o600)
    }

    pub fn read_generation_snapshot(&self, gen_id: u64) -> Result<Option<StateSnapshot>> {
        let path = self.root.join("generations").join(format!("{gen_id}.json"));
        read_json_if_exists(&path)
    }

    pub fn set_bandwidth_limits(
        &self,
        changes: &[(String, Option<String>)],
        expected_revision: Option<u64>,
    ) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        let mut meta = self
            .read_authority_metadata()
            .unwrap_or(StateAuthorityMetadata {
                committed_lease_id: None,
                revision: 0,
                fencing_token: 0,
                updated_at: now_iso_utc(),
                references: BTreeMap::new(),
                allocated_references: None,
            });
        if let Some(exp) = expected_revision
            && meta.revision != exp
        {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                "state revision changed before bandwidth limits could be saved",
                &[("stateChanged", serde_json::Value::Bool(false))],
            ));
        }
        let entries = self.list_account_entries()?;
        let mut by_id: BTreeMap<String, PathBuf> = entries
            .into_iter()
            .map(|(dir, acc)| (acc.account.id, dir.join("account.json")))
            .collect();

        for (account_id, month) in changes {
            if let Some(account_path) = by_id.get_mut(account_id) {
                let Some(mut raw) = read_json_if_exists::<serde_json::Value>(account_path)? else {
                    continue;
                };
                let Some(obj) = raw.as_object_mut() else {
                    return Err(xpanel_err(
                        ErrorCode::Validation,
                        format!(
                            "account state {} is not a JSON object",
                            account_path.display()
                        ),
                    ));
                };
                match month {
                    Some(m) => {
                        obj.insert(
                            "bandwidthLimitedMonth".to_string(),
                            serde_json::Value::String(m.clone()),
                        );
                    }
                    None => {
                        obj.remove("bandwidthLimitedMonth");
                    }
                }
                atomic_write_json(account_path, &raw, 0o640)?;
            }
        }
        meta.revision = meta.revision.saturating_add(1);
        meta.updated_at = now_iso_utc();
        atomic_write_json(&self.root.join("authority.json"), &meta, 0o640)?;
        Ok(())
    }

    pub fn restore_state_files(&self, files: &[(PathBuf, Vec<u8>, u32)]) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        let held: BTreeSet<_> = self
            .list_account_records()?
            .into_iter()
            .filter(|a| a.extra.trash.is_some())
            .map(|a| a.account.username)
            .collect();
        for (rel, bytes, _) in files {
            let key = rel
                .to_str()
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid state path"))?;
            if !held.is_empty() && key == "server/transfers/cpanel-imports.json" {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "account trash protects retained imports",
                ));
            }
            if let Some(name) = xpanel_state::paths::account_of(key)
                && (held.contains(name)
                    || (key == xpanel_state::paths::account_file(name)
                        && serde_json::from_slice::<serde_json::Value>(bytes)
                            .is_ok_and(|v| !v["trash"].is_null())))
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "restore retained accounts before a panel restore",
                ));
            }
        }
        for (rel, bytes, mode) in files {
            let target = self.root.join(rel);
            atomic_write_bytes(&target, bytes, *mode)?;
        }
        let mut meta = self
            .read_authority_metadata()
            .unwrap_or(StateAuthorityMetadata {
                committed_lease_id: None,
                revision: 0,
                fencing_token: 0,
                updated_at: now_iso_utc(),
                references: BTreeMap::new(),
                allocated_references: None,
            });
        meta.revision = meta.revision.saturating_add(1);
        meta.updated_at = now_iso_utc();
        atomic_write_json(&self.root.join("authority.json"), &meta, 0o640)?;
        Ok(())
    }
}

impl DesiredStateStore for FileDesiredStateStore {
    fn root(&self) -> &Path {
        &self.root
    }

    fn read_authority_metadata(&self) -> Result<StateAuthorityMetadata> {
        read_json_if_exists(&self.root.join("authority.json"))?.ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "desired-state authority metadata is missing",
            )
        })
    }

    fn list_accounts(&self) -> Result<Vec<Account>> {
        Ok(self
            .list_account_records()?
            .into_iter()
            .map(|r| r.account)
            .collect())
    }

    fn read_account(&self, username: &str) -> Result<Option<Account>> {
        Ok(self.get_account_by_username(username)?.map(|r| r.account))
    }

    fn snapshot_generation(&self, generation_id: &str) -> Result<()> {
        let gen_num: u64 = generation_id
            .parse()
            .map_err(|_| xpanel_err(ErrorCode::Validation, "generation id must be numeric"))?;
        let snap = self.read_snapshot()?;
        self.save_generation_snapshot(gen_num, &snap)
    }

    fn rollback_generation(&self, generation_id: &str, opts: &MutationOptions) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        let gen_num: u64 = generation_id
            .parse()
            .map_err(|_| xpanel_err(ErrorCode::Validation, "generation id must be numeric"))?;
        let mut meta = self.read_authority_metadata()?;
        if let Some(exp) = opts.expected_revision
            && meta.revision != exp
        {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "state revision changed before rollback",
            ));
        }
        let gen_path = self
            .root
            .join("generations")
            .join(format!("{gen_num}.json"));
        // Read once: the retention may remove the file while the rollback runs.
        let Some(raw_val) = read_json_if_exists::<serde_json::Value>(&gen_path)? else {
            return Err(xpanel_err(
                ErrorCode::NotFound,
                "generation snapshot not found",
            ));
        };
        let snap: StateSnapshot = serde_json::from_value(raw_val.clone()).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("malformed JSON in {}: {e}", gen_path.display()),
            )
        })?;
        // Rollback must not resurrect or remove a retained account, nor undo
        // a later restoration. Check before writing any file from the snapshot.
        let retained = |accounts: &[AccountRecord]| -> BTreeMap<_, _> {
            accounts
                .iter()
                .filter_map(|a| {
                    a.extra.trash.as_ref().map(|t| {
                        (
                            a.account.id.clone(),
                            (a.account.username.clone(), t.clone()),
                        )
                    })
                })
                .collect()
        };
        let current = self.list_account_records()?;
        if retained(&current) != retained(&snap.accounts) {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "generation crosses an account trash change",
            ));
        }
        // Its user, files and databases are gone: the records alone would be half an account.
        let mut deleted = xpanel_state::removed_accounts(&self.root)?;
        deleted.retain(|id| !current.iter().any(|a| a.account.id == *id));
        if snap
            .accounts
            .iter()
            .any(|a| deleted.contains(&a.account.id))
        {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                "this generation holds a permanently deleted account and cannot be restored",
            ));
        }

        let raw_array_by_key =
            |field: &str, key_field: &str| -> BTreeMap<String, serde_json::Value> {
                raw_val
                    .get(field)
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.get(key_field)
                                    .and_then(|k| k.as_str())
                                    .map(|k| (k.to_string(), item.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };

        let mut account_usernames_by_id: BTreeMap<String, String> = BTreeMap::new();
        let mut kept_usernames = BTreeSet::new();
        for acc in &snap.accounts {
            if !is_safe_segment(&acc.account.username) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "invalid account username '{}' in snapshot",
                        acc.account.username
                    ),
                ));
            }
            account_usernames_by_id.insert(acc.account.id.clone(), acc.account.username.clone());
            kept_usernames.insert(acc.account.username.clone());
        }

        // Server records
        let settings = self.server_record(ServerRecord::Settings);
        if let Some(raw_srv) = raw_val.get("server").filter(|v| v.is_object()) {
            atomic_write_json(&settings, raw_srv, 0o640)?;
        } else if let Some(srv) = &snap.server {
            atomic_write_json(&settings, srv, 0o640)?;
        } else {
            remove_file_if_exists(&settings)?;
        }

        if let Some(raw_fw) = raw_val.get("firewall").filter(|v| v.is_object()) {
            atomic_write_json(&self.server_record(ServerRecord::Firewall), raw_fw, 0o640)?;
        } else if let Some(fw) = &snap.firewall {
            atomic_write_json(&self.server_record(ServerRecord::Firewall), fw, 0o640)?;
        }

        let uid_allocator = self.root.join(paths::UID_ALLOCATOR_FILE);
        if let Some(raw_uid) = raw_val.get("uidAllocator").filter(|v| v.is_object())
            && let Ok(target_uids) = serde_json::from_value::<UidAllocatorState>(raw_uid.clone())
        {
            let current_uids: Option<UidAllocatorState> = read_json_if_exists(&uid_allocator)?;
            let merged = merge_uid_allocator_monotonically(current_uids.as_ref(), &target_uids);
            atomic_write_json(&uid_allocator, &merged, 0o640)?;
        }

        let ip_pool = self.server_record(ServerRecord::IpPool);
        if !snap.ip_pool.is_empty() {
            if let Some(raw_pool) = raw_val
                .get("ipPool")
                .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            {
                atomic_write_json(&ip_pool, raw_pool, 0o640)?;
            } else {
                atomic_write_json(&ip_pool, &snap.ip_pool, 0o640)?;
            }
        } else {
            remove_file_if_exists(&ip_pool)?;
        }

        let ip_ranges = self.server_record(ServerRecord::Ipv6Ranges);
        if let Some(raw_ranges) = raw_val
            .get("ipv6Ranges")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        {
            atomic_write_json(&ip_ranges, raw_ranges, 0o640)?;
        } else {
            remove_file_if_exists(&ip_ranges)?;
        }

        let mail_ips = self.server_record(ServerRecord::MailIps);
        if let Some(raw_mail_ips) = raw_val.get("mailIpConfig").filter(|v| v.is_object()) {
            atomic_write_json(&mail_ips, raw_mail_ips, 0o640)?;
        } else {
            remove_file_if_exists(&mail_ips)?;
        }

        // Resellers: a folder each, holding its plans and feature lists.
        let mut reseller_usernames_by_id: BTreeMap<&str, &str> = BTreeMap::new();
        for r in &snap.resellers {
            if !is_safe_segment(&r.username) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    format!("invalid reseller username '{}' in snapshot", r.username),
                ));
            }
            reseller_usernames_by_id.insert(r.id.as_str(), r.username.as_str());
        }
        for (existing_username, existing_dir) in
            list_subdirs(&self.root.join(paths::RESELLERS_DIR))?
        {
            if !snap
                .resellers
                .iter()
                .any(|r| r.username == existing_username)
            {
                remove_dir_if_exists(&existing_dir)?;
            }
        }
        let raw_resellers = raw_array_by_key("resellers", "id");
        for r in &snap.resellers {
            let val = raw_resellers
                .get(&r.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(r).unwrap_or(serde_json::Value::Null));
            atomic_write_json(
                &self.root.join(paths::reseller_file(&r.username)),
                &val,
                0o640,
            )?;
        }
        let owner_scope = |owner_id: Option<&str>, what: &str, id: &str| match owner_id {
            None => Ok(Scope::Server),
            Some(rid) => reseller_usernames_by_id
                .get(rid)
                .map(|u| Scope::Reseller(u))
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        format!("{what} {id} references unknown reseller {rid}"),
                    )
                }),
        };
        let owner_scopes: Vec<Scope> = std::iter::once(Scope::Server)
            .chain(snap.resellers.iter().map(|r| Scope::Reseller(&r.username)))
            .collect();

        let raw_fl = raw_array_by_key("featureLists", "id");
        let mut fl_items: BTreeMap<String, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for fl in &snap.feature_lists {
            let val = raw_fl
                .get(&fl.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(fl).unwrap_or(serde_json::Value::Null));
            let scope = owner_scope(fl.owner_id.as_deref(), "feature list", &fl.id)?;
            fl_items
                .entry(paths::feature_lists_dir(scope))
                .or_default()
                .push((format!("{}.json", fl.id), val));
        }
        let raw_plans = raw_array_by_key("plans", "id");
        let mut plan_items: BTreeMap<String, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for p in &snap.plans {
            let val = raw_plans
                .get(&p.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(p).unwrap_or(serde_json::Value::Null));
            let scope = owner_scope(p.owner_id.as_deref(), "plan", &p.id)?;
            plan_items
                .entry(paths::plans_dir(scope))
                .or_default()
                .push((format!("{}.json", p.id), val));
        }
        for &scope in &owner_scopes {
            for (dir, items) in [
                (paths::feature_lists_dir(scope), &fl_items),
                (paths::plans_dir(scope), &plan_items),
            ] {
                let files = items.get(&dir).map_or(&[][..], Vec::as_slice);
                sync_json_dir(&self.root.join(dir), files, 0o640)?;
            }
        }

        // Zones and certificates: in the folder of their account, the server's when none.
        let account_scope = |account_id: Option<&str>, what: &str, id: &str| match account_id {
            None => Ok(Scope::Server),
            Some(aid) => account_usernames_by_id
                .get(aid)
                .map(|u| Scope::Account(u))
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        format!("{what} {id} references unknown account {aid}"),
                    )
                }),
        };
        let raw_certs = raw_array_by_key("certificates", "id");
        let mut cert_items: BTreeMap<String, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for c in &snap.certificates {
            let val = raw_certs
                .get(&c.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(c).unwrap_or(serde_json::Value::Null));
            let scope = account_scope(c.account_id.as_deref(), "certificate", &c.id)?;
            cert_items
                .entry(paths::certificates_dir(scope))
                .or_default()
                .push((format!("{}.json", c.id), val));
        }
        let raw_zones = raw_array_by_key("zones", "name");
        let mut zone_items: BTreeMap<String, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for z in &snap.zones {
            let val = raw_zones
                .get(&z.name)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(z).unwrap_or(serde_json::Value::Null));
            let scope = account_scope(z.account_id.as_deref(), "zone", &z.name)?;
            zone_items
                .entry(paths::zones_dir(scope))
                .or_default()
                .push((format!("{}.json", z.name), val));
        }
        let holding_scopes: Vec<Scope> = std::iter::once(Scope::Server)
            .chain(
                snap.accounts
                    .iter()
                    .map(|a| Scope::Account(&a.account.username)),
            )
            .collect();
        for &scope in &holding_scopes {
            for (dir, items) in [
                (paths::certificates_dir(scope), &cert_items),
                (paths::zones_dir(scope), &zone_items),
            ] {
                let files = items.get(&dir).map_or(&[][..], Vec::as_slice);
                sync_json_dir(&self.root.join(dir), files, 0o640)?;
            }
        }

        let acl_items: Vec<(String, serde_json::Value)> = raw_val
            .get("aclLists")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        item.get("name")
                            .and_then(|n| n.as_str())
                            .map(|name| (format!("{name}.json"), item.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        sync_json_dir(&self.root.join(paths::acl_lists_dir()), &acl_items, 0o640)?;

        // Per-account directories
        for (existing_username, existing_dir) in
            list_subdirs(&self.root.join(xpanel_state::paths::ACCOUNTS_DIR))?
        {
            if !kept_usernames.contains(&existing_username) {
                remove_dir_if_exists(&existing_dir)?;
            }
        }

        let raw_accounts = raw_array_by_key("accounts", "id");
        let raw_domains = raw_array_by_key("domains", "id");
        let raw_users = raw_array_by_key("serviceUsers", "id");
        let raw_dbs = raw_array_by_key("databases", "id");
        let raw_db_users = raw_array_by_key("databaseUsers", "id");
        let raw_crons = raw_array_by_key("cronJobs", "id");

        let mut domains_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for d in &snap.domains {
            let username = account_usernames_by_id.get(&d.account_id).ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "domain {} references unknown account {}",
                        d.id, d.account_id
                    ),
                )
            })?;
            let val = raw_domains
                .get(&d.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(d).unwrap_or(serde_json::Value::Null));
            domains_by_acc
                .entry(username.as_str())
                .or_default()
                .push((format!("{}.json", d.name), val));
        }

        let mut users_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for u in &snap.service_users {
            let username = account_usernames_by_id.get(&u.account_id).ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "service user {} references unknown account {}",
                        u.id, u.account_id
                    ),
                )
            })?;
            let val = raw_users
                .get(&u.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(u).unwrap_or(serde_json::Value::Null));
            users_by_acc
                .entry(username.as_str())
                .or_default()
                .push((format!("{}.json", u.id), val));
        }

        let has_separate_pg = raw_val
            .get("postgresqlDatabases")
            .and_then(|v| v.as_array())
            .is_some()
            || raw_val
                .get("postgresqlUsers")
                .and_then(|v| v.as_array())
                .is_some();

        let mut dbs_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        let mut pg_dbs_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for db in &snap.databases {
            let username = account_usernames_by_id.get(&db.account_id).ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "database {} references unknown account {}",
                        db.id, db.account_id
                    ),
                )
            })?;
            let val = raw_dbs
                .get(&db.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(db).unwrap_or(serde_json::Value::Null));
            if !has_separate_pg && db.engine.eq_ignore_ascii_case("postgresql") {
                pg_dbs_by_acc
                    .entry(username.as_str())
                    .or_default()
                    .push((format!("{}.json", db.name), val));
            } else {
                dbs_by_acc
                    .entry(username.as_str())
                    .or_default()
                    .push((format!("{}.json", db.name), val));
            }
        }
        if let Some(raw_pg_dbs) = raw_val
            .get("postgresqlDatabases")
            .and_then(|v| v.as_array())
        {
            for item in raw_pg_dbs {
                if let (Some(aid), Some(name)) = (
                    item.get("accountId").and_then(|v| v.as_str()),
                    item.get("name").and_then(|v| v.as_str()),
                ) && let Some(username) = account_usernames_by_id.get(aid)
                {
                    pg_dbs_by_acc
                        .entry(username.as_str())
                        .or_default()
                        .push((format!("{name}.json"), item.clone()));
                }
            }
        }

        let mut db_users_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        let mut pg_users_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        for dbu in &snap.database_users {
            let username = account_usernames_by_id
                .get(&dbu.account_id)
                .ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::Validation,
                        format!(
                            "database user {} references unknown account {}",
                            dbu.id, dbu.account_id
                        ),
                    )
                })?;
            let val = raw_db_users
                .get(&dbu.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(dbu).unwrap_or(serde_json::Value::Null));
            if !has_separate_pg && dbu.engine.eq_ignore_ascii_case("postgresql") {
                pg_users_by_acc
                    .entry(username.as_str())
                    .or_default()
                    .push((format!("{}.json", dbu.name), val));
            } else {
                db_users_by_acc
                    .entry(username.as_str())
                    .or_default()
                    .push((format!("{}.json", dbu.name), val));
            }
        }
        if let Some(raw_pg_users) = raw_val.get("postgresqlUsers").and_then(|v| v.as_array()) {
            for item in raw_pg_users {
                if let (Some(aid), Some(name)) = (
                    item.get("accountId").and_then(|v| v.as_str()),
                    item.get("name").and_then(|v| v.as_str()),
                ) && let Some(username) = account_usernames_by_id.get(aid)
                {
                    pg_users_by_acc
                        .entry(username.as_str())
                        .or_default()
                        .push((format!("{name}.json"), item.clone()));
                }
            }
        }

        let mut userdata_by_acc: BTreeMap<&str, Vec<(String, serde_json::Value)>> = BTreeMap::new();
        if let Some(raw_cfgs) = raw_val
            .get("domainCustomConfigs")
            .and_then(|v| v.as_array())
        {
            for item in raw_cfgs {
                if let (Some(aid), Some(did)) = (
                    item.get("accountId").and_then(|v| v.as_str()),
                    item.get("domainId").and_then(|v| v.as_str()),
                ) && let Some(username) = account_usernames_by_id.get(aid)
                {
                    userdata_by_acc
                        .entry(username.as_str())
                        .or_default()
                        .push((format!("{did}.json"), item.clone()));
                }
            }
        }

        let mut crons_by_acc: BTreeMap<&str, Vec<serde_json::Value>> = BTreeMap::new();
        for cj in &snap.cron_jobs {
            let username = account_usernames_by_id.get(&cj.account_id).ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "cron job {} references unknown account {}",
                        cj.id, cj.account_id
                    ),
                )
            })?;
            let val = raw_crons
                .get(&cj.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(cj).unwrap_or(serde_json::Value::Null));
            crons_by_acc.entry(username.as_str()).or_default().push(val);
        }

        for acc in &snap.accounts {
            let uname = acc.account.username.as_str();
            let acc_val = raw_accounts
                .get(&acc.account.id)
                .cloned()
                .unwrap_or_else(|| serde_json::to_value(acc).unwrap_or(serde_json::Value::Null));
            atomic_write_json(
                &self.root.join(xpanel_state::paths::account_file(uname)),
                &acc_val,
                0o640,
            )?;

            sync_json_dir(
                &self
                    .root
                    .join(xpanel_state::paths::account_domains_dir(uname)),
                domains_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self
                    .root
                    .join(xpanel_state::paths::account_users_dir(uname)),
                users_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self.root.join(xpanel_state::paths::account_databases_dir(
                    uname,
                    xpanel_state::paths::DatabaseEngine::Mariadb,
                )),
                dbs_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self
                    .root
                    .join(xpanel_state::paths::account_database_users_dir(
                        uname,
                        xpanel_state::paths::DatabaseEngine::Mariadb,
                    )),
                db_users_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self.root.join(xpanel_state::paths::account_databases_dir(
                    uname,
                    xpanel_state::paths::DatabaseEngine::Postgresql,
                )),
                pg_dbs_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self
                    .root
                    .join(xpanel_state::paths::account_database_users_dir(
                        uname,
                        xpanel_state::paths::DatabaseEngine::Postgresql,
                    )),
                pg_users_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;
            sync_json_dir(
                &self
                    .root
                    .join(xpanel_state::paths::account_userdata_dir(uname)),
                userdata_by_acc.get(uname).map_or(&[][..], Vec::as_slice),
                0o640,
            )?;

            let cron_path = self.root.join(xpanel_state::paths::account_cron(uname));
            if let Some(jobs) = crons_by_acc.get(uname).filter(|j| !j.is_empty()) {
                atomic_write_json(&cron_path, jobs, 0o640)?;
            } else {
                remove_file_if_exists(&cron_path)?;
            }
        }

        // Mail routing: every record in the files of the account that owns it.
        let routing_val = raw_val
            .get("mailRouting")
            .filter(|v| v.is_object())
            .or(snap.mail_routing.as_ref());
        let routing: xpanel_state::MailRoutingState = match routing_val {
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!("generation snapshot holds unreadable mail routing: {e}"),
                )
            })?,
            None => xpanel_state::MailRoutingState::default(),
        };
        let owners = xpanel_state::account_mail::MailOwners::new(
            snap.accounts
                .iter()
                .map(|a| (a.account.id.as_str(), a.account.username.as_str())),
            snap.domains
                .iter()
                .map(|d| (d.name.as_str(), d.account_id.as_str())),
        );
        let mail_files = xpanel_state::account_mail::split(&routing, &owners)?.files;
        for (rel, value) in &mail_files {
            atomic_write_json(
                &self.root.join(rel),
                value,
                xpanel_state::account_mail::MAIL_FILE_MODE,
            )?;
        }
        for rel in xpanel_state::account_mail::existing_files(&self.root)? {
            if !mail_files.contains_key(&rel) {
                remove_file_if_exists(&self.root.join(rel))?;
            }
        }

        meta.revision = meta.revision.saturating_add(1);
        meta.updated_at = now_iso_utc();
        atomic_write_json(&self.root.join("authority.json"), &meta, 0o640)?;
        Ok(())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentDbTables {
    #[serde(default)]
    principals: Vec<PrincipalRecord>,
    #[serde(default)]
    generations: Vec<ConfigGenerationRecord>,
    #[serde(default)]
    upgrades: Vec<UpgradeRecord>,
    #[serde(default)]
    jobs: Vec<DurableJobRecord>,
    #[serde(default)]
    audit_log: Vec<AuditFileRecord>,
    #[serde(default)]
    host_metrics: Vec<serde_json::Value>,
    #[serde(default)]
    account_metrics: Vec<serde_json::Value>,
}

/// Durable operational store backing `AgentDbPort`.
/// Stores operational records under `<state_root>/agent-runtime/` with `flock` + hash-chained audit.
/// When `xpanel-db` SQLite handle is integrated, it implements `AgentDbPort` cleanly.
pub struct LocalAgentDb {
    runtime_dir: PathBuf,
    guard: Mutex<()>,
}

impl LocalAgentDb {
    pub fn new(db_path: &Path, state_root: &Path) -> Self {
        let runtime_dir = if db_path == Path::new(":memory:") {
            state_root.join("agent-runtime")
        } else {
            db_path.parent().unwrap_or(state_root).join("agent-runtime")
        };
        Self {
            runtime_dir,
            guard: Mutex::new(()),
        }
    }

    fn tables_path(&self) -> PathBuf {
        self.runtime_dir.join("operational.json")
    }

    fn read_tables_sync(&self) -> Result<AgentDbTables> {
        Ok(read_json_if_exists(&self.tables_path())?.unwrap_or_default())
    }

    fn write_tables_sync(&self, tables: &AgentDbTables) -> Result<()> {
        atomic_write_json(&self.tables_path(), tables, 0o600)
    }

    fn compute_audit_hash(
        seq: u64,
        event_uid: &str,
        at: &str,
        entry: &NewAuditEntry,
        prev_hash: &str,
    ) -> String {
        let mut hasher = Sha256::new();
        let outcome = match entry.outcome {
            AuditOutcome::Ok => "ok",
            AuditOutcome::Denied => "denied",
            AuditOutcome::Failed => "failed",
        };
        let detail_json = serde_json::to_string(&entry.detail).unwrap_or_else(|_| "{}".to_string());
        let payload = format!(
            "{seq}\0{event_uid}\0{at}\0{}\0{}\0{}\0{}\0{outcome}\0{detail_json}\0{prev_hash}",
            entry.actor,
            entry.principal_id.as_deref().unwrap_or(""),
            entry.ip.as_deref().unwrap_or(""),
            entry.action,
        );
        hasher.update(payload.as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.target.as_bytes());
        hasher.finalize_hex()
    }
}

impl AgentDbPort for LocalAgentDb {
    fn get_principal(&self, id: &str) -> BoxFuture<'_, Result<Option<PrincipalRecord>>> {
        let id = id.to_string();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            if let Some(p) = tables.principals.into_iter().find(|p| p.id == id) {
                return Ok(Some(p));
            }
            // Also consult state_root/principals.json if provisioned by API.
            let fallback: Vec<PrincipalRecord> = read_json_if_exists(
                &self
                    .runtime_dir
                    .parent()
                    .unwrap_or(&self.runtime_dir)
                    .join("state/principals.json"),
            )?
            .unwrap_or_default();
            Ok(fallback.into_iter().find(|p| p.id == id))
        })
    }

    fn latest_active_generation(&self) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            Ok(tables
                .generations
                .into_iter()
                .filter(|g| g.status == GenerationStatus::Active)
                .max_by_key(|g| g.id))
        })
    }

    fn get_generation(&self, id: u64) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            Ok(tables.generations.into_iter().find(|g| g.id == id))
        })
    }

    fn list_generations(&self, limit: usize) -> BoxFuture<'_, Result<Vec<ConfigGenerationRecord>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut gens = self.read_tables_sync()?.generations;
            gens.sort_by_key(|g| std::cmp::Reverse(g.id));
            gens.truncate(limit);
            Ok(gens)
        })
    }

    fn generation_identities(&self) -> BoxFuture<'_, Result<Vec<GenerationIdentity>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            Ok(self
                .read_tables_sync()?
                .generations
                .into_iter()
                .map(|g| GenerationIdentity {
                    id: g.id,
                    status: g.status,
                    checksum: g.checksum,
                })
                .collect())
        })
    }

    fn remove_generations(&self, ids: Vec<u64>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            tables
                .generations
                .retain(|g| g.status == GenerationStatus::Active || !ids.contains(&g.id));
            self.write_tables_sync(&tables)
        })
    }

    fn create_generation(
        &self,
        checksum: &str,
        actor: &str,
    ) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let checksum = checksum.to_string();
        let actor = actor.to_string();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let next_id = tables.generations.iter().map(|g| g.id).max().unwrap_or(0) + 1;
            let record = ConfigGenerationRecord {
                id: next_id,
                checksum,
                status: GenerationStatus::Pending,
                actor,
                created_at: now_iso_utc(),
                tested_at: None,
                activated_at: None,
                failed_at: None,
                rolled_back_at: None,
                error: None,
            };
            tables.generations.push(record.clone());
            self.write_tables_sync(&tables)?;
            Ok(record)
        })
    }

    fn mark_tested(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let gen_rec = tables
                .generations
                .iter_mut()
                .find(|g| g.id == id)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "generation not found"))?;
            gen_rec.status = GenerationStatus::Tested;
            gen_rec.tested_at = Some(now_iso_utc());
            let cloned = gen_rec.clone();
            self.write_tables_sync(&tables)?;
            Ok(cloned)
        })
    }

    fn activate_generation(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let now = now_iso_utc();
            for item in &mut tables.generations {
                if item.status == GenerationStatus::Active && item.id != id {
                    item.status = GenerationStatus::Superseded;
                }
            }
            let gen_rec = tables
                .generations
                .iter_mut()
                .find(|g| g.id == id)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "generation not found"))?;
            gen_rec.status = GenerationStatus::Active;
            gen_rec.activated_at = Some(now);
            let cloned = gen_rec.clone();
            self.write_tables_sync(&tables)?;
            Ok(cloned)
        })
    }

    fn mark_failed(&self, id: u64, error: &str) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let error = error.to_string();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let gen_rec = tables
                .generations
                .iter_mut()
                .find(|g| g.id == id)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "generation not found"))?;
            gen_rec.status = GenerationStatus::Failed;
            gen_rec.failed_at = Some(now_iso_utc());
            gen_rec.error = Some(error);
            let cloned = gen_rec.clone();
            self.write_tables_sync(&tables)?;
            Ok(cloned)
        })
    }

    fn mark_rolled_back(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let gen_rec = tables
                .generations
                .iter_mut()
                .find(|g| g.id == id)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "generation not found"))?;
            gen_rec.status = GenerationStatus::RolledBack;
            gen_rec.rolled_back_at = Some(now_iso_utc());
            let cloned = gen_rec.clone();
            self.write_tables_sync(&tables)?;
            Ok(cloned)
        })
    }

    fn append_audit(&self, entry: NewAuditEntry) -> BoxFuture<'_, Result<AuditFileRecord>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            let seq = tables.audit_log.last().map(|r| r.seq + 1).unwrap_or(1);
            let prev_hash = tables
                .audit_log
                .last()
                .map(|r| r.entry_hash.clone())
                .unwrap_or_else(|| GENESIS_AUDIT_HASH.to_string());
            let event_uid = uuid::Uuid::new_v4().to_string();
            let id = event_uid.clone();
            let at = now_iso_utc();
            let entry_hash = Self::compute_audit_hash(seq, &event_uid, &at, &entry, &prev_hash);
            let record = AuditFileRecord {
                seq,
                event_uid,
                id,
                at,
                actor: entry.actor,
                principal_id: entry.principal_id,
                ip: entry.ip,
                action: entry.action,
                target: entry.target,
                detail: entry.detail,
                outcome: entry.outcome,
                prev_hash,
                entry_hash,
            };
            tables.audit_log.push(record.clone());
            if tables.audit_log.len() > 2000 {
                let drain = tables.audit_log.len() - 2000;
                tables.audit_log.drain(0..drain);
            }
            self.write_tables_sync(&tables)?;
            Ok(record)
        })
    }

    fn audit_log_readable(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            self.read_tables_sync().is_ok()
        })
    }

    fn list_upgrades(&self, limit: usize) -> BoxFuture<'_, Result<Vec<UpgradeRecord>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            let mut rows = tables.upgrades;
            rows.reverse();
            rows.truncate(limit);
            Ok(rows)
        })
    }

    fn list_upgrade_audit(&self, limit: usize) -> BoxFuture<'_, Result<Vec<AuditFileRecord>>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            let mut rows: Vec<_> = tables
                .audit_log
                .into_iter()
                .filter(|r| r.action.starts_with("upgrade."))
                .collect();
            rows.reverse();
            rows.truncate(limit);
            Ok(rows)
        })
    }

    fn record_host_metrics(
        &self,
        at: &str,
        observation: &HostMetricsObservation,
    ) -> BoxFuture<'_, Result<()>> {
        let at = at.to_string();
        let obs = observation.clone();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            tables.host_metrics.push(serde_json::json!({
                "at": at,
                "kind": "host",
                "observation": obs,
            }));
            if tables.host_metrics.len() > 10_080 {
                let drain = tables.host_metrics.len() - 10_080;
                tables.host_metrics.drain(0..drain);
            }
            self.write_tables_sync(&tables)
        })
    }

    fn prune_metrics_history(&self, older_than_iso: &str) -> BoxFuture<'_, Result<()>> {
        let cutoff = older_than_iso.to_string();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            tables.host_metrics.retain(|row| {
                row.get("at")
                    .and_then(|v| v.as_str())
                    .map(|at| at >= cutoff.as_str())
                    .unwrap_or(true)
            });
            self.write_tables_sync(&tables)
        })
    }

    fn record_account_metrics(
        &self,
        account_id: &str,
        at: &str,
        metrics: &serde_json::Value,
    ) -> BoxFuture<'_, Result<()>> {
        let account_id = account_id.to_string();
        let at = at.to_string();
        let metrics = metrics.clone();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            tables.account_metrics.push(serde_json::json!({
                "accountId": account_id,
                "at": at,
                "metrics": metrics,
            }));
            if tables.account_metrics.len() > 10_000 {
                let drain = tables.account_metrics.len() - 10_000;
                tables.account_metrics.drain(0..drain);
            }
            self.write_tables_sync(&tables)
        })
    }

    fn get_durable_job(&self, id: &str) -> BoxFuture<'_, Result<Option<DurableJobRecord>>> {
        let id = id.to_string();
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            Ok(tables.jobs.into_iter().find(|j| j.id == id))
        })
    }

    fn list_durable_jobs(
        &self,
        kind_prefix: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<DurableJobRecord>>> {
        let kind_prefix = kind_prefix.map(str::to_string);
        let status = status.map(str::to_string);
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            let mut rows: Vec<_> = tables
                .jobs
                .into_iter()
                .filter(|j| {
                    kind_prefix
                        .as_deref()
                        .map(|p| j.kind.starts_with(p))
                        .unwrap_or(true)
                        && status.as_deref().map(|s| j.status == s).unwrap_or(true)
                })
                .collect();
            rows.reverse();
            rows.truncate(limit);
            Ok(rows)
        })
    }

    fn enqueue_durable_job(
        &self,
        job: DurableJobRecord,
    ) -> BoxFuture<'_, Result<(DurableJobRecord, bool)>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            if let Some(ref key) = job.idempotency_key
                && let Some(existing) = tables
                    .jobs
                    .iter()
                    .find(|j| j.idempotency_key.as_deref() == Some(key.as_str()))
            {
                return Ok((existing.clone(), true));
            }
            tables.jobs.push(job.clone());
            self.write_tables_sync(&tables)?;
            Ok((job, false))
        })
    }

    fn update_durable_job(&self, job: DurableJobRecord) -> BoxFuture<'_, Result<DurableJobRecord>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let mut tables = self.read_tables_sync()?;
            if let Some(slot) = tables.jobs.iter_mut().find(|j| j.id == job.id) {
                *slot = job.clone();
            } else {
                tables.jobs.push(job.clone());
            }
            self.write_tables_sync(&tables)?;
            Ok(job)
        })
    }

    fn host_operation_in_flight(&self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let _lock = self.guard.lock().await;
            let tables = self.read_tables_sync()?;
            Ok(tables
                .jobs
                .iter()
                .any(|j| j.status == "running" || j.status == "queued"))
        })
    }

    fn current_schema_version(&self) -> BoxFuture<'_, Result<usize>> {
        Box::pin(async move { Ok(OPERATIONAL_SCHEMA_VERSION) })
    }

    fn reindex_from_state(&self, _snapshot: &StateSnapshot) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { Ok(()) })
    }
}
