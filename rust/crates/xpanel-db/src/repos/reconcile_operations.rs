use crate::client::Db;
use crate::errors::{
    SqliteResultExt, fail_conflict, fail_limit, fail_not_found, fail_precondition, fail_validation,
};
use crate::repos::official_references::{
    ReferenceOrigin, issue_reserved_job_reference_tx, require_operational_identity_tx,
    reserve_official_job_reference_tx,
};
use crate::validation::{
    assert_abs_path, assert_id, assert_int_range, assert_line, assert_sha256_hex, format_iso_ms,
    is_uuid, now_iso, sha256_hex,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileOperationSnapshot {
    pub locator: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileIntentReceipt {
    pub event_uid: String,
    pub entry_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileOperationRecord {
    pub job_id: Id,
    pub issuer_id: Id,
    pub request_key: String,
    pub request_fingerprint: String,
    pub binding: serde_json::Value,
    pub source_revision: i64,
    pub source_checksum: String,
    pub source_committed_lease_id: Option<Id>,
    pub snapshot: ReconcileOperationSnapshot,
    pub status: String,
    pub phase: String,
    pub reason: Option<String>,
    pub intent: Option<ReconcileIntentReceipt>,
    pub host_epoch: Option<i64>,
    pub execution_started_at: Option<String>,
    pub reference: Option<String>,
    pub cancel_requested: bool,
    pub lease_owner: Option<String>,
    pub fencing_token: i64,
    pub lease_expires_at: Option<String>,
    pub attempt: i64,
    pub max_attempts: i64,
    pub generation_id: Option<i64>,
    pub journal: Option<ReconcileOperationSnapshot>,
    pub receipt: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileExecutionLease {
    pub job_id: Id,
    pub worker_id: String,
    pub fencing_token: i64,
    pub host_epoch: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ReconcileClaimResult {
    Claimed {
        lease: ReconcileExecutionLease,
    },
    Idle,
    Blocked {
        #[serde(rename = "blockingJobId")]
        blocking_job_id: Id,
        #[serde(rename = "blockingStatus")]
        blocking_status: String,
        reference: Option<String>,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReserveReconcileResult {
    pub operation: ReconcileOperationRecord,
    pub deduplicated: bool,
    pub accepted: bool,
}

fn read_operation_tx(conn: &Connection, job_id: &str) -> Result<Option<ReconcileOperationRecord>> {
    conn.query_row(
        "SELECT o.job_id, o.issuer_id, o.request_key, o.request_fingerprint, o.binding_json,
                o.source_revision, o.source_checksum, o.source_committed_lease_id,
                o.snapshot_locator, o.snapshot_sha256, o.status, o.phase, o.reason,
                o.intent_event_uid, o.intent_entry_hash, o.host_epoch, o.execution_started_at,
                o.generation_id, o.journal_locator, o.journal_sha256, o.receipt_json,
                l.cancel_requested, l.lease_owner, l.fencing_token, l.lease_expires_at,
                l.attempt, l.max_attempts, r.reference_code
         FROM reconcile_operations o
         JOIN job_runtime_leases l ON l.job_id = o.job_id
         LEFT JOIN official_reference_ledger r
           ON r.issuer_id = o.issuer_id AND r.kind = 'job' AND r.entity_id = o.job_id
           AND r.publication_state = 'issued' AND r.tombstoned_at IS NULL
         WHERE o.job_id = ?1",
        params![job_id],
        |row| {
            let binding_s: String = row.get(4)?;
            let intent_uid: Option<String> = row.get(13)?;
            let intent_hash: Option<String> = row.get(14)?;
            let journal_loc: Option<String> = row.get(18)?;
            let journal_sha: Option<String> = row.get(19)?;
            let receipt_s: Option<String> = row.get(20)?;
            let cancel_req: i64 = row.get(21)?;

            Ok(ReconcileOperationRecord {
                job_id: row.get(0)?,
                issuer_id: row.get(1)?,
                request_key: row.get(2)?,
                request_fingerprint: row.get(3)?,
                binding: serde_json::from_str(&binding_s).unwrap_or(serde_json::Value::Null),
                source_revision: row.get(5)?,
                source_checksum: row.get(6)?,
                source_committed_lease_id: row.get(7)?,
                snapshot: ReconcileOperationSnapshot {
                    locator: row.get(8)?,
                    sha256: row.get(9)?,
                },
                status: row.get(10)?,
                phase: row.get(11)?,
                reason: row.get(12)?,
                intent: match (intent_uid, intent_hash) {
                    (Some(u), Some(h)) => Some(ReconcileIntentReceipt {
                        event_uid: u,
                        entry_hash: h,
                    }),
                    _ => None,
                },
                host_epoch: row.get(15)?,
                execution_started_at: row.get(16)?,
                generation_id: row.get(17)?,
                journal: match (journal_loc, journal_sha) {
                    (Some(l), Some(s)) => Some(ReconcileOperationSnapshot {
                        locator: l,
                        sha256: s,
                    }),
                    _ => None,
                },
                receipt: receipt_s.and_then(|s| serde_json::from_str(&s).ok()),
                cancel_requested: cancel_req == 1,
                lease_owner: row.get(22)?,
                fencing_token: row.get(23)?,
                lease_expires_at: row.get(24)?,
                attempt: row.get(25)?,
                max_attempts: row.get(26)?,
                reference: row.get(27)?,
            })
        },
    )
    .optional()
    .map_db()
}

pub fn get_reconcile_operation(
    db: &Db,
    job_id: &str,
) -> Result<Option<ReconcileOperationRecord>> {
    if !is_uuid(job_id) {
        return Ok(None);
    }
    let mode = db.migration_mode();
    let jid = job_id.to_ascii_lowercase();
    db.with_conn(|conn| {
        require_operational_identity_tx(conn, mode)?;
        read_operation_tx(conn, &jid)
    })
}

pub fn reserve_reconcile_operation(
    db: &Db,
    binding: &serde_json::Value,
    snapshot_locator: &str,
    snapshot_sha256: &str,
) -> Result<ReserveReconcileResult> {
    if !db.is_strict() {
        return Err(fail_precondition(
            "a verified strict file-backed database transaction is required",
        ));
    }
    let locator = assert_abs_path(snapshot_locator, "snapshot.locator")?;
    let snapshot_digest = assert_sha256_hex(snapshot_sha256, "snapshot.sha256")?;

    let request_key = binding
        .get("requestKey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| fail_validation("invalid reconcile requestKey"))?;
    let request_key = assert_line(request_key, 128, "requestKey", false)?;
    let request_fingerprint = binding
        .get("requestFingerprint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| fail_validation("invalid reconcile requestFingerprint"))?;
    let request_fingerprint = assert_sha256_hex(request_fingerprint, "requestFingerprint")?;

    let source = binding
        .get("source")
        .and_then(|v| v.as_object())
        .ok_or_else(|| fail_validation("invalid reconcile source"))?;
    let source_revision = source
        .get("revision")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| fail_validation("invalid reconcile source.revision"))?;
    let source_checksum = source
        .get("checksum")
        .and_then(|v| v.as_str())
        .ok_or_else(|| fail_validation("invalid reconcile source.checksum"))?;
    let source_checksum = assert_sha256_hex(source_checksum, "source.checksum")?;
    let source_lease = source
        .get("committedLeaseId")
        .and_then(|v| v.as_str())
        .map(|s| assert_id(s, "source.committedLeaseId"))
        .transpose()?;

    let principal_id = binding
        .get("authorization")
        .and_then(|v| v.get("principalId"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| fail_validation("invalid reconcile authorization.principalId"))?;
    let principal_id = assert_id(principal_id, "authorization.principalId")?;

    let account_id = binding
        .get("subject")
        .and_then(|v| v.get("account"))
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_str())
        .map(|s| assert_id(s, "subject.account.id"))
        .transpose()?;

    let binding_json = serde_json::to_string(binding)
        .map_err(|e| fail_validation(format!("cannot serialize reconcile binding: {e}")))?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        let issuer = require_operational_identity_tx(tx, mode)?;
        let existing: Option<(String, String, String)> = tx
            .query_row(
                "SELECT job_id, request_fingerprint, snapshot_sha256
                 FROM reconcile_operations WHERE issuer_id=?1 AND request_key=?2",
                params![issuer, request_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_db()?;

        if let Some((ex_job_id, ex_fp, ex_sha)) = existing {
            if ex_fp != request_fingerprint || ex_sha != snapshot_digest {
                return Err(fail_conflict(
                    "reconcile request key already binds a different operation",
                ));
            }
            let op = read_operation_tx(tx, &ex_job_id)?
                .ok_or_else(|| fail_not_found("reconcile operation", &ex_job_id))?;
            let accepted = op.intent.is_some() && op.status != "awaiting_intent";
            return Ok(ReserveReconcileResult {
                operation: op,
                deduplicated: true,
                accepted,
            });
        }

        let job_id = Uuid::new_v4().to_string();
        let now = now_iso();
        let reference = reserve_official_job_reference_tx(
            tx,
            &job_id,
            &now,
            ReferenceOrigin::New,
            None,
            false,
            mode,
        )?;
        tx.execute(
            "INSERT INTO jobs(id, kind, account_id, actor, status, summary, created_at, updated_at)
             VALUES(?1, 'host.reconcile', ?2, ?3, 'queued', 'Host configuration', ?4, ?4)",
            params![job_id, account_id, principal_id, now],
        )
        .map_db()?;
        tx.execute(
            "INSERT INTO job_runtime_leases(job_id, request_fingerprint, target_revision, reference_code, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![job_id, request_fingerprint, source_revision, reference, now],
        )
        .map_db()?;
        tx.execute(
            "INSERT INTO reconcile_operations(
               job_id, issuer_id, request_key, request_fingerprint, binding_json,
               source_revision, source_checksum, source_committed_lease_id,
               snapshot_locator, snapshot_sha256, status, phase, reason, created_at, updated_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'awaiting_intent', 'intent', 'submission_not_accepted', ?11, ?11)",
            params![
                job_id,
                issuer,
                request_key,
                request_fingerprint,
                binding_json,
                source_revision,
                source_checksum,
                source_lease,
                locator,
                snapshot_digest,
                now,
            ],
        )
        .map_db()?;

        let op = read_operation_tx(tx, &job_id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &job_id))?;
        Ok(ReserveReconcileResult {
            operation: op,
            deduplicated: false,
            accepted: false,
        })
    })
}

pub fn confirm_reconcile_intent(
    db: &Db,
    job_id: &str,
    intent_event_uid: &str,
    intent_entry_hash: &str,
) -> Result<ReconcileOperationRecord> {
    if !db.is_strict() {
        return Err(fail_precondition(
            "a verified strict file-backed database transaction is required",
        ));
    }
    let id = assert_id(job_id, "jobId")?;
    let event_uid = assert_id(intent_event_uid, "intentEventUid")?;
    let entry_hash = assert_sha256_hex(intent_entry_hash, "intentEntryHash")?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let op = read_operation_tx(tx, &id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &id))?;
        if let Some(ref existing_intent) = op.intent {
            if existing_intent.event_uid != event_uid || existing_intent.entry_hash != entry_hash {
                return Err(fail_conflict(
                    "operation intent differs from the confirmed audit record",
                ));
            }
            return Ok(op);
        }
        if op.status != "awaiting_intent" {
            return Err(fail_precondition(
                "operation is not awaiting intent confirmation",
            ));
        }
        let now = now_iso();
        issue_reserved_job_reference_tx(tx, &id, &now, mode)?;
        tx.execute(
            "UPDATE reconcile_operations
             SET status='queued', phase='queued', reason=NULL, intent_event_uid=?1, intent_entry_hash=?2, updated_at=?3
             WHERE job_id=?4 AND status='awaiting_intent'",
            params![event_uid, entry_hash, now, id],
        )
        .map_db()?;
        read_operation_tx(tx, &id)?.ok_or_else(|| fail_not_found("reconcile operation", &id))
    })
}

pub fn request_reconcile_cancellation(
    db: &Db,
    job_id: &str,
) -> Result<ReconcileOperationRecord> {
    if !db.is_strict() {
        return Err(fail_precondition(
            "a verified strict file-backed database transaction is required",
        ));
    }
    let id = assert_id(job_id, "jobId")?;
    let mode = db.migration_mode();
    db.transaction(|tx| {
        let issuer = require_operational_identity_tx(tx, mode)?;
        let op = read_operation_tx(tx, &id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &id))?;
        if op.status == "cancelled" {
            return Ok(op);
        }
        if !matches!(
            op.status.as_str(),
            "awaiting_intent" | "queued" | "running" | "cancelling"
        ) {
            return Err(fail_precondition(
                "operation cannot be cancelled in this state",
            ));
        }
        let now = now_iso();
        if op.status == "awaiting_intent" || op.status == "queued" {
            tx.execute(
                "UPDATE official_reference_ledger SET publication_state='abandoned'
                 WHERE issuer_id=?1 AND kind='job' AND entity_id=?2 AND publication_state='reserved'",
                params![issuer, id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE reconcile_operations
                 SET status='cancelled', phase='settled', reason='cancelled_before_effect', settled_at=?1, updated_at=?1
                 WHERE job_id=?2",
                params![now, id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE jobs SET status='cancelled', finished_at=?1, updated_at=?1 WHERE id=?2",
                params![now, id],
            )
            .map_db()?;
        } else {
            tx.execute(
                "UPDATE reconcile_operations SET status='cancelling', updated_at=?1 WHERE job_id=?2",
                params![now, id],
            )
            .map_db()?;
        }
        tx.execute(
            "UPDATE job_runtime_leases SET cancel_requested=1, updated_at=?1 WHERE job_id=?2",
            params![now, id],
        )
        .map_db()?;
        read_operation_tx(tx, &id)?.ok_or_else(|| fail_not_found("reconcile operation", &id))
    })
}

fn quarantine_expired_tx(conn: &Connection, now: &str) -> Result<usize> {
    let mut expired = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT o.job_id FROM reconcile_operations o
                 JOIN job_runtime_leases l ON l.job_id=o.job_id
                 WHERE o.status IN ('running','cancelling')
                   AND l.lease_expires_at IS NOT NULL AND l.lease_expires_at <= ?1
                 ORDER BY l.lease_expires_at, o.job_id LIMIT 100",
            )
            .map_db()?;
        let rows = stmt
            .query_map(params![now], |r| r.get::<_, String>(0))
            .map_db()?;
        for r in rows {
            expired.push(r.map_db()?);
        }
    }
    for id in &expired {
        conn.execute(
            "UPDATE reconcile_operations SET status='needs_attention', phase='attention', reason='lease_lost', updated_at=?1 WHERE job_id=?2",
            params![now, id],
        )
        .map_db()?;
        conn.execute(
            "UPDATE jobs SET status='failed', error='Execution lease lost; owned runtime quiescence and recovery inspection are required', finished_at=?1, updated_at=?1 WHERE id=?2",
            params![now, id],
        )
        .map_db()?;
        conn.execute(
            "UPDATE job_runtime_leases SET lease_owner=NULL, lease_expires_at=NULL, needs_attention=1, failure_class='unknown_outcome', updated_at=?1 WHERE job_id=?2",
            params![now, id],
        )
        .map_db()?;
    }
    Ok(expired.len())
}

pub fn quarantine_expired_reconcile_operations(db: &Db) -> Result<usize> {
    if !db.is_strict() {
        return Err(fail_precondition(
            "a verified strict file-backed database transaction is required",
        ));
    }
    let mode = db.migration_mode();
    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        quarantine_expired_tx(tx, &now_iso())
    })
}

