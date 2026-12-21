use rusqlite::{Connection, Error as SqliteError, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;
use xpanel_core::{AuditOutcome, ErrorCode, GENESIS_AUDIT_HASH};
use xpanel_db::repos::audit::{
    AuditChainStatus as DbAuditChainStatus, AuditWriteOptions, append_audit,
    replay_audit_log_to_index, verify_audit_chain,
    verify_audit_log_status as db_verify_audit_log_status,
};
use xpanel_db::{
    AuditChainVerificationResult, AuditFileRecord, AuditRotationResult, DERIVED_INDEX_TABLES, Db,
    DbConfig, DurabilityMode, MigrateResult, NewAuditEntry, OPERATIONAL_MIGRATION_NAMES,
    OPERATIONAL_SCHEMA_VERSION, OPERATIONAL_TABLES, OperationalMigrationMode,
};

const MIGRATIONS_BOOTSTRAP_SQL: &str = "
CREATE TABLE IF NOT EXISTS xpanel_schema_migrations (
  version INTEGER PRIMARY KEY CHECK (version > 0),
  name TEXT NOT NULL UNIQUE,
  checksum TEXT NOT NULL CHECK (length(checksum) = 64 AND checksum NOT GLOB '*[^0-9a-f]*'),
  applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
  execution_ms INTEGER NOT NULL DEFAULT 0 CHECK (execution_ms >= 0)
) STRICT;
";

fn migrations_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/migrations")
}

