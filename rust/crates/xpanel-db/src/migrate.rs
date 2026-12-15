use crate::MigrateResult;
use crate::errors::{SqliteResultExt, fail_precondition, fail_validation};
use crate::schema::EMBEDDED_MIGRATION_SQLS;
use crate::sql_lexer::{split_statements, strip_comments};
use crate::validation::sha256_hex;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Instant;
use xpanel_core::Result;

pub const MIGRATIONS_TABLE: &str = "xpanel_schema_migrations";

static FILE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{4})_([a-z0-9]+(?:_[a-z0-9]+)*)\.sql$").unwrap());
static DROP_TABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bDROP\s+TABLE\b").unwrap());
static DROP_SCHEMA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bDROP\s+SCHEMA\b").unwrap());
static DROP_COLUMN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bDROP\s+COLUMN\b").unwrap());
static ALTER_COLUMN_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bALTER\s+(?:COLUMN\s+)?(?:"(?:[^"]|"")+"|[A-Za-z_][\w$]*)\s+(?:SET\s+DATA\s+)?TYPE\b"#).unwrap()
});
static RENAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bRENAME\b").unwrap());
static DROP_OBJ_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bDROP\s+(?:MATERIALIZED\s+VIEW|VIEW|SEQUENCE|TYPE|DOMAIN|EXTENSION|DATABASE|OWNED)\b").unwrap()
});
static SET_NOT_NULL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bSET\s+NOT\s+NULL\b").unwrap());
static ALTER_TABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^ALTER\s+TABLE\b").unwrap());
static DROP_WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bDROP\s+(\S+)").unwrap());
static TRANSACTION_CONTROL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(BEGIN|COMMIT|ROLLBACK|START\s+TRANSACTION|SAVEPOINT|RELEASE|END|ABORT)\b")
        .unwrap()
});
static CONCURRENTLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bCONCURRENTLY\b").unwrap());
static TRUNCATE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^TRUNCATE\b").unwrap());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub version: usize,
    pub name: String,
    pub sql: String,
    pub checksum: String,
    pub contract: bool,
}

