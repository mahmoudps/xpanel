//! Operational database adapter bridging `AgentDbPort` onto `xpanel_db::Db`.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use xpanel_core::{Account, ErrorCode, Id, Limit, Result, ShellAccess};
use xpanel_db::client::Db;
use xpanel_db::repos::audit::{AuditWriteOptions, append_audit, verify_audit_log_status};
use xpanel_db::repos::generations;
use xpanel_db::repos::jobs;
use xpanel_db::repos::metrics;
use xpanel_db::repos::official_references;
use xpanel_db::repos::principals;
use xpanel_db::repos::reindex::{
    self, IndexedPlanRow, IndexedResellerRow, ReindexDatabaseInput, ReindexDomainInput,
    ReindexServiceUserInput, ReindexSnapshot,
};
use xpanel_db::repos::upgrades;
use xpanel_db::{AuditFileRecord, NewAuditEntry};
use xpanel_state::GenerationStatus;
use xpanel_state::types::GenerationIdentity;

use crate::error::xpanel_err;
use crate::ports::{
    AgentDbPort, BoxFuture, ConfigGenerationRecord, DurableJobRecord, HostMetricsObservation,
    PrincipalRecord, StateSnapshot, UpgradeRecord, now_iso_utc,
};

#[derive(Clone)]
pub struct SqliteAgentDb {
    db: Db,
    db_path: PathBuf,
    sidecar_owner: Option<(u32, u32)>,
    audit_log_path: Option<PathBuf>,
}

impl SqliteAgentDb {
    pub fn open(db_path: &Path, _state_root: &Path) -> Result<Self> {
        let sidecar_owner = resolve_existing_or_parent_owner(db_path);
        let db = Db::open_path(db_path)?;
        apply_sqlite_memory_pragmas(&db)?;
        let _ = db.migrate()?;
        let _ = official_references::initialize_operational_metadata(&db)?;
        shrink_sqlite_memory(&db);
        sync_sqlite_sidecar_permissions(db_path, sidecar_owner);
        let audit_log_path = std::env::var("XPANEL_AUDIT_LOG_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        Ok(Self {
            db,
            db_path: db_path.to_path_buf(),
            sidecar_owner,
            audit_log_path,
        })
    }

    pub fn from_db(db: Db, audit_log_path: Option<PathBuf>) -> Self {
        let _ = apply_sqlite_memory_pragmas(&db);
        let db_path = PathBuf::from(db.canonical_path());
        let sidecar_owner = resolve_existing_or_parent_owner(&db_path);
        Self {
            db,
            db_path,
            sidecar_owner,
            audit_log_path,
        }
    }

    fn run_write<F, T>(&self, f: F) -> BoxFuture<'static, Result<T>>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db_path = self.db_path.clone();
        let owner = self.sidecar_owner;
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let res = f();
                sync_sqlite_sidecar_permissions(&db_path, owner);
                res
            })
            .await
            .map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("db worker panicked: {e}"),
                )
            })?
        })
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    fn audit_opts(&self) -> AuditWriteOptions {
        AuditWriteOptions {
            audit_log_file_path: self.audit_log_path.clone(),
            require_durable_file: false,
            fail_closed: false,
            allow_spool_on_index_failure: true,
        }
    }
}

fn resolve_existing_or_parent_owner(db_path: &Path) -> Option<(u32, u32)> {
    if db_path.as_os_str() == ":memory:" {
        return None;
    }
    if let Ok(meta) = fs::symlink_metadata(db_path) {
        return Some((meta.uid(), meta.gid()));
    }
    let parent = db_path.parent()?;
    let meta = fs::symlink_metadata(parent).ok()?;
    if meta.uid() != 0 || meta.gid() != 0 {
        Some((meta.uid(), meta.gid()))
    } else {
        None
    }
}

