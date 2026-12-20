//! Host database observation, runtime inspection, and configuration handlers
//! for `/host/databases/*`.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

fn first_bin(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

async fn run_mariadb_sql(state: &AgentAppState, sql: &str) -> Option<String> {
    state.executor.run_mariadb(sql).await.ok()
}

pub(crate) async fn systemd_unit_state(
    state: &AgentAppState,
    units: &[&str],
) -> Option<(String, String, String)> {
    let ctl = first_bin(&["/usr/bin/systemctl", "/bin/systemctl"])?;
    for u in units {
        let unit_file = format!("/lib/systemd/system/{u}");
        let alt_file = format!("/etc/systemd/system/{u}");
        let usr_file = format!("/usr/lib/systemd/system/{u}");
        if Path::new(&unit_file).exists()
            || Path::new(&alt_file).exists()
            || Path::new(&usr_file).exists()
        {
            let active = state
                .executor
                .run_command(&[ctl.clone(), "is-active".to_owned(), (*u).to_owned()])
                .await
                .map(|r| r.stdout.trim().to_owned())
                .unwrap_or_else(|_| "unknown".to_owned());
            let enabled = state
                .executor
                .run_command(&[ctl.clone(), "is-enabled".to_owned(), (*u).to_owned()])
                .await
                .map(|r| r.stdout.trim().to_owned())
                .unwrap_or_else(|_| "unknown".to_owned());
            return Some(((*u).to_owned(), active, enabled));
        }
    }
    None
}

pub(crate) async fn dpkg_version(state: &AgentAppState, pkgs: &[&str]) -> Option<(String, String)> {
    let dpkg = first_bin(&["/usr/bin/dpkg-query", "/bin/dpkg-query"])?;
    for pkg in pkgs {
        if let Ok(res) = state
            .executor
            .run_command(&[
                dpkg.clone(),
                "-W".to_owned(),
                "-f=${Status}\t${Version}".to_owned(),
                (*pkg).to_owned(),
            ])
            .await
            && res.ok
            && res.stdout.starts_with("install ok installed")
            && let Some((_, ver)) = res.stdout.split_once('\t')
        {
            return Some(((*pkg).to_owned(), ver.trim().to_owned()));
        }
    }
    None
}

pub async fn dispatch_databases(
    state: &AgentAppState,
    actor: &str,
    method: &str,
    subpath: &str,
    _query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    if let Some(svc_rest) = subpath.strip_prefix("services/") {
        return match (method, svc_rest) {
            ("GET", "mysql/config" | "mariadb/config") => {
                Box::pin(crate::db_services::mysql_config(state)).await
            }
            ("GET", _)
                if matches!(
                    svc_rest.rsplit_once('/'),
                    Some((_, "config" | "hba" | "log"))
                ) =>
            {
                Box::pin(service_file(state, svc_rest)).await
            }
            ("GET", "redis/versions") => Box::pin(crate::db_redis::versions(state)).await,
            ("GET", "postgresql/versions") => {
                Box::pin(crate::db_services::postgresql_versions(state)).await
            }
            ("GET", _) => Box::pin(handle_service_panel(state, svc_rest)).await,
            ("POST", _) if svc_rest.ends_with("/control") => {
                let engine = svc_rest.trim_end_matches("/control");
                let (_, units) = engine_packages_and_units(engine)?;
                crate::db_admin::control_service(state, units, body).await
            }
            _ => {
                Box::pin(crate::db_services::save(
                    state, actor, method, svc_rest, body,
                ))
                .await
            }
        };
    }

    match (method, subpath) {
        ("GET", "overview") => Box::pin(handle_overview(state)).await,
        ("GET", "quota") => crate::db_quota::view(state).await,
        ("PUT", "quota") => crate::db_quota::put(state, body).await,
        ("POST", "maintenance") => Box::pin(handle_maintenance(state, body)).await,
        ("POST", "ownership/inspect") => crate::db_admin::inspect_for_map(state, body).await,
        ("GET", "users") => Box::pin(handle_users(state)).await,
        ("GET", "processes") => Box::pin(handle_processes(state)).await,
        ("POST", "processes/kill") => Box::pin(handle_process_kill(state, body)).await,
        ("GET", "engines") => Box::pin(handle_engines(state)).await,
        ("GET", "upgrade") => crate::mariadb_upgrade::read(state).await,
        ("POST", "upgrade/apply") => crate::mariadb_upgrade::apply(state, body, actor).await,
        ("GET", "web-clients") => Box::pin(crate::phpmyadmin::root_view(state)).await,
        ("POST", "web-clients/phpmyadmin/sign-on") => {
            Box::pin(crate::phpmyadmin::root_sign_on(state, body)).await
        }
        ("GET", "phpmyadmin-access") => crate::phpmyadmin::host_facts(state),
        ("GET", "tuning") => crate::db_tuning::read(state).await,
        ("POST", "tuning/preview") => crate::db_tuning::preview(state, body).await,
        ("POST", "tuning/apply") => crate::db_tuning::apply(state, body).await,
        ("POST", "tuning/rollback") => crate::db_tuning::rollback(state, body).await,
        ("GET", "servers") => Box::pin(handle_servers(state)).await,
        ("GET", "postgresql") => Box::pin(handle_postgresql(state)).await,
        ("POST", "postgresql/superuser-password") => {
            crate::db_admin::postgresql_superuser_password(state, body).await
        }
        ("GET" | "POST", "root-password") => {
            crate::db_admin::root_password(state, method, body).await
        }
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("database route {method} /host/databases/{subpath} not found"),
        )),
    }
}

