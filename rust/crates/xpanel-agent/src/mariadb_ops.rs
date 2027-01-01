//! MariaDB maintenance on an account's own databases: check, repair and charset change.

use std::time::Duration;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use xpanel_os::db::{quote_ident, quote_string};

use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::ports::AccountRecord;

const MAX_TABLES: usize = 1000;

/// Character sets and collations an account may choose, as the previous panel allowed.
const CHARSETS: &[(&str, &[&str])] = &[
    (
        "utf8mb4",
        &[
            "utf8mb4_unicode_ci",
            "utf8mb4_unicode_520_ci",
            "utf8mb4_general_ci",
        ],
    ),
    ("utf8mb3", &["utf8mb3_unicode_ci", "utf8mb3_general_ci"]),
    ("latin1", &["latin1_swedish_ci", "latin1_general_ci"]),
];

/// The account's live (not trashed) MariaDB database called `name`.
pub(crate) fn owned_database(
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    name: &str,
) -> Result<String> {
    databases
        .iter()
        .find(|d| {
            d.name == name
                && d.account_id == acc.account.id
                && d.trashed_at.is_none()
                && (d.engine.is_empty() || d.engine == "mariadb")
        })
        .map(|d| d.name.clone())
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "database not found"))
}

/// Whether this account may move database `from` to the name `to`. One of the two is its saved
/// database and the other is a new name of the account that no account's state records: `to`, or
/// `from` when a rename that could not be saved goes back. `databases` are those of every account.
pub fn check_rename(
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    from: &str,
    to: &str,
) -> Result<()> {
    // Capitals make no other name: MariaDB may keep both and the state cannot.
    let saved = |name: &str| databases.iter().any(|d| d.name.eq_ignore_ascii_case(name));
    let (record, new) = if saved(from) { (from, to) } else { (to, from) };
    owned_database(acc, databases, record)?;
    if !new.starts_with(&format!("{}_", acc.account.username)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the new name must start with the account name and _",
        ));
    }
    if saved(new) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {new} already exists"),
        ));
    }
    Ok(())
}

/// Moves a database of this account to another name, with its views, routines, triggers, events and
/// grants ([`crate::inplace_adopt::db::rename`]).
pub async fn rename_database(
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    from: &str,
    to: &str,
) -> Result<Value> {
    check_rename(acc, databases, from, to)?;
    let (old, new) = (from.to_owned(), to.to_owned());
    tokio::task::spawn_blocking(move || {
        crate::inplace_adopt::db::rename(&crate::inplace_adopt::SystemHost, &old, &new)
    })
    .await
    .map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the database rename stopped; ask for the same rename again",
        )
    })??;
    Ok(json!({ "from": from, "to": to }))
}

/// Reads `CHECK TABLE` / `REPAIR TABLE` output (Table, Op, Msg_type, Msg_text per row)
/// into one result per table of `db`, whose own name can hold a dot.
fn table_results(
    db: &str,
    output: &str,
    repair: bool,
) -> std::collections::BTreeMap<String, (&'static str, String)> {
    let mut out = std::collections::BTreeMap::<String, (&'static str, String)>::new();
    for line in output.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        let [table, _op, kind, text] = cols[..] else {
            continue;
        };
        let name = table
            .strip_prefix(db)
            .and_then(|t| t.strip_prefix('.'))
            .unwrap_or(table)
            .to_owned();
        let lower = text.to_ascii_lowercase();
        let verdict = if lower.contains("doesn't support") {
            "not-supported"
        } else if kind.eq_ignore_ascii_case("error") || lower.contains("corrupt") {
            if repair { "failed" } else { "corrupt" }
        } else if kind.eq_ignore_ascii_case("status") && lower == "ok" {
            if repair { "repaired" } else { "ok" }
        } else {
            continue;
        };
        let entry = out.entry(name).or_insert((verdict, String::new()));
        // A failure reported for any row of a table decides its result.
        if matches!(verdict, "corrupt" | "failed" | "not-supported") || entry.1.is_empty() {
            *entry = (verdict, text.to_owned());
        }
    }
    out
}

