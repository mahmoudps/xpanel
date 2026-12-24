//! MariaDB maintenance on an account's own databases: check, repair and charset change.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use xpanel_os::db::{quote_ident, quote_string};

use crate::executor::LinuxHostExecutor;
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

/// The statements that remove what a rename left behind. `database` is the side this account's
/// state holds: the new name once the rename is saved, the old one when it was not. `leftover`
/// is the other copy, and it goes only when no account's state holds it. `databases` are those
/// of every account.
pub fn rename_leftover(
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    leftover: &str,
) -> Result<Vec<String>> {
    owned_database(acc, databases, database)?;
    if databases
        .iter()
        .any(|d| d.name.eq_ignore_ascii_case(leftover))
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("{leftover} is a saved database; it was not removed"),
        ));
    }
    xpanel_os::db::drop_database(leftover)
}

/// Reads `CHECK TABLE` / `REPAIR TABLE` output (Table, Op, Msg_type, Msg_text per row)
/// into one result per table.
fn table_results(
    output: &str,
    repair: bool,
) -> std::collections::BTreeMap<String, (&'static str, String)> {
    let mut out = std::collections::BTreeMap::<String, (&'static str, String)>::new();
    for line in output.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        let [table, _op, kind, text] = cols[..] else {
            continue;
        };
        let name = table.split_once('.').map_or(table, |(_, t)| t).to_owned();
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
        results = table_results(&output, repair);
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
    let now = exec
        .run_mariadb(&format!(
            "SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA \
             WHERE SCHEMA_NAME = {};",
            quote_string(&db)?
        ))
        .await?;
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

pub(crate) const ADMIN_CNF: &str = "/etc/xpanel/mariadb-admin.cnf";
/// Dumps and imports pass through the agent with no size cap, but must finish before the
/// management proxy (300 s) gives up on the request.
const TRANSFER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(280);

/// The bound of one dump or load. A restore that came with a longer bound for its commands (an
/// import or a server transfer, which no request waits on) keeps it for its databases too.
fn transfer_timeout(exec: &LinuxHostExecutor) -> std::time::Duration {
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

async fn schema_exists(exec: &LinuxHostExecutor, name: &str) -> Result<bool> {
    let out = exec
        .run_mariadb(&format!(
            "SELECT COUNT(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {};",
            quote_string(name)?
        ))
        .await?;
    Ok(out.trim() != "0")
}

/// Copies database `from` into a new database `to` with its routines, triggers and events.
/// The caller moves the desired state and then drops `from`.
pub async fn copy_database(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    from: &str,
    to: &str,
) -> Result<Value> {
    let src = owned_database(acc, databases, from)?;
    if !to.starts_with(&format!("{}_", acc.account.username)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the new name must start with the account name and _",
        ));
    }
    xpanel_os::validate::db_grant_pattern(to)?;
    // Capitals make no other name: a copy beside a saved name that differs only in them could
    // never be dropped again (`rename_leftover`).
    if databases.iter().any(|d| d.name.eq_ignore_ascii_case(to)) || schema_exists(exec, to).await? {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            format!("database {to} already exists"),
        ));
    }
    let cs = exec
        .run_mariadb(&format!(
            "SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA \
             WHERE SCHEMA_NAME = {};",
            quote_string(&src)?
        ))
        .await?;
    let (charset, collation) = cs.trim().split_once('\t').ok_or_else(|| {
        xpanel_err(
            ErrorCode::NotFound,
            "the database does not exist on the server",
        )
    })?;
    let valid_word =
        |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_word(charset) || !valid_word(collation) {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "unexpected character set reported",
        ));
    }
    exec.run_mariadb(&format!(
        "CREATE DATABASE {} CHARACTER SET {charset} COLLATE {collation};",
        quote_ident(to)?
    ))
    .await?;
    let mut dump = admin_args(client_bin(&[
        "/usr/bin/mariadb-dump",
        "/usr/bin/mysqldump",
    ])?);
    dump.extend(
        [
            "--single-transaction",
            "--routines",
            "--triggers",
            "--events",
            "--hex-blob",
            "--",
            &src,
        ]
        .map(str::to_owned),
    );
    let mut load = admin_args(client_bin(&["/usr/bin/mariadb", "/usr/bin/mysql"])?);
    load.push(format!("--database={to}"));
    // What ran as the old database's definer runs as the copy's own.
    let (old, new) = (
        xpanel_os::db::definer_user(&src),
        xpanel_os::db::definer_user(to),
    );
    let held = exec
        .run_mariadb(&format!(
            "SELECT COUNT(*) FROM mysql.user WHERE User = {} AND Host = 'localhost';",
            quote_string(&old)?
        ))
        .await?;
    if held.trim() != "0" {
        let target = format!("{}@'localhost'", quote_string(&new)?);
        exec.run_mariadb(&format!(
            "CREATE USER IF NOT EXISTS {target} IDENTIFIED BY {} ACCOUNT LOCK;\n\
             GRANT ALL PRIVILEGES ON {}.* TO {target};",
            quote_string(&uuid::Uuid::new_v4().simple().to_string())?,
            quote_ident(&xpanel_os::validate::db_grant_pattern(to)?)?
        ))
        .await?;
        dump = edited(
            &dump,
            &format!(
                "s/`{}`@`localhost`/`{new}`@`localhost`/g\n",
                old.replace('.', "\\.")
            ),
        );
    }
    if let Err(e) = exec
        .run_pipeline(&dump, None, &load, None, transfer_timeout(exec))
        .await
    {
        // Leave nothing half-copied behind.
        let _ = exec
            .run_mariadb(&xpanel_os::db::drop_database(to)?.join("\n"))
            .await;
        return Err(e);
    }
    Ok(json!({ "from": src, "to": to }))
}