fn host_blocker_tx(conn: &Connection) -> Result<Option<ReconcileClaimResult>> {
    conn.query_row(
        "SELECT o.job_id, o.status,
           CASE WHEN o.status IN ('running','cancelling') THEN 'execution_in_progress' ELSE o.reason END AS reason,
           r.reference_code
         FROM reconcile_operations o
         LEFT JOIN official_reference_ledger r
           ON r.entity_id=o.job_id AND r.kind='job' AND r.publication_state='issued' AND r.tombstoned_at IS NULL
         WHERE o.status IN ('running','cancelling','needs_attention')
         ORDER BY CASE WHEN o.status='needs_attention' THEN 0 ELSE 1 END, o.created_at, o.job_id
         LIMIT 1",
        [],
        |row| {
            Ok(ReconcileClaimResult::Blocked {
                blocking_job_id: row.get(0)?,
                blocking_status: row.get(1)?,
                reason: row.get(2)?,
                reference: row.get(3)?,
            })
        },
    )
    .optional()
    .map_db()
}

pub fn get_reconcile_host_blocker(db: &Db) -> Result<Option<ReconcileClaimResult>> {
    let mode = db.migration_mode();
    db.with_conn(|conn| {
        require_operational_identity_tx(conn, mode)?;
        host_blocker_tx(conn)
    })
}

