//! Atomic desired-state JSON store (`/var/lib/xpanel/state/`) with `flock` writer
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
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;
use xpanel_core::{Account, AuditOutcome, ErrorCode, GENESIS_AUDIT_HASH, Result};
use xpanel_db::{AuditFileRecord, NewAuditEntry, OPERATIONAL_SCHEMA_VERSION};
use xpanel_state::{
    DesiredStateStore, GenerationStatus, MutationOptions, StateAuthorityMetadata, WriterLease,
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

pub fn atomic_write_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        xpanel_err(ErrorCode::Validation, "atomic write requires parent directory")
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("unable to create parent dir {}: {e}", parent.display()),
        )
    })?;
    let target_owner = if unsafe { libc::geteuid() } == 0 {
        fs::symlink_metadata(path)
            .ok()
            .or_else(|| fs::symlink_metadata(parent).ok())
            .filter(|m| m.uid() != 0 || m.gid() != 0)
            .map(|m| (m.uid(), m.gid()))
    } else {
        None
    };
    let tmp = parent.join(format!(".tmp-{}.part", uuid::Uuid::new_v4()));
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut f = opts.open(&tmp).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("unable to create temp file {}: {e}", tmp.display()),
            )
        })?;
        if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed writing temp file {}: {e}", tmp.display()),
            ));
        }
    }
    if let Some((uid, gid)) = target_owner {
        if let Ok(ctmp) = CString::new(tmp.as_os_str().as_bytes()) {
            unsafe {
                libc::lchown(ctmp.as_ptr(), uid, gid);
            }
        }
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

#[derive(Debug, Clone)]
pub struct FileDesiredStateStore {
    root: PathBuf,
}

impl FileDesiredStateStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn acquire_writer_lock(&self) -> Result<FileWriterLease> {
        fs::create_dir_all(&self.root).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed creating state root: {e}"),
            )
        })?;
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
        if unsafe { libc::geteuid() } == 0 {
            if let Ok(pmeta) = fs::symlink_metadata(&self.root) {
                if pmeta.uid() != 0 || pmeta.gid() != 0 {
                    if let Ok(cpath) = CString::new(lock_path.as_os_str().as_bytes()) {
                        unsafe {
                            libc::lchown(cpath.as_ptr(), pmeta.uid(), pmeta.gid());
                        }
                    }
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o660));
                }
            }
        }
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "failed to acquire exclusive state writer lock",
            ));
        }
        let meta = self.read_authority_metadata().unwrap_or(StateAuthorityMetadata {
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

    pub fn read_snapshot(&self) -> Result<StateSnapshot> {
        let authority = self.read_authority_metadata().ok();
        let revision = authority.as_ref().map(|a| a.revision).unwrap_or(0);
        let accounts: Vec<AccountRecord> =
            read_json_if_exists(&self.root.join("accounts.json"))?.unwrap_or_default();
        let plans: Vec<PlanRecord> =
            read_json_if_exists(&self.root.join("plans.json"))?.unwrap_or_default();
        let resellers: Vec<ResellerRecord> =
            read_json_if_exists(&self.root.join("resellers.json"))?.unwrap_or_default();
        let feature_lists: Vec<FeatureListRecord> =
            read_json_if_exists(&self.root.join("feature-lists.json"))?.unwrap_or_default();
        let domains: Vec<DomainRecord> =
            read_json_if_exists(&self.root.join("domains.json"))?.unwrap_or_default();
        let service_users: Vec<ServiceUserRecord> =
            read_json_if_exists(&self.root.join("service-users.json"))?.unwrap_or_default();
        let databases: Vec<DatabaseRecord> =
            read_json_if_exists(&self.root.join("databases.json"))?.unwrap_or_default();
        let database_users: Vec<DatabaseUserRecord> =
            read_json_if_exists(&self.root.join("database-users.json"))?.unwrap_or_default();
        let zones: Vec<DnsZoneRecord> =
            read_json_if_exists(&self.root.join("dns-zones.json"))?.unwrap_or_default();
        let certificates: Vec<CertificateRecord> =
            read_json_if_exists(&self.root.join("certificates.json"))?.unwrap_or_default();
        let cron_jobs: Vec<CronJobRecord> =
            read_json_if_exists(&self.root.join("cron-jobs.json"))?.unwrap_or_default();
        let server: Option<crate::ports::ServerRecord> =
            read_json_if_exists(&self.root.join("server.json"))?;
        let firewall: Option<serde_json::Value> =
            read_json_if_exists(&self.root.join("firewall.json"))?;
        let ip_pool: Vec<crate::ports::IpPoolEntry> =
            read_json_if_exists(&self.root.join("ip-pool.json"))?.unwrap_or_default();
        let mail_routing: Option<serde_json::Value> =
            read_json_if_exists(&self.root.join("mail-routing.json"))?;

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
        Ok(read_json_if_exists(&self.root.join("accounts.json"))?.unwrap_or_default())
    }

    pub fn get_account(&self, id: &str) -> Result<Option<AccountRecord>> {
        Ok(self
            .list_account_records()?
            .into_iter()
            .find(|a| a.account.id == id))
    }

    pub fn get_account_by_username(&self, username: &str) -> Result<Option<AccountRecord>> {
        Ok(self
            .list_account_records()?
            .into_iter()
            .find(|a| a.account.username == username))
    }

    pub fn get_plan(&self, id: &str) -> Result<Option<PlanRecord>> {
        let plans: Vec<PlanRecord> =
            read_json_if_exists(&self.root.join("plans.json"))?.unwrap_or_default();
        Ok(plans.into_iter().find(|p| p.id == id))
    }

    pub fn get_reseller(&self, id: &str) -> Result<Option<ResellerRecord>> {
        let resellers: Vec<ResellerRecord> =
            read_json_if_exists(&self.root.join("resellers.json"))?.unwrap_or_default();
        Ok(resellers.into_iter().find(|r| r.id == id))
    }

    pub fn get_feature_list(&self, id: &str) -> Result<Option<FeatureListRecord>> {
        let lists: Vec<FeatureListRecord> =
            read_json_if_exists(&self.root.join("feature-lists.json"))?.unwrap_or_default();
        Ok(lists.into_iter().find(|f| f.id == id))
    }

    pub fn list_domains(&self, account_id: Option<&str>) -> Result<Vec<DomainRecord>> {
        let domains: Vec<DomainRecord> =
            read_json_if_exists(&self.root.join("domains.json"))?.unwrap_or_default();
        Ok(match account_id {
            Some(aid) => domains.into_iter().filter(|d| d.account_id == aid).collect(),
            None => domains,
        })
    }

    pub fn get_domain(&self, id: &str) -> Result<Option<DomainRecord>> {
        Ok(self.list_domains(None)?.into_iter().find(|d| d.id == id))
    }

    pub fn get_service_user_by_login(&self, login: &str) -> Result<Option<ServiceUserRecord>> {
        let users: Vec<ServiceUserRecord> =
            read_json_if_exists(&self.root.join("service-users.json"))?.unwrap_or_default();
        Ok(users
            .into_iter()
            .find(|u| u.login.eq_ignore_ascii_case(login)))
    }

    pub fn list_service_users(&self, account_id: &str) -> Result<Vec<ServiceUserRecord>> {
        let users: Vec<ServiceUserRecord> =
            read_json_if_exists(&self.root.join("service-users.json"))?.unwrap_or_default();
        Ok(users
            .into_iter()
            .filter(|u| u.account_id == account_id)
            .collect())
    }

    pub fn list_databases(&self, account_id: &str) -> Result<Vec<DatabaseRecord>> {
        let dbs: Vec<DatabaseRecord> =
            read_json_if_exists(&self.root.join("databases.json"))?.unwrap_or_default();
        Ok(dbs
            .into_iter()
            .filter(|d| d.account_id == account_id)
            .collect())
    }

    pub fn list_dns_zones(&self, account_id: Option<&str>) -> Result<Vec<DnsZoneRecord>> {
        let zones: Vec<DnsZoneRecord> =
            read_json_if_exists(&self.root.join("dns-zones.json"))?.unwrap_or_default();
        Ok(match account_id {
            Some(aid) => zones
                .into_iter()
                .filter(|z| z.account_id.as_deref() == Some(aid))
                .collect(),
            None => zones,
        })
    }

    pub fn get_server_settings(&self) -> Result<Option<ServerSettingsRecord>> {
        let srv: Option<crate::ports::ServerRecord> =
            read_json_if_exists(&self.root.join("server.json"))?;
        Ok(srv.map(|s| s.settings))
    }

    pub fn save_generation_snapshot(&self, gen_id: u64, snapshot: &StateSnapshot) -> Result<()> {
        let path = self
            .root
            .join("generations")
            .join("snapshots")
            .join(format!("gen-{gen_id}.json"));
        atomic_write_json(&path, snapshot, 0o600)
    }

    pub fn read_generation_snapshot(&self, gen_id: u64) -> Result<Option<StateSnapshot>> {
        let path = self
            .root
            .join("generations")
            .join("snapshots")
            .join(format!("gen-{gen_id}.json"));
        read_json_if_exists(&path)
    }

    pub fn set_bandwidth_limits(
        &self,
        changes: &[(String, Option<String>)],
        expected_revision: Option<u64>,
    ) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        let mut meta = self.read_authority_metadata().unwrap_or(StateAuthorityMetadata {
            committed_lease_id: None,
            revision: 0,
            fencing_token: 0,
            updated_at: now_iso_utc(),
            references: BTreeMap::new(),
            allocated_references: None,
        });
        if let Some(exp) = expected_revision {
            if meta.revision != exp {
                return Err(xpanel_err_detail(
                    ErrorCode::Conflict,
                    "state revision changed before bandwidth limits could be saved",
                    &[("stateChanged", serde_json::Value::Bool(false))],
                ));
            }
        }
        let mut accounts = self.list_account_records()?;
        for (account_id, month) in changes {
            if let Some(acc) = accounts.iter_mut().find(|a| &a.account.id == account_id) {
                acc.extra.bandwidth_limited_month = month.clone();
            }
        }
        atomic_write_json(&self.root.join("accounts.json"), &accounts, 0o640)?;
        meta.revision = meta.revision.saturating_add(1);
        meta.updated_at = now_iso_utc();
        atomic_write_json(&self.root.join("authority.json"), &meta, 0o640)?;
        Ok(())
    }

    pub fn restore_state_files(&self, files: &[(PathBuf, Vec<u8>, u32)]) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        for (rel, bytes, mode) in files {
            let target = self.root.join(rel);
            atomic_write_bytes(&target, bytes, *mode)?;
        }
        let mut meta = self.read_authority_metadata().unwrap_or(StateAuthorityMetadata {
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
        Ok(self
            .get_account_by_username(username)?
            .map(|r| r.account))
    }

    fn snapshot_generation(&self, generation_id: &str) -> Result<()> {
        let gen_num: u64 = generation_id.parse().map_err(|_| {
            xpanel_err(ErrorCode::Validation, "generation id must be numeric")
        })?;
        let snap = self.read_snapshot()?;
        self.save_generation_snapshot(gen_num, &snap)
    }

    fn rollback_generation(&self, generation_id: &str, opts: &MutationOptions) -> Result<()> {
        let _lease = self.acquire_writer_lock()?;
        let gen_num: u64 = generation_id.parse().map_err(|_| {
            xpanel_err(ErrorCode::Validation, "generation id must be numeric")
        })?;
        let mut meta = self.read_authority_metadata()?;
        if let Some(exp) = opts.expected_revision {
            if meta.revision != exp {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "state revision changed before rollback",
                ));
            }
        }
        let snap = self.read_generation_snapshot(gen_num)?.ok_or_else(|| {
            xpanel_err(ErrorCode::NotFound, "generation snapshot not found")
        })?;
        atomic_write_json(&self.root.join("accounts.json"), &snap.accounts, 0o640)?;
        atomic_write_json(&self.root.join("plans.json"), &snap.plans, 0o640)?;
        atomic_write_json(&self.root.join("resellers.json"), &snap.resellers, 0o640)?;
        atomic_write_json(
            &self.root.join("feature-lists.json"),
            &snap.feature_lists,
            0o640,
        )?;
        atomic_write_json(&self.root.join("domains.json"), &snap.domains, 0o640)?;
        atomic_write_json(
            &self.root.join("service-users.json"),
            &snap.service_users,
            0o640,
        )?;
        atomic_write_json(&self.root.join("databases.json"), &snap.databases, 0o640)?;
        atomic_write_json(
            &self.root.join("database-users.json"),
            &snap.database_users,
            0o640,
        )?;
        atomic_write_json(&self.root.join("dns-zones.json"), &snap.zones, 0o640)?;
        atomic_write_json(
            &self.root.join("certificates.json"),
            &snap.certificates,
            0o640,
        )?;
        atomic_write_json(&self.root.join("cron-jobs.json"), &snap.cron_jobs, 0o640)?;
        if let Some(srv) = &snap.server {
            atomic_write_json(&self.root.join("server.json"), srv, 0o640)?;
        }
        if let Some(fw) = &snap.firewall {
            atomic_write_json(&self.root.join("firewall.json"), fw, 0o640)?;
        }
        atomic_write_json(&self.root.join("ip-pool.json"), &snap.ip_pool, 0o640)?;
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
            db_path
                .parent()
                .unwrap_or(state_root)
                .join("agent-runtime")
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
            gens.sort_by(|a, b| b.id.cmp(&a.id));
            gens.truncate(limit);
            Ok(gens)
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
            if let Some(ref key) = job.idempotency_key {
                if let Some(existing) = tables
                    .jobs
                    .iter()
                    .find(|j| j.idempotency_key.as_deref() == Some(key.as_str()))
                {
                    return Ok((existing.clone(), true));
                }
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
