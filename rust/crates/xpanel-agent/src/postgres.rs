//! PostgreSQL roles and databases of hosting accounts.
//!
//! The desired state holds each role's SCRAM-SHA-256 verifier and each database's owner and
//! trash mark; `apply` converges the server to it through `psql` (statements on stdin, run as
//! the `postgres` superuser). Drops happen first on the server, then in the desired state.
//! SQL an account can write never runs as the superuser: it goes through [`SignIn`].

use std::collections::BTreeSet;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::{Database, StateStore, StoredAccount, StoredPostgresqlUser};

use crate::db_services::ServiceHost;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::AccountRecord;

const PSQL: &str = "/usr/bin/psql";
/// The sign-in rules of the server on Enterprise Linux.
const EL_HBA: &str = "/var/lib/pgsql/data/pg_hba.conf";

/// A PostgreSQL identifier: `"name"` with embedded quotes doubled.
pub(crate) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A string literal (standard_conforming_strings is on by default).
pub(crate) fn lit(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub struct Role<'a> {
    pub name: &'a str,
    pub verifier: &'a str,
    pub login: bool,
}

pub struct Db<'a> {
    pub name: &'a str,
    pub owner: &'a str,
    pub trashed_at: Option<&'a str>,
}

/// The psql script that brings the account's roles and databases to the desired state.
pub fn converge_sql(roles: &[Role<'_>], dbs: &[Db<'_>]) -> String {
    let mut sql = String::new();
    for r in roles {
        sql.push_str(&format!(
            "SELECT format('CREATE ROLE %I', {name}) WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = {name})\n\\gexec\n",
            name = lit(r.name)
        ));
        sql.push_str(&format!(
            "ALTER ROLE {} {} NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD {};\n",
            ident(r.name),
            if r.login { "LOGIN" } else { "NOLOGIN" },
            lit(r.verifier)
        ));
    }
    for d in dbs {
        sql.push_str(&format!(
            "SELECT format('CREATE DATABASE %I OWNER %I', {name}, {}) WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = {name})\n\\gexec\n",
            lit(d.owner),
            name = lit(d.name)
        ));
        sql.push_str(&format!(
            "ALTER DATABASE {db} OWNER TO {};\nREVOKE ALL ON DATABASE {db} FROM PUBLIC;\n",
            ident(d.owner),
            db = ident(d.name)
        ));
        match d.trashed_at {
            Some(at) => sql.push_str(&format!(
                "ALTER DATABASE {db} ALLOW_CONNECTIONS false;\nCOMMENT ON DATABASE {db} IS {};\n\
                 SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = {};\n",
                lit(&format!("xpanel-trash:{at}")),
                lit(d.name),
                db = ident(d.name)
            )),
            // Up to PostgreSQL 14 `public` belongs to the superuser, and `CLOSE_SHARED` leaves no role
            // the right to create in it, so the database's owner gets it.
            None => sql.push_str(&format!(
                "ALTER DATABASE {db} ALLOW_CONNECTIONS true;\nCOMMENT ON DATABASE {db} IS NULL;\n\\connect {db}\n\
                 SELECT format('ALTER SCHEMA public OWNER TO %I', {}) FROM pg_namespace WHERE nspname = 'public' AND nspowner IN (SELECT oid FROM pg_roles WHERE rolsuper)\n\\gexec\n\
                 \\connect postgres\n",
                lit(d.owner),
                db = ident(d.name)
            )),
        }
    }
    sql
}

/// The server is installed when the client and the `postgres` system user both exist; a client
/// alone (tools for remote servers) is not a local PostgreSQL.
fn installed() -> bool {
    std::path::Path::new(PSQL).exists()
        && nix::unistd::User::from_name("postgres").is_ok_and(|u| u.is_some())
}

/// `program` run as PostgreSQL's superuser: `postgres` is a system user, not an account, so it is
/// named here rather than through the account run-as path. What its statements name is PostgreSQL's
/// own: a function or an operator an account made is never found, and the client's options win over
/// the settings of a database and of a role.
pub(crate) fn admin_argv(program: &str) -> Vec<String> {
    [
        "/usr/sbin/runuser",
        "-u",
        "postgres",
        "--",
        "/usr/bin/env",
        "PGOPTIONS=-c search_path=pg_catalog",
        program,
    ]
    .map(str::to_string)
    .to_vec()
}

