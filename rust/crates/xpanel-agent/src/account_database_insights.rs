//! Database insights of one account: the size, tables and largest tables of its saved databases
//! and the presence of its saved users, read live from MariaDB and PostgreSQL. Names come from
//! saved state only, never from the request. Row counts and MariaDB sizes are the engines' own
//! estimates. A value the server did not report stays null.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_core::Result;
use xpanel_os::db::quote_string;

use crate::ports::{AccountRecord, now_iso_millis_utc};
use crate::postgres::{ident, lit, psql};
use crate::routes::AgentAppState;

const MAX_DATABASES: usize = 50;
const MAX_USERS: usize = 200;
const TOP_TABLES: usize = 20;
/// PostgreSQL is read one database at a time; the ones left after this stay unread.
const POSTGRESQL_BUDGET: Duration = Duration::from_secs(20);

#[derive(Debug, Default, Clone, PartialEq)]
struct Database {
    character_set: Option<String>,
    collation: Option<String>,
    /// Table count, data, index and free bytes; `None` when they could not be read.
    totals: Option<[Option<u64>; 4]>,
    tables: Vec<Value>,
}

/// What one engine reported: `None` when the read failed.
#[derive(Debug, Default, PartialEq)]
struct Observed {
    databases: BTreeMap<String, Database>,
    /// Each user with the hosts it can connect from (PostgreSQL roles have none).
    users: BTreeMap<String, Option<u64>>,
}

fn quoted_list(names: &[&str]) -> Result<String> {
    let quoted: Result<Vec<String>> = names.iter().map(|n| quote_string(n)).collect();
    // An empty IN list is a syntax error; no name is the empty string.
    Ok(quoted.map(|q| {
        if q.is_empty() {
            "''".into()
        } else {
            q.join(", ")
        }
    })?)
}

/// Tagged rows: `S` schemas, `T` totals, `L` the largest tables with the name last, `U` users.
fn mariadb_sql(databases: &[&str], users: &[&str]) -> Result<String> {
    let (dbs, users) = (quoted_list(databases)?, quoted_list(users)?);
    Ok(format!(
        "SELECT 'S', SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ({dbs});\n\
         SELECT 'T', TABLE_SCHEMA, COUNT(*), COALESCE(SUM(DATA_LENGTH), 0), COALESCE(SUM(INDEX_LENGTH), 0), COALESCE(SUM(DATA_FREE), 0) FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({dbs}) AND TABLE_TYPE <> 'VIEW' GROUP BY TABLE_SCHEMA;\n\
         SELECT 'L', s, e, r, d, i, f, t FROM (SELECT TABLE_SCHEMA AS s, REGEXP_REPLACE(TABLE_NAME, '[[:cntrl:]]', ' ') AS t, COALESCE(ENGINE, '') AS e, TABLE_ROWS AS r, DATA_LENGTH AS d, INDEX_LENGTH AS i, DATA_FREE AS f, ROW_NUMBER() OVER (PARTITION BY TABLE_SCHEMA ORDER BY COALESCE(DATA_LENGTH, 0) + COALESCE(INDEX_LENGTH, 0) DESC, TABLE_NAME) AS n FROM information_schema.TABLES WHERE TABLE_SCHEMA IN ({dbs}) AND TABLE_TYPE <> 'VIEW') ranked WHERE n <= {TOP_TABLES} ORDER BY s, n;\n\
         SELECT 'U', User, COUNT(*) FROM mysql.user WHERE User IN ({users}) GROUP BY User;\n"
    ))
}

