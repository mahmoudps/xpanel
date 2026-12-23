use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_not_found, fail_precondition, fail_validation};
use crate::repos::util::{clamp_limit, must_exist};
use crate::validation::{assert_line, assert_sha256_hex, now_iso};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use xpanel_core::Result;
use xpanel_state::GenerationStatus;
use xpanel_state::types::GenerationIdentity;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGeneration {
    pub id: i64,
    pub created_at: String,
    pub status: GenerationStatus,
    pub checksum: String,
    pub error: Option<String>,
    pub actor: String,
    pub tested_at: Option<String>,
    pub activated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackGenerationOutcome {
    pub rolled_back: ConfigGeneration,
    pub active: Option<ConfigGeneration>,
}

const GEN_COLS: &str = "id, created_at, status, checksum, error, actor, tested_at, activated_at";

fn status_as_str(s: GenerationStatus) -> &'static str {
    match s {
        GenerationStatus::Pending => "pending",
        GenerationStatus::Tested => "tested",
        GenerationStatus::Active => "active",
        GenerationStatus::Superseded => "superseded",
        GenerationStatus::Failed => "failed",
        GenerationStatus::RolledBack => "rolled_back",
    }
}

fn parse_status(s: &str) -> GenerationStatus {
    match s {
        "tested" => GenerationStatus::Tested,
        "active" => GenerationStatus::Active,
        "superseded" => GenerationStatus::Superseded,
        "failed" => GenerationStatus::Failed,
        "rolled_back" => GenerationStatus::RolledBack,
        _ => GenerationStatus::Pending,
    }
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ConfigGeneration> {
    let status_s: String = row.get(2)?;
    Ok(ConfigGeneration {
        id: row.get(0)?,
        created_at: row.get(1)?,
        status: parse_status(&status_s),
        checksum: row.get(3)?,
        error: row.get(4)?,
        actor: row.get(5)?,
        tested_at: row.get(6)?,
        activated_at: row.get(7)?,
    })
}

fn assert_gen_id(id: i64) -> Result<i64> {
    if id > 0 {
        Ok(id)
    } else {
        Err(fail_validation("invalid generation id"))
    }
}

fn assert_error_text(e: &str) -> Result<String> {
    if e.is_empty() {
        return Err(fail_validation("error text is required"));
    }
    if e.contains('\0') {
        return Err(fail_validation("error text contains NUL"));
    }
    if e.chars().count() > 16_000 {
        let head: String = e.chars().take(15_990).collect();
        Ok(format!("{head}...[cut]"))
    } else {
        Ok(e.to_string())
    }
}

fn get_generation_tx(conn: &Connection, id: i64) -> Result<Option<ConfigGeneration>> {
    if id <= 0 {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {GEN_COLS} FROM config_generations WHERE id = ?1"),
        params![id],
        from_row,
    )
    .optional()
    .map_db()
}

pub fn get_generation(db: &Db, id: i64) -> Result<Option<ConfigGeneration>> {
    if id <= 0 {
        return Ok(None);
    }
    db.with_conn(|conn| get_generation_tx(conn, id))
}

fn transition_error_tx<T>(conn: &Connection, id: i64, to: GenerationStatus) -> Result<T> {
    let g = get_generation_tx(conn, id)?
        .ok_or_else(|| fail_not_found("config generation", &id.to_string()))?;
    Err(fail_precondition(format!(
        "config generation {id} cannot go from {} to {}",
        status_as_str(g.status),
        status_as_str(to)
    )))
}

pub fn create_generation(db: &Db, checksum: &str, actor: Option<&str>) -> Result<ConfigGeneration> {
    let clean_checksum = assert_sha256_hex(checksum, "checksum")?;
    let clean_actor = assert_line(actor.unwrap_or("system"), 255, "actor", false)?;
    let now = now_iso();
    db.transaction(|tx| {
        tx.query_row(
            &format!(
                "INSERT INTO config_generations (created_at, status, checksum, actor)
                 VALUES (?1, 'pending', ?2, ?3)
                 RETURNING {GEN_COLS}"
            ),
            params![now, clean_checksum, clean_actor],
            from_row,
        )
        .map_db()
    })
}

pub fn mark_tested(db: &Db, id: i64) -> Result<ConfigGeneration> {
    let gid = assert_gen_id(id)?;
    let now = now_iso();
    db.transaction(|tx| {
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE config_generations SET status = 'tested', tested_at = ?1
                     WHERE id = ?2 AND status = 'pending' RETURNING {GEN_COLS}"
                ),
                params![now, gid],
                from_row,
            )
            .optional()
            .map_db()?;
        match updated {
            Some(row) => Ok(row),
            None => transition_error_tx(tx, gid, GenerationStatus::Tested),
        }
    })
}