pub async fn maintenance(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    operation: &str,
) -> Result<Value> {
    let repair = match operation {
        "check" => false,
        "repair" => true,
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "operation must be check or repair",
            ));
        }
    };
    let db = owned_database(acc, databases, database)?;
    let listing = exec
        .run_mariadb(&format!(
            "SELECT TABLE_NAME, IFNULL(ENGINE, '') FROM information_schema.TABLES \
             WHERE TABLE_SCHEMA = {} AND TABLE_TYPE = 'BASE TABLE' ORDER BY TABLE_NAME LIMIT {};",
            quote_string(&db)?,
            MAX_TABLES + 1
        ))
        .await?;
    let tables: Vec<(String, String)> = listing
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(t, e)| (t.to_owned(), e.to_owned()))
        .collect();
    if tables.len() > MAX_TABLES {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!(
                "this database has more than {MAX_TABLES} tables; check it with a database client"
            ),
        ));
    }
    let mut results = std::collections::BTreeMap::new();
    if !tables.is_empty() {
        let mut targets = Vec::with_capacity(tables.len());
        for (t, _) in &tables {
            targets.push(format!("{}.{}", quote_ident(&db)?, quote_ident(t)?));
        }
        let verb = if repair { "REPAIR" } else { "CHECK" };
        let output = exec
            .run_mariadb(&format!("{verb} TABLE {};", targets.join(", ")))
            .await?;
        results = table_results(&db, &output, repair);
    }
    let rows: Vec<Value> = tables
        .iter()
        .map(|(name, engine)| {
            let (result, message) = results
                .get(name)
                .cloned()
                .unwrap_or(("failed", "no result was reported for this table".to_owned()));
            json!({
                "name": name,
                "engine": (!engine.is_empty()).then_some(engine),
                "result": result,
                "message": (!message.is_empty() && message != "OK").then_some(message),
            })
        })
        .collect();
    Ok(json!({
        "database": db,
        "action": operation,
        "observedAt": crate::ports::now_iso_millis_utc(),
        "tables": rows,
    }))
}

pub async fn set_charset(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    charset: &str,
    collation: &str,
) -> Result<Value> {
    let allowed = CHARSETS
        .iter()
        .any(|(cs, cols)| *cs == charset && cols.contains(&collation));
    if !allowed {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "choose a supported character set and a collation that belongs to it",
        ));
    }
    let db = owned_database(acc, databases, database)?;
    exec.run_mariadb(&format!(
        "ALTER DATABASE {} CHARACTER SET = {charset} COLLATE = {collation};",
        quote_ident(&db)?
    ))
    .await?;
    let now = charset_of(exec, &db).await?;
    let (cs, co) = now.trim().split_once('\t').ok_or_else(|| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the database was not found after the change",
        )
    })?;
    if cs != charset || co != collation {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("the server reports {cs}/{co} after the change"),
        ));
    }
    Ok(json!({ "database": db, "charset": cs, "collation": co }))
}

/// The default character set and collation of a database, tab-separated; empty when it is gone.
async fn charset_of(exec: &LinuxHostExecutor, db: &str) -> Result<String> {
    exec.run_mariadb(&format!(
        "SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA \
         WHERE SCHEMA_NAME = {};",
        quote_string(db)?
    ))
    .await
}

/// Leaves a database of the account with nothing in it, so that a dump loaded next is all it
/// holds. Its character set stays, and so do the grants, which name the database.
pub async fn empty(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
) -> Result<()> {
    let db = owned_database(acc, databases, database)?;
    let now = charset_of(exec, &db).await?;
    let (charset, collation) = now.trim().split_once('\t').unzip();
    let mut stmts = xpanel_os::db::drop_database(&db)?;
    stmts.extend(xpanel_os::db::create_database(&db, charset, collation)?);
    exec.run_mariadb(&stmts.join("\n")).await.map(drop)
}

/// Whether a database holds no table, view or routine; `false` when its server does not say.
pub async fn is_empty(exec: &LinuxHostExecutor, database: &str) -> bool {
    let Ok(schema) = quote_string(database) else {
        return false;
    };
    exec.run_mariadb(&format!(
        "SELECT (SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = {schema}) \
         + (SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {schema});"
    ))
    .await
    .is_ok_and(|n| n.trim() == "0")
}

pub(crate) const ADMIN_CNF: &str = "/etc/xpanel/mariadb-admin.cnf";
/// Dumps pass through the agent with no size cap, but must finish before the API (295 s) gives
/// up on the request.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(280);

/// The bound of one dump or load. A restore that came with a longer bound for its commands (an
/// import or a server transfer, which no request waits on) keeps it for its databases too.
fn transfer_timeout(exec: &LinuxHostExecutor) -> Duration {
    exec.timeout.max(TRANSFER_TIMEOUT)
}

pub(crate) fn client_bin(names: &[&'static str]) -> Result<&'static str> {
    names
        .iter()
        .copied()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the MariaDB client tools are not installed",
            )
        })
}

pub(crate) fn admin_args(bin: &str) -> Vec<String> {
    let mut v = vec![bin.to_owned()];
    if std::path::Path::new(ADMIN_CNF).exists() {
        v.push(format!("--defaults-extra-file={ADMIN_CNF}"));
    }
    v
}

/// The dump program with xPanel's administrator sign-in: root itself may have none.
pub(crate) fn dump_args() -> Result<Vec<String>> {
    client_bin(&["/usr/bin/mariadb-dump", "/usr/bin/mysqldump"]).map(admin_args)
}

/// Every schema and every user name MariaDB holds, whoever made them.
pub async fn names_held(exec: &LinuxHostExecutor) -> Result<(Vec<String>, Vec<String>)> {
    let rows = exec
        .run_mariadb(
            "SELECT 'D', SCHEMA_NAME FROM information_schema.SCHEMATA;\n\
             SELECT DISTINCT 'U', User FROM mysql.user;",
        )
        .await?;
    Ok(held_names(&rows))
}