pub(crate) async fn psql(exec: &LinuxHostExecutor, sql: &str) -> Result<String> {
    if !installed() {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "PostgreSQL is not installed on this server",
        ));
    }
    // Statements travel on stdin, never in the process list.
    let mut argv = admin_argv(PSQL);
    argv.extend(
        [
            "-X",
            "-q",
            "-A",
            "-t",
            "-F",
            "\t",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            "postgres",
        ]
        .map(str::to_string),
    );
    let res = exec
        .run_command_input(&argv, None, Some(sql.as_bytes()))
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("postgresql: {}", res.stderr.trim()),
        ));
    }
    Ok(res.stdout)
}

/// The schemas a dump can hold. One that belongs to an extension stays: PostgreSQL refuses to drop
/// it alone, and no dump holds it.
const SCHEMAS: &str = "pg_catalog.pg_namespace n WHERE n.nspname !~ '^pg_' \
AND n.nspname <> 'information_schema' AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
WHERE d.classid = 'pg_catalog.pg_namespace'::pg_catalog.regclass AND d.objid = n.oid \
AND d.deptype = 'e')";

/// A sign-in for one job in one of the account's databases, for SQL the account can write: the dump
/// it uploads, or a read of tables it may change meanwhile. Its role holds what the account's own
/// roles hold and nothing else, and the client runs as the account. `SET ROLE` in a session of the
/// superuser is no such limit: any statement, or a function a table calls, can take it back.
struct SignIn {
    role: String,
    owner: String,
    port: String,
    database: String,
    /// The password for the client, which only the account can read.
    file: String,
    _one: crate::mariadb_ops::Loading,
}