fn normalize_sql(raw: &str) -> String {
    raw.strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn sha256_hex(input: &[u8]) -> String {
    hex::encode(Sha256::digest(input))
}

fn apply_all_canonical_migrations(conn: &mut Connection) -> MigrateResult {
    conn.pragma_update(None, "foreign_keys", "ON")
        .expect("enable PRAGMA foreign_keys = ON");
    conn.execute_batch(MIGRATIONS_BOOTSTRAP_SQL)
        .expect("bootstrap xpanel_schema_migrations");

    let dir = migrations_dir();
    let mut applied = Vec::new();
    let mut already_applied = Vec::new();

    for (idx, name) in OPERATIONAL_MIGRATION_NAMES.iter().enumerate() {
        let version = idx + 1;
        let sql_raw = fs::read_to_string(dir.join(name))
            .unwrap_or_else(|e| panic!("read migration {name} from {}: {e}", dir.display()));
        let sql = normalize_sql(&sql_raw);
        let checksum = sha256_hex(sql.as_bytes());

        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT name, checksum FROM xpanel_schema_migrations WHERE version = ?1",
                params![version as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok();

        if let Some((prev_name, prev_checksum)) = existing {
            assert_eq!(prev_name, *name, "migration name mismatch at {version}");
            assert_eq!(
                prev_checksum, checksum,
                "migration checksum mismatch at {name}"
            );
            already_applied.push((*name).to_string());
            continue;
        }

        let tx = conn.transaction().expect("begin migration tx");
        tx.execute_batch(&sql)
            .unwrap_or_else(|e| panic!("execute migration {name}: {e}"));
        tx.execute(
            "INSERT INTO xpanel_schema_migrations (version, name, checksum, execution_ms) VALUES (?1, ?2, ?3, 0)",
            params![version as i64, *name, checksum],
        )
        .expect("record applied migration");
        tx.commit().expect("commit migration tx");
        applied.push((*name).to_string());
    }

    let current_version: usize = conn
        .query_row(
            "SELECT coalesce(max(version), 0) FROM xpanel_schema_migrations",
            [],
            |row| row.get::<_, i64>(0),
        )
        .expect("read schema version") as usize;

    MigrateResult {
        applied,
        already_applied,
        unknown_applied: Vec::new(),
        version: current_version,
    }
}

fn canonicalize_json_value(val: &Value) -> Value {
    match val {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        Value::Object(map) => {
            let mut sorted = Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for k in keys {
                sorted.insert(k.clone(), canonicalize_json_value(&map[k]));
            }
            Value::Object(sorted)
        }
        other => other.clone(),
    }
}

fn strip_internal_audit_meta(detail: &Map<String, Value>) -> Map<String, Value> {
    let mut copy = detail.clone();
    for key in [
        "_auditEventUid",
        "_auditEntryHash",
        "_auditPrevHash",
        "_auditSeq",
        "_dbEntryHash",
        "_dbPrevHash",
        "_dbSeq",
    ] {
        copy.remove(key);
    }
    copy
}

#[allow(clippy::too_many_arguments)]
fn compute_audit_entry_hash(
    seq: u64,
    event_uid: &str,
    at: &str,
    actor: &str,
    principal_id: Option<&str>,
    ip: Option<&str>,
    action: &str,
    target: &str,
    detail: &Map<String, Value>,
    outcome: &str,
    prev_hash: &str,
) -> String {
    let clean_detail = strip_internal_audit_meta(detail);
    let payload = canonicalize_json_value(&json!({
        "seq": seq,
        "eventUid": event_uid,
        "at": at,
        "actor": actor,
        "principalId": principal_id,
        "ip": ip,
        "action": action,
        "target": target,
        "detail": Value::Object(clean_detail),
        "outcome": outcome,
        "prevHash": prev_hash,
    }));
    let serialized = serde_json::to_string(&payload).expect("serialize canonical audit payload");
    sha256_hex(serialized.as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditChainStatus {
    status: &'static str,
    entries_verified: u64,
    total_entries: u64,
    last_seq: Option<u64>,
    broken_at_seq: Option<u64>,
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn verify_audit_log_status(conn: &Connection) -> AuditChainStatus {
    let mut stmt = conn
        .prepare("SELECT id, at, actor, principal_id, ip, action, target, detail, outcome FROM audit_log ORDER BY id ASC")
        .expect("prepare audit_log query");

    type AuditLogRow = (
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
        String,
    );
    let rows: Vec<AuditLogRow> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        })
        .expect("query audit_log")
        .map(|r| r.expect("audit_log row"))
        .collect();

    if rows.is_empty() {
        return AuditChainStatus {
            status: "verified",
            entries_verified: 0,
            total_entries: 0,
            last_seq: Some(0),
            broken_at_seq: None,
        };
    }

    let mut db_expected_seq: u64 = 0;
    let mut db_expected_prev = GENESIS_AUDIT_HASH.to_string();
    let mut entries_verified: u64 = 0;
    let mut unchained_count: u64 = 0;
    let mut last_seq: Option<u64> = None;
    let mut broken_at_seq: Option<u64> = None;

    for (id, at, actor, principal_id, ip, action, target, detail_raw, outcome) in &rows {
        let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(detail_raw) else {
            broken_at_seq = Some(*id as u64);
            break;
        };

        let has_db_chain = parsed.contains_key("_dbSeq")
            || parsed.contains_key("_dbPrevHash")
            || parsed.contains_key("_dbEntryHash");

        if has_db_chain {
            let seq = parsed.get("_dbSeq").and_then(|v| v.as_u64());
            let prev_hash = parsed.get("_dbPrevHash").and_then(|v| v.as_str());
            let entry_hash = parsed.get("_dbEntryHash").and_then(|v| v.as_str());
            let event_uid = parsed.get("_auditEventUid").and_then(|v| v.as_str());

            match (seq, prev_hash, entry_hash, event_uid) {
                (Some(s), Some(ph), Some(eh), Some(uid))
                    if s == db_expected_seq + 1 && ph == db_expected_prev && is_hex_64(eh) =>
                {
                    let computed = compute_audit_entry_hash(
                        s,
                        uid,
                        at,
                        actor,
                        principal_id.as_deref(),
                        ip.as_deref(),
                        action,
                        target,
                        &parsed,
                        outcome,
                        ph,
                    );
                    if computed != eh {
                        broken_at_seq = Some(s);
                        break;
                    }
                    db_expected_seq = s;
                    db_expected_prev = eh.to_string();
                    entries_verified += 1;
                    last_seq = Some(s);
                }
                _ => {
                    broken_at_seq = Some(seq.unwrap_or(*id as u64));
                    break;
                }
            }
        } else {
            unchained_count += 1;
        }
    }

    let total_entries = rows.len() as u64;
    if broken_at_seq.is_some() {
        AuditChainStatus {
            status: "broken",
            entries_verified,
            total_entries,
            last_seq,
            broken_at_seq,
        }
    } else if unchained_count > 0 {
        AuditChainStatus {
            status: "unverified",
            entries_verified,
            total_entries,
            last_seq,
            broken_at_seq: None,
        }
    } else {
        AuditChainStatus {
            status: "verified",
            entries_verified,
            total_entries,
            last_seq,
            broken_at_seq: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_chained_audit_row(
    conn: &Connection,
    seq: u64,
    prev_hash: &str,
    actor: &str,
    action: &str,
    target: &str,
    user_detail: Map<String, Value>,
    outcome: AuditOutcome,
) -> String {
    let at = format!("2026-12-14T12:00:0{seq}.000Z");
    let event_uid = Uuid::new_v4().to_string();
    let outcome_str = match outcome {
        AuditOutcome::Ok => "ok",
        AuditOutcome::Denied => "denied",
        AuditOutcome::Failed => "failed",
    };
    let entry_hash = compute_audit_entry_hash(
        seq,
        &event_uid,
        &at,
        actor,
        None,
        Some("192.0.2.10"),
        action,
        target,
        &user_detail,
        outcome_str,
        prev_hash,
    );
    let mut stored = user_detail;
    stored.insert("_auditEventUid".into(), json!(event_uid));
    stored.insert("_dbSeq".into(), json!(seq));
    stored.insert("_dbPrevHash".into(), json!(prev_hash));
    stored.insert("_dbEntryHash".into(), json!(entry_hash));

    conn.execute(
        "INSERT INTO audit_log (at, actor, principal_id, ip, action, target, detail, outcome) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7)",
        params![
            at,
            actor,
            "192.0.2.10",
            action,
            target,
            serde_json::to_string(&Value::Object(stored)).unwrap(),
            outcome_str
        ],
    )
    .expect("insert chained audit_log row");

    entry_hash
}

#[test]
fn all_migrations_apply_cleanly_and_idempotently_on_fresh_db() {
    let expected = OPERATIONAL_MIGRATION_NAMES;
    assert_eq!(OPERATIONAL_SCHEMA_VERSION, 3);

    let mut conn = Connection::open_in_memory().expect("open in-memory SQLite");
    let first = apply_all_canonical_migrations(&mut conn);
    assert_eq!(first.applied, expected);
    assert!(first.already_applied.is_empty());
    assert!(first.unknown_applied.is_empty());
    assert_eq!(first.version, expected.len());

    // Re-running migrations is an idempotent no-op
    let second = apply_all_canonical_migrations(&mut conn);
    assert!(second.applied.is_empty());
    assert_eq!(second.already_applied, expected);
    assert_eq!(second.version, expected.len());

    // A migrated token retains its principal subject and existing scope semantics.
    let token_default = |column: &str| {
        conn.query_row(
            r#"SELECT trim(dflt_value, char(39)) FROM pragma_table_info('api_tokens')
               WHERE name = ?1 AND "notnull" = 1"#,
            [column],
            |row| row.get::<_, String>(0),
        )
        .expect("required token column with a default")
    };
    assert_eq!(token_default("subject"), r#"{"kind":"principal"}"#);
    assert_eq!(token_default("accounts"), "[]");
    assert_eq!(token_default("domains"), "[]");

    // Verify all operational + derived index + FTS5 tables exist
    let tables: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    for expected in OPERATIONAL_TABLES {
        assert!(
            tables.contains(*expected),
            "missing operational table {expected}"
        );
    }
    for expected in DERIVED_INDEX_TABLES {
        assert!(
            tables.contains(*expected),
            "missing derived index table {expected}"
        );
    }
    assert!(
        tables.contains("search_fts"),
        "missing FTS5 virtual table search_fts"
    );

    // Verify DbConfig contract defaults
    let cfg = DbConfig {
        path: PathBuf::from("/var/lib/xpanel/xpanel.db"),
        durability: DurabilityMode::Strict,
        busy_timeout_ms: 5000,
        wal: true,
        migrations: OperationalMigrationMode::Complete,
    };
    assert_eq!(cfg.durability, DurabilityMode::Strict);
    assert!(cfg.wal);
}

#[test]
fn a_moved_password_survives_the_rebuild_that_lets_it_be_bcrypt_or_yescrypt() {
    let all = xpanel_db::embedded_migrations().expect("embedded migrations");
    let at = all
        .iter()
        .position(|m| m.name == "0013_moved_password_schemes_contract.sql")
        .expect("0013 is embedded");
    let mut conn = Connection::open_in_memory().expect("open in-memory SQLite");
    conn.pragma_update(None, "foreign_keys", "ON")
        .expect("enable PRAGMA foreign_keys = ON");
    xpanel_db::migrate_conn(&mut conn, &all[..at]).expect("migrate up to 0012");

    let argon = "$argon2id$v=19$m=65536,t=3,p=4$QkJCQkJCQkJCQkJCQkJCQg$02+8XtfLLaSCZqlfA84rmzJ5VytASY+ko8Y0KCBMjk8";
    let principal = |conn: &Connection, name: &str| {
        let id = Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO principals (id, kind, username, password_hash, account_id) VALUES (?1, 'user', ?2, ?3, ?4)",
            params![id, name, argon, Uuid::new_v4().to_string()],
        )
        .expect("insert principal");
        id
    };
    let keep = |conn: &Connection, id: &str, hash: &str| {
        conn.execute(
            "INSERT INTO moved_password_hashes (principal_id, password_hash, created_at) VALUES (?1, ?2, '2026-12-21T12:00:00.000Z')",
            params![id, hash],
        )
    };
    let sha = format!("{{SHA512-CRYPT}}$6$saltsalt${}", "a".repeat(86));
    let bcrypt = format!("{{BLF-CRYPT}}$2b$12${}", "b".repeat(53));
    let alice = principal(&conn, "alice");
    let bob = principal(&conn, "bob");
    keep(&conn, &alice, &sha).expect("a SHA-512-crypt hash before 0013");
    assert!(keep(&conn, &bob, &bcrypt).is_err(), "0009 takes no bcrypt");

    let done = xpanel_db::migrate_conn(&mut conn, &all).expect("migrate through 0013");
    assert_eq!(done.applied, ["0013_moved_password_schemes_contract.sql"]);
    let kept: String = conn
        .query_row(
            "SELECT password_hash FROM moved_password_hashes WHERE principal_id = ?1",
            params![alice],
            |r| r.get(0),
        )
        .expect("the SHA-512-crypt row is kept");
    assert_eq!(kept, sha);
    keep(&conn, &bob, &bcrypt).expect("a bcrypt hash after 0013");
    let dave = principal(&conn, "dave");
    let yescrypt = format!("{{CRYPT}}$y$j9T$F5Jx5fExrKuPp53xLKQ..1${}", "c".repeat(43));
    keep(&conn, &dave, &yescrypt).expect("a yescrypt hash after 0013");
    let refused = [
        format!("{{BLF-CRYPT}}$2b$12${}", "b".repeat(52)),
        format!("{{BLF-CRYPT}}$2x$12${}", "b".repeat(53)),
        format!("{{MD5-CRYPT}}$1$saltsalt${}", "c".repeat(60)),
        format!("{{CRYPT}}$6$saltsalt${}", "a".repeat(86)),
        format!("{{CRYPT}}$y${}", "c".repeat(170)),
    ];
    for (i, hash) in refused.iter().enumerate() {
        let carol = principal(&conn, &format!("carol{i}"));
        assert!(keep(&conn, &carol, hash).is_err(), "{hash}");
    }
    conn.execute("DELETE FROM principals WHERE id = ?1", params![bob])
        .expect("delete principal");
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM moved_password_hashes", [], |r| {
            r.get(0)
        })
        .expect("count");
    assert_eq!(rows, 2, "a principal's moved hash goes with it");
}

#[test]
fn foreign_key_enforcement_cascade_deletes_and_immutability_triggers() {
    let mut conn = Connection::open_in_memory().expect("open in-memory SQLite");
    apply_all_canonical_migrations(&mut conn);

    let fk_enabled: i64 = conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .expect("query PRAGMA foreign_keys");
    assert_eq!(fk_enabled, 1, "PRAGMA foreign_keys MUST be ON");

    let missing_principal = Uuid::new_v4().to_string();
    let missing_session = Uuid::new_v4().to_string();
    let dummy_hash = "$argon2id$v=19$m=65536,t=3,p=4$QkJCQkJCQkJCQkJCQkJCQg$02+8XtfLLaSCZqlfA84rmzJ5VytASY+ko8Y0KCBMjk8";
    let hex_hash = "a".repeat(64);
    let now = "2026-12-14T12:00:00.000Z";
    let later = "2026-12-14T13:00:00.000Z";

    // Orphan inserts MUST fail with SQLITE_CONSTRAINT_FOREIGNKEY
    let assert_fk_fail = |res: std::result::Result<usize, SqliteError>, label: &str| {
        let err = res.expect_err(&format!("{label} must fail FK check"));
        match err {
            SqliteError::SqliteFailure(ffi_err, _) => {
                assert_eq!(
                    ffi_err.extended_code,
                    std::num::NonZero::new(rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY).unwrap(),
                    "expected SQLITE_CONSTRAINT_FOREIGNKEY for {label}, got {ffi_err:?}"
                );
            }
            other => panic!("unexpected error for {label}: {other:?}"),
        }
    };

    assert_fk_fail(
        conn.execute(
            "INSERT INTO sessions (id, principal_id, token_hash, created_at, last_seen_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![Uuid::new_v4().to_string(), missing_principal, hex_hash, now, later],
        ),
        "sessions->principals",
    );

    assert_fk_fail(
        conn.execute(
            "INSERT INTO api_tokens (id, principal_id, name, token_hash, expires_at, created_at) VALUES (?1, ?2, 'tok', ?3, ?4, ?5)",
            params![Uuid::new_v4().to_string(), missing_principal, hex_hash, later, now],
        ),
        "api_tokens->principals",
    );

    assert_fk_fail(
        conn.execute(
            "INSERT INTO mailbox_sessions (session_id, mailbox, service_user_id, account_id, sealed_password, created_at) VALUES (?1, 'u@example.test', ?2, ?3, ?4, ?5)",
            params![missing_session, Uuid::new_v4().to_string(), Uuid::new_v4().to_string(), vec![1u8; 32], now],
        ),
        "mailbox_sessions->sessions",
    );

    assert_fk_fail(
        conn.execute(
            "INSERT INTO security_questions (principal_id, position, question, answer_hash, created_at) VALUES (?1, 1, 'What is your pet?', ?2, ?3)",
            params![missing_principal, dummy_hash, now],
        ),
        "security_questions->principals",
    );

    // Insert valid principal + session + api_token + security_question and verify ON DELETE CASCADE
    let principal_id = Uuid::new_v4().to_string();
    let account_id = Uuid::new_v4().to_string();
    let session_id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO principals (id, kind, username, password_hash, account_id) VALUES (?1, 'user', 'alice', ?2, ?3)",
        params![principal_id, dummy_hash, account_id],
    )
    .expect("insert principal");
    conn.execute(
        "INSERT INTO sessions (id, principal_id, token_hash, created_at, last_seen_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![session_id, principal_id, hex_hash, now, later],
    )
    .expect("insert session");
    conn.execute(
        "INSERT INTO mailbox_sessions (session_id, mailbox, service_user_id, account_id, sealed_password, created_at) VALUES (?1, 'alice@example.test', ?2, ?3, ?4, ?5)",
        params![session_id, Uuid::new_v4().to_string(), account_id, vec![2u8; 32], now],
    )
    .expect("insert mailbox_session");
    conn.execute(
        "INSERT INTO security_questions (principal_id, position, question, answer_hash, created_at) VALUES (?1, 1, 'What is your city?', ?2, ?3)",
        params![principal_id, dummy_hash, now],
    )
    .expect("insert security_question");

    conn.execute(
        "DELETE FROM principals WHERE id = ?1",
        params![principal_id],
    )
    .expect("delete principal cascades");

    for table in ["sessions", "mailbox_sessions", "security_questions"] {
        let count: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table} row must cascade-delete");
    }

    // Verify operational_identity immutability triggers
    let issuer_id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO operational_identity (singleton, issuer_id, initialized_at, schema_version, migration_checksums_json, legacy_import_count, legacy_import_sha256) VALUES (1, ?1, ?2, 3, '[]', 0, ?3)",
        params![issuer_id, now, hex_hash],
    )
    .expect("insert operational_identity");

    assert!(
        conn.execute(
            "UPDATE operational_identity SET legacy_import_count = 1",
            []
        )
        .is_err(),
        "operational_identity must forbid UPDATE"
    );
    assert!(
        conn.execute("DELETE FROM operational_identity", [])
            .is_err(),
        "operational_identity must forbid DELETE"
    );
}

#[test]
fn tamper_evident_audit_hash_chain_verification_detects_tampering() {
    let mut conn = Connection::open_in_memory().expect("open in-memory SQLite");
    apply_all_canonical_migrations(&mut conn);

    // 1. Empty audit_log -> verified with 0 entries
    let empty = verify_audit_log_status(&conn);
    assert_eq!(empty.status, "verified");
    assert_eq!(empty.entries_verified, 0);
    assert_eq!(empty.total_entries, 0);
    assert_eq!(empty.last_seq, Some(0));
    assert_eq!(empty.broken_at_seq, None);

    // 2. Append 4 chained entries from GENESIS_AUDIT_HASH
    let mut prev = GENESIS_AUDIT_HASH.to_string();
    for seq in 1..=4u64 {
        let mut detail = Map::new();
        detail.insert("step".into(), json!(seq));
        detail.insert("domain".into(), json!("alice.example.test"));
        prev = append_chained_audit_row(
            &conn,
            seq,
            &prev,
            "root",
            "account.create",
            &format!("account:alice-{seq}"),
            detail,
            AuditOutcome::Ok,
        );
    }

    let ok_status = verify_audit_log_status(&conn);
    assert_eq!(ok_status.status, "verified");
    assert_eq!(ok_status.entries_verified, 4);
    assert_eq!(ok_status.total_entries, 4);
    assert_eq!(ok_status.last_seq, Some(4));
    assert_eq!(ok_status.broken_at_seq, None);

    // 3. Append-only triggers block direct UPDATE/DELETE while intact
    assert!(
        conn.execute(
            "UPDATE audit_log SET target = 'account:tampered' WHERE id = 2",
            [],
        )
        .is_err(),
        "audit_log_no_update trigger must reject direct UPDATE"
    );
    assert!(
        conn.execute("DELETE FROM audit_log WHERE id = 2", [])
            .is_err(),
        "audit_log_no_delete trigger must reject direct DELETE"
    );

    // Simulate out-of-band DB tampering by dropping the append-only update trigger
    conn.execute("DROP TRIGGER audit_log_no_update", [])
        .expect("drop audit_log_no_update trigger for out-of-band tamper simulation");

    // 4. Tamper row 2's target -> verifyAuditLogStatus reports broken at seq 2
    conn.execute(
        "UPDATE audit_log SET target = 'account:tampered' WHERE id = 2",
        [],
    )
    .expect("tamper row 2");
    let broken_target = verify_audit_log_status(&conn);
    assert_eq!(broken_target.status, "broken");
    assert_eq!(broken_target.entries_verified, 1);
    assert_eq!(broken_target.broken_at_seq, Some(2));

    // 4. Restore row 2 target, then tamper row 3's detail payload -> broken at seq 3
    conn.execute(
        "UPDATE audit_log SET target = 'account:alice-2' WHERE id = 2",
        [],
    )
    .unwrap();
    assert_eq!(verify_audit_log_status(&conn).status, "verified");

    let row3_detail: String = conn
        .query_row("SELECT detail FROM audit_log WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut row3_map: Map<String, Value> = serde_json::from_str(&row3_detail).unwrap();
    row3_map.insert("domain".into(), json!("evil.example.test"));
    conn.execute(
        "UPDATE audit_log SET detail = ?1 WHERE id = 3",
        params![serde_json::to_string(&Value::Object(row3_map)).unwrap()],
    )
    .unwrap();
    let broken_detail = verify_audit_log_status(&conn);
    assert_eq!(broken_detail.status, "broken");
    assert_eq!(broken_detail.entries_verified, 2);
    assert_eq!(broken_detail.broken_at_seq, Some(3));

    // 5. Unchained row on a fresh DB reports unverified
    let mut fresh = Connection::open_in_memory().unwrap();
    apply_all_canonical_migrations(&mut fresh);
    fresh
        .execute(
            "INSERT INTO audit_log (at, actor, action, target, detail, outcome) VALUES ('2026-12-14T12:00:00Z', 'root', 'legacy.op', 'x', '{}', 'ok')",
            [],
        )
        .unwrap();
    let unverified = verify_audit_log_status(&fresh);
    assert_eq!(unverified.status, "unverified");
    assert_eq!(unverified.entries_verified, 0);
    assert_eq!(unverified.total_entries, 1);
    assert_eq!(unverified.broken_at_seq, None);

    // 6. Contract DTO serde parity checks
    let new_entry = NewAuditEntry {
        actor: "root".into(),
        action: "account.suspend".into(),
        target: "account:alice".into(),
        detail: BTreeMap::from([("reason".into(), json!("nonpayment"))]),
        outcome: AuditOutcome::Ok,
        principal_id: None,
        ip: Some("192.0.2.10".into()),
    };
    let file_record = AuditFileRecord {
        seq: 1,
        event_uid: Uuid::new_v4().to_string(),
        id: "1".into(),
        at: "2026-12-14T12:00:00Z".into(),
        actor: new_entry.actor.clone(),
        principal_id: None,
        ip: new_entry.ip.clone(),
        action: new_entry.action.clone(),
        target: new_entry.target.clone(),
        detail: new_entry.detail.clone(),
        outcome: new_entry.outcome,
        prev_hash: GENESIS_AUDIT_HASH.into(),
        entry_hash: prev,
    };
    let roundtrip_rec: AuditFileRecord =
        serde_json::from_value(serde_json::to_value(&file_record).unwrap()).unwrap();
    assert_eq!(roundtrip_rec, file_record);

    let verify_dto: AuditChainVerificationResult = serde_json::from_value(json!({
        "valid": true,
        "entriesVerified": 4,
        "lastSeq": 4,
        "lastEntryHash": GENESIS_AUDIT_HASH,
        "tamperedAtSeq": null,
        "error": null,
        "quarantinedTail": null
    }))
    .unwrap();
    assert!(verify_dto.valid);

    let rot_dto: AuditRotationResult = serde_json::from_value(json!({
        "archivePath": "/var/log/xpanel/audit-1.jsonl",
        "anchorPath": "/var/log/xpanel/audit.jsonl.anchor.json",
        "rotatedEntries": 4,
        "lastSeq": 4,
        "lastEntryHash": GENESIS_AUDIT_HASH
    }))
    .unwrap();
    assert_eq!(rot_dto.rotated_entries, 4);
}

struct TempAuditDir {
    root: PathBuf,
}

impl TempAuditDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("xpanel-db-audit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create temp audit dir");
        Self { root }
    }
}