pub fn normalise_sql(sql: &str) -> String {
    let no_bom = sql.strip_prefix('\u{FEFF}').unwrap_or(sql);
    no_bom.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn checksum_of(sql: &str) -> String {
    sha256_hex(normalise_sql(sql).as_bytes())
}

pub fn parse_migration(name: &str, sql: &str) -> Result<Migration> {
    let caps = FILE_NAME_RE.captures(name).ok_or_else(|| {
        fail_validation(format!(
            "migration file name must look like 0001_name.sql: {name}"
        ))
    })?;
    let version: usize = caps
        .get(1)
        .unwrap()
        .as_str()
        .parse()
        .map_err(|_| fail_validation(format!("invalid migration version: {name}")))?;
    if version < 1 {
        return Err(fail_validation(format!(
            "migration numbers start at 0001: {name}"
        )));
    }
    let slug = caps.get(2).unwrap().as_str();
    let normalised = normalise_sql(sql);
    let checksum = sha256_hex(normalised.as_bytes());
    Ok(Migration {
        version,
        name: name.to_string(),
        sql: normalised,
        checksum,
        contract: slug.ends_with("_contract") || slug == "contract",
    })
}

pub fn assert_sequence(migrations: &[Migration]) -> Result<()> {
    let mut sorted = migrations.to_vec();
    sorted.sort_by_key(|m| m.version);
    for (i, m) in sorted.iter().enumerate() {
        if m.version != i + 1 {
            return Err(fail_validation(format!(
                "migration sequence broken at {}: expected {:04}",
                m.name,
                i + 1
            )));
        }
    }
    Ok(())
}

pub fn embedded_migrations() -> Result<Vec<Migration>> {
    let mut migrations = Vec::with_capacity(EMBEDDED_MIGRATION_SQLS.len());
    for &(name, sql) in EMBEDDED_MIGRATION_SQLS {
        migrations.push(parse_migration(name, sql)?);
    }
    assert_sequence(&migrations)?;
    migrations.sort_by_key(|m| m.version);
    Ok(migrations)
}

pub fn load_migrations_from_dir(dir: &Path) -> Result<Vec<Migration>> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| fail_precondition(format!("cannot read migrations directory: {e}")))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|e| fail_precondition(format!("cannot read migration entry: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sql") {
            files.push((name, entry.path()));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut migrations = Vec::with_capacity(files.len());
    for (name, path) in files {
        let sql = std::fs::read_to_string(&path)
            .map_err(|e| fail_precondition(format!("cannot read migration {name}: {e}")))?;
        migrations.push(parse_migration(&name, &sql)?);
    }
    assert_sequence(&migrations)?;
    migrations.sort_by_key(|m| m.version);
    Ok(migrations)
}

pub fn migration_violations(m: &Migration) -> Vec<String> {
    let Ok(code) = strip_comments(&m.sql) else {
        return vec!["unparseable SQL".to_string()];
    };
    let Ok(statements) = split_statements(&m.sql) else {
        return vec!["unparseable SQL".to_string()];
    };

    let mut found = BTreeSet::new();
    for st in &statements {
        if TRANSACTION_CONTROL_RE.is_match(st) {
            found.insert(
                "transaction control (the runner wraps each migration in a transaction)"
                    .to_string(),
            );
        }
        if CONCURRENTLY_RE.is_match(st) {
            found.insert("CONCURRENTLY (cannot run inside a transaction)".to_string());
        }
    }

    if !m.contract {
        if DROP_TABLE_RE.is_match(&code) {
            found.insert("DROP TABLE".to_string());
        }
        if DROP_SCHEMA_RE.is_match(&code) {
            found.insert("DROP SCHEMA".to_string());
        }
        if DROP_COLUMN_RE.is_match(&code) {
            found.insert("DROP COLUMN".to_string());
        }
        if ALTER_COLUMN_TYPE_RE.is_match(&code) {
            found.insert("ALTER COLUMN ... TYPE".to_string());
        }
        if RENAME_RE.is_match(&code) {
            found.insert("RENAME".to_string());
        }
        if DROP_OBJ_RE.is_match(&code) {
            found.insert("DROP <view|sequence|type|domain|extension|database|owned>".to_string());
        }
        if SET_NOT_NULL_RE.is_match(&code) {
            found.insert("SET NOT NULL".to_string());
        }
        for st in &statements {
            if TRUNCATE_RE.is_match(st) {
                found.insert("TRUNCATE".to_string());
            }
            if ALTER_TABLE_RE.is_match(st) {
                for caps in DROP_WORD_RE.captures_iter(st) {
                    let next_word = caps
                        .get(1)
                        .map(|w| w.as_str().to_ascii_uppercase())
                        .unwrap_or_default();
                    let allowed = matches!(
                        next_word.as_str(),
                        "CONSTRAINT" | "DEFAULT" | "NOT" | "IDENTITY" | "EXPRESSION" | "COLUMN"
                    );
                    if !allowed {
                        found.insert("ALTER TABLE ... DROP <column>".to_string());
                    }
                }
            }
        }
    }

    found.into_iter().collect()
}

pub fn assert_migration_allowed(m: &Migration) -> Result<()> {
    let violations = migration_violations(m);
    if violations.is_empty() {
        return Ok(());
    }
    let msg = if m.contract {
        format!(
            "migration {} is not runnable: {}",
            m.name,
            violations.join(", ")
        )
    } else {
        format!(
            "migration {} is expand-only but contains: {}; move it to a *_contract.sql migration",
            m.name,
            violations.join(", ")
        )
    };
    Err(fail_validation(msg))
}

const BOOTSTRAP_SQL: &str = "
CREATE TABLE IF NOT EXISTS xpanel_schema_migrations (
  version INTEGER PRIMARY KEY CHECK (version > 0),
  name TEXT NOT NULL UNIQUE,
  checksum TEXT NOT NULL CHECK (length(checksum) = 64 AND checksum NOT GLOB '*[^0-9a-f]*'),
  applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  execution_ms INTEGER NOT NULL DEFAULT 0 CHECK (execution_ms >= 0)
) STRICT";

#[derive(Debug, Clone)]
struct AppliedRow {
    version: usize,
    name: String,
    checksum: String,
}

fn read_applied(conn: &Connection) -> Result<Vec<AppliedRow>> {
    let mut stmt = conn
        .prepare("SELECT version, name, checksum FROM xpanel_schema_migrations ORDER BY version")
        .map_db()?;
    let rows = stmt
        .query_map([], |row| {
            let v: i64 = row.get(0)?;
            Ok(AppliedRow {
                version: usize::try_from(v).unwrap_or(0),
                name: row.get(1)?,
                checksum: row.get(2)?,
            })
        })
        .map_db()?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_db()?);
    }
    Ok(out)
}