fn sync_sqlite_sidecar_permissions(db_path: &Path, owner: Option<(u32, u32)>) {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Some((uid, gid)) = owner else {
        return;
    };
    if db_path.as_os_str() == ":memory:" || (uid == 0 && gid == 0) {
        return;
    }
    let raw = db_path.to_string_lossy();
    let candidates = [
        db_path.to_path_buf(),
        PathBuf::from(format!("{raw}-wal")),
        PathBuf::from(format!("{raw}-shm")),
    ];
    for (idx, path) in candidates.iter().enumerate() {
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if (meta.uid() != uid || meta.gid() != gid)
            && let Ok(cpath) = CString::new(path.as_os_str().as_bytes())
        {
            unsafe {
                libc::lchown(cpath.as_ptr(), uid, gid);
            }
        }
        // Keep -wal/-shm (and newly root-created db) group-rw 0660 so xpanel:xpanel and root share cleanly.
        let mode = meta.permissions().mode() & 0o777;
        let needs_chmod = (idx > 0 && (mode & 0o660) != 0o660)
            || (idx == 0 && (mode & 0o660) != 0o660 && (mode & 0o640) != 0o640);
        if needs_chmod {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o660));
        }
    }
}

fn map_gen(g: generations::ConfigGeneration) -> ConfigGenerationRecord {
    let failed_at = if g.status == GenerationStatus::Failed {
        g.activated_at.clone()
    } else {
        None
    };
    ConfigGenerationRecord {
        id: g.id.max(0) as u64,
        checksum: g.checksum,
        status: g.status,
        actor: g.actor,
        created_at: g.created_at,
        tested_at: g.tested_at,
        activated_at: g.activated_at,
        failed_at,
        rolled_back_at: None,
        error: g.error,
    }
}

fn map_upgrade(u: upgrades::UpgradeRecord) -> UpgradeRecord {
    let status = serde_json::to_value(u.status)
        .ok()
        .and_then(|v| v.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "pending".to_string());
    let phase = u.phase.and_then(|p| {
        serde_json::to_value(p)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
    });
    UpgradeRecord {
        id: u.id,
        from_version: u.from_version,
        to_version: u.to_version,
        from_schema_version: u.from_schema_version.map(|v| v.max(0) as u64),
        to_schema_version: u.to_schema_version.map(|v| v.max(0) as u64),
        status,
        phase,
        error: u.error,
        actor: u.actor,
        created_at: u.created_at,
        started_at: u.started_at,
        finished_at: u.finished_at,
    }
}

fn map_durable_job(j: jobs::DurableJobRecord) -> DurableJobRecord {
    let status = serde_json::to_value(j.status)
        .ok()
        .and_then(|v| v.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "queued".to_string());
    let failure_class = j
        .failure_class
        .and_then(|fc| {
            serde_json::to_value(fc)
                .ok()
                .and_then(|v| v.as_str().map(ToString::to_string))
        })
        .or_else(|| {
            j.detail
                .get("failureClass")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        });
    let detail = serde_json::Value::Object(j.detail.into_iter().collect());
    let checkpoint = j
        .checkpoint_step
        .map(|step| serde_json::json!({ "step": step, "data": j.checkpoint_data }));
    DurableJobRecord {
        id: j.id,
        kind: j.kind,
        reference_code: j.reference_code,
        status,
        actor: j.actor,
        account_id: j.account_id,
        attempt: j.attempt.max(0) as u32,
        max_attempts: j.max_attempts.max(1) as u32,
        idempotency_key: j.idempotency_key,
        request_fingerprint: Some(j.request_fingerprint),
        summary: Some(j.summary),
        detail,
        checkpoint,
        fencing_token: u64::try_from(j.fencing_token).ok(),
        lease_owner: j.lease_owner,
        lease_expires_at: j.lease_expires_at,
        needs_attention: j.needs_attention,
        cancel_requested: j.cancel_requested,
        error: j.error,
        failure_class,
        created_at: j.created_at,
        updated_at: j.updated_at,
    }
}

