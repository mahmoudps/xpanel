use crate::errors::{SqliteResultExt, fail_precondition, fail_validation};
use crate::migrate::{Migration, current_schema_version_conn, embedded_migrations, migrate_conn};
use crate::repos::official_references::initialize_operational_metadata_tx;
use crate::{DbConfig, DurabilityMode, MigrateResult, MigrationRunner, OperationalMigrationMode};
use rusqlite::{Connection, FileControl, OpenFlags, Transaction, TransactionBehavior};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use xpanel_core::Result;

/// What the database keeps free inside its own files for a full disk.
const ROOM_BYTES: u64 = 8 * 1024 * 1024;
/// How long a write waits for the one another program makes.
pub const BUSY_TIMEOUT_MS: u32 = 15_000;
const SLOW_TRANSACTION: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictDatabaseIdentity {
    pub file: String,
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug)]
struct DbInner {
    conn: Mutex<Connection>,
    config: DbConfig,
    canonical_path: String,
    file_identity: Option<StrictDatabaseIdentity>,
    migrations_completed: AtomicBool,
}

/// Thread-safe, serialized SQLite operational database handle.
///
/// Enforces WAL mode, `PRAGMA foreign_keys = ON`, `PRAGMA synchronous = FULL` (in `Strict` mode),
/// and serializes all write transactions (`BEGIN IMMEDIATE`) through an internal mutex.
#[derive(Debug, Clone)]
pub struct Db {
    inner: Arc<DbInner>,
}

fn resolve_sqlite_path(raw: &Path) -> Result<String> {
    let s = raw
        .to_str()
        .ok_or_else(|| fail_validation("database path must be valid UTF-8"))?;
    if s.trim().is_empty() || s.contains('\0') {
        return Err(fail_validation(
            "database path must be a non-empty file path or :memory:",
        ));
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("postgres://")
        || lower.starts_with("postgresql://")
        || lower.starts_with("mysql://")
        || lower.starts_with("mariadb://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return Err(fail_validation(
            "database path must be a SQLite file path or :memory:",
        ));
    }
    if let Some(rest) = s.strip_prefix("sqlite://") {
        if rest.is_empty() {
            return Err(fail_validation("invalid sqlite:// URL"));
        }
        return Ok(rest.to_string());
    }
    Ok(s.to_string())
}

fn capture_file_identity(path: &Path) -> Result<StrictDatabaseIdentity> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| fail_precondition(format!("cannot canonicalize database path: {e}")))?;
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| fail_precondition(format!("cannot stat database file: {e}")))?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(fail_precondition(
            "database must be a regular file with exactly one hard link",
        ));
    }
    let file = canonical
        .to_str()
        .ok_or_else(|| fail_validation("database path must be valid UTF-8"))?
        .to_string();
    Ok(StrictDatabaseIdentity {
        file,
        device: meta.dev(),
        inode: meta.ino(),
    })
}

