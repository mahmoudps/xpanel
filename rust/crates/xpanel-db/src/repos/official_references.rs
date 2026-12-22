use crate::client::Db;
use crate::errors::{
    SqliteResultExt, fail_conflict, fail_limit, fail_precondition, fail_validation,
};
use crate::schema::{
    EMBEDDED_MIGRATION_SQLS, OPERATIONAL_IDENTITY_MIGRATIONS_JSON, ReviewedMigrationRow,
    is_reviewed_operational_migration_set, matches_reviewed_operational_migrations,
    reviewed_migrations,
};
use crate::sql_lexer::{SegmentKind, lex_sql};
use crate::validation::{assert_id, now_iso, parse_iso_ms, sha256_hex};
use crate::{OPERATIONAL_SCHEMA_VERSION, OperationalMigrationMode};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use time::UtcOffset;
use uuid::Uuid;
use xpanel_core::{Id, Result};

static CANONICAL_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^XP-JOB-([0-9]{4})-([0-9]{6,16})$").unwrap());
static UUID_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
});
static SAFE_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 ._:/-]*$").unwrap());
static IF_NOT_EXISTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bIF\s+NOT\s+EXISTS\b").unwrap());
static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalInitResult {
    pub issuer_id: Id,
    pub imported: usize,
}

/// How a job reference entered the ledger; the stored values are fixed by migration 0003.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceOrigin {
    /// A reference the job held before the operational identity existed.
    #[serde(rename = "legacy")]
    Imported,
    New,
    Repair,
}

impl ReferenceOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "legacy",
            Self::New => "new",
            Self::Repair => "repair",
        }
    }
}

fn normalized_sql(sql: &str) -> Result<String> {
    let segments = lex_sql(sql)?;
    let mut out = String::new();
    for seg in segments {
        match seg.kind {
            SegmentKind::Comment => {}
            SegmentKind::Code => {
                let no_if = IF_NOT_EXISTS_RE.replace_all(&seg.text, "");
                let no_ws = WHITESPACE_RE.replace_all(&no_if, "");
                out.push_str(&no_ws.to_ascii_lowercase());
            }
            _ => out.push_str(&seg.text),
        }
    }
    Ok(out.strip_suffix(';').unwrap_or(&out).to_string())
}

fn applied_migrations_tx(conn: &Connection) -> Result<Vec<ReviewedMigrationRow>> {
    let mut stmt = conn
        .prepare("SELECT version, name, checksum FROM xpanel_schema_migrations ORDER BY version")
        .map_db()?;
    let rows = stmt
        .query_map([], |r| {
            let v: i64 = r.get(0)?;
            Ok(ReviewedMigrationRow {
                version: usize::try_from(v).unwrap_or(0),
                name: r.get(1)?,
                checksum: r.get(2)?,
            })
        })
        .map_db()?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_db()?);
    }
    Ok(out)
}

fn parsed_sequence(reference: &str) -> Option<(i64, i64)> {
    let caps = CANONICAL_REF_RE.captures(reference)?;
    let year: i64 = caps.get(1)?.as_str().parse().ok()?;
    let seq_str = caps.get(2)?.as_str();
    let seq: i64 = seq_str.parse().ok()?;
    if year < 1 || seq < 1 || format!("{seq:06}") != seq_str {
        return None;
    }
    Some((year, seq))
}

fn imported_reference_review_reason(reference: &str) -> Option<&'static str> {
    if reference == "XP-JOB-000000" {
        return Some("unissued_sentinel");
    }
    if UUID_REF_RE.is_match(reference) {
        return Some("internal_id");
    }
    if reference.is_empty() || reference.len() > 128 || !SAFE_REF_RE.is_match(reference) {
        return Some("unsafe_reference");
    }
    None
}

fn expected_job_runtime_norm() -> Result<String> {
    let migration_3_sql = EMBEDDED_MIGRATION_SQLS
        .get(OPERATIONAL_SCHEMA_VERSION - 1)
        .map(|(_, sql)| *sql)
        .ok_or_else(|| fail_precondition("the operational migration is unavailable"))?;
    let start = migration_3_sql
        .find("CREATE TABLE IF NOT EXISTS job_runtime_leases")
        .ok_or_else(|| fail_precondition("the operational migration is unavailable"))?;
    let rest = &migration_3_sql[start..];
    let end_rel = rest
        .find(") STRICT;")
        .ok_or_else(|| fail_precondition("the operational migration is unavailable"))?;
    let ddl = &rest[..end_rel + ") STRICT;".len()];
    normalized_sql(ddl)
}