async fn handle_overview(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let accounts = state.store.list_account_records()?;
    let mut acc_rows = Vec::new();
    let mut db_rows = Vec::new();
    let mut total_dbs = 0usize;
    let mut total_trashed = 0usize;
    let total_users = 0usize;
    let total_grants = 0usize;

    let mut acc_name_by_db: HashMap<String, String> = HashMap::new();
    let mut saved_dbs = Vec::new();
    for acc in &accounts {
        let acc_id = &acc.account.id;
        let dbs = state.store.list_databases(acc_id)?;
        let active_dbs = dbs.iter().filter(|d| d.trashed_at.is_none()).count();
        let trashed_dbs = dbs.len() - active_dbs;
        total_dbs += active_dbs;
        total_trashed += trashed_dbs;
        acc_rows.push(json!({
        "account": acc.account.username,
        "owner": Value::Null,
        "status": if acc.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
        "databases": active_dbs,
        "trashedDatabases": trashed_dbs,
        "users": 0,
        "grants": 0,
        "observedSizeBytes": Value::Null,
    }));
        for db in dbs {
            acc_name_by_db.insert(db.name.clone(), acc.account.username.clone());
            saved_dbs.push(db);
        }
    }

    let version = run_mariadb_sql(state, "SELECT VERSION()")
        .await
        .map(|s| s.trim().to_owned());
    let mut live_sizes: HashMap<String, (u64, u64)> = HashMap::new();
    if let Some(sizes_raw) = run_mariadb_sql(
        state,
        "SELECT table_schema, COUNT(*), COALESCE(SUM(data_length + index_length), 0) FROM information_schema.TABLES GROUP BY table_schema",
    )
    .await
    {
        for line in sizes_raw.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 3 {
                let tables = cols[1].parse::<u64>().unwrap_or(0);
                let bytes = cols[2].parse::<u64>().unwrap_or(0);
                live_sizes.insert(cols[0].to_owned(), (bytes, tables));
            }
        }
    }

    for db in &saved_dbs {
        let live = live_sizes.get(&db.name);
        db_rows.push(json!({
            "name": db.name,
            "account": acc_name_by_db.get(&db.name),
            "trashed": db.trashed_at.is_some(),
            "sizeBytes": live.map(|x| x.0),
            "tables": live.map(|x| x.1),
            "drift": if version.is_none() { "unobserved" } else if live.is_some() { "ok" } else { "saved_only" },
        }));
    }

    let total_size_bytes: Option<u64> = version
        .as_ref()
        .map(|_| live_sizes.values().map(|v| v.0).sum());
    let schema_count: Option<u64> = version.as_ref().map(|_| live_sizes.len() as u64);
    let obs_state = if version.is_some() {
        "read"
    } else {
        "unavailable"
    };

    Ok(json!({
        "observed": {
            "state": obs_state,
            "observedAt": version.as_ref().map(|_| observed_at),
            "version": version,
            "status": Value::Null,
            "schemaCount": schema_count,
            "totalSizeBytes": total_size_bytes,
        },
        "saved": {
            "accounts": acc_rows,
            "totals": {
                "accounts": accounts.len(),
                "databases": total_dbs,
                "trashedDatabases": total_trashed,
                "users": total_users,
                "grants": total_grants,
            },
        },
        "databases": db_rows,
        "drift": Value::Null,
    }))
}

/// The result of a `CHECK TABLE`/`REPAIR TABLE` run, from its `Table, Op, Msg_type, Msg_text`
/// rows: `ok`, `repaired`, `corrupt`, `not-supported` or `failed`, with the last message. A failed
/// or empty run is never `ok`.
fn table_result(output: Option<&str>, repair: bool) -> (&'static str, Option<String>) {
    let rows: Vec<Vec<&str>> = output
        .unwrap_or_default()
        .lines()
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .filter(|cols| cols.len() >= 4)
        .collect();
    let Some(last) = rows.last() else {
        return ("failed", None);
    };
    let message = Some(last[3].chars().take(256).collect());
    let result = if rows
        .iter()
        .any(|r| r[2] == "note" && r[3].to_ascii_lowercase().contains("doesn't support"))
    {
        "not-supported"
    } else if last[2] == "status"
        && (last[3] == "OK" || last[3].eq_ignore_ascii_case("Table is already up to date"))
    {
        if repair && rows.len() > 1 {
            "repaired"
        } else {
            "ok"
        }
    } else if repair {
        "failed"
    } else {
        "corrupt"
    };
    (result, message)
}