impl SignIn {
    /// The owner is read from the server and must be one of the account's roles.
    async fn open(exec: &LinuxHostExecutor, acc: &AccountRecord, database: &str) -> Result<Self> {
        let _one = crate::mariadb_ops::Loading::claim(database)?;
        let said = psql(
            exec,
            &format!(
                "SELECT pg_get_userbyid(datdba), current_setting('port') FROM pg_database WHERE datname = {};",
                lit(database)
            ),
        )
        .await?;
        let (owner, port) = said.trim_end().split_once('\t').unwrap_or_default();
        if !owner.starts_with(&format!("{}_", acc.account.username)) {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("{database} is not owned by one of the account's roles on this server"),
            ));
        }
        // One name for each database: a role that a stopped server left is taken again.
        let digest = crate::crypto_util::sha256_hex(database.as_bytes());
        let sign_in = Self {
            role: format!("xpload-{}", &digest[..16]),
            owner: owner.to_owned(),
            port: port.to_owned(),
            database: database.to_owned(),
            file: format!("/run/xpanel-pgpass-{}", uuid::Uuid::new_v4().simple()),
            _one,
        };
        let password = uuid::Uuid::new_v4().simple().to_string();
        let ready = async {
            psql(exec, &sign_in.open_sql(&acc.account.username, &password)).await?;
            sign_in.write_password(&password, acc.account.uid)
        }
        .await;
        match ready {
            Ok(()) => Ok(sign_in),
            Err(e) => {
                let _ = sign_in.close(exec).await;
                Err(e)
            }
        }
    }

    /// Makes the role, and hands the database's owner what is there and no role of the account
    /// owns, such as the `public` schema of an old server: a load has to empty the whole database.
    fn open_sql(&self, username: &str, password: &str) -> String {
        let (role, owner) = (lit(&self.role), lit(&self.owner));
        let own = format!(
            "(SELECT oid FROM pg_roles WHERE rolname LIKE {})",
            lit(&format!("{username}\\_%"))
        );
        format!(
            "SELECT format('CREATE ROLE %I', {role}) WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = {role})\n\\gexec\n\
             SELECT format('ALTER ROLE %I LOGIN INHERIT NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS VALID UNTIL %L PASSWORD %L', {role}, now() + interval '10 minutes', {verifier})\n\\gexec\n\
             SELECT format('GRANT %I TO %I', rolname, {role}) FROM pg_roles WHERE oid IN {own}\n\\gexec\n\
             \\connect {db}\n\
             SELECT format('ALTER SCHEMA %I OWNER TO %I', n.nspname, {owner}) FROM {SCHEMAS} AND n.nspowner NOT IN {own}\n\\gexec\n\
             SELECT format('ALTER LARGE OBJECT %s OWNER TO %I', oid, {owner}) FROM pg_largeobject_metadata WHERE lomowner NOT IN {own}\n\\gexec\n",
            verifier = lit(&xpanel_os::pg_scram::scram_verifier(password)),
            db = ident(&self.database),
        )
    }

    fn write_password(&self, password: &str, uid: u32) -> Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.file)
            .and_then(|mut f| writeln!(f, "*:*:*:{}:{password}", self.role))
            .and_then(|()| std::os::unix::fs::chown(&self.file, Some(uid), None))
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))
    }

    /// The client, to be run as the account. psql obeys the commands it reads in a dump; the limit
    /// of one process keeps them from starting a program outside the account's limits.
    fn argv(&self, options: &[&str]) -> Vec<String> {
        [
            "/usr/bin/env",
            &format!("PGPASSFILE={}", self.file),
            "/usr/bin/prlimit",
            "--nproc=1",
            PSQL,
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "--no-password",
            "--host=localhost",
            &format!("--port={}", self.port),
            &format!("--username={}", self.role),
            &format!("--dbname={}", self.database),
        ]
        .into_iter()
        .chain(options.iter().copied())
        .map(str::to_owned)
        .collect()
    }

    /// Ends the sign-in, then gives what it owns to the database's owner and drops the role.
    async fn close(&self, exec: &LinuxHostExecutor) -> Result<()> {
        psql(exec, &self.close_sql()).await.map(|_| ())
    }

    fn close_sql(&self) -> String {
        let role = ident(&self.role);
        // Something a dump made with this role in another database keeps the role, closed.
        format!(
            "ALTER ROLE {role} NOLOGIN PASSWORD NULL;\n\
             SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = {};\n\
             \\connect {}\nREASSIGN OWNED BY {role} TO {};\nDROP OWNED BY {role};\n\
             \\set ON_ERROR_STOP 0\nDROP ROLE {role};\n",
            lit(&self.role),
            ident(&self.database),
            ident(&self.owner)
        )
    }
}