/// Whether MariaDB's event scheduler runs, so that a scheduled event fires.
pub async fn event_scheduler_on(exec: &LinuxHostExecutor) -> Result<bool> {
    let out = exec.run_mariadb("SELECT @@GLOBAL.event_scheduler;").await?;
    Ok(out.trim().eq_ignore_ascii_case("ON"))
}

/// The character set and the SQL mode of a connection that names none.
pub async fn connection_defaults(exec: &LinuxHostExecutor) -> Result<(String, String)> {
    let out = exec
        .run_mariadb("SELECT @@GLOBAL.character_set_server, @@GLOBAL.sql_mode;")
        .await?;
    let (charset, mode) = out.trim_end_matches('\n').split_once('\t').ok_or_else(|| {
        crate::error::xpanel_err(
            xpanel_core::ErrorCode::ServiceUnavailable,
            "MariaDB did not say its defaults",
        )
    })?;
    Ok((charset.to_owned(), mode.to_owned()))
}

fn held_names(rows: &str) -> (Vec<String>, Vec<String>) {
    let of = |kind: &str| {
        rows.lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(k, _)| *k == kind)
            .map(|(_, name)| name.to_owned())
            .collect()
    };
    (of("D"), of("U"))
}

/// A dump path inside the account's home: relative, `.sql` or `.sql.gz`, no `..`.
pub(crate) fn dump_path(home: &str, rel: &str) -> Result<(String, bool)> {
    let bad = rel.is_empty()
        || rel.len() > 1024
        || rel.starts_with('/')
        || rel.chars().any(char::is_control)
        || rel
            .split('/')
            .any(|seg| seg == ".." || seg == "." || seg.is_empty());
    let gz = rel.ends_with(".sql.gz");
    if bad || !(gz || rel.ends_with(".sql")) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "give a .sql or .sql.gz file path relative to the home directory",
        ));
    }
    Ok((format!("{}/{rel}", home.trim_end_matches('/')), gz))
}

/// Loads a dump from the account's home into one of its databases. The file is read as the
/// account (so only its own files can be used) and loaded by the database's definer user, which
/// reaches this one database only, so statements aimed at other databases fail. A file that opens
/// a database by another name is refused there: it may hold several, one over the other.
pub async fn import_dump(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    rel_path: &str,
) -> Result<Value> {
    let (abs, gz) = dump_path(&acc.account.home, rel_path)?;
    let reader: Vec<String> = if gz {
        vec!["/usr/bin/gzip".into(), "-dc".into(), "--".into(), abs]
    } else {
        vec!["/usr/bin/cat".into(), "--".into(), abs]
    };
    let db = load_into_database(
        exec,
        acc,
        databases,
        database,
        database,
        &reader,
        Some(&acc.account.username),
    )
    .await?;
    Ok(json!({ "database": db, "importedFrom": rel_path }))
}

/// The client argv of [`OwnLogin`]. The client runs as root: a dump must not run shell, file
/// or pager commands (`\!`, `source`, `tee`) or send local files (`LOAD DATA LOCAL INFILE`), and
/// `--sandbox`, where the client has it, refuses every client command that reaches the system.
fn own_argv(client: &str, cnf: &str, db: &str, sandbox: bool, more: &[&str]) -> Vec<String> {
    let mut argv = vec![
        client.to_owned(),
        format!("--defaults-extra-file={cnf}"),
        "--default-character-set=utf8mb4".to_owned(),
        "--binary-mode".to_owned(),
        "--local-infile=0".to_owned(),
    ];
    if sandbox {
        argv.push("--sandbox".to_owned());
    }
    argv.push(format!("--database={db}"));
    argv.extend(more.iter().map(|option| (*option).to_owned()));
    argv
}

/// sed commands that every dump passes on its way to the client. Rows of data pass unread.
const DATA_ROWS: &str = "/^(INSERT|REPLACE) /b\n/^\\(/b\n";

/// A dump names the user each view, routine, trigger and event runs as. That user is the
/// source server's; naming another user needs a server-wide privilege the load never has.
/// Without the clause the object belongs to the user that loads it.
const DROP_DEFINERS: &str = "s/[[:space:]]DEFINER[[:space:]]*=[[:space:]]*(`[^`]*`|'[^']*'|[A-Za-z0-9_.%$-]+)@(`[^`]*`|'[^']*'|[A-Za-z0-9_.%$-]+)//g\n";

/// Around an object made under another character set than the database has now, a dump switches the
/// database to it and back by the name it had there. Without a name it is the one being loaded.
const ALTER_HERE: &str =
    "s/^ALTER DATABASE `([^`]|``)+` CHARACTER SET /ALTER DATABASE CHARACTER SET /\n";

/// Leaves out the statements that make and open the database under `source`, its name where the
/// dump was written: here it is made and open as `db`. Any other name stays, and is refused.
fn drop_old_name(source: &str, db: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    if source == db || !source.bytes().all(plain) {
        return String::new();
    }
    let name = source.replace('.', "[.]");
    format!(
        "/^(USE `{name}`|CREATE DATABASE [^`]*`{name}`( [^`]*)?|\\/\\*![0-9]+ DROP DATABASE IF EXISTS `{name}`\\*\\/);$/d\n"
    )
}

