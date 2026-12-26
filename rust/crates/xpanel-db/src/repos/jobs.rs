use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_precondition, fail_validation};
use crate::repos::official_references::{
    ReferenceOrigin, require_operational_identity, require_operational_identity_tx,
    reserve_official_job_reference_tx,
};
use crate::repos::util::{clamp_limit, must_exist};
use crate::validation::{
    assert_abs_path, assert_id, assert_id_or_null, assert_int_range, assert_line,
    canonicalize_json, clean_log, format_iso_ms, is_uuid, now_iso, parse_iso_ms, redact_secrets,
    sha256_hex,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use xpanel_core::i18n::msgctxt;
use xpanel_core::{Id, Locale, Result, StoredMessage, translator};

static JOB_KIND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_.:-]{0,127}$").unwrap());

pub const DEFAULT_LEASE_MS: i64 = 30_000;
pub const MIN_LEASE_MS: i64 = 50;
pub const MAX_LEASE_MS: i64 = 3_600_000;
pub const UPGRADE_JOB_KIND: &str = "lifecycle.upgrade";
/// The detail key of the message a job's summary was written from. `summary` keeps its English
/// rendering for logs and searches; a reader is served the message in their own language.
pub const SUMMARY_MESSAGE_KEY: &str = "summaryMessage";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobFailureClass {
    Retryable,
    Permanent,
    UnknownOutcome,
}

impl JobFailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retryable => "retryable",
            Self::Permanent => "permanent",
            Self::UnknownOutcome => "unknown_outcome",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub reference_code: Option<String>,
    pub id: Id,
    pub kind: String,
    pub account_id: Option<Id>,
    pub actor: String,
    pub status: JobStatus,
    pub progress: i64,
    pub summary: String,
    pub detail: BTreeMap<String, serde_json::Value>,
    pub error: Option<String>,
    pub log_path: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub updated_at: String,
}