impl Drop for TempAuditDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn durable_audit_append_verify_chain_replay_and_file_guard() {
    let sandbox = TempAuditDir::new();
    let audit_log_path = sandbox.root.join("audit.jsonl");

    let db = Db::open_test().expect("open test DB with migrations");
    let opts = AuditWriteOptions::with_file(&audit_log_path);

    let mut last_hash = GENESIS_AUDIT_HASH.to_string();
    for seq in 1..=3u64 {
        let entry = NewAuditEntry {
            actor: "root".into(),
            action: "account.create".into(),
            target: format!("account:tenant-{seq}"),
            detail: BTreeMap::from([
                ("domain".into(), json!(format!("tenant-{seq}.example.test"))),
                ("step".into(), json!(seq)),
            ]),
            outcome: AuditOutcome::Ok,
            principal_id: None,
            ip: Some("192.0.2.50".into()),
        };
        let written = append_audit(&db, &entry, &opts).expect("append_audit succeeds");
        assert_eq!(written.seq, Some(seq));
        assert_eq!(written.prev_hash.as_deref(), Some(last_hash.as_str()));
        let entry_hash = written.entry_hash.expect("entry_hash present");
        assert!(is_hex_64(&entry_hash));
        last_hash = entry_hash;
    }

    // Direct verify_audit_chain (exercises with_audit_file_guard internally)
    let file_check = verify_audit_chain(&audit_log_path, &[], false)
        .expect("verify_audit_chain on valid durable file");
    assert!(file_check.valid);
    assert_eq!(file_check.entries_verified, 3);
    assert_eq!(file_check.last_seq, 3);
    assert_eq!(file_check.last_entry_hash, last_hash);
    assert_eq!(file_check.tampered_at_seq, None);