impl Drop for SignIn {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

/// Empties the database and makes its `public` schema again for `owner`; what follows belongs to it.
fn empty_sql(owner: &str) -> String {
    format!(
        "DO $empty$ DECLARE s name; BEGIN FOR s IN SELECT n.nspname FROM {SCHEMAS} \
         LOOP EXECUTE pg_catalog.format('DROP SCHEMA %I CASCADE', s); END LOOP; \
         PERFORM pg_catalog.lo_unlink(oid) FROM pg_catalog.pg_largeobject_metadata; END $empty$; \
         CREATE SCHEMA public AUTHORIZATION {o}; SET ROLE {o};",
        o = ident(owner)
    )
}

/// Prints what `reader` prints between `\restrict` and `\unrestrict` with `key`, so `psql` itself
/// refuses every meta-command of the dump. The pair `pg_dump` writes of its own, known by its place
/// and its key, is left out; no other byte changes. An empty `key` is for a `psql` without it.
/// Where the reader fails, the last lines are an error for `psql`, which then keeps nothing.
fn restricted_reader(reader: &[String], key: &str) -> Vec<String> {
    const SCRIPT: &str = r#"key=$1; shift
[ -z "$key" ] || printf '\\restrict %s\n' "$key"
"$@" | LC_ALL=C /usr/bin/awk 'NR <= 20 && !key && /^\\restrict [0-9A-Za-z]+$/ { key = $2; next }
key && $0 == "\\unrestrict " key { next }
{ print }' || { code=$?; printf '\n\\.\n\\unrestrict\n'; exit "$code"; }
[ -z "$key" ] || printf '\n\\unrestrict %s\n' "$key""#;
    ["/usr/bin/bash", "-o", "pipefail", "-c", SCRIPT, "bash", key]
        .into_iter()
        .map(str::to_owned)
        .chain(reader.iter().cloned())
        .collect()
}

/// Loads the plain `pg_dump` that `reader` prints into the account's own PostgreSQL database, in one
/// transaction: the load replaces what the database holds, and any error leaves it as it was.
pub async fn load_into_database(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[crate::ports::DatabaseRecord],
    database: &str,
    reader: &[String],
) -> Result<()> {
    let owned = databases.iter().any(|d| {
        d.name == database
            && d.account_id == acc.account.id
            && d.trashed_at.is_none()
            && matches!(d.engine.as_str(), "postgres" | "postgresql")
    });
    if !owned {
        return Err(xpanel_err(ErrorCode::NotFound, "database not found"));
    }
    let sign_in = SignIn::open(exec, acc, database).await?;
    let help = exec
        .run_command(&[PSQL.to_owned(), "--help=commands".to_owned()])
        .await;
    let key = match help {
        Ok(h) if h.stdout.contains("\\restrict") => uuid::Uuid::new_v4().simple().to_string(),
        _ => String::new(),
    };
    let empty = format!("--command={}", empty_sql(&sign_in.owner));
    let loaded = exec
        .run_pipeline(
            &restricted_reader(reader, &key),
            None,
            // Not `--single-transaction`: psql 14 commits after a command of its own that failed.
            &sign_in.argv(&["--command=BEGIN", &empty, "--file=-", "--command=COMMIT"]),
            Some(&acc.account.username),
            // A restore of a whole account's data brings a longer bound of its own.
            exec.timeout.max(std::time::Duration::from_secs(3600)),
        )
        .await;
    let closed = sign_in.close(exec).await;
    loaded.and(closed)
}

/// What `sql` prints in one of the account's databases, run with the account's own rights.
pub(crate) async fn query_as_account(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    database: &str,
    sql: &str,
) -> Result<String> {
    let sign_in = SignIn::open(exec, acc, database).await?;
    let said = exec
        .run_command_input(
            &sign_in.argv(&["-A", "-t", "--file=-"]),
            Some(&acc.account.username),
            Some(sql.as_bytes()),
        )
        .await;
    let closed = sign_in.close(exec).await;
    let said = said?;
    closed?;
    if !said.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("postgresql: {}", said.stderr.trim()),
        ));
    }
    Ok(said.stdout)
}

/// The sign-in rules with a password in place of `ident` for connections from this server.
/// Enterprise Linux sets the server up with `ident`, which asks a service no server runs, so no
/// role with a password could sign in. `None` when neither of those two lines is there.
fn password_rules(rules: &str) -> Option<String> {
    let mut out = String::with_capacity(rules.len() + 32);
    let mut changed = false;
    for line in rules.split_inclusive('\n') {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let ["host", "all", "all", "127.0.0.1/32" | "::1/128", "ident"] = words[..] {
            out.push_str(&line.replace("ident", "scram-sha-256"));
            changed = true;
        } else {
            out.push_str(line);
        }
    }
    changed.then_some(out)
}

/// Up to PostgreSQL 14, and on a server brought up from one, every role may create in the `public`
/// schema of the databases all roles can open: the superuser's own, and the one that each new
/// database is a copy of.
const CLOSE_SHARED: &str = "SELECT 'REVOKE CREATE ON SCHEMA public FROM PUBLIC' FROM pg_namespace \
WHERE nspname = 'public' AND has_schema_privilege('public', oid, 'CREATE')\n\\gexec\n";

/// Runs the script of the desired state on a server whose roles can sign in.
async fn converge(exec: &LinuxHostExecutor, sql: &str) -> Result<()> {
    if let Some(owner) = exec.stat(EL_HBA)
        && let Some(rules) = exec.read_file(EL_HBA).await?
        && let Some(rules) = password_rules(&rules)
    {
        exec.write(EL_HBA, Some(&rules), owner).await?;
        psql(exec, "SELECT pg_reload_conf();").await?;
    }
    psql(exec, &format!(
        "{CLOSE_SHARED}SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'template1' AND datallowconn) AS open \\gset\n\
         \\if :open\n\\connect template1\n{CLOSE_SHARED}\\connect postgres\n\\endif\n{sql}"
    )).await.map(|_| ())
}

