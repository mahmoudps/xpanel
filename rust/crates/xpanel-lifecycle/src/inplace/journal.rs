//! The journal of every run: `/var/lib/xpanel-inplace/journal.sqlite` (folder 0700, file 0600),
//! WAL with `synchronous=FULL`. A step that changes the server is written with its undo before it
//! acts (`started`) and marked `done` after; a resumed run does a `started` step again.

use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::model::Pass;
use super::model::{Check, CheckState, Mapping, Panel, Phase, Plan, RunState, StepState, Undo};
use super::system::{JOURNAL_DIR, JOURNAL_FILE, now, private_dir};
use crate::error::{LifecycleError, Result};

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    created TEXT NOT NULL,
    updated TEXT NOT NULL,
    panel TEXT NOT NULL,
    panel_version TEXT,
    system TEXT NOT NULL,
    options TEXT NOT NULL,
    plan TEXT NOT NULL,
    plan_sha256 TEXT NOT NULL,
    phase TEXT NOT NULL,
    state TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS steps (
    run TEXT NOT NULL REFERENCES runs(id),
    seq INTEGER NOT NULL,
    phase TEXT NOT NULL,
    name TEXT NOT NULL,
    state TEXT NOT NULL,
    started TEXT NOT NULL,
    ended TEXT,
    detail TEXT,
    error TEXT,
    undo TEXT NOT NULL,
    PRIMARY KEY (run, seq),
    UNIQUE (run, name)
);
CREATE TABLE IF NOT EXISTS checks (
    run TEXT NOT NULL REFERENCES runs(id),
    pass TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    state TEXT NOT NULL,
    critical INTEGER NOT NULL,
    before TEXT,
    after TEXT,
    detail TEXT,
    PRIMARY KEY (run, pass, seq)
);
CREATE TABLE IF NOT EXISTS snapshot_files (
    run TEXT NOT NULL REFERENCES runs(id),
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    mode INTEGER NOT NULL,
    size INTEGER NOT NULL,
    PRIMARY KEY (run, path)
);
CREATE TABLE IF NOT EXISTS mapping (
    run TEXT NOT NULL REFERENCES runs(id),
    pass TEXT NOT NULL,
    seq INTEGER NOT NULL,
    row TEXT NOT NULL,
    PRIMARY KEY (run, pass, seq)
);
";

/// What the operator asked of a run; a resumed run keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOptions {
    pub cleanup_after_verify: bool,
    pub no_auto_rollback: bool,
    pub installer_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRow {
    pub id: String,
    pub created: String,
    pub updated: String,
    pub panel: Panel,
    pub panel_version: Option<String>,
    pub system: String,
    pub options: RunOptions,
    pub plan: Plan,
    pub plan_sha256: String,
    pub phase: Phase,
    pub state: RunState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRow {
    pub seq: i64,
    pub phase: Phase,
    pub name: String,
    pub state: StepState,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub detail: Option<String>,
    pub error: Option<String>,
    pub undo: Undo,
}

/// A file of the snapshot folder: its path below the folder, SHA-256, mode and size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFile {
    pub path: String,
    pub sha256: String,
    pub mode: u32,
    pub size: u64,
}

pub struct Journal {
    db: Connection,
}

/// The text a value has in the journal: its serde name.
pub fn text<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

fn parse_text<T: DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map_err(LifecycleError::json_with("read the journal"))
}

fn parse_json<T: DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(LifecycleError::json_with("read the journal"))
}

fn json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(LifecycleError::json_with("write the journal"))
}

fn db_err(e: rusqlite::Error) -> LifecycleError {
    LifecycleError::io("the in-place journal", std::io::Error::other(e.to_string()))
}

