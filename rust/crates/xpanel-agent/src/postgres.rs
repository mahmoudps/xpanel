//! PostgreSQL roles and databases of hosting accounts.
//!
//! The desired state holds each role's SCRAM-SHA-256 verifier and each database's owner and
//! trash mark; `apply` converges the server to it through `psql` (statements on stdin, run as
//! the `postgres` superuser). Drops happen first on the server, then in the desired state.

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
            "SELECT format('CREATE DATABASE %I OWNER %I', {db}, {owner}) WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = {db})\n\\gexec\n",
            db = lit(d.name),
            owner = lit(d.owner)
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
            None => sql.push_str(&format!(
                "ALTER DATABASE {db} ALLOW_CONNECTIONS true;\nCOMMENT ON DATABASE {db} IS NULL;\n",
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

pub(crate) async fn psql(exec: &LinuxHostExecutor, sql: &str) -> Result<String> {
    if !installed() {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "PostgreSQL is not installed on this server",
        ));
    }
    // `postgres` is a system user, not an account, so it is named here rather than through the
    // account run-as path. Statements travel on stdin, never in the process list.
    let argv: Vec<String> = [
        "/usr/sbin/runuser",
        "-u",
        "postgres",
        "--",
        PSQL,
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
    .map(str::to_string)
    .to_vec();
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

/// Drops every schema a dump can hold and every large object. A schema that belongs to an
/// extension stays: PostgreSQL refuses to drop it alone, and no dump holds it.
const EMPTY_DATABASE: &str = "DO $empty$ DECLARE s name; BEGIN \
FOR s IN SELECT n.nspname FROM pg_catalog.pg_namespace n WHERE n.nspname !~ '^pg_' \
AND n.nspname <> 'information_schema' AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
WHERE d.classid = 'pg_catalog.pg_namespace'::pg_catalog.regclass AND d.objid = n.oid \
AND d.deptype = 'e') LOOP EXECUTE pg_catalog.format('DROP SCHEMA %I CASCADE', s); END LOOP; \
PERFORM pg_catalog.lo_unlink(oid) FROM pg_catalog.pg_largeobject_metadata; END $empty$;";

/// The psql writer that loads a plain `pg_dump` into `database` as its owner role, in one
/// transaction: the database is emptied and its public schema made again for the owner, so the
/// load replaces what the database holds, and any error rolls everything back.
pub fn restore_argv(database: &str, owner: &str) -> Vec<String> {
    let prepare = format!(
        "{EMPTY_DATABASE} CREATE SCHEMA public AUTHORIZATION {o}; SET ROLE {o};",
        o = ident(owner)
    );
    [
        "/usr/sbin/runuser",
        "-u",
        "postgres",
        "--",
        PSQL,
        "-X",
        "-q",
        "-v",
        "ON_ERROR_STOP=1",
        "--single-transaction",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([
        format!("--dbname={database}"),
        format!("--command={prepare}"),
        "--file=-".to_owned(),
    ])
    .collect()
}

/// Loads the dump `reader` prints into the account's own PostgreSQL database. The owner is
/// read from the server and must be one of the account's roles.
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
    let owner = psql(
        exec,
        &format!(
            "SELECT pg_catalog.pg_get_userbyid(datdba) FROM pg_catalog.pg_database WHERE datname = {};",
            lit(database)
        ),
    )
    .await?
    .trim()
    .to_owned();
    if !owner.starts_with(&format!("{}_", acc.account.username)) {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{database} is not owned by one of the account's roles on this server"),
        ));
    }
    exec.run_pipeline(
        reader,
        None,
        &restore_argv(database, &owner),
        None,
        // A restore of a whole account's data brings a longer bound of its own.
        exec.timeout.max(std::time::Duration::from_secs(3600)),
    )
    .await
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

/// Runs the script of the desired state on a server whose roles can sign in.
async fn converge(exec: &LinuxHostExecutor, sql: &str) -> Result<()> {
    if let Some(owner) = exec.stat(EL_HBA)
        && let Some(rules) = exec.read_file(EL_HBA).await?
        && let Some(rules) = password_rules(&rules)
    {
        exec.write(EL_HBA, Some(&rules), owner).await?;
        psql(exec, "SELECT pg_reload_conf();").await?;
    }
    psql(exec, sql).await.map(|_| ())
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
    fn restore_loads_as_the_owner_in_one_transaction() {
        let argv = super::restore_argv("al_pg", "al_r");
        assert_eq!(&argv[..4], ["/usr/sbin/runuser", "-u", "postgres", "--"]);
        assert!(argv.contains(&"--single-transaction".to_owned()));
        assert!(argv.contains(&"ON_ERROR_STOP=1".to_owned()));
        assert!(argv.contains(&"--dbname=al_pg".to_owned()));
        assert!(argv.contains(&format!(
            "--command={} CREATE SCHEMA public AUTHORIZATION \"al_r\"; SET ROLE \"al_r\";",
            super::EMPTY_DATABASE
        )));
        assert_eq!(argv.last().unwrap(), "--file=-");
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