pub fn initialize_operational_metadata_tx(conn: &Connection) -> Result<OperationalInitResult> {
    let expected = reviewed_migrations();
    let applied = applied_migrations_tx(conn)?;
    if applied != expected {
        return Err(fail_precondition(
            "applied operational migration names, versions or checksums require review",
        ));
    }
    let runtime_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='job_runtime_leases'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    let Some(runtime_sql) = runtime_sql else {
        return Err(fail_precondition(
            "existing job runtime schema requires explicit compatibility review",
        ));
    };
    if normalized_sql(&runtime_sql)? != expected_job_runtime_norm()? {
        return Err(fail_precondition(
            "existing job runtime schema requires explicit compatibility review",
        ));
    }

    let existing: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT issuer_id, schema_version, migration_checksums_json FROM operational_identity WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_db()?;
    if let Some((issuer_id, schema_version, receipt)) = existing {
        if schema_version != OPERATIONAL_SCHEMA_VERSION as i64
            || !matches_reviewed_operational_migrations(
                &receipt,
                expected,
                OperationalMigrationMode::Complete,
            )
        {
            return Err(fail_precondition(
                "unsupported operational metadata version or migration receipt",
            ));
        }
        return Ok(OperationalInitResult {
            issuer_id: assert_id(&issuer_id, "issuerId")?,
            imported: 0,
        });
    }

    let mut imported_rows = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT job_id, reference_code, updated_at FROM job_runtime_leases ORDER BY job_id",
            )
            .map_db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_db()?;
        for r in rows {
            imported_rows.push(r.map_db()?);
        }
    }

    let imported_items: Vec<serde_json::Value> = imported_rows
        .iter()
        .map(|(job_id, reference_code, updated_at)| {
            serde_json::json!({
                "job_id": job_id,
                "reference_code": reference_code,
                "updated_at": updated_at,
            })
        })
        .collect();
    let digest = sha256_hex(
        serde_json::to_string(&imported_items)
            .unwrap_or_else(|_| "[]".to_string())
            .as_bytes(),
    );

    let issuer_id = Uuid::new_v4().to_string();
    let now = now_iso();
    conn.execute(
        "INSERT INTO operational_identity(
           singleton, issuer_id, initialized_at, schema_version, migration_checksums_json,
           legacy_import_count, legacy_import_sha256
         ) VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            issuer_id,
            now,
            OPERATIONAL_SCHEMA_VERSION as i64,
            OPERATIONAL_IDENTITY_MIGRATIONS_JSON,
            imported_rows.len() as i64,
            digest,
        ],
    )
    .map_db()?;

    let mut imported = 0usize;
    for (job_id, reference_code, updated_at) in imported_rows {
        if let Some(reason) = imported_reference_review_reason(&reference_code) {
            conn.execute(
                "INSERT INTO legacy_reference_reviews(job_id, raw_reference, reason, recorded_at) VALUES(?1, ?2, ?3, ?4)",
                params![job_id, reference_code, reason, now],
            )
            .map_db()?;
            continue;
        }
        let parsed = parsed_sequence(&reference_code);
        let (year, seq) = match parsed {
            Some((y, s)) => (Some(y), Some(s)),
            None => (None, None),
        };
        conn.execute(
            "INSERT INTO official_reference_ledger(
               issuer_id, kind, entity_id, reference_code, issued_year, sequence,
               origin, publication_state, created_at, issued_at
             ) VALUES(?1, 'job', ?2, ?3, ?4, ?5, ?6, 'issued', ?7, ?7)",
            params![
                issuer_id,
                job_id,
                reference_code,
                year,
                seq,
                ReferenceOrigin::Imported.as_str(),
                updated_at
            ],
        )
        .map_db()?;
        if let Some((y, s)) = parsed {
            let existing_seq: Option<i64> = conn
                .query_row(
                    "SELECT last_sequence FROM official_reference_counters WHERE issuer_id=?1 AND kind='job' AND issued_year=?2",
                    params![issuer_id, y],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            match existing_seq {
                None => {
                    conn.execute(
                        "INSERT INTO official_reference_counters(issuer_id, kind, issued_year, last_sequence) VALUES(?1, 'job', ?2, ?3)",
                        params![issuer_id, y, s],
                    )
                    .map_db()?;
                }
                Some(cur) if s > cur => {
                    conn.execute(
                        "UPDATE official_reference_counters SET last_sequence=?1 WHERE issuer_id=?2 AND kind='job' AND issued_year=?3",
                        params![s, issuer_id, y],
                    )
                    .map_db()?;
                }
                Some(_) => {}
            }
        }
        imported += 1;
    }

    conn.execute(
        "INSERT INTO reconcile_host_epochs(issuer_id, last_epoch) VALUES(?1, 0)",
        params![issuer_id],
    )
    .map_db()?;

    Ok(OperationalInitResult {
        issuer_id,
        imported,
    })
}