pub fn claim_reconcile_operation(
    db: &Db,
    worker_id: &str,
    job_id: Option<&str>,
    lease_duration_ms: Option<i64>,
) -> Result<ReconcileClaimResult> {
    if !db.is_strict() {
        return Err(fail_precondition(
            "a verified strict file-backed database transaction is required",
        ));
    }
    let worker = assert_line(worker_id, 128, "workerId", false)?;
    let duration = match lease_duration_ms {
        None => 30_000,
        Some(ms) => assert_int_range(ms, 50, 3_600_000, "leaseDurationMs")?,
    };
    let id_filter = job_id.map(|id| assert_id(id, "jobId")).transpose()?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        let issuer = require_operational_identity_tx(tx, mode)?;
        let now_dt = OffsetDateTime::now_utc();
        let now = format_iso_ms(now_dt);
        quarantine_expired_tx(tx, &now)?;
        if let Some(blocker) = host_blocker_tx(tx)? {
            return Ok(blocker);
        }
        let candidate: Option<String> = tx
            .query_row(
                "SELECT o.job_id FROM reconcile_operations o
                 JOIN job_runtime_leases l ON l.job_id=o.job_id
                 WHERE o.issuer_id=?1 AND (?2 IS NULL OR o.job_id=?2) AND o.status='queued'
                 ORDER BY o.created_at, o.job_id LIMIT 1",
                params![issuer, id_filter],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        let Some(cand_id) = candidate else {
            return Ok(ReconcileClaimResult::Idle);
        };
        let op = read_operation_tx(tx, &cand_id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &cand_id))?;
        if op.intent.is_none() || op.reference.is_none() {
            return Err(fail_precondition(
                "unconfirmed or unissued operation is ineligible",
            ));
        }
        let prev_effect: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM reconcile_operation_effects WHERE job_id=?1 LIMIT 1",
                params![op.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if op.attempt >= op.max_attempts || prev_effect.is_some() {
            tx.execute(
                "UPDATE reconcile_operations SET status='needs_attention', phase='attention', reason='effect_outcome_unknown', updated_at=?1 WHERE job_id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE jobs SET status='failed', error='Reconcile execution requires recovery review', finished_at=?1, updated_at=?1 WHERE id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE job_runtime_leases SET lease_owner=NULL, lease_expires_at=NULL, needs_attention=1, failure_class='unknown_outcome', updated_at=?1 WHERE job_id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            return Ok(host_blocker_tx(tx)?.unwrap_or(ReconcileClaimResult::Idle));
        }
        if op.cancel_requested {
            tx.execute(
                "UPDATE reconcile_operations SET status='needs_attention', phase='attention', reason='effect_outcome_unknown', updated_at=?1 WHERE job_id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE jobs SET status='failed', error='Inconsistent cancellation requires owned runtime recovery inspection', finished_at=?1, updated_at=?1 WHERE id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            tx.execute(
                "UPDATE job_runtime_leases SET lease_owner=NULL, lease_expires_at=NULL, needs_attention=1, failure_class='unknown_outcome', updated_at=?1 WHERE job_id=?2",
                params![now, op.job_id],
            )
            .map_db()?;
            return Ok(host_blocker_tx(tx)?.unwrap_or(ReconcileClaimResult::Idle));
        }

        let epoch: Option<i64> = tx
            .query_row(
                "UPDATE reconcile_host_epochs SET last_epoch=last_epoch+1
                 WHERE issuer_id=?1 AND last_epoch<9007199254740991 RETURNING last_epoch",
                params![issuer],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        let Some(host_epoch) = epoch else {
            return Err(fail_limit("reconcile execution epoch is exhausted"));
        };
        let token = op.fencing_token + 1;
        let lease_expiry = format_iso_ms(now_dt + Duration::milliseconds(duration));
        tx.execute(
            "UPDATE job_runtime_leases
             SET lease_owner=?1, fencing_token=?2, attempt=attempt+1, lease_expires_at=?3, updated_at=?4
             WHERE job_id=?5",
            params![worker, token, lease_expiry, now, op.job_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE jobs SET status='running', started_at=COALESCE(started_at,?1), updated_at=?1 WHERE id=?2",
            params![now, op.job_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE reconcile_operations
             SET status='running', phase='prepare', host_epoch=?1, execution_started_at=?2, updated_at=?2
             WHERE job_id=?3",
            params![host_epoch, now, op.job_id],
        )
        .map_db()?;

        Ok(ReconcileClaimResult::Claimed {
            lease: ReconcileExecutionLease {
                job_id: op.job_id,
                worker_id: worker,
                fencing_token: token,
                host_epoch,
            },
        })
    })
}

fn active_lease_tx(
    conn: &Connection,
    lease: &ReconcileExecutionLease,
    now: &str,
) -> Result<ReconcileOperationRecord> {
    let op = read_operation_tx(conn, &assert_id(&lease.job_id, "jobId")?)?
        .ok_or_else(|| fail_not_found("reconcile operation", &lease.job_id))?;
    let last_epoch: Option<i64> = conn
        .query_row(
            "SELECT last_epoch FROM reconcile_host_epochs WHERE issuer_id=?1",
            params![op.issuer_id],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    if last_epoch != Some(lease.host_epoch)
        || op.host_epoch != Some(lease.host_epoch)
        || op.lease_owner.as_deref() != Some(lease.worker_id.as_str())
        || op.fencing_token != lease.fencing_token
        || op.lease_expires_at.as_deref().is_none_or(|e| e <= now)
    {
        return Err(fail_conflict(
            "reconcile execution lease is expired or superseded",
        ));
    }
    if op.status != "running" && op.status != "cancelling" {
        return Err(fail_precondition("reconcile operation is not running"));
    }
    Ok(op)
}

pub fn renew_reconcile_lease(
    db: &Db,
    lease: &ReconcileExecutionLease,
    duration_ms: Option<i64>,
) -> Result<ReconcileOperationRecord> {
    let duration = match duration_ms {
        None => 30_000,
        Some(ms) => assert_int_range(ms, 50, 3_600_000, "leaseDurationMs")?,
    };
    let mode = db.migration_mode();
    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let now_dt = OffsetDateTime::now_utc();
        let now = format_iso_ms(now_dt);
        active_lease_tx(tx, lease, &now)?;
        let expiry = format_iso_ms(now_dt + Duration::milliseconds(duration));
        tx.execute(
            "UPDATE job_runtime_leases SET lease_expires_at=?1, updated_at=?2 WHERE job_id=?3",
            params![expiry, now, lease.job_id],
        )
        .map_db()?;
        read_operation_tx(tx, &lease.job_id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &lease.job_id))
    })
}

pub fn checkpoint_reconcile_operation(
    db: &Db,
    lease: &ReconcileExecutionLease,
    phase: &str,
    generation_id: Option<i64>,
    journal: Option<&ReconcileOperationSnapshot>,
) -> Result<ReconcileOperationRecord> {
    if !matches!(
        phase,
        "prepare" | "stage" | "test" | "activate" | "reload" | "verify" | "settle"
    ) {
        return Err(fail_validation("invalid reconcile phase"));
    }
    let gen_id = generation_id
        .map(|g| assert_int_range(g, 1, i64::MAX, "generationId"))
        .transpose()?;
    let (j_loc, j_sha) = match journal {
        None => (None, None),
        Some(j) => (
            Some(assert_abs_path(&j.locator, "journal.locator")?),
            Some(assert_sha256_hex(&j.sha256, "journal.sha256")?),
        ),
    };
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let now = now_iso();
        let op = active_lease_tx(tx, lease, &now)?;
        if let Some(gid) = gen_id {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT id FROM config_generations WHERE id=?1",
                    params![gid],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if exists.is_none() {
                return Err(fail_precondition(
                    "operation generation must exist in the durable generation registry",
                ));
            }
            if let Some(existing_gid) = op.generation_id
                && existing_gid != gid
            {
                return Err(fail_conflict("operation generation is already bound"));
            }
        }
        if let (Some(existing_j), Some(loc), Some(sha)) = (&op.journal, &j_loc, &j_sha)
            && (&existing_j.locator != loc || &existing_j.sha256 != sha)
        {
            return Err(fail_conflict("operation journal is already bound"));
        }

        tx.execute(
            "UPDATE reconcile_operations
             SET phase=?1, generation_id=COALESCE(generation_id,?2),
                 journal_locator=COALESCE(journal_locator,?3),
                 journal_sha256=COALESCE(journal_sha256,?4),
                 updated_at=?5
             WHERE job_id=?6",
            params![phase, gen_id, j_loc, j_sha, now, lease.job_id],
        )
        .map_db()?;
        read_operation_tx(tx, &lease.job_id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &lease.job_id))
    })
}