/// MariaDB 11.5 made `uca1400` collations the default; an older server has none of them.
const MAP_UCA1400: &str = "s/\\b(utf8mb3|utf8)_uca1400_[a-z0-9_]+/utf8_unicode_520_ci/g\n\
s/\\b(utf8mb4|ucs2|utf16|utf32)_uca1400_[a-z0-9_]*_cs\\b/\\1_bin/g\n\
s/\\b(utf8mb4|ucs2|utf16|utf32)_uca1400_[a-z0-9_]+/\\1_unicode_520_ci/g\n";

/// MySQL 8's default collations, which MariaDB does not list.
const MAP_0900: &str = "s/\\butf8mb4_([a-z0-9]+_)*0900_(as_cs|bin)\\b/utf8mb4_bin/g\n\
s/\\butf8mb4_([a-z0-9]+_)*0900_[a-z0-9_]+/utf8mb4_unicode_520_ci/g\n";

/// Empties a table that the dump itself made again, once it is locked for its rows: a program of the
/// site may write between the two, and a row of its own with the key of a dumped one stops the load.
const EMPTY_LOCKED: &str = "/^DROP TABLE IF EXISTS `/h\n/^LOCK TABLES `/{\nG\n\
s/^(LOCK TABLES (`.+`) WRITE;)\\nDROP TABLE IF EXISTS \\2;$/\\1\\nDELETE FROM \\2;/\ns/\\nDROP TABLE .*$//\ns/\\n$//\nx\ns/.*//\nx\n}\n";

/// `reader` with the statements it writes edited by the sed commands `edits`.
fn edited(reader: &[String], edits: &str) -> Vec<String> {
    let mut argv: Vec<String> = [
        "/usr/bin/bash",
        "-o",
        "pipefail",
        "-c",
        r#"edits=$1; shift; "$@" | LC_ALL=C exec /usr/bin/sed -E -e "$edits""#,
        "bash",
        &format!("{DATA_ROWS}{EMPTY_LOCKED}{edits}"),
    ]
    .map(str::to_owned)
    .to_vec();
    argv.extend_from_slice(reader);
    argv
}

/// The sed commands for a dump of another server: no definers, no name of another database, and
/// no collation this server lacks.
async fn foreign_dump_edits(exec: &LinuxHostExecutor) -> Result<String> {
    let known = exec
        .run_mariadb(
            "SELECT COLLATION_NAME FROM information_schema.COLLATIONS \
             WHERE COLLATION_NAME IN ('utf8mb4_uca1400_ai_ci', 'utf8mb4_0900_ai_ci');",
        )
        .await?;
    let mut edits = [DROP_DEFINERS, ALTER_HERE].concat();
    if !known.contains("uca1400") {
        edits.push_str(MAP_UCA1400);
    }
    if !known.contains("0900") {
        edits.push_str(MAP_0900);
    }
    Ok(edits)
}

/// One load into a database at a time: the user or role it signs in as has one password.
pub(crate) struct Loading(String);

static LOADING: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