/// Converges one account's PostgreSQL roles and databases to the desired state. Roles may log
/// in only while the account is active.
pub async fn apply(
    exec: &LinuxHostExecutor,
    store: &StateStore,
    acc: &StoredAccount,
) -> Result<Value> {
    let users = store.list_stored_postgresql_users(Some(&acc.id))?;
    let dbs = store.list_postgresql_databases(Some(&acc.id))?;
    if users.is_empty() && dbs.is_empty() {
        return Ok(json!({ "state": "not-needed" }));
    }
    converge(exec, &desired_sql(std::slice::from_ref(acc), &users, &dbs)?).await?;
    Ok(json!({ "state": "applied", "roles": users.len(), "databases": dbs.len() }))
}

/// Converges every account (or the one given) that has PostgreSQL roles or databases, so a
/// suspension or unsuspension takes effect on the server with the rest of the state apply.
/// The saved state is read once and the server is asked once, however many accounts there are.
pub(crate) async fn apply_all(
    exec: &LinuxHostExecutor,
    store: &StateStore,
    account_id: Option<&str>,
    restore: Option<&crate::ports::AccountRestore>,
) -> Result<()> {
    let users = store.list_stored_postgresql_users(account_id)?;
    let dbs = store.list_postgresql_databases(account_id)?;
    if users.is_empty() && dbs.is_empty() {
        return Ok(());
    }
    let mut accounts = store.list_stored_accounts(None)?;
    if let Some(request) = restore {
        for acc in accounts.iter_mut().filter(|a| a.id == request.account_id) {
            request.project(&mut acc.status, &mut acc.trash)?;
        }
    }
    converge(exec, &desired_sql(&accounts, &users, &dbs)?).await
}

/// The script for these roles and databases; a role may log in only while its account is active.
fn desired_sql(
    accounts: &[StoredAccount],
    users: &[StoredPostgresqlUser],
    dbs: &[Database],
) -> Result<String> {
    let active: BTreeSet<&str> = accounts
        .iter()
        .filter(|a| a.status == xpanel_core::AccountStatus::Active)
        .map(|a| a.id.as_str())
        .collect();
    let roles: Vec<Role<'_>> = users
        .iter()
        .map(|u| Role {
            name: &u.name,
            verifier: &u.auth_string,
            login: active.contains(u.account_id.as_str()),
        })
        .collect();
    let mut wanted = Vec::new();
    for d in dbs {
        let owner = d.owner.as_deref().ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("database {} has no owner", d.name),
            )
        })?;
        wanted.push(Db {
            name: &d.name,
            owner,
            trashed_at: d.trashed_at.as_deref(),
        });
    }
    Ok(converge_sql(&roles, &wanted))
}

/// Gives databases and roles their new names; one that has it already, or is not there, stays as it
/// is. A database is renamed only while nobody is connected to it.
pub(crate) async fn rename(
    exec: &LinuxHostExecutor,
    databases: &std::collections::BTreeMap<String, String>,
    roles: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    if databases.is_empty() && roles.is_empty() {
        return Ok(());
    }
    psql(exec, &rename_sql(databases, roles)).await.map(|_| ())
}

fn rename_sql(
    databases: &std::collections::BTreeMap<String, String>,
    roles: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut sql = String::new();
    for (kind, catalog, column, names) in [
        ("DATABASE", "pg_database", "datname", databases),
        ("ROLE", "pg_roles", "rolname", roles),
    ] {
        for (from, to) in names {
            let (from, to) = (lit(from), lit(to));
            if kind == "DATABASE" {
                sql += &format!(
                    "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = {from};\n"
                );
            }
            sql += &format!(
                "SELECT format('ALTER {kind} %I RENAME TO %I', {from}, {to}) \
                 WHERE EXISTS (SELECT 1 FROM {catalog} WHERE {column} = {from}) \
                 AND NOT EXISTS (SELECT 1 FROM {catalog} WHERE {column} = {to})\n\\gexec\n"
            );
        }
    }
    sql
}