pub fn initialize_operational_metadata(db: &Db) -> Result<OperationalInitResult> {
    if !is_reviewed_operational_migration_set(
        reviewed_migrations(),
        OperationalMigrationMode::Complete,
    ) {
        return Err(fail_precondition(
            "this operational implementation supports only the reviewed migration set",
        ));
    }
    db.transaction(|tx| initialize_operational_metadata_tx(tx))
}

pub fn require_operational_identity_tx(
    conn: &Connection,
    mode: OperationalMigrationMode,
) -> Result<Id> {
    let table: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='operational_identity'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    if table.is_none() {
        return Err(fail_precondition(
            "operational database migration and explicit startup initialization are required",
        ));
    }
    let identity: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT issuer_id, schema_version, migration_checksums_json FROM operational_identity WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_db()?;
    let Some((issuer_id, schema_version, receipt)) = identity else {
        return Err(fail_precondition(
            "explicit operational database startup initialization is required",
        ));
    };
    if schema_version != OPERATIONAL_SCHEMA_VERSION as i64 {
        return Err(fail_precondition(
            "explicit operational database startup initialization is required",
        ));
    }
    let applied = applied_migrations_tx(conn)?;
    if !matches_reviewed_operational_migrations(&receipt, &applied, mode) {
        return Err(fail_precondition(
            "operational schema differs from the reviewed initialized migration set",
        ));
    }
    assert_id(&issuer_id, "issuerId")
}

pub fn require_operational_identity(db: &Db) -> Result<Id> {
    let mode = db.migration_mode();
    db.with_conn(|conn| require_operational_identity_tx(conn, mode))
}

pub fn reserve_official_job_reference_tx(
    conn: &Connection,
    job_id: &str,
    at_iso: &str,
    origin: ReferenceOrigin,
    repair_id: Option<&str>,
    issued: bool,
    mode: OperationalMigrationMode,
) -> Result<String> {
    let issuer = require_operational_identity_tx(conn, mode)?;
    let jid = assert_id(job_id, "jobId")?;
    let dt = parse_iso_ms(at_iso, "at")?.to_offset(UtcOffset::UTC);
    let year = i64::from(dt.year());
    if !(1..=9999).contains(&year) {
        return Err(fail_validation("reference issue time is invalid"));
    }

    let existing: Option<String> = conn
        .query_row(
            "SELECT reference_code FROM official_reference_ledger WHERE issuer_id=?1 AND kind='job' AND entity_id=?2",
            params![issuer, jid],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    if existing.is_some() {
        return Err(fail_conflict(
            "job identity already has permanent reference history",
        ));
    }

    conn.execute(
        "INSERT INTO official_reference_counters(issuer_id, kind, issued_year, last_sequence)
         SELECT ?1, 'job', ?2, 0
         WHERE NOT EXISTS(SELECT 1 FROM official_reference_counters WHERE issuer_id=?1 AND kind='job' AND issued_year=?2)",
        params![issuer, year],
    )
    .map_db()?;

    let allocated: Option<i64> = conn
        .query_row(
            "UPDATE official_reference_counters
             SET last_sequence = last_sequence + 1
             WHERE issuer_id=?1 AND kind='job' AND issued_year=?2 AND last_sequence < 9007199254740991
             RETURNING last_sequence",
            params![issuer, year],
            |r| r.get(0),
        )
        .optional()
        .map_db()?;
    let Some(seq) = allocated else {
        return Err(fail_limit("official reference sequence is exhausted"));
    };

    let reference = format!("XP-JOB-{year:04}-{seq:06}");
    let pub_state = if issued { "issued" } else { "reserved" };
    let issued_at = if issued { Some(at_iso) } else { None };
    conn.execute(
        "INSERT INTO official_reference_ledger(
           issuer_id, kind, entity_id, reference_code, issued_year, sequence,
           origin, publication_state, created_at, issued_at, repair_id
         ) VALUES(?1, 'job', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            issuer,
            jid,
            reference,
            year,
            seq,
            origin.as_str(),
            pub_state,
            at_iso,
            issued_at,
            repair_id,
        ],
    )
    .map_db()?;
    Ok(reference)
}
