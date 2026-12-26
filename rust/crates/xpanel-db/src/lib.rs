//! Operational SQLite database, reviewed expand-only migration runner,
//! and tamper-evident SHA-256 hash-chained audit repository.

pub mod client;
pub mod errors;
pub mod migrate;
pub mod repos;
pub mod schema;
pub mod sql_lexer;
pub mod validation;

pub use client::{Db, StrictDatabaseIdentity, copy_database, verify_strict_connection};
pub use errors::to_xpanel_error;
pub use migrate::{
    MIGRATIONS_TABLE, Migration, assert_migration_allowed, assert_sequence, checksum_of,
    current_schema_version_conn, embedded_migrations, latest_schema_version,
    load_migrations_from_dir, migrate_conn, migration_violations, parse_migration,
};
pub use repos::*;
pub use schema::{
    ALL_STRICT_TABLES, EMBEDDED_MIGRATION_SQLS, GENERATION_STATUSES, JOB_STATUSES,
    OPERATIONAL_IDENTITY_MIGRATIONS_JSON, ReviewedMigrationRow, UPGRADE_PHASES, UPGRADE_STATUSES,
    is_reviewed_operational_migration_set, matches_reviewed_operational_migrations,
    reviewed_migrations,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use xpanel_core::{AuditOutcome, Result};

pub const OPERATIONAL_SCHEMA_VERSION: usize = 3;

pub const OPERATIONAL_MIGRATION_NAMES: &[&str] = &[
    "0001_init.sql",
    "0002_mailbox_sessions.sql",
    "0003_job_references_reconcile.sql",
    "0004_host_metrics_observations.sql",
    "0005_team_sign_in.sql",
    "0006_panel_handoffs.sql",
    "0007_reseller_oversell.sql",
    "0008_identity_factors.sql",
    "0009_moved_password_hashes.sql",
    "0010_api_token_accounts.sql",
    "0011_api_token_subject.sql",
    "0012_idempotency_keys.sql",
    "0013_moved_password_schemes_contract.sql",
];

pub const OPERATIONAL_TABLES: &[&str] = &[
    "xpanel_schema_migrations",
    "principals",
    "sessions",
    "mailbox_sessions",
    "handoff_mailbox_sessions",
    "totp_enrollments",
    "api_tokens",
    "login_attempts",
    "lockouts",
    "login_failure_counters",
    "team_credentials",
    "team_sessions",
    "panel_handoffs",
    "security_questions",
    "security_verified_ips",
    "external_identities",
    "moved_password_hashes",
    "idempotency_keys",
    "config_generations",
    "upgrades",
    "jobs",
    "job_runtime_leases",
    "operational_identity",
    "official_reference_counters",
    "official_reference_ledger",
    "legacy_reference_reviews",
    "legacy_reference_repairs",
    "reconcile_host_epochs",
    "reconcile_operations",
    "reconcile_operation_effects",
    "metrics_history",
    "audit_log",
];

pub const DERIVED_INDEX_TABLES: &[&str] = &[
    "idx_resellers",
    "idx_plans",
    "idx_accounts",
    "idx_domains",
    "idx_service_users",
    "idx_databases",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DurabilityMode {
    Normal,
    #[default]
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OperationalMigrationMode {
    #[default]
    Complete,
    PreMigration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbConfig {
    pub path: PathBuf,
    pub durability: DurabilityMode,
    pub busy_timeout_ms: u32,
    pub wal: bool,
    pub migrations: OperationalMigrationMode,
}

impl Default for DbConfig {
    fn default() -> Self {
        Self {
            path: PathBuf::from(":memory:"),
            durability: DurabilityMode::Normal,
            busy_timeout_ms: client::BUSY_TIMEOUT_MS,
            wal: false,
            migrations: OperationalMigrationMode::Complete,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateResult {
    pub applied: Vec<String>,
    pub already_applied: Vec<String>,
    pub unknown_applied: Vec<String>,
    pub version: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAuditEntry {
    pub actor: String,
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub detail: BTreeMap<String, serde_json::Value>,
    pub outcome: AuditOutcome,
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditFileRecord {
    pub seq: u64,
    pub event_uid: String,
    pub id: String,
    pub at: String,
    pub actor: String,
    pub principal_id: Option<String>,
    pub ip: Option<String>,
    pub action: String,
    pub target: String,
    pub detail: BTreeMap<String, serde_json::Value>,
    pub outcome: AuditOutcome,
    pub prev_hash: String,
    pub entry_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainVerificationResult {
    pub valid: bool,
    pub entries_verified: u64,
    pub last_seq: u64,
    pub last_entry_hash: String,
    pub tampered_at_seq: Option<u64>,
    pub error: Option<String>,
    pub quarantined_tail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditRotationResult {
    pub archive_path: String,
    pub anchor_path: String,
    pub rotated_entries: u64,
    pub last_seq: u64,
    pub last_entry_hash: String,
}

pub trait MigrationRunner {
    fn migrate(&self) -> Result<MigrateResult>;
    fn current_schema_version(&self) -> Result<usize>;
}

pub trait AuditRepository {
    fn append_audit(
        &self,
        entry: &NewAuditEntry,
        audit_log_path: Option<&std::path::Path>,
    ) -> Result<AuditFileRecord>;

    fn verify_audit_chain(
        &self,
        audit_log_path: &std::path::Path,
        quarantine_truncated_tail: bool,
    ) -> Result<AuditChainVerificationResult>;
}