pub(crate) fn run_blocking<F, T>(f: F) -> BoxFuture<'static, Result<T>>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    Box::pin(async move {
        tokio::task::spawn_blocking(f).await.map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("db worker panicked: {e}"),
            )
        })?
    })
}

/// The row of an account's sample; `None` for one without its counters.
fn account_sample(
    at: &str,
    account_id: Id,
    sample: &serde_json::Value,
) -> Option<metrics::NewMetricsSample> {
    let decimal = |key: &str| sample[key].as_f64().unwrap_or(0.0);
    let whole = |key: &str| sample[key].as_i64().unwrap_or(0);
    // AccountSliceMetrics holds instantaneous cgroup counters, not rates.
    Some(metrics::NewMetricsSample {
        at: Some(at.to_string()),
        scope: metrics::MetricsScope::Account,
        account_id: Some(account_id),
        cpu_percent: decimal("cpuPercent"),
        memory_mb: sample["memoryCurrentBytes"].as_u64()? as f64 / 1_048_576.0,
        disk_mb: decimal("diskMb"),
        bandwidth_bytes: whole("bandwidthBytes"),
        io_read_bps: whole("ioReadBps"),
        io_write_bps: whole("ioWriteBps"),
        processes: sample["pidsCurrent"].as_i64().filter(|n| *n >= 0)?,
        load1: decimal("load1"),
    })
}