impl Loading {
    pub(crate) fn claim(db: &str) -> Result<Self> {
        let mut busy = LOADING.lock().unwrap_or_else(|e| e.into_inner());
        if !busy.insert(db.to_owned()) {
            return Err(xpanel_err(
                ErrorCode::Conflict,
                format!("another dump is being loaded into {db}"),
            ));
        }
        Ok(Self(db.to_owned()))
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        LOADING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// A sign-in that reaches one database of an account and nothing else: the database's definer
/// user, with a password for this time. What an account keeps in its database may be code of its
/// own, so everything that reads or writes in there does it through this, never as the
/// administrator. The user stays, locked, while a view, routine, trigger or event of the database
/// runs as it; a database without any loses it again.
pub(crate) struct OwnLogin<'a> {
    exec: &'a LinuxHostExecutor,
    db: String,
    target: String,
    cnf: String,
    _loading: Loading,
}

impl<'a> OwnLogin<'a> {
    /// `db` is the name of a database the panel holds for an account.
    pub(crate) async fn open(exec: &'a LinuxHostExecutor, db: &str) -> Result<Self> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        let loading = Loading::claim(db)?;
        let definer = xpanel_os::db::definer_user(db);
        let password = uuid::Uuid::new_v4().simple().to_string();
        let login = Self {
            exec,
            db: db.to_owned(),
            target: format!("{}@'localhost'", quote_string(&definer)?),
            cnf: format!("/run/xpanel-database-{}.cnf", uuid::Uuid::new_v4().simple()),
            _loading: loading,
        };
        let target = &login.target;
        exec.run_mariadb(&format!(
            "CREATE USER IF NOT EXISTS {target};\n\
             ALTER USER {target} IDENTIFIED BY {} ACCOUNT UNLOCK;\n\
             GRANT ALL PRIVILEGES ON {}.* TO {target};",
            quote_string(&password)?,
            quote_ident(&xpanel_os::validate::db_grant_pattern(db)?)?
        ))
        .await?;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&login.cnf)
            .and_then(|mut f| {
                f.write_all(format!("[client]\nuser={definer}\npassword={password}\n").as_bytes())
            });
        if let Err(e) = written {
            login.close().await?;
            return Err(xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()));
        }
        Ok(login)
    }

    /// The client signed in to the database, with `more` options.
    async fn client(&self, more: &[&str]) -> Result<Vec<String>> {
        let client = client_bin(&["/usr/bin/mariadb", "/usr/bin/mysql"])?;
        let help = [client.to_owned(), "--help".to_owned()];
        let help = self.exec.run_command(&help).await?;
        let sandbox = help.stdout.contains("--sandbox");
        Ok(own_argv(client, &self.cnf, &self.db, sandbox, more))
    }

    /// Runs statements and returns what they print, without the names of the columns.
    pub(crate) async fn run(&self, sql: &str) -> Result<String> {
        let argv = self.client(&PLAIN).await?;
        let done = self
            .exec
            .run_command_input(&argv, None, Some(sql.as_bytes()))
            .await?;
        self.answered(done).map(|done| done.stdout)
    }

    /// Reads one statement row by row, however much it answers; a row has at most `longest` bytes.
    pub(crate) async fn rows(
        &self,
        sql: &str,
        longest: usize,
        row: &mut (dyn FnMut(&str) + Send),
    ) -> Result<()> {
        let mut argv = self.client(&PLAIN).await?;
        argv.extend(["--quick".to_owned(), format!("--execute={sql}")]);
        let mut patient = self.exec.clone();
        patient.timeout = Duration::from_secs(150);
        patient.max_output_bytes = longest;
        let done = patient.run_command_lines_as(&argv, None, row).await?;
        self.answered(done).map(drop)
    }

    fn answered(&self, done: CommandResult) -> Result<CommandResult> {
        if done.ok {
            return Ok(done);
        }
        let code = if done.stderr.contains("ERROR 1146 ") {
            ErrorCode::NotFound
        } else {
            ErrorCode::PreconditionFailed
        };
        Err(load_error(&self.db, xpanel_err(code, done.stderr.trim())))
    }

    /// Ends the sign-in.
    pub(crate) async fn close(self) -> Result<()> {
        let _ = std::fs::remove_file(&self.cnf);
        retire_definer(self.exec, &self.db, &self.target).await
    }
}

impl Drop for OwnLogin<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.cnf);
    }
}

const PLAIN: [&str; 4] = [
    "--batch",
    "--raw",
    "--skip-column-names",
    "--init-command=SET SESSION sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION'",
];

/// Loads SQL from `reader` (run as `reader_user`, or root) into one of the account's databases.
/// The load runs with [`OwnLogin`], so statements aimed at other databases fail. `source` is the
/// name the database had where the dump was written.
pub async fn load_into_database(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    source: &str,
    database: &str,
    reader: &[String],
    reader_user: Option<&str>,
) -> Result<String> {
    let db = owned_database(acc, databases, database)?;
    let edits = drop_old_name(source, &db) + &foreign_dump_edits(exec).await?;
    let own = OwnLogin::open(exec, &db).await?;
    let result = async {
        let load = own.client(&[]).await?;
        exec.run_pipeline(
            &edited(reader, &edits),
            reader_user,
            &load,
            None,
            transfer_timeout(exec),
        )
        .await
    }
    .await;
    let closed = own.close().await;
    result.map_err(|e| load_error(&db, e))?;
    closed?;
    Ok(db)
}

/// Prints the first warnings about values that did not fit their column.
const CUT_VALUES: &str = r"/^Warning \(Code (1265|1406)\): / && seen++ < 20";

/// Copies one database of the account over another, its rows passing through `through`, a command
/// that runs its program as the account. Both are read and written at once, with no file between.
/// Answers what the server said about values that no longer fit their column.
pub(crate) async fn copy_database(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    (from, to): (&str, &str),
    through: &[String],
) -> Result<Vec<String>> {
    let from = owned_database(acc, databases, from)?;
    let to = owned_database(acc, databases, to)?;
    empty(exec, acc, databases, &to).await?;
    let dump = crate::backup_restore::mariadb_dump_argv(dump_args()?, &from, None);
    let mut reader: Vec<String> = [
        "/usr/bin/bash",
        "-o",
        "pipefail",
        "-c",
        r#"dump=("${@:2:$1}"); shift "$(($1 + 1))"; "${dump[@]}" | "$@""#,
        "bash",
        &dump.len().to_string(),
    ]
    .map(str::to_owned)
    .to_vec();
    reader.extend(dump);
    reader.extend_from_slice(through);
    let edits = foreign_dump_edits(exec).await?;
    let own = OwnLogin::open(exec, &to).await?;
    let result = async {
        exec.pipeline(
            &edited(&reader, &edits),
            None,
            &[0],
            &own.client(&["--show-warnings"]).await?,
            None,
            Some(&["/usr/bin/awk".to_owned(), CUT_VALUES.to_owned()]),
            transfer_timeout(exec),
        )
        .await
    }
    .await;
    let closed = own.close().await;
    let (said, _) = result.map_err(|e| load_error(&to, e))?;
    closed?;
    Ok(said.lines().map(|l| format!("{to}: {l}")).collect())
}