async fn handle_maintenance(state: &AgentAppState, body: &Value) -> Result<Value> {
    let db = body
        .get("database")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "valid database name is required"))?;
    let (action, repair) = match body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("check")
    {
        "check" => ("CHECK TABLE", false),
        "repair" => ("REPAIR TABLE", true),
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "action must be check or repair",
            ));
        }
    };
    let tables_raw = run_mariadb_sql(
        state,
        &format!(
            "SELECT table_name, engine FROM information_schema.TABLES WHERE table_schema = '{db}'"
        ),
    )
    .await
    .ok_or_else(|| {
        xpanel_err(
            ErrorCode::EngineUnavailable,
            "MariaDB administrative access unavailable",
        )
    })?;
    let mut tables = Vec::new();
    for line in tables_raw.lines().filter(|l| !l.trim().is_empty()) {
        let mut cols = line.split('\t');
        let tname = cols.next().unwrap_or_default().trim();
        let engine = cols
            .next()
            .map(str::trim)
            .filter(|e| !e.is_empty() && *e != "NULL");
        if !tname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            continue;
        }
        let sql = format!("{action} `{db}`.`{tname}`");
        let (result, message) = table_result(run_mariadb_sql(state, &sql).await.as_deref(), repair);
        tables.push(json!({
            "name": tname,
            "engine": engine,
            "result": result,
            "message": message,
        }));
    }
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "database": db,
        "action": if repair { "repair" } else { "check" },
        "tables": tables,
    }))
}

async fn handle_users(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let raw = run_mariadb_sql(
        state,
        "SELECT User, Host FROM mysql.user WHERE User NOT IN ('mariadb.sys', 'mysql', 'root')",
    )
    .await;
    let Some(txt) = raw else {
        return Ok(json!({
            "observed": { "state": "unavailable", "observedAt": Value::Null },
            "users": [],
            "drift": Value::Null,
        }));
    };
    let mut users = Vec::new();
    for line in txt.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 2 {
            users.push(json!({
                "user": cols[0],
                "host": cols[1],
                "account": Value::Null,
                "role": false,
                "grants": [],
                "drift": "observed",
            }));
        }
    }
    Ok(json!({
        "observed": { "state": "read", "observedAt": observed_at },
        "users": users,
        "drift": { "savedOnly": 0, "serverOnly": 0 },
    }))
}

fn is_protected_process_user(user: &str) -> bool {
    matches!(user, "system user" | "event_scheduler" | "root")
}

async fn handle_processes(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let Some(raw) = run_mariadb_sql(state, "SHOW PROCESSLIST").await else {
        return Ok(json!({
            "observed": { "state": "unavailable", "observedAt": Value::Null },
            "processes": Value::Null,
        }));
    };
    let mut processes = Vec::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 7
            && let Ok(id) = cols[0].parse::<u64>()
        {
            let user = cols[1];
            let protected = is_protected_process_user(user);
            processes.push(json!({
                "id": id,
                "user": user,
                "host": cols[2],
                "db": (cols[3] != "NULL" && !cols[3].is_empty()).then_some(cols[3]),
                "command": cols[4],
                "timeSeconds": cols[5].parse::<u64>().unwrap_or(0),
                "threadState": cols[6],
                "protected": protected,
                "protectedReason": protected.then_some("system_thread"),
                "account": Value::Null,
            }));
        }
    }
    Ok(json!({
        "observed": { "state": "read", "observedAt": observed_at },
        "processes": processes,
    }))
}

/// One thread of `SHOW PROCESSLIST`: id, user, db and command.
fn processlist_rows(raw: &str) -> Vec<(u64, String, Option<String>, String)> {
    raw.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            let id = cols.first()?.parse::<u64>().ok()?;
            (cols.len() >= 7).then(|| {
                let db = (cols[3] != "NULL" && !cols[3].is_empty()).then(|| cols[3].to_owned());
                (id, cols[1].to_owned(), db, cols[4].to_owned())
            })
        })
        .collect()
}

/// The thread state after a kill: `absent`, `idle`, `active`, or `unread` when the list cannot be read.
fn kill_after(raw: Option<&str>, id: u64) -> &'static str {
    let Some(raw) = raw else { return "unread" };
    match processlist_rows(raw).into_iter().find(|row| row.0 == id) {
        None => "absent",
        Some(row) if row.3 == "Sleep" => "idle",
        Some(_) => "active",
    }
}

