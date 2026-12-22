use serde::{Deserialize, Serialize};
use xpanel_core::Id;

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
