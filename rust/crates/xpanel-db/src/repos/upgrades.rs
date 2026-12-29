use crate::client::Db;
use crate::errors::SqliteResultExt;
use crate::repos::util::clamp_limit;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
