use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_conflict, fail_precondition, fail_validation};
use crate::repos::util::{clamp_limit, must_exist};
use crate::validation::{assert_abs_path, assert_id, assert_line, assert_semver, is_uuid, now_iso};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    RolledBack,
}

impl UpgradeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpgradePhase {
    Precheck,
    Snapshot,
    Stage,
    Migrate,
    Switch,
    HealthCheck,
    Rollback,
}

impl UpgradePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Precheck => "precheck",
            Self::Snapshot => "snapshot",
            Self::Stage => "stage",
            Self::Migrate => "migrate",
            Self::Switch => "switch",
            Self::HealthCheck => "health-check",
            Self::Rollback => "rollback",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeRecord {
    pub id: Id,
    pub from_version: String,
    pub to_version: String,
    pub from_schema_version: Option<i64>,
    pub to_schema_version: Option<i64>,
    pub status: UpgradeStatus,
    pub phase: Option<UpgradePhase>,
    pub health_report: Option<BTreeMap<String, serde_json::Value>>,
    pub snapshot_path: Option<String>,
    pub error: Option<String>,
    pub actor: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateUpgradeInput {
    pub id: Option<Id>,
    pub from_version: String,
    pub to_version: String,
    pub actor: String,
    pub from_schema_version: Option<i64>,
    pub snapshot_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpgradeOutcome {
    pub status: UpgradeStatus,
    pub health_report: Option<BTreeMap<String, serde_json::Value>>,
    pub error: Option<String>,
    pub to_schema_version: Option<i64>,
}

const UPGRADE_COLS: &str = "id, from_version, to_version, from_schema_version, to_schema_version, status, phase, health_report, snapshot_path, error, actor, created_at, started_at, finished_at";

fn parse_status(s: &str) -> UpgradeStatus {
    match s {
        "running" => UpgradeStatus::Running,
        "succeeded" => UpgradeStatus::Succeeded,
        "failed" => UpgradeStatus::Failed,
        "rolled_back" => UpgradeStatus::RolledBack,
        _ => UpgradeStatus::Pending,
    }
}

fn parse_phase(s: &str) -> Option<UpgradePhase> {
    match s {
        "precheck" => Some(UpgradePhase::Precheck),
        "snapshot" => Some(UpgradePhase::Snapshot),
        "stage" => Some(UpgradePhase::Stage),
        "migrate" => Some(UpgradePhase::Migrate),
        "switch" => Some(UpgradePhase::Switch),
        "health-check" => Some(UpgradePhase::HealthCheck),
        "rollback" => Some(UpgradePhase::Rollback),
        _ => None,
    }
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UpgradeRecord> {
    let status_s: String = row.get(5)?;
    let phase_s: Option<String> = row.get(6)?;
    let report_s: Option<String> = row.get(7)?;
    Ok(UpgradeRecord {
        id: row.get(0)?,
        from_version: row.get(1)?,
        to_version: row.get(2)?,
        from_schema_version: row.get(3)?,
        to_schema_version: row.get(4)?,
        status: parse_status(&status_s),
        phase: phase_s.as_deref().and_then(parse_phase),
        health_report: report_s.and_then(|s| serde_json::from_str(&s).ok()),
        snapshot_path: row.get(8)?,
        error: row.get(9)?,
        actor: row.get(10)?,
        created_at: row.get(11)?,
        started_at: row.get(12)?,
        finished_at: row.get(13)?,
    })
}

fn get_upgrade_tx(conn: &Connection, id: &str) -> Result<Option<UpgradeRecord>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    let uid = assert_id(id, "id")?;
    conn.query_row(
        &format!("SELECT {UPGRADE_COLS} FROM upgrades WHERE id = ?1"),
        params![uid],
        from_row,
    )
    .optional()
    .map_db()
}

fn in_flight_upgrade_tx(conn: &Connection) -> Result<Option<UpgradeRecord>> {
    conn.query_row(
        &format!("SELECT {UPGRADE_COLS} FROM upgrades WHERE status IN ('pending', 'running') LIMIT 1"),
        [],
        from_row,
    )
    .optional()
    .map_db()
}

pub fn create_upgrade(db: &Db, input: &CreateUpgradeInput) -> Result<UpgradeRecord> {
    let from_version = assert_semver(&input.from_version, "fromVersion")?;
    let to_version = assert_semver(&input.to_version, "toVersion")?;
    if from_version == to_version {
        return Err(fail_validation(
            "fromVersion and toVersion are the same",
        ));
    }
    let id = match input.id.as_deref() {
        Some(raw) => assert_id(raw, "upgrade id")?,
        None => Uuid::new_v4().to_string(),
    };
    let actor = assert_line(&input.actor, 255, "actor", false)?;
    if let Some(sv) = input.from_schema_version
        && sv < 0
    {
        return Err(fail_validation("fromSchemaVersion must be >= 0"));
    }
    let snapshot_path = input
        .snapshot_path
        .as_deref()
        .map(|p| assert_abs_path(p, "snapshotPath"))
        .transpose()?;
    let now = now_iso();

    db.transaction(|tx| {
        if let Some(in_flight) = in_flight_upgrade_tx(tx)? {
            return Err(fail_conflict(format!(
                "another upgrade is in progress ({})",
                in_flight.id
            )));
        }
        tx.query_row(
            &format!(
                "INSERT INTO upgrades (
                   id, from_version, to_version, from_schema_version, status, snapshot_path, actor, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7)
                 RETURNING {UPGRADE_COLS}"
            ),
            params![
                id,
                from_version,
                to_version,
                input.from_schema_version,
                snapshot_path,
                actor,
                now,
            ],
            from_row,
        )
        .map_db()
    })
}

pub fn set_upgrade_phase(
    db: &Db,
    id: &str,
    phase: UpgradePhase,
    snapshot_path: Option<&str>,
) -> Result<UpgradeRecord> {
    let uid = assert_id(id, "id")?;
    let clean_snapshot = snapshot_path
        .map(|p| assert_abs_path(p, "snapshotPath"))
        .transpose()?;
    let now = now_iso();

    db.transaction(|tx| {
        let current = must_exist(get_upgrade_tx(tx, &uid)?, "upgrade", id)?;
        if current.status != UpgradeStatus::Pending && current.status != UpgradeStatus::Running {
            return Err(fail_precondition(format!(
                "upgrade is already {}",
                current.status.as_str()
            )));
        }
        let started_at = current.started_at.unwrap_or_else(|| now.clone());
        let next_snapshot = clean_snapshot.or(current.snapshot_path);
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE upgrades
                     SET status = 'running', phase = ?1, started_at = ?2, snapshot_path = ?3
                     WHERE id = ?4 AND status IN ('pending', 'running')
                     RETURNING {UPGRADE_COLS}"
                ),
                params![phase.as_str(), started_at, next_snapshot, current.id],
                from_row,
            )
            .optional()
            .map_db()?;
        match updated {
            Some(row) => Ok(row),
            None => {
                let latest = must_exist(get_upgrade_tx(tx, &uid)?, "upgrade", id)?;
                Err(fail_precondition(format!(
                    "upgrade is already {}",
                    latest.status.as_str()
                )))
            }
        }
    })
}