/// Re-reads the exact thread identity, refuses protected threads, and reports only a re-read-proven
/// effect as confirmed.
async fn handle_process_kill(state: &AgentAppState, body: &Value) -> Result<Value> {
    let fields = body.as_object().filter(|o| {
        o.len() == 4
            && ["id", "mode", "user", "db"]
                .iter()
                .all(|k| o.contains_key(*k))
    });
    let invalid = || {
        xpanel_err(
            ErrorCode::Validation,
            "a kill takes exactly id, mode, user and db",
        )
    };
    let fields = fields.ok_or_else(invalid)?;
    let id = fields["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or_else(invalid)?;
    let mode = fields["mode"]
        .as_str()
        .filter(|m| matches!(*m, "query" | "connection"))
        .ok_or_else(invalid)?;
    let user = fields["user"].as_str().ok_or_else(invalid)?;
    let db = match &fields["db"] {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return Err(invalid()),
    };
    let before = run_mariadb_sql(state, "SHOW PROCESSLIST")
        .await
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the database process list could not be read; nothing was killed",
            )
        })?;
    let target = processlist_rows(&before)
        .into_iter()
        .find(|row| row.0 == id && row.1 == user && row.2.as_deref() == db)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Conflict,
                "the database process changed before the kill; read the list again",
            )
        })?;
    if is_protected_process_user(&target.1) {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "this database process is protected",
        ));
    }
    if mode == "query" && target.3 == "Sleep" {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the connection has no running statement",
        ));
    }
    let statement = if mode == "query" {
        "KILL QUERY"
    } else {
        "KILL CONNECTION"
    };
    let accepted = run_mariadb_sql(state, &format!("{statement} {id}"))
        .await
        .is_some();
    let after_raw = run_mariadb_sql(state, "SHOW PROCESSLIST").await;
    let after = kill_after(after_raw.as_deref(), id);
    let proven = accepted && (after == "absent" || (mode == "query" && after == "idle"));
    Ok(json!({
        "id": id,
        "mode": mode,
        "user": user,
        "db": db,
        "outcome": if proven { "confirmed" } else { "attempted" },
        "statementAccepted": accepted,
        "after": after,
        "verificationRequired": !proven,
    }))
}

async fn handle_engines(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let mdb_pkg = dpkg_version(state, &["mariadb-server", "mysql-server"]).await;
    let mdb_unit = systemd_unit_state(state, &["mariadb.service", "mysql.service"]).await;
    let pg_pkg = dpkg_version(state, &["postgresql", "postgresql-16", "postgresql-15"]).await;
    let pg_unit = systemd_unit_state(state, &["postgresql.service"]).await;
    let redis_pkg = dpkg_version(state, &["redis-server", "valkey"]).await;
    let redis_unit =
        systemd_unit_state(state, &["redis-server.service", "valkey-server.service"]).await;
    let mongo_pkg = dpkg_version(state, &["mongodb-org-server", "mongodb"]).await;
    let mongo_unit = systemd_unit_state(state, &["mongod.service"]).await;

    let entry = |pkg: Option<(String, String)>, unit: Option<(String, String, String)>| {
        json!({
            "installed": pkg.is_some(),
            "package": pkg.as_ref().map(|(n, v)| json!({ "name": n, "version": v })),
            "service": unit.as_ref().map(|(u, a, e)| json!({ "unit": u, "active": a, "enabled": e })),
        })
    };

    Ok(json!({
        "observedAt": observed_at,
        "packages": if first_bin(&["/usr/bin/dpkg-query"]).is_some() { "read" } else { "unavailable" },
        "products": {
            "mariadb": entry(mdb_pkg, mdb_unit),
            "postgresql": entry(pg_pkg, pg_unit),
            "redis": entry(redis_pkg, redis_unit),
            "mongodb": entry(mongo_pkg, mongo_unit),
        },
        "redisConfig": Value::Null,
        "mongodbConfig": Value::Null,
    }))
}

async fn handle_servers(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let accounts = state.store.list_account_records()?;
    let mut saved_mdb = 0usize;
    let mut saved_pg = 0usize;
    for acc in accounts {
        for db in state.store.list_databases(&acc.account.id)? {
            if db.engine == "postgresql" {
                saved_pg += 1;
            } else {
                saved_mdb += 1;
            }
        }
    }
    let mdb_unit = systemd_unit_state(state, &["mariadb.service", "mysql.service"]).await;
    let mdb_ver = run_mariadb_sql(state, "SELECT VERSION()")
        .await
        .map(|s| s.trim().to_owned());
    let pg_unit = systemd_unit_state(state, &["postgresql.service"]).await;

    Ok(json!({
        "engines": [
            {
                "engine": "mariadb",
                "label": "MariaDB",
                "savedDatabases": saved_mdb,
                "service": mdb_unit.as_ref().map(|(u, a, _)| json!({ "state": a, "unit": u })),
                "configuration": { "protocol": "unix+tcp", "socket": "/run/mysqld/mysqld.sock" },
                "observed": {
                    "state": if mdb_ver.is_some() { "read" } else { "unavailable" },
                    "observedAt": mdb_ver.as_ref().map(|_| observed_at.clone()),
                    "version": mdb_ver,
                    "variables": Value::Null,
                },
            },
            {
                "engine": "postgresql",
                "label": "PostgreSQL",
                "savedDatabases": saved_pg,
                "service": pg_unit.as_ref().map(|(u, a, _)| json!({ "state": a, "unit": u })),
                "configuration": Value::Null,
                "observed": {
                    "state": if pg_unit.is_some() { "read" } else { "unavailable" },
                    "observedAt": pg_unit.as_ref().map(|_| observed_at),
                    "version": Value::Null,
                    "variables": Value::Null,
                },
            }
        ],
    }))
}