pub fn mark_failed(db: &Db, id: i64, error: &str) -> Result<ConfigGeneration> {
    let gid = assert_gen_id(id)?;
    let reason = assert_error_text(error)?;
    db.transaction(|tx| {
        let updated = tx
            .query_row(
                &format!(
                    "UPDATE config_generations SET status = 'failed', error = ?1
                     WHERE id = ?2 AND status IN ('pending', 'tested') RETURNING {GEN_COLS}"
                ),
                params![reason, gid],
                from_row,
            )
            .optional()
            .map_db()?;
        match updated {
            Some(row) => Ok(row),
            None => transition_error_tx(tx, gid, GenerationStatus::Failed),
        }
    })
}

pub fn activate_generation(db: &Db, id: i64) -> Result<ConfigGeneration> {
    let gid = assert_gen_id(id)?;
    db.transaction(|tx| {
        let target = must_exist(get_generation_tx(tx, gid)?, "config generation", &gid.to_string())?;
        if target.status == GenerationStatus::Active {
            return Ok(target);
        }
        if target.status != GenerationStatus::Tested
            && target.status != GenerationStatus::Superseded
        {
            return transition_error_tx(tx, gid, GenerationStatus::Active);
        }
        if target.status == GenerationStatus::Tested {
            let active_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM config_generations WHERE status = 'active' LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            if let Some(aid) = active_id
                && aid > target.id
            {
                return Err(fail_precondition(format!(
                    "config generation {gid} is older than the active generation {aid}"
                )));
            }
        }
        tx.execute(
            "UPDATE config_generations SET status = 'superseded' WHERE status = 'active' AND id <> ?1",
            params![gid],
        )
        .map_db()?;
        let now = now_iso();
        tx.query_row(
            &format!(
                "UPDATE config_generations SET status = 'active', activated_at = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
            ),
            params![now, gid],
            from_row,
        )
        .map_db()
    })
}

pub fn rollback_to_generation(db: &Db, to_id: i64, error: &str) -> Result<ConfigGeneration> {
    let gid = assert_gen_id(to_id)?;
    let reason = assert_error_text(error)?;
    db.transaction(|tx| {
        let target = must_exist(get_generation_tx(tx, gid)?, "config generation", &gid.to_string())?;
        if target.status != GenerationStatus::Superseded {
            return transition_error_tx(tx, gid, GenerationStatus::Active);
        }
        tx.execute(
            "UPDATE config_generations SET status = 'rolled_back', error = ?1 WHERE status = 'active'",
            params![reason],
        )
        .map_db()?;
        let now = now_iso();
        tx.query_row(
            &format!(
                "UPDATE config_generations SET status = 'active', activated_at = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
            ),
            params![now, gid],
            from_row,
        )
        .map_db()
    })
}