    // Direct verify_audit_log_status against Db
    let db_check = db_verify_audit_log_status(&db).expect("verify_audit_log_status");
    assert_eq!(db_check.status, DbAuditChainStatus::Verified);
    assert_eq!(db_check.entries_verified, 3);
    assert_eq!(db_check.total_entries, 3);
    assert_eq!(db_check.last_seq, Some(3));
    assert_eq!(db_check.broken_at_seq, None);

    // with_audit_file_guard rejects symlinked audit files
    #[cfg(unix)]
    {
        let symlink_log = sandbox.root.join("audit-link.jsonl");
        std::os::unix::fs::symlink(&audit_log_path, &symlink_log).expect("create symlink");
        let link_err = verify_audit_chain(&symlink_log, &[], false)
            .expect_err("with_audit_file_guard must reject symlink");
        assert_eq!(link_err.code, ErrorCode::PreconditionFailed);
    }

    // Replay durable log into a fresh Db index and confirm idempotency
    let replay_db = Db::open_test().expect("open fresh replay DB");
    let (indexed, skipped, quarantined) =
        replay_audit_log_to_index(&replay_db, &audit_log_path, &[], false)
            .expect("replay_audit_log_to_index");
    assert_eq!(indexed, 3);
    assert_eq!(skipped, 0);
    assert_eq!(quarantined, None);