/// One database's tables and sizes, in a session of that database. The account can create
/// objects there, so only `pg_catalog` is on the search path, and a table the account holds
/// locked ends the read instead of blocking it.
fn postgresql_tables_sql(database: &str) -> String {
    format!(
        "\\connect {}\n\
         SET search_path = pg_catalog;\n\
         SET lock_timeout = '2s';\n\
         SET statement_timeout = '8s';\n\
         WITH tables AS MATERIALIZED (SELECT CASE n.nspname WHEN 'public' THEN '' ELSE n.nspname || '.' END || c.relname AS t, c.reltuples::bigint AS r, pg_table_size(c.oid) AS d, pg_indexes_size(c.oid) AS i FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'm') AND c.relpersistence <> 't' AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_')\n\
         (SELECT 'T', count(*)::text, COALESCE(sum(d), 0)::text, COALESCE(sum(i), 0)::text, '' FROM tables)\n\
         UNION ALL (SELECT 'L', r::text, d::text, i::text, regexp_replace(t, '[[:cntrl:]]', ' ', 'g') FROM tables ORDER BY d + i DESC, t LIMIT {TOP_TABLES});\n",
        ident(database)
    )
}

fn table(name: &str, engine: &str, sizes: [&str; 4]) -> Value {
    // `NULL` (MariaDB) and -1 (a PostgreSQL table never analyzed) are unknown, not zero.
    let [rows, data, index, free] = sizes.map(|v| v.parse::<u64>().ok());
    json!({
        "name": name, "engine": (!engine.is_empty()).then_some(engine),
        "rows": rows, "dataBytes": data, "indexBytes": index, "freeBytes": free,
    })
}

fn parse_mariadb(out: &str) -> Observed {
    let mut seen = Observed::default();
    for line in out.lines() {
        let cols: Vec<&str> = line.splitn(8, '\t').collect();
        match cols[..] {
            ["S", db, charset, collation] => {
                let d = seen.databases.entry(db.to_owned()).or_default();
                d.character_set = Some(charset.to_owned());
                d.collation = Some(collation.to_owned());
                // A database without tables has no totals row.
                d.totals = Some([Some(0); 4]);
            }
            ["T", db, tables, data, index, free] => {
                if let Some(d) = seen.databases.get_mut(db) {
                    d.totals = Some([tables, data, index, free].map(|v| v.parse().ok()));
                }
            }
            ["L", db, engine, rows, data, index, free, name] => {
                if let Some(d) = seen.databases.get_mut(db) {
                    d.tables
                        .push(table(name, engine, [rows, data, index, free]));
                }
            }
            ["U", user, hosts] => {
                seen.users.insert(user.to_owned(), hosts.parse().ok());
            }
            _ => {}
        }
    }
    seen
}

fn parse_postgresql_tables(out: &str, database: &mut Database) {
    for line in out.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        match cols[..] {
            ["T", tables, data, index, _] => {
                let [t, d, i] = [tables, data, index].map(|v| v.parse().ok());
                // PostgreSQL has no cheap estimate of reusable space.
                database.totals = Some([t, d, i, None]);
            }
            ["L", rows, data, index, name] => {
                database
                    .tables
                    .push(table(name, "", [rows, data, index, ""]));
            }
            _ => {}
        }
    }
}

/// The catalog facts first, then each present database; a database that could not be read keeps
/// its presence with null sizes.
async fn read_postgresql(
    state: &AgentAppState,
    databases: &[&str],
    users: &[&str],
) -> Option<(Observed, bool)> {
    let list = |names: &[&str]| {
        let quoted: Vec<String> = names.iter().map(|n| lit(n)).collect();
        if quoted.is_empty() {
            "NULL".to_owned()
        } else {
            quoted.join(", ")
        }
    };
    let sql = format!(
        "SELECT 'S', datname, pg_encoding_to_char(encoding), datcollate FROM pg_database WHERE datname IN ({});\n\
         SELECT 'U', rolname FROM pg_roles WHERE rolname IN ({});\n",
        list(databases),
        list(users)
    );
    let out = psql(&state.executor, &sql).await.ok()?;
    let mut seen = Observed::default();
    for line in out.lines() {
        match line.split('\t').collect::<Vec<_>>()[..] {
            ["S", db, encoding, collation] => {
                seen.databases.insert(
                    db.to_owned(),
                    Database {
                        character_set: Some(encoding.to_owned()),
                        collation: Some(collation.to_owned()),
                        ..Database::default()
                    },
                );
            }
            ["U", role] => {
                seen.users.insert(role.to_owned(), None);
            }
            _ => {}
        }
    }
    let deadline = Instant::now() + POSTGRESQL_BUDGET;
    for (name, database) in &mut seen.databases {
        if Instant::now() >= deadline {
            break;
        }
        if let Ok(out) = psql(&state.executor, &postgresql_tables_sql(name)).await {
            parse_postgresql_tables(&out, database);
        }
    }
    let complete = seen.databases.values().all(|d| d.totals.is_some());
    Some((seen, complete))
}