/// Names the database, and leaves out the whole statement the client repeats before its error.
fn load_error(db: &str, mut e: xpanel_core::XpanelError) -> xpanel_core::XpanelError {
    let said = e
        .message
        .find("\nERROR ")
        .map_or(e.message.as_str(), |i| &e.message[i + 1..]);
    e.message = format!("{db}: {}", said.replace(char::is_control, " "));
    e
}

/// Ends the definer's sign-in. It stays, locked, only while something in `db` runs as it.
async fn retire_definer(exec: &LinuxHostExecutor, db: &str, target: &str) -> Result<()> {
    let (schema, who) = (
        quote_string(db)?,
        quote_string(&format!("{}@localhost", xpanel_os::db::definer_user(db)))?,
    );
    let owned = exec
        .run_mariadb(&format!(
            "SELECT (SELECT COUNT(*) FROM information_schema.VIEWS WHERE TABLE_SCHEMA = {schema} AND DEFINER = {who}) \
             + (SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {schema} AND DEFINER = {who}) \
             + (SELECT COUNT(*) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {schema} AND DEFINER = {who}) \
             + (SELECT COUNT(*) FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {schema} AND DEFINER = {who});"
        ))
        .await;
    let last = if owned.as_ref().is_ok_and(|n| n.trim() == "0") {
        format!("DROP USER IF EXISTS {target};")
    } else {
        format!(
            "ALTER USER {target} IDENTIFIED BY {} ACCOUNT LOCK;",
            quote_string(&uuid::Uuid::new_v4().simple().to_string())?
        )
    };
    exec.run_mariadb(&last).await?;
    owned.map(drop)
}

#[cfg(test)]
mod tests {
    use super::{ErrorCode, table_results};

    #[test]
    fn a_failed_load_names_the_database_and_the_error_alone() {
        let said = "loading failed: --------------\nCREATE TABLE `goods` (\n  KEY ((lower(`name`)))\n)\n--------------\n\nERROR 1064 (42000) at line 38: You have an error near '(lower(`name`))'\n at line 2";
        let e = super::load_error(
            "bob_shop",
            super::xpanel_err(ErrorCode::PreconditionFailed, said),
        );
        assert_eq!(
            e.message,
            "bob_shop: ERROR 1064 (42000) at line 38: You have an error near '(lower(`name`))'  at line 2"
        );
        let other = super::xpanel_err(ErrorCode::PreconditionFailed, "reading failed: no file");
        assert_eq!(
            super::load_error("bob_shop", other).message,
            "bob_shop: reading failed: no file"
        );
    }

    #[test]
    fn a_rename_moves_an_account_s_own_database_to_a_name_no_state_holds() {
        let acc = crate::account_software::tests::account();
        let db = |account: &str, name: &str, engine: &str| crate::ports::DatabaseRecord {
            id: name.to_owned(),
            account_id: account.to_owned(),
            name: name.to_owned(),
            engine: engine.to_owned(),
            trashed_at: None,
            snapshot_schedule: None,
        };
        // A kept name of an import has no prefix.
        let saved = [
            db("acc-1", "psrc1_shop", "mariadb"),
            db("acc-1", "alice_pg", "postgresql"),
            db("acc-2", "alice_Shop", ""),
            db("acc-2", "bob_shop", ""),
        ];
        let check = |from: &str, to: &str| super::check_rename(&acc, &saved, from, to);
        check("psrc1_shop", "alice_new").unwrap();
        // The rename was not saved: the database goes back to the name of its record.
        check("alice_new", "psrc1_shop").unwrap();
        for (from, to, code) in [
            // Capitals make no other name, whoever holds it.
            ("psrc1_shop", "PSRC1_shop", ErrorCode::Validation),
            ("psrc1_shop", "alice_shop", ErrorCode::Conflict),
            ("psrc1_shop", "alice_pg", ErrorCode::Conflict),
            ("psrc1_shop", "bob_new", ErrorCode::Validation),
            ("psrc1_shop", "mysql", ErrorCode::Validation),
            ("bob_shop", "alice_new", ErrorCode::NotFound),
            ("alice_new", "bob_shop", ErrorCode::NotFound),
            ("alice_pg", "alice_new", ErrorCode::NotFound),
            ("alice_gone", "alice_new", ErrorCode::NotFound),
        ] {
            assert_eq!(check(from, to).unwrap_err().code, code, "{from} {to}");
        }
    }