    let (indexed2, skipped2, _) =
        replay_audit_log_to_index(&replay_db, &audit_log_path, &[], false)
            .expect("idempotent second replay");
    assert_eq!(indexed2, 0);
    assert_eq!(skipped2, 3);

    let replayed_status = db_verify_audit_log_status(&replay_db).expect("verify replayed DB");
    assert_eq!(replayed_status.status, DbAuditChainStatus::Verified);
    assert_eq!(replayed_status.entries_verified, 3);

    // Tamper line 2 in the durable file -> verify_audit_chain detects tampering and replay refuses
    let raw = fs::read_to_string(&audit_log_path).expect("read audit.jsonl");
    let mut lines: Vec<String> = raw.lines().map(str::to_owned).collect();
    let mut rec2: Value = serde_json::from_str(&lines[1]).unwrap();
    rec2["target"] = json!("account:tampered-tenant");
    lines[1] = serde_json::to_string(&rec2).unwrap();
    fs::write(&audit_log_path, format!("{}\n", lines.join("\n"))).unwrap();

    let tampered_check = verify_audit_chain(&audit_log_path, &[], false)
        .expect("verify_audit_chain returns tampered result");
    assert!(!tampered_check.valid);
    assert_eq!(tampered_check.tampered_at_seq, Some(2));

    let replay_err = replay_audit_log_to_index(&replay_db, &audit_log_path, &[], false)
        .expect_err("replay_audit_log_to_index must refuse tampered audit log");
    assert_eq!(replay_err.code, ErrorCode::PreconditionFailed);
}