/// A dump path inside the account's home: relative, `.sql` or `.sql.gz`, no `..`.
fn dump_path(home: &str, rel: &str) -> Result<(String, bool)> {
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
/// reaches this one database only, so statements aimed at other databases fail.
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
        &reader,
        Some(&acc.account.username),
    )
    .await?;
    Ok(json!({ "database": db, "importedFrom": rel_path }))
}

/// The client argv that loads a dump. The client runs as root: a dump must not run shell, file
/// or pager commands (`\!`, `source`, `tee`) or send local files (`LOAD DATA LOCAL INFILE`), and
/// `--sandbox`, where the client has it, refuses every client command that reaches the system.
pub fn load_argv(client: &str, cnf: &str, db: &str, sandbox: bool) -> Vec<String> {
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
    argv
}

/// sed commands that every dump passes on its way to the client. Rows of data pass unread.
const DATA_ROWS: &str = "/^(INSERT|REPLACE) /b\n/^\\(/b\n";

/// A dump names the user each view, routine, trigger and event runs as. That user is the
/// source server's; naming another user needs a server-wide privilege the load never has.
/// Without the clause the object belongs to the user that loads it.
const DROP_DEFINERS: &str = "s/[[:space:]]DEFINER[[:space:]]*=[[:space:]]*(`[^`]*`|'[^']*'|[A-Za-z0-9_.%$-]+)@(`[^`]*`|'[^']*'|[A-Za-z0-9_.%$-]+)//g\n";

/// MariaDB 11.5 made `uca1400` collations the default; an older server has none of them.
const MAP_UCA1400: &str = "s/\\b(utf8mb3|utf8)_uca1400_[a-z0-9_]+/utf8_unicode_520_ci/g\n\
s/\\b(utf8mb4|ucs2|utf16|utf32)_uca1400_[a-z0-9_]*_cs\\b/\\1_bin/g\n\
s/\\b(utf8mb4|ucs2|utf16|utf32)_uca1400_[a-z0-9_]+/\\1_unicode_520_ci/g\n";

/// MySQL 8's default collations, which MariaDB does not list.
const MAP_0900: &str = "s/\\butf8mb4_([a-z0-9]+_)*0900_(as_cs|bin)\\b/utf8mb4_bin/g\n\
s/\\butf8mb4_([a-z0-9]+_)*0900_[a-z0-9_]+/utf8mb4_unicode_520_ci/g\n";

/// `reader` with the statements it writes edited by the sed commands `edits`.
fn edited(reader: &[String], edits: &str) -> Vec<String> {
    let mut argv: Vec<String> = [
        "/usr/bin/bash",
        "-o",
        "pipefail",
        "-c",
        r#"edits=$1; shift; "$@" | LC_ALL=C exec /usr/bin/sed -E -e "$edits""#,
        "bash",
        &format!("{DATA_ROWS}{edits}"),
    ]
    .map(str::to_owned)
    .to_vec();
    argv.extend_from_slice(reader);
    argv
}

/// The sed commands for a dump of another server: no definers, and no collation this server
/// lacks.
async fn foreign_dump_edits(exec: &LinuxHostExecutor) -> Result<String> {
    let known = exec
        .run_mariadb(
            "SELECT COLLATION_NAME FROM information_schema.COLLATIONS \
             WHERE COLLATION_NAME IN ('utf8mb4_uca1400_ai_ci', 'utf8mb4_0900_ai_ci');",
        )
        .await?;
    let mut edits = DROP_DEFINERS.to_owned();
    if !known.contains("uca1400") {
        edits.push_str(MAP_UCA1400);
    }
    if !known.contains("0900") {
        edits.push_str(MAP_0900);
    }
    Ok(edits)
}

/// One load into a database at a time: its definer has one password.
struct Loading(String);

static LOADING: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