pub fn record_reconcile_effect_intent(
    db: &Db,
    lease: &ReconcileExecutionLease,
    effect_key: &str,
    intent: &BTreeMap<String, serde_json::Value>,
) -> Result<(i64, bool)> {
    let key = assert_line(effect_key, 128, "effectKey", false)?;
    let text = serde_json::to_string(intent)
        .map_err(|e| fail_validation(format!("intent must be a JSON object: {e}")))?;
    if text.len() > 64 * 1024 {
        return Err(fail_limit("intent is too large"));
    }
    let fingerprint = sha256_hex(text.as_bytes());
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let now = now_iso();
        let op = active_lease_tx(tx, lease, &now)?;
        if op.cancel_requested {
            return Err(fail_precondition("cancellation prevents a new host effect"));
        }
        let existing: Option<(i64, String, String)> = tx
            .query_row(
                "SELECT effect_sequence, intent_sha256, state
                 FROM reconcile_operation_effects WHERE job_id=?1 AND attempt=?2 AND effect_key=?3",
                params![lease.job_id, op.attempt, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_db()?;
        if let Some((seq, fp, state)) = existing {
            if fp != fingerprint {
                return Err(fail_conflict("effect key already has different intent"));
            }
            if state != "observed" {
                return Err(fail_precondition(
                    "existing effect intent has an unknown outcome and must not be replayed",
                ));
            }
            return Ok((seq, true));
        }

        let seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(effect_sequence), 0) + 1
                 FROM reconcile_operation_effects WHERE job_id=?1 AND attempt=?2",
                params![lease.job_id, op.attempt],
                |r| r.get(0),
            )
            .map_db()?;
        let seq = assert_int_range(seq, 1, 1024, "effectSequence")?;
        tx.execute(
            "INSERT INTO reconcile_operation_effects(
               job_id, attempt, effect_sequence, effect_key, host_epoch,
               lease_fencing_token, intent_json, intent_sha256, state, started_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'started', ?9)",
            params![
                lease.job_id,
                op.attempt,
                seq,
                key,
                lease.host_epoch,
                lease.fencing_token,
                text,
                fingerprint,
                now,
            ],
        )
        .map_db()?;
        Ok((seq, false))
    })
}