/// Drops every PostgreSQL database and role of a terminated account. Usernames hold no `_`,
/// so the `<username>_` prefix belongs to this account alone.
pub async fn drop_account(exec: &LinuxHostExecutor, username: &str) -> Result<()> {
    if !installed() {
        return Ok(());
    }
    let like = lit(&format!("{username}\\_%"));
    psql(
        exec,
        &format!(
            "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE datname LIKE {like}\n\\gexec\n\
             SELECT format('DROP OWNED BY %I', rolname) FROM pg_roles WHERE rolname LIKE {like}\n\\gexec\n\
             SELECT format('DROP ROLE %I', rolname) FROM pg_roles WHERE rolname LIKE {like}\n\\gexec\n"
        ),
    )
    .await
    .map(|_| ())
}

/// What the server holds for the account, read live.
pub async fn live(exec: &LinuxHostExecutor, acc: &AccountRecord) -> Result<Value> {
    let prefix = format!("{}\\_%", acc.account.username);
    let out = psql(
        exec,
        &format!(
            "SELECT 'v', current_setting('server_version'), '', '';\n\
             SELECT 'd', datname, pg_get_userbyid(datdba), pg_database_size(oid) FROM pg_database WHERE datname LIKE {p};\n\
             SELECT 'r', rolname, rolcanlogin::text, '' FROM pg_roles WHERE rolname LIKE {p};\n",
            p = lit(&prefix)
        ),
    )
    .await?;
    Ok(live_view(&out))
}

/// The `live` rows; a size PostgreSQL did not report as a number is unknown (null), never 0.
fn live_view(out: &str) -> Value {
    let (mut version, mut databases, mut roles) = (None, Vec::new(), Vec::new());
    for line in out.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        match cols[..] {
            ["v", v, _, _] => version = Some(v.to_owned()),
            ["d", name, owner, size] => databases.push(json!({
                "name": name, "owner": owner, "sizeBytes": size.parse::<u64>().ok()
            })),
            ["r", name, login, _] => {
                roles.push(json!({ "name": name, "canLogin": login == "true" }))
            }
            _ => {}
        }
    }
    json!({ "version": version, "databases": databases, "roles": roles })
}