impl AgentDbPort for SqliteAgentDb {
    fn get_principal(&self, id: &str) -> BoxFuture<'_, Result<Option<PrincipalRecord>>> {
        let db = self.db.clone();
        let id = id.to_string();
        run_blocking(move || {
            let rec = principals::get_principal(&db, &id)?;
            Ok(rec.map(|p| PrincipalRecord {
                id: p.id,
                username: p.username,
                kind: p.kind.as_str().to_string(),
                account_id: p.account_id,
                disabled: p.disabled,
            }))
        })
    }

    fn latest_active_generation(&self) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>> {
        let db = self.db.clone();
        run_blocking(move || Ok(generations::latest_active_generation(&db)?.map(map_gen)))
    }

    fn get_generation(&self, id: u64) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>> {
        let db = self.db.clone();
        let gen_id = i64::try_from(id).unwrap_or(i64::MAX);
        run_blocking(move || Ok(generations::get_generation(&db, gen_id)?.map(map_gen)))
    }

    fn list_generations(&self, limit: usize) -> BoxFuture<'_, Result<Vec<ConfigGenerationRecord>>> {
        let db = self.db.clone();
        run_blocking(move || {
            Ok(generations::list_generations(&db, Some(limit))?
                .into_iter()
                .map(map_gen)
                .collect())
        })
    }

    fn generation_identities(&self) -> BoxFuture<'_, Result<Vec<GenerationIdentity>>> {
        let db = self.db.clone();
        run_blocking(move || generations::generation_identities(&db))
    }

    fn remove_generations(&self, ids: Vec<u64>) -> BoxFuture<'_, Result<()>> {
        let db = self.db.clone();
        self.run_write(move || generations::remove_generations(&db, &ids))
    }

    fn create_generation(
        &self,
        checksum: &str,
        actor: &str,
    ) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let db = self.db.clone();
        let checksum = checksum.to_string();
        let actor = actor.to_string();
        self.run_write(move || {
            Ok(map_gen(generations::create_generation(
                &db,
                &checksum,
                Some(&actor),
            )?))
        })
    }

    fn mark_tested(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let db = self.db.clone();
        let gen_id = i64::try_from(id).unwrap_or(i64::MAX);
        self.run_write(move || Ok(map_gen(generations::mark_tested(&db, gen_id)?)))
    }

    fn activate_generation(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let db = self.db.clone();
        let gen_id = i64::try_from(id).unwrap_or(i64::MAX);
        self.run_write(move || Ok(map_gen(generations::activate_generation(&db, gen_id)?)))
    }

    fn mark_failed(&self, id: u64, error: &str) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let db = self.db.clone();
        let gen_id = i64::try_from(id).unwrap_or(i64::MAX);
        let error = error.to_string();
        self.run_write(move || Ok(map_gen(generations::mark_failed(&db, gen_id, &error)?)))
    }

    fn mark_rolled_back(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>> {
        let db = self.db.clone();
        let gen_id = i64::try_from(id).unwrap_or(i64::MAX);
        self.run_write(move || {
            let restore_to_id = generations::latest_active_generation(&db)?.map(|g| g.id);
            let outcome = generations::mark_generation_rolled_back(
                &db,
                gen_id,
                restore_to_id,
                "reconciler rollback",
            )?;
            Ok(map_gen(outcome.rolled_back))
        })
    }

    fn append_audit(&self, entry: NewAuditEntry) -> BoxFuture<'_, Result<AuditFileRecord>> {
        let db = self.db.clone();
        let opts = self.audit_opts();
        self.run_write(move || {
            let durable = append_audit(&db, &entry, &opts)?;
            let event_uid = durable.event_uid.unwrap_or_else(|| durable.id.clone());
            Ok(AuditFileRecord {
                id: durable.id,
                event_uid,
                at: durable.at,
                actor: durable.actor,
                principal_id: durable.principal_id,
                ip: durable.ip,
                action: durable.action,
                target: durable.target,
                detail: durable.detail,
                outcome: durable.outcome,
                seq: durable.seq.unwrap_or(0),
                prev_hash: durable.prev_hash.unwrap_or_default(),
                entry_hash: durable.entry_hash.unwrap_or_default(),
            })
        })
    }

    fn audit_log_readable(&self) -> BoxFuture<'_, bool> {
        let db = self.db.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || verify_audit_log_status(&db).is_ok())
                .await
                .unwrap_or(false)
        })
    }

    fn list_upgrades(&self, limit: usize) -> BoxFuture<'_, Result<Vec<UpgradeRecord>>> {
        let db = self.db.clone();
        run_blocking(move || {
            let rows = upgrades::list_upgrades(&db, Some(limit))?;
            Ok(rows.into_iter().map(map_upgrade).collect())
        })
    }

    fn list_upgrade_audit(&self, limit: usize) -> BoxFuture<'_, Result<Vec<AuditFileRecord>>> {
        let db = self.db.clone();
        run_blocking(move || {
            let query = xpanel_db::repos::audit::AuditQuery {
                limit: Some(limit),
                action: Some("panel.upgrade".to_string()),
                ..Default::default()
            };
            let rows = xpanel_db::repos::audit::list_audit(&db, &query)?;
            Ok(rows
                .into_iter()
                .map(|durable| {
                    let event_uid = durable.event_uid.unwrap_or_else(|| durable.id.clone());
                    AuditFileRecord {
                        id: durable.id,
                        event_uid,
                        at: durable.at,
                        actor: durable.actor,
                        principal_id: durable.principal_id,
                        ip: durable.ip,
                        action: durable.action,
                        target: durable.target,
                        detail: durable.detail,
                        outcome: durable.outcome,
                        seq: durable.seq.unwrap_or(0),
                        prev_hash: durable.prev_hash.unwrap_or_default(),
                        entry_hash: durable.entry_hash.unwrap_or_default(),
                    }
                })
                .collect())
        })
    }

    fn record_host_metrics(
        &self,
        at: &str,
        observation: &HostMetricsObservation,
    ) -> BoxFuture<'_, Result<()>> {
        let db = self.db.clone();
        let at = at.to_string();
        let obs = metrics::HostMetricsObservation {
            load1: observation.load1,
            load5: observation.load5,
            load15: observation.load15,
            memory_total_bytes: observation.memory_total_bytes,
            memory_available_bytes: observation.memory_available_bytes,
            swap_total_bytes: observation.swap_total_bytes,
            swap_free_bytes: observation.swap_free_bytes,
            disk_total_bytes: observation.disk_total_bytes,
            disk_used_bytes: observation.disk_used_bytes,
            disk_available_bytes: observation.disk_available_bytes,
            cpu_percent: observation.cpu_percent,
            processes: observation.processes,
            traffic: observation.traffic,
        };
        self.run_write(move || {
            let _ = metrics::record_host_metrics_sample(&db, Some(&at), &obs)?;
            Ok(())
        })
    }

    fn keep_room(&self) -> BoxFuture<'_, Result<()>> {
        let db = self.db.clone();
        self.run_write(move || db.keep_room())
    }

    fn prune_metrics_history(
        &self,
        older_than_iso: &str,
        thin_before_iso: &str,
    ) -> BoxFuture<'_, Result<()>> {
        let db = self.db.clone();
        let cutoff = older_than_iso.to_string();
        let thin_before = thin_before_iso.to_string();
        self.run_write(move || {
            metrics::prune_metrics_history(&db, &cutoff, None)?;
            metrics::thin_account_samples(&db, &thin_before)?;
            Ok(())
        })
    }

    fn record_account_metrics(
        &self,
        at: &str,
        samples: Vec<(Id, serde_json::Value)>,
    ) -> BoxFuture<'_, Result<()>> {
        let rows: Option<Vec<_>> = samples
            .into_iter()
            .map(|(account_id, sample)| account_sample(at, account_id, &sample))
            .collect();
        let db = self.db.clone();
        self.run_write(move || {
            let rows = rows
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "invalid account usage sample"))?;
            metrics::record_metrics_samples(&db, &rows)
        })
    }

    fn get_durable_job(&self, id: &str) -> BoxFuture<'_, Result<Option<DurableJobRecord>>> {
        let db = self.db.clone();
        let id = id.to_string();
        run_blocking(move || Ok(jobs::get_durable_job(&db, &id)?.map(map_durable_job)))
    }

    fn cancel_unstarted_upgrade(
        &self,
        id: &str,
        actor: &str,
    ) -> BoxFuture<'_, Result<DurableJobRecord>> {
        let db = self.db.clone();
        let id = id.to_owned();
        let actor = actor.to_owned();
        self.run_write(move || {
            jobs::cancel_unstarted_upgrade(&db, &id, &actor).map(map_durable_job)
        })
    }

    fn copy_database(&self, to: PathBuf) -> BoxFuture<'_, Result<()>> {
        let from = self.db_path.clone();
        run_blocking(move || {
            let bytes = fs::metadata(&from).map_or(0, |m| m.len());
            if bytes >= crate::backups::archive_room(to.parent().unwrap_or(&to))? {
                return Err(crate::backups::no_archive_room());
            }
            xpanel_db::copy_database(&from, &to)
        })
    }

    fn alert_signals(
        &self,
        after_audit_id: Option<i64>,
        actions: &'static [&'static str],
        lockouts_after: String,
        failures_since: String,
    ) -> BoxFuture<'_, Result<xpanel_db::repos::Signals>> {
        let db = self.db.clone();
        run_blocking(move || {
            xpanel_db::repos::read_signals(
                &db,
                after_audit_id,
                actions,
                &lockouts_after,
                &failures_since,
            )
        })
    }
    fn list_durable_jobs(
        &self,
        kind_prefix: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<DurableJobRecord>>> {
        let db = self.db.clone();
        let kind_prefix = kind_prefix.map(ToString::to_string);
        let status = status
            .map(|s| serde_json::from_value::<jobs::JobStatus>(s.into()))
            .transpose()
            .map_err(|e| xpanel_err(ErrorCode::Validation, format!("invalid job status: {e}")));
        run_blocking(move || {
            let query = jobs::JobQuery {
                status: status?,
                kind_prefix,
                limit: Some(limit),
                ..jobs::JobQuery::default()
            };
            let mut out = Vec::new();
            for j in jobs::list_jobs(&db, &query)? {
                if let Some(full) = jobs::get_durable_job(&db, &j.id)? {
                    out.push(map_durable_job(full));
                }
            }
            Ok(out)
        })
    }

    fn enqueue_durable_job(
        &self,
        job: DurableJobRecord,
    ) -> BoxFuture<'_, Result<(DurableJobRecord, bool)>> {
        let db = self.db.clone();
        self.run_write(move || {
            let detail_map: BTreeMap<String, serde_json::Value> = job
                .detail
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let input = jobs::EnqueueDurableJobInput {
                id: Some(job.id),
                kind: job.kind,
                account_id: job.account_id,
                actor: job.actor,
                summary: job.summary,
                detail: detail_map,
                log_path: None,
                idempotency_key: job.idempotency_key,
                request_fingerprint: job.request_fingerprint,
                target_revision: None,
                max_attempts: Some(i64::from(job.max_attempts.max(1))),
            };
            let res = jobs::enqueue_durable_job(&db, &input)?;
            Ok((map_durable_job(res.job), res.deduplicated))
        })
    }

    fn update_durable_job(&self, job: DurableJobRecord) -> BoxFuture<'_, Result<DurableJobRecord>> {
        let db = self.db.clone();
        self.run_write(move || {
            let status: jobs::JobStatus =
                serde_json::from_value(serde_json::Value::String(job.status.clone()))
                    .unwrap_or(jobs::JobStatus::Failed);
            if matches!(status, jobs::JobStatus::Queued | jobs::JobStatus::Running) {
                // A job still in flight: record that it runs and how far it got.
                let progress = job
                    .detail
                    .get("progress")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0)
                    .clamp(0, 99);
                jobs::update_job_progress(&db, &job.id, progress, job.summary.as_deref())?;
                if let Some(detail) = job.detail.as_object() {
                    jobs::update_job_detail(
                        &db,
                        &job.id,
                        &detail.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    )?;
                }
                let full = jobs::get_durable_job(&db, &job.id)?.ok_or_else(|| {
                    xpanel_err(ErrorCode::NotFound, "updated durable job missing")
                })?;
                return Ok(map_durable_job(full));
            }
            let mut job = job;
            if let (Some(class), Some(detail)) = (&job.failure_class, job.detail.as_object_mut()) {
                detail.insert("failureClass".to_owned(), serde_json::json!(class));
            }
            let detail_map: BTreeMap<String, serde_json::Value> = job
                .detail
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let updated = jobs::finish_job(
                &db,
                &job.id,
                status,
                job.error.as_deref(),
                job.summary.as_deref(),
                Some(&detail_map),
            )?;
            let full = jobs::get_durable_job(&db, &updated.id)?
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "updated durable job missing"))?;
            Ok(map_durable_job(full))
        })
    }

    fn host_operation_in_flight(&self) -> BoxFuture<'_, Result<bool>> {
        let db = self.db.clone();
        run_blocking(move || jobs::host_operation_in_flight(&db))
    }

    fn current_schema_version(&self) -> BoxFuture<'_, Result<usize>> {
        let db = self.db.clone();
        run_blocking(move || db.current_schema_version())
    }

    fn reindex_from_state(&self, snapshot: &StateSnapshot) -> BoxFuture<'_, Result<()>> {
        let db = self.db.clone();
        let snap = snapshot.clone().live();
        self.run_write(move || {
            let resellers = snap
                .resellers
                .iter()
                .map(|r| IndexedResellerRow {
                    id: r.id.clone(),
                    username: r.username.clone(),
                    acl: r.acl.clone(),
                    max_accounts: Limit::Unlimited,
                    total_disk_mb: Limit::Unlimited,
                    total_bandwidth_mb: Limit::Unlimited,
                    oversell_disk: r.allow_overselling,
                    oversell_bandwidth: r.allow_overselling,
                    nameservers: Vec::new(),
                    delegated_ips: Vec::new(),
                })
                .collect();

            let plans = snap
                .plans
                .iter()
                .map(|p| IndexedPlanRow {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    owner_id: None,
                    feature_list_id: p.feature_list_id.clone(),
                    disk_mb: p.resources.disk_mb,
                    bandwidth_mb_month: p.resources.bandwidth_mb_month,
                    memory_mb: p.resources.memory_mb,
                    cpu_percent: p.resources.cpu_percent,
                    max_processes: p.resources.max_processes,
                    php_workers: p.caps.php_workers,
                    dedicated_ip: false,
                    shell: ShellAccess::None,
                })
                .collect();

            let accounts: Vec<Account> = snap.accounts.iter().map(|a| a.account.clone()).collect();

            let domains = snap
                .domains
                .iter()
                .map(|d| {
                    let php_version = d
                        .php
                        .as_ref()
                        .map(|p| p.version.clone())
                        .unwrap_or_else(|| "8.3".to_string());
                    let php_handler = d
                        .php
                        .as_ref()
                        .and_then(|p| serde_json::to_value(p.handler).ok())
                        .and_then(|v| v.as_str().map(ToString::to_string))
                        .unwrap_or_else(|| "fpm".to_string());
                    ReindexDomainInput {
                        id: d.id.clone(),
                        account_id: d.account_id.clone(),
                        name: d.name.clone(),
                        kind: d.kind,
                        parent_id: d.parent_id.clone(),
                        doc_root: d.doc_root.clone(),
                        site_type: d.site_type,
                        upstream: None,
                        redirect_to: None,
                        redirect_code: None,
                        php_version,
                        php_handler,
                        wildcard: false,
                        certificate_id: None,
                        suspended: false,
                        expires_at: None,
                        path_quota_mb: None,
                    }
                })
                .collect();

            let service_users = snap
                .service_users
                .iter()
                .map(|su| {
                    let domain_id = snap
                        .domains
                        .iter()
                        .find(|d| d.account_id == su.account_id)
                        .map(|d| d.id.clone())
                        .unwrap_or_default();
                    let local_part = su.login.split('@').next().unwrap_or(&su.login).to_string();
                    ReindexServiceUserInput {
                        id: su.id.clone(),
                        account_id: su.account_id.clone(),
                        domain_id,
                        local_part,
                        login: su.login.clone(),
                        email: su.services.email,
                        ftp: su.services.ftp,
                        webdisk: su.services.webdisk,
                        mailbox_quota_mb: su.mail_quota_mb.unwrap_or(Limit::Unlimited),
                        ftp_dir: String::new(),
                        ftp_login: su.ftp_login.clone(),
                    }
                })
                .collect();

            let databases = snap
                .databases
                .iter()
                .map(|db_rec| ReindexDatabaseInput {
                    id: db_rec.id.clone(),
                    account_id: db_rec.account_id.clone(),
                    engine: db_rec.engine.clone(),
                    name: db_rec.name.clone(),
                    trashed_at: db_rec.trashed_at.clone(),
                })
                .collect();

            let payload = ReindexSnapshot {
                resellers,
                plans,
                accounts,
                domains,
                service_users,
                databases,
            };
            let _ = reindex::reindex_from_snapshot(&db, &payload)?;
            let _ = now_iso_utc();
            Ok(())
        })
    }
}

