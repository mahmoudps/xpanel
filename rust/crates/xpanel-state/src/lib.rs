//! Atomic desired-state JSON store (`/var/lib/xpanel/state/`), writer locking,
//! and generation snapshot/rollback contracts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use xpanel_core::{Account, Result};

pub const DEFAULT_STATE_ROOT: &str = "/var/lib/xpanel/state";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GenerationStatus {
    Pending,
    Tested,
    Active,
    Superseded,
    Failed,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocatedReferenceRecord {
    pub r#ref: String,
    pub kind: String,
    pub sequence: u64,
    pub entity_id: Option<String>,
    pub allocated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateAuthorityMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_lease_id: Option<String>,
    pub revision: u64,
    pub fencing_token: u64,
    pub updated_at: String,
    pub references: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocated_references: Option<BTreeMap<String, AllocatedReferenceRecord>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriterLockHolder {
    pub pid: u32,
    pub fencing_token: u64,
    pub acquired_at: String,
    pub lease_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fencing_token: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateStoreConfig {
    pub root: PathBuf,
    pub state_gid: Option<u32>,
}

impl Default for StateStoreConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from(DEFAULT_STATE_ROOT),
            state_gid: None,
        }
    }
}

/// Exclusive writer-lock lease protecting desired-state and audit mutations.
pub trait WriterLease {
    fn fencing_token(&self) -> u64;
    fn lease_id(&self) -> &str;
    fn assert_stable(&self) -> Result<()>;
    fn release(self) -> Result<()>;
}

/// Desired-state JSON repository & generation lifecycle contract.
pub trait DesiredStateStore {
    fn root(&self) -> &Path;
    fn read_authority_metadata(&self) -> Result<StateAuthorityMetadata>;
    fn list_accounts(&self) -> Result<Vec<Account>>;
    fn read_account(&self, username: &str) -> Result<Option<Account>>;
    fn snapshot_generation(&self, generation_id: &str) -> Result<()>;
    fn rollback_generation(&self, generation_id: &str, opts: &MutationOptions) -> Result<()>;
}