fn assert_unchanged(row: &AppliedRow, expected: Option<&Migration>) -> Result<()> {
    let Some(m) = expected else {
        return Ok(());
    };
    if row.name != m.name {
        return Err(fail_precondition(format!(
            "migration {:04} was applied as {} but this build has {}",
            row.version, row.name, m.name
        )));
    }
    if row.checksum != m.checksum {
        return Err(fail_precondition(format!(
            "applied migration {} was modified after it ran (checksum mismatch); add a new migration instead",
            m.name
        )));
    }
    Ok(())
}

pub fn migrate_conn(conn: &mut Connection, migrations: &[Migration]) -> Result<MigrateResult> {
    let mut sorted = migrations.to_vec();
    sorted.sort_by_key(|m| m.version);
    assert_sequence(&sorted)?;

    {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_db()?;
        tx.execute_batch(BOOTSTRAP_SQL).map_db()?;
        tx.commit().map_db()?;
    }

    let by_version: HashMap<usize, &Migration> = sorted.iter().map(|m| (m.version, m)).collect();
    let applied_rows = read_applied(conn)?;
    for row in &applied_rows {
        assert_unchanged(row, by_version.get(&row.version).copied())?;
    }

    let applied_versions: HashSet<usize> = applied_rows.iter().map(|r| r.version).collect();
    let pending: Vec<&Migration> = sorted
        .iter()
        .filter(|m| !applied_versions.contains(&m.version))
        .collect();
    for m in &pending {
        assert_migration_allowed(m)?;
    }

    let mut applied = Vec::new();
    for m in pending {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_db()?;
        let existing = tx
            .query_row(
                "SELECT version, name, checksum FROM xpanel_schema_migrations WHERE version = ?1",
                params![m.version as i64],
                |row| {
                    let v: i64 = row.get(0)?;
                    Ok(AppliedRow {
                        version: usize::try_from(v).unwrap_or(0),
                        name: row.get(1)?,
                        checksum: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_db()?;

        if let Some(ex) = existing {
            assert_unchanged(&ex, Some(m))?;
            tx.commit().map_db()?;
            continue;
        }

        let started = Instant::now();
        tx.execute_batch(&m.sql).map_db()?;
        let elapsed_ms = started.elapsed().as_millis() as i64;
        tx.execute(
            "INSERT INTO xpanel_schema_migrations (version, name, checksum, execution_ms) VALUES (?1, ?2, ?3, ?4)",
            params![m.version as i64, m.name, m.checksum, elapsed_ms],
        )
        .map_db()?;
        tx.commit().map_db()?;
        applied.push(m.name.clone());
    }

    let known: HashSet<usize> = sorted.iter().map(|m| m.version).collect();
    let already_applied = applied_rows
        .iter()
        .filter(|r| known.contains(&r.version))
        .map(|r| r.name.clone())
        .collect();
    let unknown_applied = applied_rows
        .iter()
        .filter(|r| !known.contains(&r.version))
        .map(|r| r.name.clone())
        .collect();
    let version = current_schema_version_conn(conn)?;

    Ok(MigrateResult {
        applied,
        already_applied,
        unknown_applied,
        version,
    })
}

pub fn current_schema_version_conn(conn: &Connection) -> Result<usize> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![MIGRATIONS_TABLE],
            |row| row.get(0),
        )
        .optional()
        .map_db()?;
    if exists.is_none() {
        return Ok(0);
    }
    let v: i64 = conn
        .query_row(
            "SELECT coalesce(max(version), 0) FROM xpanel_schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_db()?;
    Ok(usize::try_from(v).unwrap_or(0))
}

pub fn latest_schema_version(migrations: &[Migration]) -> usize {
    migrations.iter().map(|m| m.version).max().unwrap_or(0)
}