impl JobRecord {
    /// The summary in `locale` and the technical values in it. A job written without a message has
    /// its stored summary read against the catalog, and keeps it as written where that has none.
    pub fn summary_in(&self, locale: Locale) -> (String, Vec<String>) {
        match self
            .detail
            .get(SUMMARY_MESSAGE_KEY)
            .and_then(|m| serde_json::from_value::<StoredMessage>(m.clone()).ok())
        {
            Some(message) => (message.render(locale), message.technical_values()),
            None => (
                translator(locale)
                    .translation(&self.summary)
                    .unwrap_or_else(|| self.summary.clone()),
                Vec::new(),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableJobRecord {
    pub reference_code: Option<String>,
    pub id: Id,
    pub kind: String,
    pub account_id: Option<Id>,
    pub actor: String,
    pub status: JobStatus,
    pub progress: i64,
    pub summary: String,
    pub detail: BTreeMap<String, serde_json::Value>,
    pub error: Option<String>,
    pub log_path: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub updated_at: String,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: String,
    pub target_revision: Option<i64>,
    pub lease_owner: Option<String>,
    pub fencing_token: i64,
    pub lease_expires_at: Option<String>,
    pub attempt: i64,
    pub max_attempts: i64,
    pub checkpoint_step: Option<String>,
    pub checkpoint_data: BTreeMap<String, serde_json::Value>,
    pub completed_steps: Vec<String>,
    pub cancel_requested: bool,
    pub cancel_reason: Option<String>,
    pub failure_class: Option<JobFailureClass>,
    pub needs_attention: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueJobResult {
    #[serde(flatten)]
    pub job: DurableJobRecord,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EnqueueDurableJobInput {
    pub id: Option<Id>,
    pub kind: String,
    pub account_id: Option<Id>,
    pub actor: String,
    pub summary: Option<String>,
    pub detail: BTreeMap<String, serde_json::Value>,
    pub log_path: Option<String>,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: Option<String>,
    pub target_revision: Option<i64>,
    pub max_attempts: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct AcquireJobLeaseInput {
    pub job_id: Option<Id>,
    pub kind: Option<String>,
    pub worker_id: String,
    pub lease_duration_ms: Option<i64>,
    pub now: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RenewJobLeaseInput {
    pub job_id: Id,
    pub worker_id: String,
    pub fencing_token: i64,
    pub lease_duration_ms: Option<i64>,
    pub now: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SaveJobCheckpointInput {
    pub job_id: Id,
    pub worker_id: String,
    pub fencing_token: i64,
    pub step: String,
    pub progress: Option<i64>,
    pub summary: Option<String>,
    pub data: Option<BTreeMap<String, serde_json::Value>>,
    pub now: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RequestJobCancellationInput {
    pub job_id: Id,
    pub actor: String,
    pub reason: Option<String>,
    pub now: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompleteJobWithLeaseInput {
    pub job_id: Id,
    pub worker_id: String,
    pub fencing_token: i64,
    pub status: JobStatus,
    pub summary: Option<String>,
    pub detail: Option<BTreeMap<String, serde_json::Value>>,
    pub error: Option<String>,
    pub failure_class: Option<JobFailureClass>,
    pub needs_attention: bool,
    pub requeue_on_retryable: bool,
    pub now: Option<String>,
}

fn parse_status(s: &str) -> JobStatus {
    match s {
        "running" => JobStatus::Running,
        "succeeded" => JobStatus::Succeeded,
        "failed" => JobStatus::Failed,
        "cancelled" => JobStatus::Cancelled,
        _ => JobStatus::Queued,
    }
}

fn parse_failure_class(s: &str) -> Option<JobFailureClass> {
    match s {
        "retryable" => Some(JobFailureClass::Retryable),
        "permanent" => Some(JobFailureClass::Permanent),
        "unknown_outcome" => Some(JobFailureClass::UnknownOutcome),
        _ => None,
    }
}

fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    let status_s: String = row.get(4)?;
    let detail_s: String = row.get(7)?;
    Ok(JobRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        account_id: row.get(2)?,
        actor: row.get(3)?,
        status: parse_status(&status_s),
        progress: row.get(5)?,
        summary: row.get(6)?,
        detail: serde_json::from_str(&detail_s).unwrap_or_default(),
        error: row.get(8)?,
        log_path: row.get(9)?,
        created_at: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        updated_at: row.get(13)?,
        reference_code: row.get(14)?,
    })
}

fn durable_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DurableJobRecord> {
    let base = job_from_row(row)?;
    let checkpoint_s: Option<String> = row.get(22)?;
    let completed_s: Option<String> = row.get(23)?;
    let cancel_req: Option<i64> = row.get(24)?;
    let fc_s: Option<String> = row.get(26)?;
    let needs_attn: Option<i64> = row.get(27)?;

    Ok(DurableJobRecord {
        reference_code: base.reference_code,
        id: base.id,
        kind: base.kind,
        account_id: base.account_id,
        actor: base.actor,
        status: base.status,
        progress: base.progress,
        summary: base.summary,
        detail: base.detail,
        error: base.error,
        log_path: base.log_path,
        created_at: base.created_at,
        started_at: base.started_at,
        finished_at: base.finished_at,
        updated_at: base.updated_at,
        idempotency_key: row.get(15)?,
        request_fingerprint: row.get::<_, Option<String>>(16)?.unwrap_or_default(),
        target_revision: row.get(17)?,
        lease_owner: row.get(18)?,
        fencing_token: row.get::<_, Option<i64>>(19)?.unwrap_or(0),
        lease_expires_at: row.get(20)?,
        attempt: row.get::<_, Option<i64>>(21)?.unwrap_or(0),
        max_attempts: row.get::<_, Option<i64>>(28)?.unwrap_or(3),
        checkpoint_step: row.get(29)?,
        checkpoint_data: checkpoint_s
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        completed_steps: completed_s
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        cancel_requested: cancel_req == Some(1),
        cancel_reason: row.get(25)?,
        failure_class: fc_s.as_deref().and_then(parse_failure_class),
        needs_attention: needs_attn == Some(1),
    })
}

const DURABLE_SELECT_SQL: &str = "SELECT
   j.id, j.kind, j.account_id, j.actor, j.status, j.progress, j.summary, j.detail,
   j.error, j.log_path, j.created_at, j.started_at, j.finished_at, j.updated_at,
   r.reference_code,
   l.idempotency_key, l.request_fingerprint, l.target_revision, l.lease_owner,
   l.fencing_token, l.lease_expires_at, l.attempt, l.checkpoint_json,
   l.completed_steps_json, l.cancel_requested, l.cancel_reason, l.failure_class,
   l.needs_attention, l.max_attempts, l.checkpoint_step
 FROM jobs j
 LEFT JOIN job_runtime_leases l ON l.job_id = j.id
 LEFT JOIN official_reference_ledger r
   ON r.entity_id = j.id AND r.kind = 'job' AND r.publication_state = 'issued' AND r.tombstoned_at IS NULL
 WHERE j.id = ?1";

fn assert_generic_job(kind: &str) -> Result<()> {
    if kind == "host.reconcile" {
        return Err(fail_precondition(
            "host.reconcile requires the dedicated verified operation repository",
        ));
    }
    Ok(())
}

pub fn compute_job_request_fingerprint(
    kind: &str,
    account_id: Option<&str>,
    actor: &str,
    target_revision: Option<i64>,
    detail: &BTreeMap<String, serde_json::Value>,
) -> String {
    let redacted = redact_secrets(detail);
    let payload = canonicalize_json(&serde_json::json!({
        "kind": kind,
        "accountId": account_id,
        "actor": actor,
        "targetRevision": target_revision,
        "detail": redacted,
    }));
    sha256_hex(
        serde_json::to_string(&payload)
            .unwrap_or_default()
            .as_bytes(),
    )
}

fn query_durable_job_tx(conn: &Connection, id: &str) -> Result<Option<DurableJobRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    conn.query_row(
        DURABLE_SELECT_SQL,
        params![id.to_ascii_lowercase()],
        durable_from_row,
    )
    .optional()
    .map_db()
}

fn ensure_job_lease_row_tx(conn: &Connection, job_id: &str) -> Result<()> {
    let job = must_exist(query_durable_job_tx(conn, job_id)?, "job", job_id)?;
    assert_generic_job(&job.kind)?;
    let Some(ref ref_code) = job.reference_code else {
        return Err(fail_precondition(
            "legacy job requires explicit audited reference repair before execution",
        ));
    };
    let lease_ref: Option<String> = conn
        .query_row(
            "SELECT reference_code FROM job_runtime_leases WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    if lease_ref.as_deref() != Some(ref_code.as_str()) {
        return Err(fail_precondition(
            "job reference/runtime metadata requires explicit repair",
        ));
    }
    Ok(())
}

/// The kinds whose work runs inside the agent's own process, outside the host job runner: a row
/// of them left running by a stopped agent is settled at start.
pub const AGENT_KIND_PREFIXES: [&str; 13] = [
    "account.delete",
    "system.configuration",
    "application.",
    "backup.",
    "restore.",
    "files.",
    "mail.maintenance.quota-recalc",
    "mail.maintenance.resync",
    "mail.maintenance.index",
    "mail.maintenance.search-rebuild",
    "monitoring.benchmark",
    "ssl.autossl.run",
    "ssl.issue",
];

/// The kinds a restart of the panel cuts besides [`AGENT_KIND_PREFIXES`]: work the panel itself
/// drives and moves inside a home.
const PANEL_KINDS: [&str; 2] = ["transfer.", "account.rearrange"];

/// Whether a job of this kind is cut when a change of the release restarts the panel's services.
pub fn is_cut_by_a_restart(kind: &str) -> bool {
    AGENT_KIND_PREFIXES
        .iter()
        .chain(&PANEL_KINDS)
        .any(|p| kind.starts_with(p))
}

/// What the running jobs that a restart of the panel would cut are called. One left behind by a
/// crash stops counting after a day.
pub fn jobs_cut_by_a_restart(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT kind, summary FROM jobs WHERE status = 'running'
             AND updated_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day') ORDER BY created_at",
        )
        .map_db()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_db()?;
    let mut jobs = Vec::new();
    for row in rows {
        let (kind, summary) = row.map_db()?;
        if is_cut_by_a_restart(&kind) {
            jobs.push(if summary.is_empty() { kind } else { summary });
        }
    }
    Ok(jobs)
}

pub fn enqueue_durable_job(db: &Db, input: &EnqueueDurableJobInput) -> Result<EnqueueJobResult> {
    assert_generic_job(&input.kind)?;
    let id = match input.id.as_deref() {
        Some(raw) => assert_id(raw, "id")?,
        None => Uuid::new_v4().to_string(),
    };
    if !JOB_KIND_RE.is_match(&input.kind) {
        return Err(fail_validation("job kind must look like backup.create"));
    }
    let account_id = assert_id_or_null(input.account_id.as_deref(), "accountId")?;
    let actor = assert_line(&input.actor, 255, "actor", false)?;
    let summary = assert_line(input.summary.as_deref().unwrap_or(""), 512, "summary", true)?;
    let detail = redact_secrets(&input.detail);
    let log_path = input
        .log_path
        .as_deref()
        .map(|p| assert_abs_path(p, "logPath"))
        .transpose()?;
    let idempotency_key = input
        .idempotency_key
        .as_deref()
        .map(|k| assert_line(k, 255, "idempotencyKey", false))
        .transpose()?;
    let target_revision = input
        .target_revision
        .map(|r| assert_int_range(r, 0, 1_000_000_000, "targetRevision"))
        .transpose()?;
    let max_attempts = match input.max_attempts {
        None => 3,
        Some(m) => assert_int_range(m, 1, 100, "maxAttempts")?,
    };
    let request_fingerprint = match input.request_fingerprint.as_deref() {
        Some(fp) => assert_line(fp, 255, "requestFingerprint", false)?,
        None => compute_job_request_fingerprint(
            &input.kind,
            account_id.as_deref(),
            &actor,
            target_revision,
            &detail,
        ),
    };
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;

        if let Some(ref key) = idempotency_key {
            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT job_id FROM job_runtime_leases WHERE idempotency_key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(eid) = existing_id {
                let existing = must_exist(query_durable_job_tx(tx, &eid)?, "job", &eid)?;
                if existing.kind != input.kind
                    || existing.actor != actor
                    || existing.account_id != account_id
                    || existing.request_fingerprint != request_fingerprint
                {
                    return Err(fail_conflict(
                        "idempotency key already used with different request parameters",
                    ));
                }
                return Ok(EnqueueJobResult {
                    job: existing,
                    deduplicated: true,
                });
            }
        }

        let now = now_iso();
        let ref_code = reserve_official_job_reference_tx(
            tx,
            &id,
            &now,
            ReferenceOrigin::New,
            None,
            true,
            mode,
        )?;
        let detail_json = serde_json::to_string(&detail).unwrap_or_else(|_| "{}".to_string());
        tx.execute(
            "INSERT INTO jobs (
               id, kind, account_id, actor, status, progress, summary, detail, log_path, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 'queued', 0, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                input.kind,
                account_id,
                actor,
                summary,
                detail_json,
                log_path,
                now,
                now,
            ],
        )
        .map_db()?;
        tx.execute(
            "INSERT INTO job_runtime_leases (
               job_id, idempotency_key, request_fingerprint, target_revision,
               fencing_token, attempt, max_attempts, reference_code, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5, ?6, ?7)",
            params![
                id,
                idempotency_key,
                request_fingerprint,
                target_revision,
                max_attempts,
                ref_code,
                now,
            ],
        )
        .map_db()?;
        let created = must_exist(query_durable_job_tx(tx, &id)?, "job", &id)?;
        Ok(EnqueueJobResult {
            job: created,
            deduplicated: false,
        })
    })
}

pub fn get_job(db: &Db, id: &str) -> Result<Option<JobRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    let mode = db.migration_mode();
    let jid = id.to_ascii_lowercase();
    db.with_conn(|conn| {
        require_operational_identity_tx(conn, mode)?;
        conn.query_row(
            "SELECT j.id, j.kind, j.account_id, j.actor, j.status, j.progress, j.summary, j.detail,
                    j.error, j.log_path, j.created_at, j.started_at, j.finished_at, j.updated_at,
                    r.reference_code
             FROM jobs j
             LEFT JOIN official_reference_ledger r
               ON r.entity_id=j.id AND r.kind='job' AND r.publication_state='issued' AND r.tombstoned_at IS NULL
             WHERE j.id = ?1",
            params![jid],
            job_from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn get_durable_job(db: &Db, id: &str) -> Result<Option<DurableJobRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    let mode = db.migration_mode();
    let jid = id.to_ascii_lowercase();
    db.with_conn(|conn| {
        require_operational_identity_tx(conn, mode)?;
        query_durable_job_tx(conn, &jid)
    })
}

pub fn update_job_progress(
    db: &Db,
    id: &str,
    progress: i64,
    summary: Option<&str>,
) -> Result<JobRecord> {
    let jid = assert_id(id, "id")?;
    let pct = assert_int_range(progress, 0, 100, "progress")?;
    let clean_summary = summary
        .map(|s| assert_line(s, 512, "summary", true))
        .transpose()?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let current = must_exist(query_durable_job_tx(tx, &jid)?, "job", &jid)?;
        assert_generic_job(&current.kind)?;
        if current.status != JobStatus::Queued && current.status != JobStatus::Running {
            return Err(fail_precondition(format!(
                "job is already {}",
                current.status.as_str()
            )));
        }
        let next_summary = clean_summary.unwrap_or(current.summary);
        let now = now_iso();
        let started_at = current.started_at.unwrap_or_else(|| now.clone());
        let updated = tx
            .query_row(
                "UPDATE jobs
                 SET status = 'running', progress = ?1, summary = ?2, started_at = ?3, updated_at = ?4
                 WHERE id = ?5
                 RETURNING id, kind, account_id, actor, status, progress, summary, detail,
                           error, log_path, created_at, started_at, finished_at, updated_at, NULL",
                params![pct, next_summary, started_at, now, jid],
                job_from_row,
            )
            .map_db()?;
        Ok(JobRecord {
            reference_code: current.reference_code,
            ..updated
        })
    })
}

/// Replaces the detail of a job that is still queued or running (step states, live progress).
pub fn update_job_detail(
    db: &Db,
    id: &str,
    detail: &BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let jid = assert_id(id, "id")?;
    let detail_json =
        serde_json::to_string(&redact_secrets(detail)).unwrap_or_else(|_| "{}".to_string());
    let mode = db.migration_mode();
    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let current = must_exist(query_durable_job_tx(tx, &jid)?, "job", &jid)?;
        assert_generic_job(&current.kind)?;
        if current.status != JobStatus::Queued && current.status != JobStatus::Running {
            return Err(fail_precondition(format!(
                "job is already {}",
                current.status.as_str()
            )));
        }
        tx.execute(
            "UPDATE jobs SET detail = ?1, updated_at = ?2 WHERE id = ?3",
            params![detail_json, now_iso(), jid],
        )
        .map_db()?;
        Ok(())
    })
}

pub fn finish_job(
    db: &Db,
    id: &str,
    status: JobStatus,
    error: Option<&str>,
    summary: Option<&str>,
    detail: Option<&BTreeMap<String, serde_json::Value>>,
) -> Result<JobRecord> {
    if !matches!(
        status,
        JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
    ) {
        return Err(fail_validation("status must be succeeded|failed|cancelled"));
    }
    if status == JobStatus::Failed && error.is_none_or(str::is_empty) {
        return Err(fail_validation("failed job needs an error message"));
    }
    let jid = assert_id(id, "id")?;
    let clean_summary = summary
        .map(|s| assert_line(s, 512, "summary", true))
        .transpose()?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let current = must_exist(query_durable_job_tx(tx, &jid)?, "job", &jid)?;
        assert_generic_job(&current.kind)?;
        if current.status != JobStatus::Queued && current.status != JobStatus::Running {
            return Err(fail_precondition(format!(
                "job is already {}",
                current.status.as_str()
            )));
        }
        let next_summary = clean_summary.unwrap_or(current.summary);
        let next_detail = match detail {
            Some(d) => {
                let mut rest = d.clone();
                let log = rest
                    .get("log")
                    .and_then(serde_json::Value::as_str)
                    .map(clean_log);
                if log.is_some() {
                    rest.remove("log");
                }
                let mut kept = redact_secrets(&rest);
                kept.extend(log.map(|log| ("log".to_owned(), log.into())));
                kept
            }
            None => current.detail,
        };
        let detail_json = serde_json::to_string(&next_detail).unwrap_or_else(|_| "{}".to_string());
        let progress = if status == JobStatus::Succeeded {
            100
        } else {
            current.progress
        };
        let now = now_iso();
        let started_at = current.started_at.unwrap_or_else(|| now.clone());
        let updated = tx
            .query_row(
                "UPDATE jobs
                 SET status = ?1, progress = ?2, summary = ?3, detail = ?4, error = ?5,
                     started_at = ?6, finished_at = ?7, updated_at = ?8
                 WHERE id = ?9
                 RETURNING id, kind, account_id, actor, status, progress, summary, detail,
                           error, log_path, created_at, started_at, finished_at, updated_at, NULL",
                params![
                    status.as_str(),
                    progress,
                    next_summary,
                    detail_json,
                    error,
                    started_at,
                    now,
                    now,
                    jid,
                ],
                job_from_row,
            )
            .map_db()?;
        Ok(JobRecord {
            reference_code: current.reference_code,
            ..updated
        })
    })
}