async fn handle_postgresql(state: &AgentAppState) -> Result<Value> {
    let installed = first_bin(&["/usr/bin/psql", "/bin/psql"]).is_some();
    let unit = systemd_unit_state(state, &["postgresql.service"]).await;
    let running = unit.as_ref().is_some_and(|(_, a, _)| a == "active");
    let accounts = state.store.list_account_records()?.len();
    let version = if running {
        crate::postgres::psql(&state.executor, "SHOW server_version;")
            .await
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    Ok(json!({
        "installed": installed,
        "running": running,
        "version": version,
        "accounts": accounts,
        "clientFile": "/root/.pgpass",
    }))
}

/// The packages and systemd units of each database daemon the service pages show.
fn engine_packages_and_units(
    engine: &str,
) -> Result<(&'static [&'static str], &'static [&'static str])> {
    Ok(match engine {
        "redis" => (
            &["redis-server", "valkey"],
            &[
                "redis-server.service",
                "valkey-server.service",
                "redis.service",
                "valkey.service",
            ],
        ),
        "mongodb" => (&["mongodb-org-server", "mongodb"], &["mongod.service"]),
        "postgresql" => (
            &["postgresql", "postgresql-16", "postgresql-15"],
            &["postgresql.service"],
        ),
        "mysql" | "mariadb" => (
            &["mariadb-server", "mysql-server"],
            &["mariadb.service", "mysql.service"],
        ),
        _ => return Err(xpanel_err(ErrorCode::NotFound, "unknown database engine")),
    })
}

async fn handle_service_panel(state: &AgentAppState, svc_rest: &str) -> Result<Value> {
    let (engine, tail) = match svc_rest.split_once('/') {
        Some((e, t)) => (e, Some(t)),
        None => (svc_rest, None),
    };
    if tail.is_some() {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            format!("database service route GET {svc_rest} not found"),
        ));
    }
    let (pkgs, units) = engine_packages_and_units(engine)?;
    let pkg = dpkg_version(state, pkgs).await;
    let unit = systemd_unit_state(state, units).await;
    let (settings, facts) = service_settings(state, engine).await;
    let running = unit.as_ref().is_some_and(|(_, a, _)| a == "active");
    let version = pkg.as_ref().map(|(_, v)| v.clone());
    let live = Box::pin(engine_facts(engine, running, version.clone())).await;
    Ok(json!({
        // Every daemon's unit, settings form, files, keys, backups, version switch, PostgreSQL
        // data move and MongoDB access control, databases and users are managed.
        "actions": {
            "control": unit.is_some(),
            "settings": pkg.is_some() && unit.is_some(),
            "manage": pkg.is_some() && unit.is_some(),
        },
        "settings": settings,
        "config": { "facts": facts },
        "installed": pkg.is_some(),
        "version": version,
        "passwordConfigured": live.password,
        "admin": live.admin,
        "backups": live.backups,
        "pendingRestart": [],
        "service": unit.as_ref().map(|(u, a, e)| json!({ "unit": u, "active": a, "enabled": e })),
        "runtime": live.runtime,
    }))
}

struct EngineFacts {
    password: Value,
    admin: Value,
    backups: Value,
    runtime: Value,
}

/// What the engine's own files and daemon tell: a Redis password and INFO, MongoDB's saved
/// administrator, and each engine's backups.
async fn engine_facts(engine: &str, running: bool, version: Option<String>) -> EngineFacts {
    let mut facts = EngineFacts {
        password: Value::Bool(
            engine == "mysql" && Path::new("/etc/xpanel/mariadb-admin.cnf").exists(),
        ),
        admin: Value::Null,
        backups: json!([]),
        runtime: json!({
            "state": if running { "running" } else { "unavailable" },
            "version": version,
        }),
    };
    if engine == "redis" {
        let text = first_existing(crate::db_services::REDIS_CONFIGS)
            .and_then(|p| std::fs::read_to_string(p).ok());
        let (configured, live, rows) = crate::db_redis::view(text.as_deref(), running).await;
        facts.password = json!(configured);
        facts.backups = json!(rows);
        if live["state"] == "read" {
            facts.runtime = live;
        }
    } else if engine == "mongodb" {
        facts.admin = json!(if crate::db_mongodb::admin_present() {
            "present"
        } else {
            "absent"
        });
        facts.backups = json!(crate::db_mongodb::backups());
        if running {
            facts.runtime = crate::db_mongodb::runtime().await;
        }
    }
    facts
}