pub fn finish_upgrade(db: &Db, id: &str, outcome: &UpgradeOutcome) -> Result<UpgradeRecord> {
    if !matches!(
        outcome.status,
        UpgradeStatus::Succeeded | UpgradeStatus::Failed | UpgradeStatus::RolledBack
    ) {
        return Err(fail_validation(
            "status must be succeeded|failed|rolled_back",
        ));
    }
    if outcome.status != UpgradeStatus::Succeeded
        && outcome.error.as_deref().is_none_or(str::is_empty)
    {
        return Err(fail_validation(format!(
            "{} needs an error",
            outcome.status.as_str()
        )));
    }
    if let Some(ref err) = outcome.error
        && (err.chars().count() > 16_000 || err.contains('\0'))
    {
        return Err(fail_validation("invalid error text"));
    }
    if let Some(sv) = outcome.to_schema_version
        && sv < 0
    {
        return Err(fail_validation("toSchemaVersion must be >= 0"));
    }
    let report_json = outcome
        .health_report
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| fail_validation(format!("invalid healthReport: {e}")))?;

    let uid = assert_id(id, "id")?;
    let now = now_iso();

    db.transaction(|tx| {
        let current = must_exist(get_upgrade_tx(tx, &uid)?, "upgrade", id)?;
        if current.status != UpgradeStatus::Pending && current.status != UpgradeStatus::Running {
            return Err(fail_precondition(format!(
                "upgrade is already {}",
                current.status.as_str()
            )));
        }
        let started_at = current.started_at.unwrap_or_else(|| now.clone());
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE upgrades
                     SET status = ?1, error = ?2, health_report = ?3, to_schema_version = ?4,
                         started_at = ?5, finished_at = ?6
                     WHERE id = ?7 AND status IN ('pending', 'running')
                     RETURNING {UPGRADE_COLS}"
                ),
                params![
                    outcome.status.as_str(),
                    outcome.error,
                    report_json,
                    outcome.to_schema_version,
                    started_at,
                    now,
                    current.id,
                ],
                from_row,
            )
            .optional()
            .map_db()?;
        match updated {
            Some(row) => Ok(row),
            None => {
                let latest = must_exist(get_upgrade_tx(tx, &uid)?, "upgrade", id)?;
                Err(fail_precondition(format!(
                    "upgrade is already {}",
                    latest.status.as_str()
                )))
            }
        }
    })
}

pub fn get_upgrade(db: &Db, id: &str) -> Result<Option<UpgradeRecord>> {
    db.with_conn(|conn| get_upgrade_tx(conn, id))
}

pub fn in_flight_upgrade(db: &Db) -> Result<Option<UpgradeRecord>> {
    db.with_conn(|conn| in_flight_upgrade_tx(conn))
}

pub fn list_upgrades(db: &Db, limit: Option<usize>) -> Result<Vec<UpgradeRecord>> {
    let lim = clamp_limit(limit, 50, 500)?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {UPGRADE_COLS} FROM upgrades ORDER BY created_at DESC, id DESC LIMIT ?1"
            ))
            .map_db()?;
        let rows = stmt.query_map(params![lim as i64], from_row).map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn latest_upgrade(db: &Db) -> Result<Option<UpgradeRecord>> {
    Ok(list_upgrades(db, Some(1))?.into_iter().next())
}