fn apply_sqlite_memory_pragmas(db: &Db) -> Result<()> {
    db.with_conn(|conn| {
        conn.execute_batch("PRAGMA cache_size = -1024; PRAGMA mmap_size = 0; PRAGMA shrink_memory;")
            .map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("failed applying SQLite memory pragmas: {e}"),
                )
            })
    })
}

fn shrink_sqlite_memory(db: &Db) {
    let _ = db.with_conn(|conn| {
        conn.execute_batch("PRAGMA shrink_memory;").map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("failed shrinking SQLite memory: {e}"),
            )
        })
    });
}

#[cfg(test)]
mod tests {
    use super::SqliteAgentDb;
    use crate::error::xpanel_err;
    use xpanel_core::ErrorCode;

    #[tokio::test]
    async fn account_usage_persists_the_slice_counters_in_history_units() {
        use crate::{executor::AccountSliceMetrics, ports::AgentDbPort};
        use xpanel_db::repos::metrics::{MetricsScope, list_metrics_history};

        let db = xpanel_db::Db::open_test().unwrap();
        let adapter = SqliteAgentDb::from_db(db.clone(), None);
        let id = uuid::Uuid::new_v4().to_string();
        let at = "2026-12-01T10:00:00.000Z";
        let sample = serde_json::to_value(AccountSliceMetrics {
            uid: 20000,
            cpu_usage_usec: 12,
            memory_current_bytes: 1_572_864,
            io_read_bytes: 20,
            io_write_bytes: 7,
            pids_current: 3,
            ..AccountSliceMetrics::default()
        })
        .unwrap();
        adapter
            .record_account_metrics(at, vec![(id.clone(), sample)])
            .await
            .unwrap();
        assert!(
            adapter
                .record_account_metrics(at, vec![(id.clone(), serde_json::json!({}))])
                .await
                .is_err()
        );
        let rows = list_metrics_history(&db, MetricsScope::Account, Some(&id), None, Some(2), None)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].memory_mb, rows[0].processes), (1.5, 3));
    }

    #[test]
    fn sqlite_memory_pragmas_bound_cache_and_disable_mmap() {
        let dir = crate::test_dir::TestDir::new("xpanel-db-test");
        let db_path = dir.join("control.db");
        let agent_db = SqliteAgentDb::open(&db_path, &dir).unwrap();
        let (cache_size, mmap_size): (i64, i64) = agent_db
            .db()
            .with_conn(|conn| {
                let cache: i64 = conn
                    .query_row("PRAGMA cache_size;", [], |r| r.get(0))
                    .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))?;
                let mmap: i64 = conn
                    .query_row("PRAGMA mmap_size;", [], |r| r.get(0))
                    .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))?;
                Ok((cache, mmap))
            })
            .unwrap();
        assert_eq!(cache_size, -1024);
        assert_eq!(mmap_size, 0);
        drop(agent_db);
    }

    #[tokio::test]
    async fn mark_rolled_back_transitions_tested_candidate_and_preserves_active() {
        use crate::ports::AgentDbPort;
        use xpanel_state::GenerationStatus;

        let dir = crate::test_dir::TestDir::new("xpanel-db-rb");
        let db_path = dir.join("control.db");
        let agent_db = SqliteAgentDb::open(&db_path, &dir).unwrap();

        let g1 = agent_db
            .create_generation(&"a".repeat(64), "root")
            .await
            .unwrap();
        agent_db.mark_tested(g1.id).await.unwrap();
        let g1_act = agent_db.activate_generation(g1.id).await.unwrap();
        assert_eq!(g1_act.status, GenerationStatus::Active);

        let g2 = agent_db
            .create_generation(&"b".repeat(64), "root")
            .await
            .unwrap();
        let g2_tested = agent_db.mark_tested(g2.id).await.unwrap();
        assert_eq!(g2_tested.status, GenerationStatus::Tested);

        let g2_rb = agent_db.mark_rolled_back(g2.id).await.unwrap();
        assert_eq!(g2_rb.status, GenerationStatus::RolledBack);

        let still_active = agent_db.latest_active_generation().await.unwrap().unwrap();
        assert_eq!(still_active.id, g1.id);
        assert_eq!(still_active.status, GenerationStatus::Active);

        // Whoever asks, the active one stays on the list.
        agent_db
            .remove_generations(vec![g1.id, g2.id])
            .await
            .unwrap();
        let listed = agent_db.generation_identities().await.unwrap();
        assert_eq!(listed.iter().map(|g| g.id).collect::<Vec<_>>(), [g1.id]);

        drop(agent_db);
    }
}