/// Which jobs a list shows.
#[derive(Debug, Clone, Default)]
pub struct JobQuery {
    pub account_id: Option<Id>,
    /// Only jobs of these accounts, for a reader that is not root.
    pub account_ids: Option<Vec<Id>>,
    pub status: Option<JobStatus>,
    pub kind_prefix: Option<String>,
    pub search: Option<JobSearch>,
    pub limit: Option<usize>,
    pub offset: usize,
}

/// A text looked up in the reference, kind, summary, actor and error of each job.
#[derive(Debug, Clone, Default)]
pub struct JobSearch {
    pub text: String,
    /// The summary messages whose translation holds the text.
    pub named_summaries: Vec<String>,
}

const JOB_REFERENCE_SQL: &str = "(SELECT r.reference_code FROM official_reference_ledger r
   WHERE r.entity_id=j.id AND r.kind='job' AND r.publication_state='issued' AND r.tombstoned_at IS NULL)";

/// The `WHERE` clause of `q` and its values.
fn jobs_where(q: &JobQuery) -> Result<(String, Vec<Value>)> {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(aid) = q.account_id.as_deref() {
        params.push(Value::Text(assert_id(aid, "accountId")?));
        clauses.push(format!("j.account_id = ?{}", params.len()));
    }
    if let Some(ids) = &q.account_ids {
        params.push(Value::Text(
            serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned()),
        ));
        clauses.push(format!(
            "j.account_id IN (SELECT value FROM json_each(?{}))",
            params.len()
        ));
    }
    if let Some(status) = q.status {
        params.push(Value::Text(status.as_str().to_string()));
        clauses.push(format!("j.status = ?{}", params.len()));
    }
    if let Some(prefix) = &q.kind_prefix {
        params.push(Value::Text(prefix.clone()));
        clauses.push(format!("instr(j.kind, ?{}) = 1", params.len()));
    }
    if let Some(search) = q.search.as_ref().filter(|s| !s.text.trim().is_empty()) {
        params.push(Value::Text(search.text.trim().to_lowercase()));
        let text = params.len();
        params.push(Value::Text(
            serde_json::to_string(&search.named_summaries).unwrap_or_else(|_| "[]".to_owned()),
        ));
        let named = params.len();
        clauses.push(format!(
            "(instr(lower(j.kind), ?{text}) OR instr(lower(j.summary), ?{text})
              OR instr(lower(j.actor), ?{text}) OR instr(lower(coalesce(j.error, '')), ?{text})
              OR instr(j.id, ?{text}) = 1 OR instr(lower(coalesce({JOB_REFERENCE_SQL}, '')), ?{text})
              OR json_extract(j.detail, '$.{SUMMARY_MESSAGE_KEY}.id')
                 IN (SELECT value FROM json_each(?{named})))"
        ));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    Ok((where_sql, params))
}

