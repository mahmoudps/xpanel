//! Atomic desired-state JSON store (`paths::STATE_ROOT`), writer locking,
//! and generation snapshot/rollback contracts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use xpanel_core::{Account, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GenerationStatus {
    Pending,
    Tested,
    Active,
    Superseded,
    Failed,
    #[serde(rename = "rolled_back")]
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
    /// The server administrator asks for this change, so a site may stand on a name of the
    /// server, or above or below a name of another account.
    #[serde(default)]
    pub by_administrator: bool,
}

impl MutationOptions {
    pub fn by_administrator() -> Self {
        Self {
            by_administrator: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateStoreConfig {
    pub root: PathBuf,
    pub state_gid: Option<u32>,
}

impl Default for StateStoreConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from(paths::STATE_ROOT),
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

pub mod account_mail;
pub mod account_moves;
pub mod account_rename;
pub mod atomic;
pub mod autossl;
pub mod backup_cron;
pub mod backup_target;
pub mod domain_forwards;
pub mod dynamic_dns;
mod feature_list_move;
pub mod generation;
pub mod integrations;
pub mod layout_move;
pub mod lifecycle_admission;
pub mod lifecycle_hooks;
pub mod lock;
pub mod mail_access;
pub mod mail_marketing;
pub mod mail_outbound;
pub mod monitoring_alerts;
pub mod notification_templates;
pub mod paths;
pub mod server_settings;
pub mod site_applications;
mod state_copy;
pub mod state_keys;
pub mod store;
pub mod types;
pub mod update_policy;
pub mod validate;

pub use atomic::{
    CLOCK_SLACK, atomic_remove, atomic_remove_checked, atomic_write_bytes, atomic_write_json,
    atomic_write_json_checked, claim_state_ownership, confined_state_path, ensure_state_dir,
    format_iso_utc, fsync_dir, list_json_files, list_subdirs, lookup_passwd_owner, now_iso_utc,
    parse_iso_utc, read_json_if_exists, read_json_value_if_exists, read_text_if_exists, saved_time,
    sha256_hex,
};
pub use generation::{
    detect_config_drift, kept_generations, list_generation_ids, parse_generation_id,
    read_applied_generation, read_drift_report, read_generation_manifest, read_generation_snapshot,
    read_validated_generation_snapshot, record_applied_generation, remove_old_generation_files,
    removed_accounts, restore_snapshot_with_lock, save_drift_report, save_generation_manifest,
    save_generation_snapshot, validate_snapshot,
};
pub use lock::{
    FileWriterLease, WriteIntentBackup, WriteIntentRecord, WriterLock, WriterLockOptions,
};
pub use mail_access::MailAccess;
pub use server_settings::ServerSettingsStore;
pub use state_copy::{StateFile, read_copy};
pub use store::StateStore;
pub use types::*;