fn database_row(engine: &str, name: &str, seen: Option<&Observed>) -> Value {
    let found = seen.and_then(|s| s.databases.get(name));
    let [tables, data, index, free] = found.and_then(|d| d.totals).unwrap_or_default();
    json!({
        "name": name, "engine": engine,
        "server": seen.map(|_| if found.is_some() { "present" } else { "absent" }),
        "characterSet": found.and_then(|d| d.character_set.clone()),
        "collation": found.and_then(|d| d.collation.clone()),
        "tables": tables, "dataBytes": data, "indexBytes": index, "freeBytes": free,
        "largestTables": found.filter(|d| d.totals.is_some()).map(|d| d.tables.clone()),
    })
}

fn user_row(engine: &str, name: &str, seen: Option<&Observed>) -> Value {
    let found = seen.and_then(|s| s.users.get(name));
    json!({
        "name": name, "engine": engine,
        "server": seen.map(|_| if found.is_some() { "present" } else { "absent" }),
        "hosts": found.copied().flatten(),
    })
}

fn named<'a>(rows: &'a [(String, String)], engine: &str) -> Vec<&'a str> {
    rows.iter()
        .filter(|(e, _)| e == engine)
        .map(|(_, n)| n.as_str())
        .collect()
}

/// `GET /accounts/{username}/database-insights`.
pub async fn view(state: &AgentAppState, acc: &AccountRecord) -> Result<Value> {
    let engine = |e: String| {
        if e == "postgresql" {
            e
        } else {
            "mariadb".to_owned()
        }
    };
    let mut databases: Vec<(String, String)> = state
        .store
        .list_databases(&acc.account.id)?
        .into_iter()
        .filter(|d| d.trashed_at.is_none())
        .map(|d| (engine(d.engine), d.name))
        .collect();
    let mut users: Vec<(String, String)> = state
        .store
        .list_database_users(&acc.account.username)?
        .into_iter()
        .filter(|u| u.account_id == acc.account.id)
        .map(|u| (engine(u.engine), u.name))
        .collect();
    let omitted = (
        databases.len().saturating_sub(MAX_DATABASES),
        users.len().saturating_sub(MAX_USERS),
    );
    databases.truncate(MAX_DATABASES);
    users.truncate(MAX_USERS);

    let mut seen: BTreeMap<&str, Option<Observed>> = BTreeMap::new();
    let mut complete = true;
    for engine in ["mariadb", "postgresql"] {
        let (dbs, people) = (named(&databases, engine), named(&users, engine));
        if dbs.is_empty() && people.is_empty() {
            continue;
        }
        let observed = if engine == "mariadb" {
            let sql = mariadb_sql(&dbs, &people)?;
            let out = state.executor.run_mariadb(&sql).await;
            out.ok().map(|out| parse_mariadb(&out))
        } else {
            let read = read_postgresql(state, &dbs, &people).await;
            complete &= read.as_ref().is_none_or(|(_, all)| *all);
            read.map(|(observed, _)| observed)
        };
        seen.insert(engine, observed);
    }
    let unread = seen.values().filter(|o| o.is_none()).count();
    let status = if unread > 0 && unread == seen.len() {
        "unavailable"
    } else if unread > 0 || !complete {
        "partial"
    } else {
        "read"
    };
    let of = |engine: &str| seen.get(engine).and_then(Option::as_ref);
    Ok(json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "state": status,
        "observedAt": now_iso_millis_utc(),
        "limits": {
            "maxDatabases": MAX_DATABASES, "maxUsers": MAX_USERS, "tablesPerDatabase": TOP_TABLES,
        },
        "omitted": { "databases": omitted.0, "users": omitted.1 },
        "databases": databases.iter().map(|(e, n)| database_row(e, n, of(e))).collect::<Vec<_>>(),
        "users": users.iter().map(|(e, n)| user_row(e, n, of(e))).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mariadb_rows_become_sizes_and_the_largest_tables() {
        let out = "S\talice_app\tutf8mb4\tutf8mb4_unicode_ci\n\
                   S\talice_empty\tlatin1\tlatin1_swedish_ci\n\
                   T\talice_app\t2\t4096\t1024\t0\n\
                   L\talice_app\tInnoDB\t120\t3072\t1024\t0\torders\n\
                   L\talice_app\tMEMORY\tNULL\tNULL\t0\t0\tcache\n\
                   L\tbob_app\tInnoDB\t1\t1\t1\t1\tsecrets\n\
                   U\talice_app\t2\n";
        let seen = parse_mariadb(out);
        let row = database_row("mariadb", "alice_app", Some(&seen));
        assert_eq!(row["server"], "present");
        assert_eq!(
            (&row["tables"], &row["dataBytes"]),
            (&json!(2), &json!(4096))
        );
        assert_eq!(row["largestTables"][0]["name"], "orders");
        // NULL is unknown, never zero.
        assert_eq!(row["largestTables"][1]["rows"], Value::Null);
        assert_eq!(row["largestTables"][1]["dataBytes"], Value::Null);
        let empty = database_row("mariadb", "alice_empty", Some(&seen));
        assert_eq!(
            (&empty["tables"], &empty["largestTables"]),
            (&json!(0), &json!([]))
        );
        let gone = database_row("mariadb", "alice_gone", Some(&seen));
        assert_eq!(
            (&gone["server"], &gone["tables"]),
            (&json!("absent"), &Value::Null)
        );
        // Nothing read is unknown, not absent.
        assert_eq!(
            database_row("mariadb", "alice_app", None)["server"],
            Value::Null
        );
        assert_eq!(user_row("mariadb", "alice_app", Some(&seen))["hosts"], 2);
        assert!(!seen.databases.contains_key("bob_app"));
    }

    #[test]
    fn names_are_quoted_and_an_empty_list_stays_valid_sql() {
        let sql = mariadb_sql(&["alice_app", "o'neil"], &[]).unwrap();
        assert!(sql.contains("SCHEMA_NAME IN ('alice_app', 'o''neil')"));
        assert!(sql.contains("User IN ('')"));
        assert!(!sql.contains("authentication_string") && !sql.contains("Password"));
        let pg = postgresql_tables_sql("Alice\"App");
        assert!(pg.starts_with("\\connect \"Alice\"\"App\"\nSET search_path = pg_catalog;"));
    }

    #[test]
    fn a_postgresql_database_that_could_not_be_read_keeps_null_sizes() {
        let mut d = Database::default();
        parse_postgresql_tables(
            "T\t1\t8192\t16384\t\nL\t-1\t8192\t16384\tsales.orders\n",
            &mut d,
        );
        let mut seen = Observed::default();
        seen.databases.insert("alice_pg".into(), d);
        seen.databases
            .insert("alice_locked".into(), Database::default());
        let row = database_row("postgresql", "alice_pg", Some(&seen));
        assert_eq!(
            (&row["indexBytes"], &row["freeBytes"]),
            (&json!(16384), &Value::Null)
        );
        assert_eq!(row["largestTables"][0]["rows"], Value::Null);
        assert_eq!(row["largestTables"][0]["name"], "sales.orders");
        let locked = database_row("postgresql", "alice_locked", Some(&seen));
        assert_eq!(
            (
                &locked["server"],
                &locked["tables"],
                &locked["largestTables"]
            ),
            (&json!("present"), &Value::Null, &Value::Null)
        );
    }
}