/// The jobs `q` asks for, newest first.
pub fn list_jobs(db: &Db, q: &JobQuery) -> Result<Vec<JobRecord>> {
    let limit = clamp_limit(q.limit, 50, 500)?;
    let (where_sql, mut params) = jobs_where(q)?;
    params.push(Value::Integer(limit as i64));
    let limit_at = params.len();
    params.push(Value::Integer(i64::try_from(q.offset).unwrap_or(i64::MAX)));
    let sql = format!(
        "SELECT j.id, j.kind, j.account_id, j.actor, j.status, j.progress, j.summary, j.detail,
                j.error, j.log_path, j.created_at, j.started_at, j.finished_at, j.updated_at,
                {JOB_REFERENCE_SQL} AS reference_code
         FROM jobs j {where_sql} ORDER BY j.created_at DESC, j.id LIMIT ?{limit_at} OFFSET ?{}",
        params.len()
    );
    let mode = db.migration_mode();
    db.with_conn(|conn| {
        require_operational_identity_tx(conn, mode)?;
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), job_from_row)
            .map_db()?;
        rows.collect::<rusqlite::Result<_>>().map_db()
    })
}

/// How many jobs `q` matches, whatever its limit and offset.
pub fn count_jobs(db: &Db, q: &JobQuery) -> Result<u64> {
    let (where_sql, params) = jobs_where(q)?;
    db.with_conn(|conn| {
        conn.query_row(
            &format!("SELECT count(*) FROM jobs j {where_sql}"),
            params_from_iter(params),
            |row| row.get::<_, i64>(0),
        )
        .map_db()
    })
    .map(|n| u64::try_from(n).unwrap_or(0))
}

