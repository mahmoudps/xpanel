use crate::migrate::checksum_of;
use crate::{OPERATIONAL_MIGRATION_NAMES, OPERATIONAL_SCHEMA_VERSION, OperationalMigrationMode};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

pub const ALL_STRICT_TABLES: &[&str] = &[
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
    "idx_resellers",
    "idx_plans",
    "idx_accounts",
    "idx_domains",
    "idx_service_users",
    "idx_databases",
];

pub const UPGRADE_STATUSES: &[&str] = &["pending", "running", "succeeded", "failed", "rolled_back"];
pub const UPGRADE_PHASES: &[&str] = &[
    "precheck",
    "snapshot",
    "stage",
    "migrate",
    "switch",
    "health-check",
    "rollback",
];
pub const GENERATION_STATUSES: &[&str] = &[
    "pending",
    "tested",
    "active",
    "superseded",
    "failed",
    "rolled_back",
];
pub const JOB_STATUSES: &[&str] = &["queued", "running", "succeeded", "failed", "cancelled"];

pub const EMBEDDED_MIGRATION_SQLS: &[(&str, &str)] = &[
    ("0001_init.sql", include_str!("migrations/0001_init.sql")),
    (
        "0002_mailbox_sessions.sql",
        include_str!("migrations/0002_mailbox_sessions.sql"),
    ),
    (
        "0003_job_references_reconcile.sql",
        include_str!("migrations/0003_job_references_reconcile.sql"),
    ),
    (
        "0004_host_metrics_observations.sql",
        include_str!("migrations/0004_host_metrics_observations.sql"),
    ),
    (
        "0005_team_sign_in.sql",
        include_str!("migrations/0005_team_sign_in.sql"),
    ),
    (
        "0006_panel_handoffs.sql",
        include_str!("migrations/0006_panel_handoffs.sql"),
    ),
    (
        "0007_reseller_oversell.sql",
        include_str!("migrations/0007_reseller_oversell.sql"),
    ),
    (
        "0008_identity_factors.sql",
        include_str!("migrations/0008_identity_factors.sql"),
    ),
    (
        "0009_moved_password_hashes.sql",
        include_str!("migrations/0009_moved_password_hashes.sql"),
    ),
    (
        "0010_api_token_accounts.sql",
        include_str!("migrations/0010_api_token_accounts.sql"),
    ),
    (
        "0011_api_token_subject.sql",
        include_str!("migrations/0011_api_token_subject.sql"),
    ),
    (
        "0012_idempotency_keys.sql",
        include_str!("migrations/0012_idempotency_keys.sql"),
    ),
    (
        "0013_moved_password_schemes_contract.sql",
        include_str!("migrations/0013_moved_password_schemes_contract.sql"),
    ),
];

/// Immutable reference identity schema 3 predates all subsequent additive migrations.
pub const OPERATIONAL_IDENTITY_MIGRATIONS_JSON: &str = concat!(
    r#"[{"version":1,"name":"0001_init.sql","checksum":"bf031b22c2150c8cad858faebfe7f8f74774c5018cdb7cf7fb08c674f584d8ba"},"#,
    r#"{"version":2,"name":"0002_mailbox_sessions.sql","checksum":"e3ecf5c4bca98a5c85fca1f35a7dd894342f0206a5e586500df7628cc737f68c"},"#,
    r#"{"version":3,"name":"0003_job_references_reconcile.sql","checksum":"3393ca7c8a4bc04ecf3202b989bc34e13fa3ee5a417eceeb5092c14a1c59ca99"}]"#
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedMigrationRow {
    pub version: usize,
    pub name: String,
    pub checksum: String,
}

static REVIEWED_MIGRATIONS: LazyLock<Vec<ReviewedMigrationRow>> = LazyLock::new(|| {
    EMBEDDED_MIGRATION_SQLS
        .iter()
        .enumerate()
        .map(|(idx, (name, sql))| ReviewedMigrationRow {
            version: idx + 1,
            name: (*name).to_string(),
            checksum: checksum_of(sql),
        })
        .collect()
});

pub fn reviewed_migrations() -> &'static [ReviewedMigrationRow] {
    &REVIEWED_MIGRATIONS
}

pub fn is_reviewed_operational_migration_set(
    rows: &[ReviewedMigrationRow],
    mode: OperationalMigrationMode,
) -> bool {
    let expected = reviewed_migrations();
    let len_ok = match mode {
        OperationalMigrationMode::Complete => rows.len() == expected.len(),
        OperationalMigrationMode::PreMigration => {
            rows.len() >= OPERATIONAL_SCHEMA_VERSION && rows.len() <= expected.len()
        }
    };
    if !len_ok {
        return false;
    }
    rows.iter()
        .zip(expected.iter())
        .all(|(row, exp)| row == exp)
}

pub fn matches_reviewed_operational_migrations(
    receipt: &str,
    applied: &[ReviewedMigrationRow],
    mode: OperationalMigrationMode,
) -> bool {
    if !is_reviewed_operational_migration_set(applied, mode) {
        return false;
    }
    if receipt == OPERATIONAL_IDENTITY_MIGRATIONS_JSON {
        return true;
    }
    match serde_json::to_string(applied) {
        Ok(exact_applied) => receipt == exact_applied,
        Err(_) => false,
    }
}

pub fn expected_migration_names_match() -> bool {
    EMBEDDED_MIGRATION_SQLS
        .iter()
        .map(|(n, _)| *n)
        .eq(OPERATIONAL_MIGRATION_NAMES.iter().copied())
}