pub fn mark_generation_rolled_back(
    db: &Db,
    candidate_id: i64,
    restore_to_id: Option<i64>,
    error: &str,
) -> Result<RollbackGenerationOutcome> {
    let cid = assert_gen_id(candidate_id)?;
    let reason = assert_error_text(error)?;
    let now = now_iso();

    db.transaction(|tx| {
        let mut candidate = must_exist(
            get_generation_tx(tx, cid)?,
            "config generation",
            &cid.to_string(),
        )?;

        if candidate.status == GenerationStatus::Pending {
            candidate = tx
                .query_row(
                    &format!(
                        "UPDATE config_generations SET status = 'tested', tested_at = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
                    ),
                    params![now, cid],
                    from_row,
                )
                .map_db()?;
        }

        if candidate.status == GenerationStatus::Tested {
            tx.execute(
                "UPDATE config_generations SET status = 'superseded' WHERE status = 'active' AND id <> ?1",
                params![cid],
            )
            .map_db()?;
            tx.execute(
                "UPDATE config_generations SET status = 'active', activated_at = ?1 WHERE id = ?2",
                params![now, cid],
            )
            .map_db()?;
            candidate = tx
                .query_row(
                    &format!(
                        "UPDATE config_generations SET status = 'rolled_back', error = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
                    ),
                    params![reason, cid],
                    from_row,
                )
                .map_db()?;
        } else if candidate.status == GenerationStatus::Active {
            candidate = tx
                .query_row(
                    &format!(
                        "UPDATE config_generations SET status = 'rolled_back', error = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
                    ),
                    params![reason, cid],
                    from_row,
                )
                .map_db()?;
        } else if candidate.status != GenerationStatus::RolledBack {
            return transition_error_tx(tx, cid, GenerationStatus::RolledBack);
        }

        let active_gen = match restore_to_id {
            None => None,
            Some(rid) => {
                let rid = assert_gen_id(rid)?;
                let target = must_exist(
                    get_generation_tx(tx, rid)?,
                    "config generation",
                    &rid.to_string(),
                )?;
                if target.status == GenerationStatus::Active {
                    Some(target)
                } else if target.status == GenerationStatus::Superseded
                    || target.status == GenerationStatus::Tested
                {
                    tx.execute(
                        "UPDATE config_generations SET status = 'superseded' WHERE status = 'active' AND id <> ?1",
                        params![rid],
                    )
                    .map_db()?;
                    let act = tx
                        .query_row(
                            &format!(
                                "UPDATE config_generations SET status = 'active', activated_at = ?1 WHERE id = ?2 RETURNING {GEN_COLS}"
                            ),
                            params![now, rid],
                            from_row,
                        )
                        .map_db()?;
                    Some(act)
                } else {
                    return transition_error_tx(tx, rid, GenerationStatus::Active);
                }
            }
        };

        Ok(RollbackGenerationOutcome {
            rolled_back: candidate,
            active: active_gen,
        })
    })
}

pub fn latest_active_generation(db: &Db) -> Result<Option<ConfigGeneration>> {
    db.with_conn(|conn| {
        conn.query_row(
            &format!("SELECT {GEN_COLS} FROM config_generations WHERE status = 'active' LIMIT 1"),
            [],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn previous_generation(db: &Db) -> Result<Option<ConfigGeneration>> {
    db.with_conn(|conn| {
        conn.query_row(
            &format!(
                "SELECT {GEN_COLS} FROM config_generations
                 WHERE status = 'superseded'
                 ORDER BY activated_at DESC, id DESC
                 LIMIT 1"
            ),
            [],
            from_row,
        )
        .optional()
        .map_db()
    })
}

pub fn list_generations(db: &Db, limit: Option<usize>) -> Result<Vec<ConfigGeneration>> {
    let lim = clamp_limit(limit, 50, 1000)?;
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {GEN_COLS} FROM config_generations ORDER BY id DESC LIMIT ?1"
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

/// Every generation, for the retention rule.
pub fn generation_identities(db: &Db) -> Result<Vec<GenerationIdentity>> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare("SELECT id, status, checksum FROM config_generations")
            .map_db()?;
        let rows = stmt
            .query_map([], |row| {
                Ok(GenerationIdentity {
                    id: row.get::<_, i64>(0)? as u64,
                    status: parse_status(&row.get::<_, String>(1)?),
                    checksum: row.get(2)?,
                })
            })
            .map_db()?;
        rows.collect::<rusqlite::Result<_>>().map_db()
    })
}

/// Takes generations off the list, never the active one. Their ids are not used again
/// (`AUTOINCREMENT`).
pub fn remove_generations(db: &Db, ids: &[u64]) -> Result<()> {
    db.transaction(|tx| {
        let mut stmt = tx
            .prepare("DELETE FROM config_generations WHERE id = ?1 AND status <> 'active'")
            .map_db()?;
        for id in ids {
            stmt.execute(params![*id as i64]).map_db()?;
        }
        Ok(())
    })
}