pub fn record_reconcile_effect_observation(
    db: &Db,
    lease: &ReconcileExecutionLease,
    sequence: i64,
    observation: &BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let text = serde_json::to_string(observation)
        .map_err(|e| fail_validation(format!("observation must be a JSON object: {e}")))?;
    if text.len() > 64 * 1024 {
        return Err(fail_limit("observation is too large"));
    }
    let idx = assert_int_range(sequence, 1, 1024, "effectSequence")?;
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let now = now_iso();
        let op = active_lease_tx(tx, lease, &now)?;
        let updated: Option<i64> = tx
            .query_row(
                "UPDATE reconcile_operation_effects
                 SET state='observed', observation_json=?1, observed_at=?2
                 WHERE job_id=?3 AND attempt=?4 AND effect_sequence=?5
                   AND host_epoch=?6 AND lease_fencing_token=?7 AND state='started'
                 RETURNING effect_sequence",
                params![
                    text,
                    now,
                    lease.job_id,
                    op.attempt,
                    idx,
                    lease.host_epoch,
                    lease.fencing_token,
                ],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if updated.is_none() {
            return Err(fail_conflict(
                "effect intent is missing, superseded or already observed",
            ));
        }
        Ok(())
    })
}

pub fn settle_reconcile_operation(
    db: &Db,
    lease: &ReconcileExecutionLease,
    status: &str,
    reason: Option<&str>,
    receipt: Option<&serde_json::Value>,
) -> Result<ReconcileOperationRecord> {
    if !matches!(
        status,
        "applied" | "unchanged" | "failed" | "cancelled" | "superseded" | "needs_attention"
    ) {
        return Err(fail_validation("invalid reconcile settlement status"));
    }
    let success = status == "applied" || status == "unchanged";
    let mode = db.migration_mode();

    db.transaction(|tx| {
        require_operational_identity_tx(tx, mode)?;
        let now = now_iso();
        let op = active_lease_tx(tx, lease, &now)?;
        let outstanding: Option<String> = tx
            .query_row(
                "SELECT state FROM reconcile_operation_effects WHERE job_id=?1 AND state != 'observed' LIMIT 1",
                params![lease.job_id],
                |r| r.get(0),
            )
            .optional()
            .map_db()?;
        if outstanding.is_some() && status != "needs_attention" {
            return Err(fail_precondition(
                "unobserved effects require recovery attention before final settlement",
            ));
        }

        let receipt_json = if success {
            let r = receipt.ok_or_else(|| fail_validation("completed outcome requires receipt"))?;
            let gen_id = r
                .get("generation")
                .and_then(|g| g.get("id"))
                .and_then(|v| v.as_i64());
            let files_checksum = r
                .get("generation")
                .and_then(|g| g.get("filesChecksum"))
                .and_then(|v| v.as_str());
            if op.generation_id.is_none() || gen_id != op.generation_id {
                return Err(fail_conflict(
                    "receipt generation does not match the bound operation",
                ));
            }
            let active_gen: Option<(String, String)> = tx
                .query_row(
                    "SELECT status, checksum FROM config_generations WHERE id=?1",
                    params![op.generation_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_db()?;
            match active_gen {
                Some((st, cs)) if st == "active" && Some(cs.as_str()) == files_checksum => {}
                _ => {
                    return Err(fail_precondition(
                        "receipt must match the actual durable active generation",
                    ));
                }
            }
            Some(
                serde_json::to_string(r)
                    .map_err(|e| fail_validation(format!("invalid receipt: {e}")))?,
            )
        } else {
            None
        };

        let phase = if status == "needs_attention" {
            "attention"
        } else {
            "settled"
        };
        let final_reason = if success { None } else { reason };
        let job_status = if success {
            "succeeded"
        } else if status == "cancelled" {
            "cancelled"
        } else {
            "failed"
        };
        let job_progress = if success { 100i64 } else { 0i64 };
        let job_error = if job_status == "failed" {
            Some("Reconcile operation did not complete; inspect the operation outcome")
        } else {
            None
        };
        let needs_attention = if status == "needs_attention" { 1i64 } else { 0i64 };
        let failure_class = if status == "needs_attention" {
            Some("unknown_outcome")
        } else {
            None
        };

        tx.execute(
            "UPDATE reconcile_operations
             SET status=?1, phase=?2, reason=?3, receipt_json=?4, settled_at=?5, updated_at=?5
             WHERE job_id=?6",
            params![status, phase, final_reason, receipt_json, now, lease.job_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE jobs SET status=?1, progress=?2, error=?3, finished_at=?4, updated_at=?4 WHERE id=?5",
            params![job_status, job_progress, job_error, now, lease.job_id],
        )
        .map_db()?;
        tx.execute(
            "UPDATE job_runtime_leases
             SET lease_owner=NULL, lease_expires_at=NULL, needs_attention=?1, failure_class=?2, updated_at=?3
             WHERE job_id=?4",
            params![needs_attention, failure_class, now, lease.job_id],
        )
        .map_db()?;

        read_operation_tx(tx, &lease.job_id)?
            .ok_or_else(|| fail_not_found("reconcile operation", &lease.job_id))
    })
}