impl Journal {
    /// Opens the journal, creating it (folder 0700, file 0600) when it is not there.
    pub fn open(host: &dyn super::model::Host) -> Result<Journal> {
        private_dir(host, Path::new(JOURNAL_DIR))?;
        let path = host.path(Path::new(JOURNAL_FILE));
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .and_then(|f| f.set_permissions(fs::Permissions::from_mode(0o600)))
            .map_err(|e| LifecycleError::io(format!("open {JOURNAL_FILE}"), e))?;
        let db = Connection::open(&path).map_err(db_err)?;
        db.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_err)?;
        db.pragma_update(None, "synchronous", "FULL")
            .map_err(db_err)?;
        db.pragma_update(None, "foreign_keys", "ON")
            .map_err(db_err)?;
        db.busy_timeout(std::time::Duration::from_secs(10))
            .map_err(db_err)?;
        db.execute_batch(SCHEMA).map_err(db_err)?;
        let version: Option<i64> = db
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        match version {
            None => {
                db.execute(
                    "INSERT INTO schema_version (version) VALUES (?1)",
                    [SCHEMA_VERSION],
                )
                .map_err(db_err)?;
            }
            Some(SCHEMA_VERSION) => {}
            Some(other) => {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_JOURNAL_VERSION",
                    format!("the journal has schema {other}, which this release does not read"),
                ));
            }
        }
        for side in ["-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(side);
            let _ = fs::set_permissions(&name, fs::Permissions::from_mode(0o600));
        }
        Ok(Journal { db })
    }

    /// Opens the journal when there is one; reading commands never create it.
    pub fn open_existing(host: &dyn super::model::Host) -> Result<Option<Journal>> {
        if host.path(Path::new(JOURNAL_FILE)).is_file() {
            Self::open(host).map(Some)
        } else {
            Ok(None)
        }
    }

    pub fn create_run(&self, run: &RunRow) -> Result<()> {
        self.db
            .execute(
                "INSERT INTO runs (id, created, updated, panel, panel_version, system, options, plan,
                 plan_sha256, phase, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    run.id,
                    run.created,
                    run.updated,
                    text(&run.panel),
                    run.panel_version,
                    run.system,
                    json(&run.options)?,
                    json(&run.plan)?,
                    run.plan_sha256,
                    text(&run.phase),
                    text(&run.state),
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<[String; 11]> {
        Ok([
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
        ])
    }

    fn run_from(cols: [String; 11]) -> Result<RunRow> {
        let [
            id,
            created,
            updated,
            panel,
            panel_version,
            system,
            options,
            plan,
            plan_sha256,
            phase,
            state,
        ] = cols;
        let plan_json = plan;
        let digest = crate::trust::sha256_bytes(plan_json.as_bytes());
        if digest != plan_sha256 {
            return Err(LifecycleError::attention(
                "INPLACE_PLAN_CHANGED",
                format!("the plan of run {id} does not match its checksum"),
            ));
        }
        Ok(RunRow {
            panel: parse_text(&panel)?,
            panel_version: (!panel_version.is_empty()).then_some(panel_version),
            options: parse_json(&options)?,
            plan: parse_json(&plan_json)?,
            phase: parse_text(&phase)?,
            state: parse_text(&state)?,
            id,
            created,
            updated,
            system,
            plan_sha256,
        })
    }

    const RUN_COLUMNS: &'static str = "id, created, updated, panel, panel_version, system, options, plan, plan_sha256, phase, state";

    pub fn run(&self, id: &str) -> Result<RunRow> {
        let cols = self
            .db
            .query_row(
                &format!("SELECT {} FROM runs WHERE id = ?1", Self::RUN_COLUMNS),
                [id],
                Self::row,
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| {
                LifecycleError::usage(
                    "INPLACE_RUN_NOT_FOUND",
                    format!("no in-place run has the id {id}"),
                )
            })?;
        Self::run_from(cols)
    }

    /// Every run, newest first.
    pub fn runs(&self) -> Result<Vec<RunRow>> {
        let mut stmt = self
            .db
            .prepare(&format!(
                "SELECT {} FROM runs ORDER BY created DESC, rowid DESC",
                Self::RUN_COLUMNS
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], Self::row)
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        rows.into_iter().map(Self::run_from).collect()
    }

    /// The run that is not finished, forward or back.
    pub fn open_run(&self) -> Result<Option<RunRow>> {
        Ok(self
            .runs()?
            .into_iter()
            .find(|r| matches!(r.state, RunState::Running | RunState::RollbackFailed)))
    }

    pub fn set_phase(&self, id: &str, phase: Phase) -> Result<()> {
        self.db
            .execute(
                "UPDATE runs SET phase = ?2, updated = ?3 WHERE id = ?1",
                params![id, text(&phase), now()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn set_options(&self, id: &str, options: &RunOptions) -> Result<()> {
        self.db
            .execute(
                "UPDATE runs SET options = ?2, updated = ?3 WHERE id = ?1",
                params![id, json(options)?, now()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn set_state(&self, id: &str, state: RunState) -> Result<()> {
        self.db
            .execute(
                "UPDATE runs SET state = ?2, updated = ?3 WHERE id = ?1",
                params![id, text(&state), now()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn step_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<[Option<String>; 9]> {
        Ok([
            Some(r.get::<_, i64>(0)?.to_string()),
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
        ])
    }

    fn step_row(cols: [Option<String>; 9]) -> Result<StepRow> {
        let [seq, phase, name, state, started, ended, detail, error, undo] = cols;
        Ok(StepRow {
            seq: seq.and_then(|s| s.parse().ok()).unwrap_or_default(),
            phase: parse_text(phase.as_deref().unwrap_or_default())?,
            name: name.unwrap_or_default(),
            state: parse_text(state.as_deref().unwrap_or_default())?,
            started_at: started.unwrap_or_default(),
            ended_at: ended,
            detail,
            error,
            undo: parse_json(undo.as_deref().unwrap_or("null"))?,
        })
    }

    const STEP_COLUMNS: &'static str =
        "seq, phase, name, state, started, ended, detail, error, undo";

    pub fn steps(&self, id: &str) -> Result<Vec<StepRow>> {
        let mut stmt = self
            .db
            .prepare(&format!(
                "SELECT {} FROM steps WHERE run = ?1 ORDER BY seq",
                Self::STEP_COLUMNS
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map([id], Self::step_from)
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        rows.into_iter().map(Self::step_row).collect()
    }

    pub fn step(&self, id: &str, name: &str) -> Result<Option<StepRow>> {
        let cols = self
            .db
            .query_row(
                &format!(
                    "SELECT {} FROM steps WHERE run = ?1 AND name = ?2",
                    Self::STEP_COLUMNS
                ),
                [id, name],
                Self::step_from,
            )
            .optional()
            .map_err(db_err)?;
        cols.map(Self::step_row).transpose()
    }

    /// Writes a step as started with its undo, before it acts.
    pub fn begin(&self, id: &str, phase: Phase, name: &str, undo: &Undo) -> Result<()> {
        let undo = json(undo)?;
        let updated = self
            .db
            .execute(
                "UPDATE steps SET state = ?3, started = ?4, ended = NULL, error = NULL, undo = ?5
                 WHERE run = ?1 AND name = ?2",
                params![id, name, text(&StepState::Started), now(), undo],
            )
            .map_err(db_err)?;
        if updated == 0 {
            self.db
                .execute(
                    "INSERT INTO steps (run, seq, phase, name, state, started, undo)
                     VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM steps WHERE run = ?1),
                     ?2, ?3, ?4, ?5, ?6)",
                    params![
                        id,
                        text(&phase),
                        name,
                        text(&StepState::Started),
                        now(),
                        undo
                    ],
                )
                .map_err(db_err)?;
        }
        Ok(())
    }

    pub fn finish(&self, id: &str, name: &str, detail: Option<&str>) -> Result<()> {
        self.set_step(id, name, StepState::Done, detail, None)
    }

    pub fn fail(&self, id: &str, name: &str, error: &str) -> Result<()> {
        self.set_step(id, name, StepState::Failed, None, Some(error))
    }

    /// Sets a step's state, and its detail or error when given.
    pub fn set_step(
        &self,
        id: &str,
        name: &str,
        state: StepState,
        detail: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.db
            .execute(
                "UPDATE steps SET state = ?3, ended = ?4, detail = COALESCE(?5, detail),
                 error = ?6 WHERE run = ?1 AND name = ?2",
                params![id, name, text(&state), now(), detail, error],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Records a pass of checks, replacing an earlier one of the same pass.
    pub fn save_checks(&self, id: &str, pass: Pass, checks: &[Check]) -> Result<()> {
        let tx = self.db.unchecked_transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM checks WHERE run = ?1 AND pass = ?2",
            params![id, pass.as_str()],
        )
        .map_err(db_err)?;
        for (seq, c) in checks.iter().enumerate() {
            tx.execute(
                "INSERT INTO checks (run, pass, seq, kind, subject, state, critical, before, after,
                 detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    pass.as_str(),
                    seq as i64,
                    c.kind,
                    c.subject,
                    text(&c.state),
                    c.critical,
                    c.before,
                    c.after,
                    c.detail
                ],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    /// Every check of the run, pass by pass in the order they were taken.
    pub fn checks(&self, id: &str) -> Result<Vec<(Pass, Check)>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT pass, kind, subject, state, critical, before, after, detail FROM checks
                 WHERE run = ?1 ORDER BY rowid",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        rows.into_iter()
            .map(
                |(pass, kind, subject, state, critical, before, after, detail)| {
                    Ok((
                        parse_text::<Pass>(&pass)?,
                        Check {
                            kind,
                            subject,
                            state: parse_text::<CheckState>(&state)?,
                            critical,
                            before,
                            after,
                            detail,
                        },
                    ))
                },
            )
            .collect()
    }

    pub fn checks_of(&self, id: &str, pass: Pass) -> Result<Vec<Check>> {
        Ok(self
            .checks(id)?
            .into_iter()
            .filter(|(p, _)| *p == pass)
            .map(|(_, c)| c)
            .collect())
    }

    pub fn save_mapping(&self, id: &str, pass: Pass, rows: &[Mapping]) -> Result<()> {
        let tx = self.db.unchecked_transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM mapping WHERE run = ?1 AND pass = ?2",
            params![id, pass.as_str()],
        )
        .map_err(db_err)?;
        for (seq, row) in rows.iter().enumerate() {
            tx.execute(
                "INSERT INTO mapping (run, pass, seq, row) VALUES (?1, ?2, ?3, ?4)",
                params![id, pass.as_str(), seq as i64, json(row)?],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    /// The mapping report of the pass written last.
    pub fn mapping(&self, id: &str) -> Result<Vec<Mapping>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT row FROM mapping WHERE run = ?1 AND pass = (SELECT pass FROM mapping
                 WHERE run = ?1 ORDER BY rowid DESC LIMIT 1) ORDER BY seq",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([id], |r| r.get::<_, String>(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        rows.iter().map(|r| parse_json(r)).collect()
    }

    pub fn save_snapshot_files(&self, id: &str, files: &[SnapshotFile]) -> Result<()> {
        let tx = self.db.unchecked_transaction().map_err(db_err)?;
        tx.execute("DELETE FROM snapshot_files WHERE run = ?1", [id])
            .map_err(db_err)?;
        for f in files {
            tx.execute(
                "INSERT INTO snapshot_files (run, path, sha256, mode, size) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, f.path, f.sha256, f.mode, f.size as i64],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn snapshot_files(&self, id: &str) -> Result<Vec<SnapshotFile>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT path, sha256, mode, size FROM snapshot_files WHERE run = ?1 ORDER BY path",
            )
            .map_err(db_err)?;
        stmt.query_map([id], |r| {
            Ok(SnapshotFile {
                path: r.get(0)?,
                sha256: r.get(1)?,
                mode: r.get(2)?,
                size: r.get::<_, i64>(3)? as u64,
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)
    }
}

/// The digest the journal keeps beside a plan.
pub fn plan_json(plan: &Plan) -> Result<(String, String)> {
    let text = json(plan)?;
    let digest = crate::trust::sha256_bytes(text.as_bytes());
    Ok((text, digest))
}