    #[test]
    fn the_names_mariadb_holds_are_read_by_kind() {
        let (databases, users) =
            super::held_names("D\tmysql\nD\tpsrc1_shop\nU\troot\nU\tmariadb.sys\nU\tshop user\n");
        assert_eq!(databases, ["mysql", "psrc1_shop"]);
        assert_eq!(users, ["root", "mariadb.sys", "shop user"]);
    }

    #[test]
    fn a_database_load_keeps_the_longer_bound_of_a_restore_from_another_server() {
        use crate::executor::{ACCOUNT_DATA_TIMEOUT, LinuxHostExecutor};
        // A request the management proxy waits on ends before the proxy gives up.
        assert_eq!(
            super::transfer_timeout(&LinuxHostExecutor::default()),
            super::TRANSFER_TIMEOUT
        );
        // An import or a server transfer loads databases of any size.
        assert_eq!(
            super::transfer_timeout(&LinuxHostExecutor::default().for_account_data()),
            ACCOUNT_DATA_TIMEOUT
        );
        assert!(ACCOUNT_DATA_TIMEOUT > super::TRANSFER_TIMEOUT);
    }

    #[test]
    fn a_table_the_dump_makes_again_is_empty_when_its_rows_go_in() {
        let loaded = |dump: &str| {
            let reader = ["/usr/bin/printf", "%s", dump].map(str::to_owned);
            let argv = super::edited(&reader, super::DROP_DEFINERS);
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        let made = "DROP TABLE IF EXISTS `a``b`;\nCREATE TABLE `a``b` (`n` int);\n\nLOCK TABLES `a``b` WRITE;\n";
        let rows = "INSERT INTO `a``b` VALUES (1);\nUNLOCK TABLES;\n";
        assert_eq!(
            loaded(&format!("{made}{rows}")),
            format!("{made}DELETE FROM `a``b`;\n{rows}")
        );
        let more = format!("{made}{rows}LOCK TABLES `a``b` WRITE;\n{rows}");
        assert_eq!(loaded(&more).matches("DELETE FROM").count(), 1);
        // A dump of rows alone adds to what the table holds.
        for kept in [
            "LOCK TABLES `t` WRITE;\nINSERT INTO `t` VALUES (1);\n",
            "DROP TABLE IF EXISTS `s`;\nCREATE TABLE `s` (`n` int);\nLOCK TABLES `t` WRITE;\n",
            "DROP TABLE IF EXISTS `t`;\nLOCK TABLES `t` WRITE, `s` WRITE;\n",
        ] {
            assert_eq!(loaded(kept), kept);
        }
    }

    #[test]
    fn a_dump_loads_under_another_name_than_its_database_had() {
        let loaded = |dump: &str, source: &str| {
            let reader = ["/usr/bin/printf", "%s", dump].map(str::to_owned);
            let edits = super::drop_old_name(source, "bob_stock") + super::ALTER_HERE;
            let argv = super::edited(&reader, &edits);
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };
        // mysqldump opens a listed database again before its views.
        let listed = "\
-- Current Database: `Stock.v2`
/*!40000 DROP DATABASE IF EXISTS `Stock.v2`*/;
CREATE DATABASE /*!32312 IF NOT EXISTS*/ `Stock.v2` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;
USE `Stock.v2`;
INSERT INTO `t` VALUES
(1,'USE `Stock.v2`;');
ALTER DATABASE `Stock.v2` CHARACTER SET latin1 COLLATE latin1_swedish_ci ;
USE `Stock.v2`;
";
        let here = "\
-- Current Database: `Stock.v2`
INSERT INTO `t` VALUES
(1,'USE `Stock.v2`;');
ALTER DATABASE CHARACTER SET latin1 COLLATE latin1_swedish_ci ;
";
        assert_eq!(loaded(listed, "Stock.v2"), here);
        // Another database in the same dump is still named, and the server refuses it.
        let two = "CREATE DATABASE `Stockxv2`;\nUSE `Stockxv2`;\n";
        assert_eq!(loaded(two, "Stock.v2"), two);
        assert_eq!(loaded(two, "Stockxv2"), "");
        assert_eq!(super::drop_old_name("bob_stock", "bob_stock"), "");
        assert_eq!(super::drop_old_name("a`/d", "bob_stock"), "");
    }

    #[test]
    fn a_dump_of_another_server_loses_its_definers_and_unknown_collations_but_no_data() {
        let dump = "\
CREATE TABLE t (n INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci;
CREATE TABLE u (n VARCHAR(9) COLLATE utf8mb4_0900_as_cs, m VARCHAR(9) COLLATE utf8mb4_de_pb_0900_ai_ci) DEFAULT CHARSET=utf8mb3 COLLATE=utf8mb3_uca1400_ai_ci;
INSERT INTO t VALUES ('DEFINER=`root`@`localhost` utf8mb4_uca1400_ai_ci');
INSERT INTO `t` VALUES
('DEFINER=`root`@`localhost` utf8mb4_0900_ai_ci');
/*!50001 SET collation_connection      = utf8mb4_uca1400_as_cs */;
/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */
/*!50003 CREATE*/ /*!50017 DEFINER=`shop_user`@`%`*/ /*!50003 TRIGGER tr AFTER INSERT ON t FOR EACH ROW SET @n = 1 */;;
CREATE DEFINER=root@localhost PROCEDURE p() SELECT 1 ;;
CREATE DEFINER = 'old'@'10.0.0.%' FUNCTION f() RETURNS INT RETURN 1 ;;
";
        let wanted = "\
CREATE TABLE t (n INT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_520_ci;
CREATE TABLE u (n VARCHAR(9) COLLATE utf8mb4_bin, m VARCHAR(9) COLLATE utf8mb4_unicode_520_ci) DEFAULT CHARSET=utf8mb3 COLLATE=utf8_unicode_520_ci;
INSERT INTO t VALUES ('DEFINER=`root`@`localhost` utf8mb4_uca1400_ai_ci');
INSERT INTO `t` VALUES
('DEFINER=`root`@`localhost` utf8mb4_0900_ai_ci');
/*!50001 SET collation_connection      = utf8mb4_bin */;
/*!50013 SQL SECURITY DEFINER */
/*!50003 CREATE*/ /*!50017*/ /*!50003 TRIGGER tr AFTER INSERT ON t FOR EACH ROW SET @n = 1 */;;
CREATE PROCEDURE p() SELECT 1 ;;
CREATE FUNCTION f() RETURNS INT RETURN 1 ;;
";
        let run = |reader: &[&str], edits: &str| {
            let reader: Vec<String> = reader.iter().map(|s| (*s).to_owned()).collect();
            let argv = super::edited(&reader, edits);
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap()
        };
        let edits = [super::DROP_DEFINERS, super::MAP_UCA1400, super::MAP_0900].concat();
        let out = run(&["/usr/bin/printf", "%s", dump], &edits);
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), wanted);
        // A server that has the collations keeps them.
        let out = run(&["/usr/bin/printf", "%s", dump], super::DROP_DEFINERS);
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("COLLATE=utf8mb4_uca1400_ai_ci;")
        );
        // A reader that fails fails the load.
        assert!(!run(&["/usr/bin/false"], &edits).status.success());

        assert_eq!(
            xpanel_os::db::drop_database("alice_db").unwrap(),
            [
                "DROP DATABASE IF EXISTS `alice_db`;",
                "DROP USER IF EXISTS 'alice_db.definer'@'localhost';"
            ]
        );
        let _first = super::Loading::claim("alice_db").unwrap();
        assert!(super::Loading::claim("alice_db").is_err());
        drop(_first);
        assert!(super::Loading::claim("alice_db").is_ok());
    }

    #[test]
    fn a_dump_loads_sandboxed_without_local_files_or_shell_commands() {
        let argv = super::own_argv("/usr/bin/mariadb", "/run/x.cnf", "alice_db", true, &[]);
        assert_eq!(
            argv,
            [
                "/usr/bin/mariadb",
                "--defaults-extra-file=/run/x.cnf",
                "--default-character-set=utf8mb4",
                "--binary-mode",
                "--local-infile=0",
                "--sandbox",
                "--database=alice_db",
            ]
        );
        let plain = super::own_argv(
            "/usr/bin/mysql",
            "/run/x.cnf",
            "alice_db",
            false,
            &["--batch"],
        );
        assert!(!plain.contains(&"--sandbox".to_owned()));
        assert_eq!(plain.last().unwrap(), "--batch");
        assert!(plain.contains(&"--binary-mode".to_owned()));
        assert!(plain.contains(&"--local-infile=0".to_owned()));
    }

    #[test]
    fn dump_paths_stay_inside_the_home() {
        use super::dump_path;
        assert_eq!(
            dump_path("/home/a", "backups/x.sql.gz").unwrap(),
            ("/home/a/backups/x.sql.gz".into(), true)
        );
        for bad in [
            "/etc/shadow.sql",
            "../b/x.sql",
            "a/../../x.sql",
            "x.txt",
            "a//x.sql",
            "",
        ] {
            assert!(dump_path("/home/a", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn check_and_repair_output_become_per_table_results() {
        let check = "app.t1\tcheck\tstatus\tOK\n\
                     app.t2\tcheck\twarning\tTable is marked as crashed\n\
                     app.t2\tcheck\terror\tCorrupt\n";
        let r = table_results("app", check, false);
        assert_eq!(r["t1"].0, "ok");
        assert_eq!(r["t2"], ("corrupt", "Corrupt".to_owned()));
        let repair = "app.t1\trepair\tnote\tThe storage engine for the table doesn't support repair\n\
                      app.t3\trepair\tstatus\tOK\n";
        let r = table_results("app", repair, true);
        assert_eq!(r["t1"].0, "not-supported");
        assert_eq!(r["t3"].0, "repaired");
        let dotted = "Stock-Cap.v2.t1\tcheck\tstatus\tOK\n";
        assert_eq!(table_results("Stock-Cap.v2", dotted, false)["t1"].0, "ok");
    }
}