/// Drops databases (forcing connections closed) and roles of the account on the server.
pub async fn drop(
    exec: &LinuxHostExecutor,
    acc: &AccountRecord,
    dbs: &[String],
    roles: &[String],
) -> Result<()> {
    let prefix = format!("{}_", acc.account.username);
    if let Some(bad) = dbs.iter().chain(roles).find(|n| !n.starts_with(&prefix)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{bad} does not belong to account {}", acc.account.username),
        ));
    }
    let mut sql = String::new();
    for d in dbs {
        sql.push_str(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE);\n",
            ident(d)
        ));
    }
    for r in roles {
        sql.push_str(&format!(
            "SELECT format('DROP OWNED BY %I', rolname) FROM pg_roles WHERE rolname = {}\n\\gexec\nDROP ROLE IF EXISTS {};\n",
            lit(r),
            ident(r)
        ));
    }
    if sql.is_empty() {
        return Ok(());
    }
    psql(exec, &sql).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_of_an_account_runs_with_the_accounts_own_rights() {
        let sign_in = SignIn {
            role: "xpload-0123456789abcdef".to_owned(),
            owner: "al_r".to_owned(),
            port: "5433".to_owned(),
            database: "al_pg".to_owned(),
            file: "/run/xpanel-pgpass-x".to_owned(),
            _one: crate::mariadb_ops::Loading::claim("al_pg").unwrap(),
        };
        let argv = sign_in.argv(&["--file=-"]);
        assert_eq!(
            argv[..5],
            [
                "/usr/bin/env",
                "PGPASSFILE=/run/xpanel-pgpass-x",
                "/usr/bin/prlimit",
                "--nproc=1",
                PSQL
            ]
        );
        for wanted in [
            "--username=xpload-0123456789abcdef",
            "--dbname=al_pg",
            "--port=5433",
            "ON_ERROR_STOP=1",
        ] {
            assert!(argv.iter().any(|a| a == wanted), "{wanted}");
        }
        assert_eq!(argv.last().unwrap(), "--file=-");
        // The account alone may run it, never the superuser.
        let run = LinuxHostExecutor::user_argv(&argv, Some("al")).unwrap();
        assert_eq!(run[..4], ["/usr/sbin/runuser", "-u", "al", "--"]);

        let open = sign_in.open_sql("al", "secret-word");
        assert!(open.contains(" LOGIN INHERIT NOSUPERUSER NOCREATEDB NOCREATEROLE "));
        assert!(open.contains("rolname LIKE 'al\\_%'"));
        assert!(!open.contains("secret-word"), "only its verifier is sent");
        let close = sign_in.close_sql();
        let at = |part: &str| close.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at("NOLOGIN PASSWORD NULL") < at("pg_terminate_backend"));
        assert!(at("REASSIGN OWNED BY") < at("DROP ROLE"));

        let empty = empty_sql(&sign_in.owner);
        assert!(empty.ends_with("CREATE SCHEMA public AUTHORIZATION \"al_r\"; SET ROLE \"al_r\";"));

        let key = "0123456789abcdef0123456789abcdef";
        let read = |key: &str, script: &str| {
            let reader = ["/usr/bin/bash", "-c", script].map(str::to_owned);
            let argv = restricted_reader(&reader, key);
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stdout).unwrap())
        };
        // The pair of pg_dump goes; rows and commands that only look like it stay as they are, and
        // a key that is not ours ends the load.
        let rows = "COPY post FROM stdin;\n1\tUse \\\\restrict KEY here\n\\.\nSELECT '\\unrestrict x';\n\\unrestrict other\n\\o /tmp/x\n";
        let dump = format!(
            "cat <<'END'\n--\n-- PostgreSQL database dump\n--\n\n\\restrict Own1\n{rows}\\unrestrict Own1\nEND"
        );
        let body = format!("--\n-- PostgreSQL database dump\n--\n\n{rows}");
        assert_eq!(
            read(key, &dump),
            (
                Some(0),
                format!("\\restrict {key}\n{body}\n\\unrestrict {key}\n")
            )
        );
        assert_eq!(read("", &dump), (Some(0), body));
        // A reader that fails is reported, and psql gets an error instead of a clean end.
        let (code, cut) = read(key, "echo 'SELECT 1;'; exit 3");
        assert_eq!(code, Some(3));
        assert!(cut.ends_with("SELECT 1;\n\n\\.\n\\unrestrict\n"), "{cut}");
    }

    #[test]
    fn a_rename_asks_for_what_is_there_and_quotes_both_names() {
        let one = |from: &str, to: &str| [(from.to_owned(), to.to_owned())].into();
        let sql = rename_sql(&one("bob_shop", "rob_shop"), &one("bob_pg", "rob_pg"));
        let lines: Vec<&str> = sql.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains("pg_terminate_backend"));
        assert_eq!(
            lines[3],
            "SELECT format('ALTER ROLE %I RENAME TO %I', 'bob_pg', 'rob_pg') WHERE EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'bob_pg') AND NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rob_pg')"
        );
        assert_eq!((lines[2], lines[4]), ("\\gexec", "\\gexec"));
    }

    #[test]
    fn the_superuser_finds_only_postgresqls_own_functions() {
        assert_eq!(
            admin_argv(PSQL),
            [
                "/usr/sbin/runuser",
                "-u",
                "postgres",
                "--",
                "/usr/bin/env",
                "PGOPTIONS=-c search_path=pg_catalog",
                PSQL
            ]
        );
    }

    #[test]
    fn roles_sign_in_with_their_password_where_the_system_asked_for_ident() {
        let line =
            |address: &str, method: &str| format!("host    all   all   {address}   {method}\n");
        let rest = "# ident\nlocal   all   all   peer\nhost   shop   all   10.0.0.0/8   ident\n";
        let of = |method: &str| {
            format!(
                "{rest}{}{}",
                line("127.0.0.1/32", method),
                line("::1/128", method)
            )
        };
        assert_eq!(password_rules(&of("ident")), Some(of("scram-sha-256")));
        assert_eq!(password_rules(&of("scram-sha-256")), None);
        assert_eq!(password_rules(&of("md5")), None);
    }

    #[test]
    fn converge_script_creates_once_sets_verifier_and_trash_state() {
        let sql = converge_sql(
            &[Role {
                name: "al_r",
                verifier: "SCRAM-SHA-256$4096:a$b:c",
                login: true,
            }],
            &[
                Db {
                    name: "al_a",
                    owner: "al_r",
                    trashed_at: None,
                },
                Db {
                    name: "al_b",
                    owner: "al_r",
                    trashed_at: Some("2026-12-16T00:00:00Z"),
                },
            ],
        );
        assert!(
            sql.contains(
                "WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'al_r')\n\\gexec"
            )
        );
        assert!(sql.contains("ALTER ROLE \"al_r\" LOGIN NOSUPERUSER"));
        assert!(sql.contains("PASSWORD 'SCRAM-SHA-256$4096:a$b:c'"));
        assert!(sql.contains(
            "format('CREATE DATABASE %I OWNER %I', 'al_a', 'al_r') WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'al_a')\n\\gexec"
        ));
        // A run that stopped after `CREATE DATABASE` is made good by the next one; a closed database takes no connection.
        assert!(sql.contains(
            "\\connect \"al_a\"\nSELECT format('ALTER SCHEMA public OWNER TO %I', 'al_r')"
        ));
        assert!(!sql.contains("\\connect \"al_b\""));
        assert!(sql.contains("REVOKE ALL ON DATABASE \"al_a\" FROM PUBLIC"));
        assert!(sql.contains("ALTER DATABASE \"al_a\" ALLOW_CONNECTIONS true"));
        assert!(sql.contains("ALTER DATABASE \"al_b\" ALLOW_CONNECTIONS false"));
        assert!(sql.contains("IS 'xpanel-trash:2026-12-16T00:00:00Z'"));
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(lit("o'k"), "'o''k'");
    }

    #[test]
    fn a_role_logs_in_only_while_its_own_account_is_active() {
        let account = |id: &str, username: &str, status: &str| -> StoredAccount {
            serde_json::from_value(json!({
                "id": id, "username": username, "uid": 20001, "gid": 20001,
                "home": format!("/home/{username}"), "status": status, "planId": "p",
                "primaryDomain": format!("{username}.example.com"), "ipv4": "192.0.2.10",
                "contactEmail": "owner@example.com", "shell": "none",
                "createdAt": "2026-12-23T00:00:00Z"
            }))
            .unwrap()
        };
        let user = |id: &str, name: &str| StoredPostgresqlUser {
            id: format!("u-{name}"),
            account_id: id.to_owned(),
            name: name.to_owned(),
            auth_plugin: "scram-sha-256".to_owned(),
            auth_string: "v".to_owned(),
        };
        let accounts = [
            account("a", "ann", "active"),
            account("b", "ben", "suspended"),
        ];
        let users = [
            user("a", "ann_r"),
            user("b", "ben_r"),
            user("gone", "old_r"),
        ];
        let sql = desired_sql(&accounts, &users, &[]).unwrap();
        assert!(sql.contains("ALTER ROLE \"ann_r\" LOGIN "));
        assert!(sql.contains("ALTER ROLE \"ben_r\" NOLOGIN "));
        assert!(sql.contains("ALTER ROLE \"old_r\" NOLOGIN "));
    }

    #[test]
    fn a_size_postgresql_did_not_report_is_unknown() {
        let view =
            live_view("v\t17.2\t\t\nd\tal_a\tal_r\t8192\nd\tal_b\tal_r\t\nr\tal_r\ttrue\t\n");
        assert_eq!(view["version"], "17.2");
        assert_eq!(view["databases"][0]["sizeBytes"], 8192);
        assert_eq!(view["databases"][1]["sizeBytes"], Value::Null);
        assert_eq!(view["roles"][0]["canLogin"], true);
    }
}