/// `name<TAB>value[<TAB>unit]` rows as `{ name: { value, unit } }`.
fn settings_rows(out: &str) -> Value {
    let rows: serde_json::Map<String, Value> = out
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let name = cols.next()?.trim().to_ascii_lowercase();
            let value = cols.next()?.trim();
            let unit = cols.next().map(str::trim).filter(|u| !u.is_empty());
            (!name.is_empty()).then(|| (name, json!({ "value": value, "unit": unit })))
        })
        .collect();
    Value::Object(rows)
}

/// The live values the settings form shows: server variables for MariaDB and PostgreSQL, the
/// configuration file for Redis and MongoDB. A value that cannot be read is absent, never a default.
async fn service_settings(state: &AgentAppState, engine: &str) -> (Value, Value) {
    match engine {
        "mysql" | "mariadb" => {
            let sql = "SHOW GLOBAL VARIABLES WHERE Variable_name IN ('port', 'bind_address', 'max_connections', 'skip_networking')";
            let rows = run_mariadb_sql(state, sql).await;
            (rows.map_or(Value::Null, |r| settings_rows(&r)), Value::Null)
        }
        "postgresql" => {
            let sql = "SELECT name, setting, coalesce(unit, '') FROM pg_settings WHERE name IN ('port', 'max_connections', 'shared_buffers', 'work_mem', 'maintenance_work_mem', 'effective_cache_size', 'log_min_duration_statement')";
            let rows = crate::postgres::psql(&state.executor, sql).await.ok();
            (rows.map_or(Value::Null, |r| settings_rows(&r)), Value::Null)
        }
        "redis" => {
            let text = first_existing(&[
                "/etc/valkey/valkey.conf",
                "/etc/redis/redis.conf",
                "/etc/redis.conf",
            ])
            .and_then(|p| std::fs::read_to_string(p).ok());
            let facts = text.map_or(Value::Null, |t| {
                let get = |k: &str| config_value(&t, None, k);
                json!({
                    "port": get("port").and_then(|p| p.parse::<u16>().ok()),
                    "maxmemory": get("maxmemory"),
                    "maxmemoryPolicy": get("maxmemory-policy"),
                    "appendOnly": get("appendonly"),
                    "bind": get("bind").map(|b| b.split_whitespace().map(str::to_owned).collect::<Vec<_>>()),
                })
            });
            (Value::Null, facts)
        }
        "mongodb" => {
            let facts = std::fs::read_to_string("/etc/mongod.conf")
                .ok()
                .map_or(Value::Null, |t| {
                    json!({
                        "port": config_value(&t, Some("net"), "port").and_then(|p| p.parse::<u16>().ok()),
                        "bindIp": config_value(&t, Some("net"), "bindIp"),
                        "authorization": config_value(&t, Some("security"), "authorization"),
                    })
                });
            (Value::Null, facts)
        }
        _ => (Value::Null, Value::Null),
    }
}

const MAX_SERVICE_FILE_BYTES: usize = 1024 * 1024;
const LOG_TAIL_LINES: &str = "200";

/// The first configuration file of `candidates` that exists.
fn first_existing(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| (*p).to_owned())
}

/// The value of the first active `keyword value` line of a redis.conf, or of `key:` under
/// `section:` in a mongod.conf.
pub fn config_value(text: &str, section: Option<&str>, key: &str) -> Option<String> {
    let mut inside = section.is_none();
    let mut found = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = section {
            if !line.starts_with(char::is_whitespace) {
                inside = trimmed.strip_suffix(':') == Some(sec);
                continue;
            }
            if inside && let Some(v) = trimmed.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
                found = Some(v.trim().trim_matches(['"', '\'']).to_owned());
            }
        } else if let Some((k, v)) = trimmed.split_once(char::is_whitespace)
            && k == key
        {
            // A later line wins in redis.conf.
            found = Some(v.trim().trim_matches('"').to_owned());
        }
    }
    found.filter(|v| !v.is_empty())
}

/// Logs are read only under these roots, so a configured path cannot reach another file.
pub(crate) fn reviewed_log(path: &str) -> bool {
    Path::new(path).is_absolute()
        && !path.contains("/../")
        && [
            "/var/log/mysql/",
            "/var/log/mariadb/",
            "/var/lib/mysql/",
            "/var/log/postgresql/",
            "/var/lib/pgsql/",
            "/var/lib/postgresql/",
            "/var/log/redis/",
            "/var/log/valkey/",
            "/var/log/mongodb/",
        ]
        .iter()
        .any(|root| path.starts_with(root))
}

pub(crate) async fn postgres_setting(state: &AgentAppState, sql: &str) -> Option<String> {
    crate::postgres::psql(&state.executor, sql)
        .await
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The newest `*.log` file directly in `dir`.
pub(crate) fn newest_log(dir: &str) -> Option<String> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p.display().to_string())
}