impl Loading {
    fn claim(db: &str) -> Result<Self> {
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

/// Loads SQL from `reader` (run as `reader_user`, or root) into one of the account's databases.
/// The load runs as the database's definer user, which reaches this one database only, so
/// statements aimed at other databases fail. The user stays, locked, while a view, routine,
/// trigger or event of the database runs as it; a database without any loses it again.
pub async fn load_into_database(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    reader: &[String],
    reader_user: Option<&str>,
) -> Result<String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let db = owned_database(acc, databases, database)?;
    let _loading = Loading::claim(&db)?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let definer = xpanel_os::db::definer_user(&db);
    let password = uuid::Uuid::new_v4().simple().to_string();
    let target = format!("{}@'localhost'", quote_string(&definer)?);
    let edits = foreign_dump_edits(exec).await?;
    exec.run_mariadb(&format!(
        "CREATE USER IF NOT EXISTS {target};\n\
         ALTER USER {target} IDENTIFIED BY {} ACCOUNT UNLOCK;\n\
         GRANT ALL PRIVILEGES ON {}.* TO {target};",
        quote_string(&password)?,
        quote_ident(&xpanel_os::validate::db_grant_pattern(&db)?)?
    ))
    .await?;
    let cnf = format!("/run/xpanel-import-{token}.cnf");
    let result = async {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cnf)
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
        f.write_all(format!("[client]\nuser={definer}\npassword={password}\n").as_bytes())
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
        drop(f);
        let client = client_bin(&["/usr/bin/mariadb", "/usr/bin/mysql"])?;
        let help = exec
            .run_command(&[client.to_owned(), "--help".to_owned()])
            .await?;
        let load = load_argv(client, &cnf, &db, help.stdout.contains("--sandbox"));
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
    let _ = std::fs::remove_file(&cnf);
    let cleanup = retire_definer(exec, &db, &target).await;
    result.map_err(|e| load_error(&db, e))?;
    cleanup?;
    Ok(db)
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
    use super::{ErrorCode, LinuxHostExecutor, table_results};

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
    fn a_rename_drops_only_the_copy_that_no_account_s_state_holds() {
        let acc = crate::account_software::tests::account();
        let db = |account: &str, name: &str, engine: &str| crate::ports::DatabaseRecord {
            id: name.to_owned(),
            account_id: account.to_owned(),
            name: name.to_owned(),
            engine: engine.to_owned(),
            trashed_at: None,
        };
        // The rename is saved: alice_new is the record, the kept name psrc1_shop the old copy.
        let saved = [
            db("acc-1", "alice_new", "mariadb"),
            db("acc-1", "alice_pg", "postgresql"),
            db("acc-2", "bob_shop", ""),
        ];
        let stmts = super::rename_leftover(&acc, &saved, "alice_new", "psrc1_shop").unwrap();
        assert_eq!(stmts[0], "DROP DATABASE IF EXISTS `psrc1_shop`;");
        // The saved rename failed: the old name is still the record, the new copy goes.
        let unsaved = [db("acc-1", "psrc1_shop", "mariadb")];
        assert!(super::rename_leftover(&acc, &unsaved, "psrc1_shop", "alice_new").is_ok());
        // Never a name some state holds, in any case, and only beside this account's database.
        for (database, leftover) in [
            ("alice_new", "bob_shop"),
            ("alice_new", "BOB_SHOP"),
            ("alice_new", "alice_new"),
            ("alice_new", "alice_pg"),
            ("alice_new", "mysql"),
            ("bob_shop", "old"),
            ("alice_pg", "old"),
            ("alice_gone", "old"),
        ] {
            assert!(
                super::rename_leftover(&acc, &saved, database, leftover).is_err(),
                "{database} {leftover}"
            );
        }
    }

    #[tokio::test]
    async fn a_copy_never_lands_beside_a_saved_name_that_differs_only_in_capitals() {
        let acc = crate::account_software::tests::account();
        let db = |account: &str, name: &str| crate::ports::DatabaseRecord {
            id: name.to_owned(),
            account_id: account.to_owned(),
            name: name.to_owned(),
            engine: "mariadb".to_owned(),
            trashed_at: None,
        };
        // Refused before MariaDB is asked anything: this account's name and another's.
        let saved = [db("acc-1", "alice_old"), db("acc-2", "alice_Shop")];
        let exec = LinuxHostExecutor::with_limits(1_000, 1024);
        for to in ["alice_OLD", "alice_shop"] {
            let err = super::copy_database(&exec, &acc, &saved, "alice_old", to)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::Conflict, "{to}");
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
        let argv = super::load_argv("/usr/bin/mariadb", "/run/x.cnf", "alice_db", true);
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
        let plain = super::load_argv("/usr/bin/mysql", "/run/x.cnf", "alice_db", false);
        assert!(!plain.contains(&"--sandbox".to_owned()));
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
        let r = table_results(check, false);
        assert_eq!(r["t1"].0, "ok");
        assert_eq!(r["t2"], ("corrupt", "Corrupt".to_owned()));
        let repair = "app.t1\trepair\tnote\tThe storage engine for the table doesn't support repair\n\
                      app.t3\trepair\tstatus\tOK\n";
        let r = table_results(repair, true);
        assert_eq!(r["t1"].0, "not-supported");
        assert_eq!(r["t3"].0, "repaired");
    }
}