/// The messages the job summaries were written from.
pub fn job_summary_messages(db: &Db) -> Result<Vec<String>> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT DISTINCT json_extract(detail, '$.{SUMMARY_MESSAGE_KEY}.id') FROM jobs"
            ))
            .map_db()?;
        let rows = stmt
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .map_db()?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_db()?
            .into_iter()
            .flatten()
            .collect())
    })
}

/// What a job's record says happened, in the reader's language: each step with how it ended, then
/// the error. It is the log of a job whose work captured no output.
pub fn recorded_log(detail: &serde_json::Value, error: Option<&str>, locale: Locale) -> String {
    let t = translator(locale);
    let steps = detail["steps"]
        .as_array()
        .filter(|s| !s.is_empty())
        .or_else(|| detail["meter"]["steps"].as_array());
    let mut out = String::new();
    for step in steps.into_iter().flatten() {
        let message = serde_json::from_value::<StoredMessage>(step["titleMessage"].clone());
        let name = message
            .ok()
            .map(|title| title.render(locale))
            .or_else(|| step["title"].as_str().map(str::to_owned))
            .or_else(|| Some(t.t(&msgctxt("job step", step["id"].as_str()?))));
        let (Some(name), Some(state)) = (name, step["state"].as_str()) else {
            continue;
        };
        let state = t.t(&msgctxt("job state", state));
        if let Some(at) = step["finishedAt"]
            .as_str()
            .or_else(|| step["startedAt"].as_str())
        {
            out.push_str(&format!("[{at}] "));
        }
        out.push_str(&format!("{name}: {state}"));
        if let Some(code) = step["exitCode"].as_i64() {
            out.push_str(&format!(" ({} {code})", t.t(&msgctxt("job log", "exit"))));
        }
        out.push('\n');
    }
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        let error = t.translation(error).unwrap_or_else(|| error.to_owned());
        out.push_str(&format!("{}: {error}\n", t.t(&msgctxt("job log", "Error"))));
    }
    out
}

/// One job row's live facts: what a `job.changed` event announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobChange {
    pub id: Id,
    pub kind: String,
    pub account_id: Option<Id>,
    pub status: String,
    pub progress: i64,
    pub updated_at: String,
}