/// The log file PostgreSQL writes now: the collector's, or on Debian the cluster's own file.
pub(crate) async fn postgresql_log_path(state: &AgentAppState) -> Option<String> {
    match postgres_setting(state, "SELECT pg_current_logfile()").await {
        Some(p) if p.starts_with('/') => Some(p),
        Some(p) => postgres_setting(state, "SHOW data_directory")
            .await
            .map(|d| format!("{d}/{p}")),
        None => newest_log("/var/log/postgresql").or_else(|| newest_log("/var/lib/pgsql/data/log")),
    }
}

/// A daemon log line without control characters or anything that looks like a credential.
pub fn redact_log_line(line: &str) -> String {
    use std::sync::OnceLock;
    static PATTERNS: OnceLock<[(regex::Regex, &str); 5]> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        let re = |p: &str| regex::Regex::new(p).expect("valid redaction pattern");
        [
            (re(r#"SCRAM-SHA-256\$[^\s"',]*"#), "[REDACTED]"),
            (re(r"md5[0-9a-f]{32}"), "[REDACTED]"),
            (re(r"(?i)(PASSWORD\s+)'[^']*'"), "${1}'[REDACTED]'"),
            (
                re(r"(?i)(IDENTIFIED\s+(?:BY|(?:VIA|WITH)\s+\w+\s+(?:USING|AS|BY))\s+)'[^']*'"),
                "${1}'[REDACTED]'",
            ),
            (
                re(r#"(?i)((?:pwd|password)"?\s*[:=]\s*)"[^"]*""#),
                "${1}\"[REDACTED]\"",
            ),
        ]
    });
    let mut out: String = line
        .chars()
        .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
        .collect();
    for (re, with) in patterns {
        out = re.replace_all(&out, *with).into_owned();
    }
    out.chars().take(2000).collect()
}

/// `GET services/{engine}/config|hba|log`: the engine's configuration file (with the revision a
/// later save would name) or the tail of its error log, read from the host. Read-only.
async fn service_file(state: &AgentAppState, svc_rest: &str) -> Result<Value> {
    let (engine, kind) = svc_rest.rsplit_once('/').unwrap_or_default();
    let debian = state.os.family == OsFamily::Debian;
    let path = match (engine, kind) {
        ("mysql" | "mariadb", "config") => first_existing(&[
            "/etc/mysql/mariadb.conf.d/50-server.cnf",
            "/etc/my.cnf.d/mariadb-server.cnf",
            "/etc/my.cnf",
        ]),
        ("mysql" | "mariadb", "log") => match run_mariadb_sql(state, "SELECT @@log_error").await {
            Some(p) if p.trim().starts_with('/') => Some(p.trim().to_owned()),
            _ if debian => Some("/var/log/mysql/error.log".to_owned()),
            _ => Some("/var/log/mariadb/mariadb.log".to_owned()),
        },
        ("postgresql", "config") => postgres_setting(state, "SHOW config_file").await,
        ("postgresql", "hba") => postgres_setting(state, "SHOW hba_file").await,
        ("postgresql", "log") => postgresql_log_path(state).await,
        ("redis", "config") => first_existing(&[
            "/etc/valkey/valkey.conf",
            "/etc/redis/redis.conf",
            "/etc/redis.conf",
        ]),
        ("redis", "log") => first_existing(&[
            "/etc/valkey/valkey.conf",
            "/etc/redis/redis.conf",
            "/etc/redis.conf",
        ])
        .and_then(|c| std::fs::read_to_string(c).ok())
        .and_then(|t| config_value(&t, None, "logfile"))
        .or_else(|| Some("/var/log/redis/redis-server.log".to_owned())),
        ("mongodb", "config") => first_existing(&["/etc/mongod.conf"]),
        ("mongodb", "log") => std::fs::read_to_string("/etc/mongod.conf")
            .ok()
            .and_then(|t| config_value(&t, Some("systemLog"), "path"))
            .or_else(|| Some("/var/log/mongodb/mongod.log".to_owned())),
        ("redis" | "mongodb" | "postgresql" | "mysql" | "mariadb", _) => {
            return Err(xpanel_err(
                ErrorCode::NotFound,
                "this engine has no such file",
            ));
        }
        _ => return Err(xpanel_err(ErrorCode::NotFound, "unknown database engine")),
    };
    let unavailable = |what: &str| {
        host_gated(format!(
            "the {engine} {what} could not be located on this server"
        ))
    };
    let path = path.ok_or_else(|| {
        unavailable(if kind == "log" {
            "log"
        } else {
            "configuration file"
        })
    })?;
    if kind == "log" {
        if !reviewed_log(&path) {
            return Err(host_gated(format!(
                "the {engine} log {path} is outside the reviewed log folders"
            )));
        }
        let out = state
            .executor
            .run_command(&[
                "/usr/bin/tail".to_owned(),
                "-n".to_owned(),
                LOG_TAIL_LINES.to_owned(),
                "--".to_owned(),
                path.clone(),
            ])
            .await?;
        if !out.ok {
            return Err(host_gated(format!(
                "the {engine} log {path} could not be read"
            )));
        }
        let lines: Vec<String> = out.stdout.lines().map(redact_log_line).collect();
        return Ok(json!({ "path": path, "lines": lines, "observedAt": now_iso_millis_utc() }));
    }
    let text = state
        .executor
        .read_file(&path)
        .await?
        .ok_or_else(|| unavailable("configuration file"))?;
    if text.len() > MAX_SERVICE_FILE_BYTES {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{path} is larger than 1 MiB"),
        ));
    }
    // The editor never holds a credential; a save puts the hidden lines back. MariaDB's editor
    // writes xPanel's own drop-in, which holds none.
    let text = if engine == "mysql" || engine == "mariadb" {
        text
    } else {
        crate::db_services::hide_secrets(engine, &text)
    };
    Ok(json!({
        "path": path,
        "revision": sha256_hex(text.as_bytes()),
        "lines": text.lines().count(),
        "text": text,
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_files_read_the_configured_log_path() {
        let redis =
            "logfile /var/log/redis/a.log\n# logfile /x\nlogfile \"/var/log/redis/b.log\"\n";
        assert_eq!(
            config_value(redis, None, "logfile").as_deref(),
            Some("/var/log/redis/b.log")
        );
        let mongo = "storage:\n  dbPath: /var/lib/mongodb\nsystemLog:\n  destination: file\n  path: /var/log/mongodb/mongod.log\nnet:\n  path: /x\n";
        assert_eq!(
            config_value(mongo, Some("systemLog"), "path").as_deref(),
            Some("/var/log/mongodb/mongod.log")
        );
        assert!(reviewed_log("/var/log/mysql/error.log"));
        assert!(!reviewed_log("/etc/shadow"));
        assert!(!reviewed_log("/var/log/mysql/../../etc/shadow"));
        assert_eq!(
            redact_log_line("LOG:  statement: ALTER ROLE x PASSWORD 'hunter2' \u{1b}[0m"),
            "LOG:  statement: ALTER ROLE x PASSWORD '[REDACTED]'  [0m"
        );
        assert_eq!(
            redact_log_line(r#"{"pwd": "s3cret", "v": "SCRAM-SHA-256$4096:abc"}"#),
            r#"{"pwd": "[REDACTED]", "v": "[REDACTED]"}"#
        );
    }

    #[test]
    fn table_result_reports_failures_instead_of_ok() {
        assert_eq!(table_result(None, false), ("failed", None));
        assert_eq!(table_result(Some(""), true).0, "failed");
        assert_eq!(
            table_result(
                Some(
                    "db.t\tcheck\twarning\tTable is marked as crashed\ndb.t\tcheck\terror\tCorrupt\n"
                ),
                false
            ),
            ("corrupt", Some("Corrupt".to_owned()))
        );
        assert_eq!(
            table_result(Some("db.t\tcheck\tstatus\tOK\n"), false),
            ("ok", Some("OK".to_owned()))
        );
        assert_eq!(
            table_result(
                Some("db.t\trepair\twarning\tNumber of rows changed\ndb.t\trepair\tstatus\tOK\n"),
                true
            )
            .0,
            "repaired"
        );
        assert_eq!(
            table_result(
                Some(
                    "db.t\trepair\tnote\tThe storage engine for the table doesn't support repair\n"
                ),
                true
            )
            .0,
            "not-supported"
        );
    }

    #[test]
    fn settings_rows_keep_name_value_and_unit() {
        assert_eq!(
            settings_rows("port\t3306\nshared_buffers\t16384\t8kB\n"),
            json!({
                "port": { "value": "3306", "unit": null },
                "shared_buffers": { "value": "16384", "unit": "8kB" },
            })
        );
    }

    #[test]
    fn kill_after_reads_the_thread_state() {
        let list =
            "7\tapp\tlocalhost\tshop\tSleep\t3\t\n9\tapp\tlocalhost\tNULL\tQuery\t1\tsending\n";
        assert_eq!(kill_after(Some(list), 7), "idle");
        assert_eq!(kill_after(Some(list), 9), "active");
        assert_eq!(kill_after(Some(list), 8), "absent");
        assert_eq!(kill_after(None, 7), "unread");
        assert_eq!(
            processlist_rows(list)[0],
            (
                7,
                "app".to_owned(),
                Some("shop".to_owned()),
                "Sleep".to_owned()
            )
        );
        assert_eq!(processlist_rows(list)[1].2, None);
    }

    #[test]
    fn protected_process_users_are_system_and_admin_threads() {
        for user in ["system user", "event_scheduler", "root"] {
            assert!(is_protected_process_user(user));
        }
        assert!(!is_protected_process_user("alice_app"));
    }
}