fn canonicalize_target_path(path_str: &str) -> Result<String> {
    if path_str == ":memory:" {
        return Ok(":memory:".to_string());
    }
    let p = Path::new(path_str);
    match std::fs::canonicalize(p) {
        Ok(canon) => {
            let meta = std::fs::metadata(&canon)
                .map_err(|e| fail_precondition(format!("cannot stat database file: {e}")))?;
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(fail_precondition(
                    "database must be a regular file with exactly one hard link",
                ));
            }
            canon
                .to_str()
                .map(str::to_string)
                .ok_or_else(|| fail_validation("database path must be valid UTF-8"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(p).is_ok() {
                return Err(fail_precondition(
                    "database path is a dangling or unresolved alias",
                ));
            }
            let parent = p
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let name = p
                .file_name()
                .ok_or_else(|| fail_validation("database path missing file name"))?;
            let canon_parent = std::fs::canonicalize(parent).map_err(|err| {
                fail_precondition(format!("database parent directory unavailable: {err}"))
            })?;
            canon_parent
                .join(name)
                .to_str()
                .map(str::to_string)
                .ok_or_else(|| fail_validation("database path must be valid UTF-8"))
        }
        Err(e) => Err(fail_precondition(format!(
            "cannot resolve database path: {e}"
        ))),
    }
}

/// Writes a whole copy of the live database `from` to the new private file `to` (`0600`), as of
/// one moment, and checks it. It uses a connection of its own, so the programs that hold the
/// database open go on reading and writing.
pub fn copy_database(from: &Path, to: &Path) -> Result<()> {
    let to_str = to
        .to_str()
        .ok_or_else(|| fail_validation("database path must be valid UTF-8"))?;
    // An empty private file, which `VACUUM INTO` fills: the copy is never readable by others.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(|e| fail_precondition(format!("cannot create the database copy: {e}")))?;
    let copied = (|| {
        let conn = Connection::open_with_flags(
            from,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_db()?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_db()?;
        conn.execute("VACUUM INTO ?1", [to_str]).map_db()?;
        let copy = Connection::open_with_flags(
            to,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_db()?;
        let state: String = copy
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_db()?;
        if state == "ok" {
            Ok(())
        } else {
            Err(fail_precondition(format!(
                "the database copy is damaged: {state}"
            )))
        }
    })();
    if copied.is_err() {
        let _ = std::fs::remove_file(to);
    }
    copied
}

pub fn verify_strict_connection(
    conn: &Connection,
    expected: Option<&StrictDatabaseIdentity>,
) -> Result<StrictDatabaseIdentity> {
    let expected = expected.ok_or_else(|| {
        fail_precondition(
            "strict durability requires a file database with WAL, synchronous FULL and foreign keys enabled",
        )
    })?;
    let mut main_file: Option<String> = None;
    {
        let mut stmt = conn.prepare("PRAGMA database_list").map_db()?;
        let mut rows = stmt.query([]).map_db()?;
        while let Some(row) = rows.next().map_db()? {
            let name: String = row.get(1).map_db()?;
            if name == "main" {
                main_file = row.get::<_, Option<String>>(2).map_db()?;
                break;
            }
        }
    }
    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .map_db()?;
    let synchronous: i64 = conn
        .pragma_query_value(None, "synchronous", |r| r.get(0))
        .map_db()?;
    let foreign_keys: i64 = conn
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .map_db()?;

    let file_ok = main_file
        .as_deref()
        .is_some_and(|f| !f.is_empty() && f == expected.file);
    if !file_ok || !journal.eq_ignore_ascii_case("wal") || synchronous != 2 || foreign_keys != 1 {
        return Err(fail_precondition(
            "strict durability requires a file database with WAL, synchronous FULL and foreign keys enabled",
        ));
    }
    Ok(expected.clone())
}

impl Db {
    pub fn open(config: DbConfig) -> Result<Self> {
        if config.busy_timeout_ms > 600_000 {
            return Err(fail_validation(
                "busy_timeout_ms must be an integer in 0..600000",
            ));
        }
        let resolved = resolve_sqlite_path(&config.path)?;
        let canonical_path = canonicalize_target_path(&resolved)?;
        let is_memory = canonical_path == ":memory:";

        if config.durability == DurabilityMode::Strict && (is_memory || !config.wal) {
            return Err(fail_precondition(
                "strict durability requires a file-backed WAL database",
            ));
        }

        let conn = if is_memory {
            Connection::open_in_memory().map_db()?
        } else {
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_FULL_MUTEX;
            Connection::open_with_flags(&canonical_path, flags).map_db()?
        };

        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = ON;\nPRAGMA busy_timeout = {};\nPRAGMA cache_size = -1024;\nPRAGMA mmap_size = 0;",
            config.busy_timeout_ms
        ))
        .map_db()?;

        if !is_memory && config.wal {
            let sync_mode = match config.durability {
                DurabilityMode::Strict => "FULL",
                DurabilityMode::Normal => "NORMAL",
            };
            conn.execute_batch(&format!(
                "PRAGMA journal_mode = WAL;\nPRAGMA synchronous = {sync_mode};"
            ))
            .map_db()?;
            // The write log keeps its blocks when the last program closes the database, so a
            // restart on a full disk still has them.
            conn.file_control(Some("main"), FileControl::PersistWal(&mut 1))
                .map_db()?;
        } else if !is_memory && config.durability == DurabilityMode::Strict {
            conn.execute_batch("PRAGMA synchronous = FULL;").map_db()?;
        }

        let file_identity = if is_memory {
            None
        } else {
            Some(capture_file_identity(Path::new(&canonical_path))?)
        };

        if config.durability == DurabilityMode::Strict {
            verify_strict_connection(&conn, file_identity.as_ref())?;
        }

        Ok(Self {
            inner: Arc::new(DbInner {
                conn: Mutex::new(conn),
                config,
                canonical_path,
                file_identity,
                migrations_completed: AtomicBool::new(false),
            }),
        })
    }

    pub fn open_path(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open(DbConfig {
            path: path.into(),
            durability: DurabilityMode::Strict,
            busy_timeout_ms: BUSY_TIMEOUT_MS,
            wal: true,
            migrations: OperationalMigrationMode::Complete,
        })
    }

    pub fn open_pre_migration(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open(DbConfig {
            path: path.into(),
            durability: DurabilityMode::Strict,
            busy_timeout_ms: BUSY_TIMEOUT_MS,
            wal: true,
            migrations: OperationalMigrationMode::PreMigration,
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::open(DbConfig {
            path: PathBuf::from(":memory:"),
            durability: DurabilityMode::Normal,
            busy_timeout_ms: BUSY_TIMEOUT_MS,
            wal: false,
            migrations: OperationalMigrationMode::Complete,
        })
    }

    /// Opens an in-memory database, runs all embedded migrations, and initializes operational metadata.
    pub fn open_test() -> Result<Self> {
        let db = Self::open_in_memory()?;
        db.migrate()?;
        db.transaction(|tx| {
            initialize_operational_metadata_tx(tx)?;
            Ok(())
        })?;
        Ok(db)
    }

    pub fn config(&self) -> &DbConfig {
        &self.inner.config
    }

    pub fn canonical_path(&self) -> &str {
        &self.inner.canonical_path
    }

    pub fn migration_mode(&self) -> OperationalMigrationMode {
        if self.inner.migrations_completed.load(Ordering::SeqCst) {
            OperationalMigrationMode::Complete
        } else {
            self.inner.config.migrations
        }
    }

    pub fn mark_migrations_completed(&self) {
        self.inner
            .migrations_completed
            .store(true, Ordering::SeqCst);
    }

    fn verify_file_identity_if_needed(&self) -> Result<()> {
        if let Some(expected) = &self.inner.file_identity {
            let actual = capture_file_identity(Path::new(&self.inner.canonical_path))?;
            if &actual != expected {
                return Err(fail_precondition(
                    "database file identity changed; close and perform explicit recovery before reopening",
                ));
            }
        }
        Ok(())
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T>,
    {
        let mut guard = self
            .inner
            .conn
            .lock()
            .map_err(|_| fail_precondition("database mutex poisoned"))?;
        self.verify_file_identity_if_needed()?;
        f(&mut guard)
    }

    #[track_caller]
    pub fn transaction<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T>,
    {
        let mut guard = self
            .inner
            .conn
            .lock()
            .map_err(|_| fail_precondition("database mutex poisoned"))?;
        self.verify_file_identity_if_needed()?;
        if self.inner.config.durability == DurabilityMode::Strict {
            verify_strict_connection(&guard, self.inner.file_identity.as_ref())?;
        }
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_db()?;
        let held = std::time::Instant::now();
        let result = f(&tx)?;
        if self.inner.config.durability == DurabilityMode::Strict {
            verify_strict_connection(&tx, self.inner.file_identity.as_ref())?;
        }
        tx.commit().map_db()?;
        // Every other writer waited for this one: it is named, should one of them give up.
        let held = held.elapsed();
        if held > SLOW_TRANSACTION {
            let at = std::panic::Location::caller();
            tracing::warn!(at = %at, seconds = held.as_secs_f32(), "a change of the panel's database took long");
        }
        Ok(result)
    }

    /// Tops up the room the database keeps for a full disk. Its free pages and its write log then
    /// take new rows, such as a session, without a new block of the disk.
    pub fn keep_room(&self) -> Result<()> {
        if self.inner.file_identity.is_none() || !self.inner.config.wal {
            return Ok(());
        }
        let free = self.with_conn(|conn| {
            let number = |name| conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
            Ok(number("freelist_count").map_db()? * number("page_size").map_db()?)
        })?;
        let log = std::fs::metadata(format!("{}-wal", self.inner.canonical_path))
            .map_or(0, |meta| meta.len());
        if free.unsigned_abs().min(log) >= ROOM_BYTES / 2 {
            return Ok(());
        }
        self.transaction(|tx| {
            tx.execute_batch(&format!(
                "CREATE TABLE room (taken BLOB);
                 INSERT INTO room VALUES (zeroblob({ROOM_BYTES}));
                 DROP TABLE room;"
            ))
            .map_db()
        })
    }

    pub fn migrate_with(&self, migrations: &[Migration]) -> Result<MigrateResult> {
        self.with_conn(|conn| migrate_conn(conn, migrations))
    }

    pub fn migrate(&self) -> Result<MigrateResult> {
        let migrations = embedded_migrations()?;
        self.migrate_with(&migrations)
    }

    pub fn current_schema_version(&self) -> Result<usize> {
        self.with_conn(|conn| current_schema_version_conn(conn))
    }
}

impl MigrationRunner for Db {
    fn migrate(&self) -> Result<MigrateResult> {
        Db::migrate(self)
    }

    fn current_schema_version(&self) -> Result<usize> {
        Db::current_schema_version(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_core::ErrorCode;

    /// A database file that cannot grow by a page, as on a full disk.
    fn full(db: &Db) {
        db.with_conn(|conn| {
            conn.pragma_update_and_check(None, "max_page_count", 1, |r| r.get::<_, i64>(0))
                .map_db()?;
            Ok(())
        })
        .unwrap();
    }

    fn write(db: &Db, rows: usize) -> Result<()> {
        (0..rows).try_for_each(|_| {
            db.transaction(|tx| {
                tx.execute("INSERT INTO kept VALUES (zeroblob(400))", [])
                    .map_db()?;
                Ok(())
            })
        })
    }

    #[test]
    fn a_full_disk_takes_rows_from_the_room_the_database_keeps() {
        let dir = std::env::temp_dir().join(format!("xpanel-db-room-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.db");
        let log = dir.join("control.db-wal");
        let db = Db::open_path(&path).unwrap();
        db.with_conn(|conn| conn.execute_batch("CREATE TABLE kept (b BLOB)").map_db())
            .unwrap();

        full(&db);
        let refused = write(&db, 100).unwrap_err();
        assert_eq!(refused.code, ErrorCode::LimitExceeded);
        assert!(refused.message.starts_with("The server's disk is full"));

        drop(db);
        let db = Db::open_path(&path).unwrap();
        db.keep_room().unwrap();
        let size = |file: &Path| std::fs::metadata(file).unwrap().len();
        let (data, held) = (size(&path), size(&log));
        assert!(data >= ROOM_BYTES && held >= ROOM_BYTES);
        full(&db);
        write(&db, 1000).unwrap();
        // Neither file took a new block, and a second call has nothing to top up.
        db.keep_room().unwrap();
        assert_eq!((size(&path), size(&log)), (data, held));

        // The log keeps its blocks when the last program closes the database.
        drop(db);
        assert_eq!(size(&log), held);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