/// The jobs whose row changed after `after` (`updated_at`), oldest change first.
pub fn list_jobs_changed_after(db: &Db, after: &str, limit: usize) -> Result<Vec<JobChange>> {
    let lim = clamp_limit(Some(limit), 50, 500)?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, account_id, status, progress, updated_at FROM jobs
                 WHERE updated_at > ?1 ORDER BY updated_at ASC LIMIT ?2",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![after, lim as i64], |row| {
                Ok(JobChange {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    account_id: row.get(2)?,
                    status: row.get(3)?,
                    progress: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn host_operation_in_flight(db: &Db) -> Result<bool> {
    let running = list_jobs(
        db,
        &JobQuery {
            status: Some(JobStatus::Running),
            limit: Some(500),
            ..JobQuery::default()
        },
    )?;
    let now = now_iso();
    for job in running {
        if let Some(held) = get_durable_job(db, &job.id)?
            && (held.kind == "account.provision" || held.target_revision.is_some())
            && held
                .lease_expires_at
                .as_deref()
                .is_some_and(|exp| exp > now.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lease_clock(now_opt: Option<&str>, lease_duration_ms: i64) -> Result<(String, String)> {
    let dt = match now_opt {
        Some(s) => parse_iso_ms(s, "now")?,
        None => OffsetDateTime::now_utc(),
    };
    let now = format_iso_ms(dt);
    let exp = format_iso_ms(dt + Duration::milliseconds(lease_duration_ms));
    Ok((now, exp))
}

pub fn acquire_job_lease(
    db: &Db,
    input: &AcquireJobLeaseInput,
) -> Result<Option<DurableJobRecord>> {
    require_operational_identity(db)?;
    let worker_id = assert_line(&input.worker_id, 128, "workerId", false)?;
    if input.kind.as_deref() == Some("host.reconcile") {
        assert_generic_job("host.reconcile")?;
    }
    let lease_ms = match input.lease_duration_ms {
        None => DEFAULT_LEASE_MS,
        Some(ms) => assert_int_range(ms, MIN_LEASE_MS, MAX_LEASE_MS, "leaseDurationMs")?,
    };
    let job_id_filter = input
        .job_id
        .as_deref()
        .map(|id| assert_id(id, "jobId"))
        .transpose()?;
    let kind_filter = input
        .kind
        .as_deref()
        .map(|k| assert_line(k, 128, "kind", false))
        .transpose()?;

    enum Outcome {
        Acquired(Box<DurableJobRecord>),
        None,
        CancelledBeforeLease,
        Exhausted(String),
    }

    let outcome = db.transaction(|tx| {
        let (now, lease_expiry) = lease_clock(input.now.as_deref(), lease_ms)?;

        let target_job_id: Id = if let Some(ref jid) = job_id_filter {
            ensure_job_lease_row_tx(tx, jid)?;
            let current = must_exist(query_durable_job_tx(tx, jid)?, "job", jid)?;
            if matches!(
                current.status,
                JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
            ) {
                return Err(fail_precondition(format!(
                    "job is already {}",
                    current.status.as_str()
                )));
            }
            if current.needs_attention {
                return Err(fail_precondition(
                    "job is flagged needs_attention and requires operator review",
                ));
            }
            if current.cancel_requested {
                tx.execute(
                    "UPDATE jobs SET status = 'cancelled', finished_at = ?1, updated_at = ?1 WHERE id = ?2",
                    params![now, jid],
                )
                .map_db()?;
                tx.execute(
                    "UPDATE job_runtime_leases SET lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1 WHERE job_id = ?2",
                    params![now, jid],
                )
                .map_db()?;
                return Ok(Outcome::CancelledBeforeLease);
            }
            if current.status == JobStatus::Running
                && current.lease_owner.is_some()
                && current
                    .lease_expires_at
                    .as_deref()
                    .is_some_and(|exp| exp > now.as_str())
            {
                return Err(fail_conflict("job already has an active lease"));
            }
            if current.attempt >= current.max_attempts {
                let msg = format!(
                    "job exceeded maxAttempts ({}) after lease expiry",
                    current.max_attempts
                );
                tx.execute(
                    "UPDATE jobs SET status = 'failed', error = ?1, finished_at = ?2, updated_at = ?2 WHERE id = ?3",
                    params![msg, now, jid],
                )
                .map_db()?;
                tx.execute(
                    "UPDATE job_runtime_leases
                     SET lease_owner = NULL, lease_expires_at = NULL, failure_class = 'unknown_outcome', needs_attention = 1, updated_at = ?1
                     WHERE job_id = ?2",
                    params![now, jid],
                )
                .map_db()?;
                return Ok(Outcome::Exhausted(msg));
            }
            jid.clone()
        } else {
            let cand: Option<String> = tx
                .query_row(
                    "SELECT j.id
                     FROM jobs j
                     LEFT JOIN job_runtime_leases l ON l.job_id = j.id
                     JOIN official_reference_ledger r
                       ON r.entity_id=j.id AND r.kind='job' AND r.publication_state='issued' AND r.tombstoned_at IS NULL
                     WHERE j.kind != 'host.reconcile' AND (?1 IS NULL OR j.kind = ?1)
                       AND COALESCE(l.cancel_requested, 0) = 0
                       AND COALESCE(l.needs_attention, 0) = 0
                       AND COALESCE(l.attempt, 0) < COALESCE(l.max_attempts, 3)
                       AND (
                         j.status = 'queued'
                         OR (j.status = 'running' AND l.lease_expires_at IS NOT NULL AND l.lease_expires_at <= ?2)
                       )
                     ORDER BY j.created_at ASC, j.id ASC
                     LIMIT 1",
                    params![kind_filter, now],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            let Some(cid) = cand else {
                return Ok(Outcome::None);
            };
            ensure_job_lease_row_tx(tx, &cid)?;
            cid
        };

        let current = must_exist(query_durable_job_tx(tx, &target_job_id)?, "job", &target_job_id)?;
        let next_fencing_token = current.fencing_token + 1;
        let next_attempt = current.attempt + 1;
        let started_at = current.started_at.unwrap_or_else(|| now.clone());

        tx.execute(
            "UPDATE jobs SET status = 'running', started_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![started_at, now, target_job_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE job_runtime_leases
             SET lease_owner = ?1, fencing_token = ?2, lease_expires_at = ?3, attempt = ?4, updated_at = ?5
             WHERE job_id = ?6",
            params![
                worker_id,
                next_fencing_token,
                lease_expiry,
                next_attempt,
                now,
                target_job_id,
            ],
        )
        .map_db()?;
        let acquired = must_exist(
            query_durable_job_tx(tx, &target_job_id)?,
            "job",
            &target_job_id,
        )?;
        Ok(Outcome::Acquired(Box::new(acquired)))
    })?;

    match outcome {
        Outcome::None => Ok(None),
        Outcome::Acquired(job) => Ok(Some(*job)),
        Outcome::CancelledBeforeLease => Err(fail_precondition(
            "job cancellation was requested before lease acquisition",
        )),
        Outcome::Exhausted(msg) => Err(fail_precondition(msg)),
    }
}

fn cancel_queued_job_tx(
    tx: &Connection,
    job_id: &str,
    summary: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE jobs SET status = 'cancelled', summary = ?1, finished_at = ?2, updated_at = ?2 WHERE id = ?3",
        params![summary, now, job_id],
    )
    .map_db()?;
    tx.execute(
        "UPDATE job_runtime_leases
         SET cancel_requested = 1, cancel_reason = ?1, lease_owner = NULL, lease_expires_at = NULL, updated_at = ?2
         WHERE job_id = ?3",
        params![reason, now, job_id],
    )
    .map_db()?;
    Ok(())
}

/// Close a queue record for which the lifecycle coordinator has no queue worker.
/// Check the actual lease row under the same immediate transaction as the write.
/// A missing lease looks idle in the read model and cannot establish inactivity.
pub fn cancel_unstarted_upgrade(db: &Db, id: &str, actor: &str) -> Result<DurableJobRecord> {
    let id = assert_id(id, "jobId")?;
    let actor = assert_line(actor, 255, "actor", false)?;
    let mode = db.migration_mode();
    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let summary: Option<String> = tx
            .query_row(
                "SELECT j.summary FROM jobs j JOIN job_runtime_leases l ON l.job_id = j.id
                 WHERE j.id = ?1 AND j.kind = ?2 AND j.account_id IS NULL
                   AND j.status = 'queued' AND j.progress = 0 AND j.updated_at = j.created_at
                   AND j.started_at IS NULL AND j.finished_at IS NULL AND j.error IS NULL
                   AND j.log_path IS NULL AND json_type(j.detail, '$.runner') IS NULL
                   AND json_type(j.detail, '$.steps') IS NULL AND json_type(j.detail, '$.log') IS NULL
                   AND l.target_revision IS NULL AND l.attempt = 0 AND l.fencing_token = 0
                   AND l.lease_owner IS NULL AND l.lease_expires_at IS NULL
                   AND l.checkpoint_step IS NULL AND json(l.checkpoint_json) = '{}'
                   AND json(l.completed_steps_json) = '[]' AND l.failure_class IS NULL
                   AND l.needs_attention = 0 AND l.cancel_requested = 0 AND l.cancel_reason IS NULL
                   AND NOT EXISTS (SELECT 1 FROM upgrades WHERE status IN ('pending', 'running'))",
                params![id, UPGRADE_JOB_KIND],
                |row| row.get(0),
            )
            .optional()
            .map_db()?;
        let Some(summary) = summary else {
            return Err(fail_precondition("operation cannot be cancelled in this state"));
        };
        cancel_queued_job_tx(tx, &id, &summary, &format!("cancelled by {actor}"), &now_iso())?;
        must_exist(query_durable_job_tx(tx, &id)?, "job", &id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::upgrades::{
        CreateUpgradeInput, UpgradePhase, create_upgrade, set_upgrade_phase,
    };
    use xpanel_core::ErrorCode;

    #[test]
    fn a_job_without_output_has_the_log_of_its_record() {
        let detail = serde_json::json!({ "steps": [
            { "id": "save", "title": "Save the account", "state": "succeeded", "exitCode": null,
              "finishedAt": "2026-12-22T00:00:00.000Z" },
            { "id": "host", "title": "Create the account on the server", "state": "failed", "exitCode": 1 },
        ] });
        assert_eq!(
            recorded_log(&detail, Some("the web server refused"), Locale::En),
            "[2026-12-22T00:00:00.000Z] Save the account: succeeded\n\
             Create the account on the server: failed (exit 1)\n\
             Error: the web server refused\n"
        );
        let meter =
            serde_json::json!({ "meter": { "steps": [{ "id": "archive", "state": "done" }] } });
        assert_eq!(recorded_log(&meter, None, Locale::En), "archive: done\n");
        assert_eq!(
            recorded_log(&meter, Some("job not found"), Locale::Ar),
            "كتابة الأرشيف: تم\nخطأ: لم يُعثر على المهمة\n"
        );
        assert_eq!(recorded_log(&serde_json::json!({}), None, Locale::Ar), "");
    }

    #[test]
    fn a_finished_job_keeps_its_whole_log_and_its_lines() {
        let db = Db::open_test().unwrap();
        let input = EnqueueDurableJobInput {
            kind: "host.scan".into(),
            actor: "root".into(),
            ..Default::default()
        };
        let job = enqueue_durable_job(&db, &input).unwrap().job;
        let line = "/home/alice/a.txt:\tTest-Signature FOUND\n";
        let log = format!("{}\u{1b}[1mpassword=hunter22\n", line.repeat(1000));
        let detail = BTreeMap::from([
            ("log".to_owned(), log.into()),
            ("target".to_owned(), "a\nb".into()),
        ]);
        finish_job(
            &db,
            &job.id,
            JobStatus::Succeeded,
            None,
            None,
            Some(&detail),
        )
        .unwrap();
        let kept = get_durable_job(&db, &job.id).unwrap().unwrap().detail;
        let log = kept["log"].as_str().unwrap();
        assert_eq!(log.matches(line).count(), 1000);
        assert!(
            log.contains("\\u001b[1m") && !log.contains("hunter22"),
            "{}",
            &log[log.len() - 80..]
        );
        assert_eq!(kept["target"], "a\\u000ab");
    }

    fn queued(db: &Db) -> DurableJobRecord {
        enqueue_durable_job(
            db,
            &EnqueueDurableJobInput {
                kind: UPGRADE_JOB_KIND.into(),
                actor: "requester".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .job
    }

    fn assert_refused(db: &Db, id: &str) {
        let before = get_durable_job(db, id).unwrap().unwrap();
        let err = cancel_unstarted_upgrade(db, id, "operator").unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert_eq!(get_durable_job(db, id).unwrap().unwrap(), before);
    }

    #[test]
    fn a_change_of_the_release_waits_for_the_running_jobs_it_would_cut() {
        let db = Db::open_test().unwrap();
        db.with_conn(|conn| {
            for (kind, status, updated) in [
                ("backup.run", "running", "now"),
                ("transfer.pull", "running", "now"),
                ("host.reconcile", "running", "now"),
                ("restore.home", "succeeded", "now"),
                ("restore.home", "running", "-2 days"),
            ] {
                conn.execute(
                    "INSERT INTO jobs (id, kind, actor, status, summary, updated_at) VALUES
                     (?1, ?2, 'root', ?3, iif(?2 = 'backup.run', 'Back up account alice', ''),
                      strftime('%Y-%m-%dT%H:%M:%fZ', 'now', iif(?4 = 'now', '+0 days', ?4)))",
                    params![Uuid::new_v4().to_string(), kind, status, updated],
                )
                .map_db()?;
            }
            let mut jobs = jobs_cut_by_a_restart(conn)?;
            jobs.sort();
            assert_eq!(jobs, ["Back up account alice", "transfer.pull"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unstarted_upgrade_cancellation_requires_positive_evidence_of_an_idle_queue_record() {
        let db = Db::open_test().unwrap();
        for change in [
            "UPDATE jobs SET kind='host.reconcile' WHERE id=?1",
            "UPDATE jobs SET kind='account.provision' WHERE id=?1",
            "UPDATE jobs SET account_id=id WHERE id=?1",
            "UPDATE jobs SET status='running' WHERE id=?1",
            "UPDATE jobs SET status='succeeded' WHERE id=?1",
            "UPDATE jobs SET progress=1 WHERE id=?1",
            "UPDATE jobs SET started_at=created_at WHERE id=?1",
            "UPDATE jobs SET finished_at=created_at WHERE id=?1",
            "UPDATE jobs SET updated_at='2000-01-01T00:00:00.000Z' WHERE id=?1",
            "UPDATE jobs SET error='interrupted' WHERE id=?1",
            "UPDATE jobs SET log_path='/logs/job' WHERE id=?1",
            r#"UPDATE jobs SET detail='{"runner":"worker"}' WHERE id=?1"#,
            r#"UPDATE jobs SET detail='{"runner":null}' WHERE id=?1"#,
            r#"UPDATE jobs SET detail='{"steps":[]}' WHERE id=?1"#,
            r#"UPDATE jobs SET detail='{"log":"started"}' WHERE id=?1"#,
            "UPDATE job_runtime_leases SET target_revision=1 WHERE job_id=?1",
            "UPDATE job_runtime_leases SET lease_owner='worker' WHERE job_id=?1",
            "UPDATE job_runtime_leases SET lease_expires_at='2000-01-01T00:00:00.000Z' WHERE job_id=?1",
            "UPDATE job_runtime_leases SET attempt=1 WHERE job_id=?1",
            "UPDATE job_runtime_leases SET fencing_token=1 WHERE job_id=?1",
            "UPDATE job_runtime_leases SET checkpoint_step='precheck' WHERE job_id=?1",
            r#"UPDATE job_runtime_leases SET checkpoint_json='{"ok":true}' WHERE job_id=?1"#,
            r#"UPDATE job_runtime_leases SET completed_steps_json='["precheck"]' WHERE job_id=?1"#,
            "UPDATE job_runtime_leases SET failure_class='retryable' WHERE job_id=?1",
            "UPDATE job_runtime_leases SET needs_attention=1 WHERE job_id=?1",
            "UPDATE job_runtime_leases SET cancel_requested=1 WHERE job_id=?1",
            "UPDATE job_runtime_leases SET cancel_reason='prior request' WHERE job_id=?1",
        ] {
            let job = queued(&db);
            assert_eq!(
                db.with_conn(|tx| tx.execute(change, [&job.id]).map_db())
                    .unwrap(),
                1
            );
            assert_refused(&db, &job.id);
        }

        let id = Uuid::new_v4().to_string();
        db.with_conn(|tx| {
            tx.execute(
                "INSERT INTO jobs (id,kind,actor) VALUES (?1,?2,'requester')",
                params![id, UPGRADE_JOB_KIND],
            )
            .map_db()
        })
        .unwrap();
        assert_refused(&db, &id);
    }

    #[test]
    fn unstarted_upgrade_cancellation_rechecks_a_claim_and_an_active_lifecycle_transaction() {
        let db = Db::open_test().unwrap();
        let job = queued(&db);
        acquire_job_lease(
            &db,
            &AcquireJobLeaseInput {
                job_id: Some(job.id.clone()),
                kind: None,
                worker_id: "worker".into(),
                lease_duration_ms: None,
                now: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_refused(&db, &job.id);

        let waiting = queued(&db);
        let upgrade = create_upgrade(
            &db,
            &CreateUpgradeInput {
                id: None,
                from_version: "1.0.0".into(),
                to_version: "1.1.0".into(),
                actor: "operator".into(),
                from_schema_version: None,
                snapshot_path: None,
            },
        )
        .unwrap();
        assert_refused(&db, &waiting.id);
        set_upgrade_phase(&db, &upgrade.id, UpgradePhase::Precheck, None).unwrap();
        assert_refused(&db, &waiting.id);
    }
}
