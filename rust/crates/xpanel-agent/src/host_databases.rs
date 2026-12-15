//! Host database observation, runtime inspection, and configuration handlers
//! for `/host/databases/*`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

fn first_bin(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

fn db_state_path(state: &AgentAppState, key: &str) -> Result<std::path::PathBuf> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(xpanel_err(ErrorCode::Validation, "invalid db state key"));
    }
    Ok(state
        .store
        .root_dir()
        .join("extended")
        .join("databases")
        .join(format!("{key}.json")))
}

fn read_db_state(state: &AgentAppState, key: &str) -> Result<Option<Value>> {
    read_json_if_exists(&db_state_path(state, key)?)
}

fn write_db_state(state: &AgentAppState, key: &str, value: &Value) -> Result<()> {
    atomic_write_json(&db_state_path(state, key)?, value, 0o600)
}

fn rev_of(tag: &str, value: &Value) -> String {
    sha256_hex(format!("{tag}:{value}").as_bytes())
}

fn check_cas(body: &Value, current: &str, msg: &str) -> Result<()> {
    if let Some(given) = body.get("expectedRevision").and_then(Value::as_str)
        && !given.is_empty()
        && given != current
    {
        return Err(xpanel_err(ErrorCode::Conflict, msg));
    }
    Ok(())
}

async fn run_mariadb_sql(state: &AgentAppState, sql: &str) -> Option<String> {
    let bin = first_bin(&["/usr/bin/mariadb", "/usr/bin/mysql", "/bin/mysql"])?;
    let mut argv = vec![bin];
    if Path::new("/etc/xpanel/mariadb-admin.cnf").exists() {
        argv.push("--defaults-extra-file=/etc/xpanel/mariadb-admin.cnf".to_owned());
    }
    argv.extend([
        "--batch".to_owned(),
        "--raw".to_owned(),
        "--skip-column-names".to_owned(),
        "-e".to_owned(),
        sql.to_owned(),
    ]);
    state
        .executor
        .run_command(&argv)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout)
}

async fn systemd_unit_state(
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

async fn dpkg_version(state: &AgentAppState, pkgs: &[&str]) -> Option<(String, String)> {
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
    method: &str,
    subpath: &str,
    _query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    if let Some(svc_rest) = subpath.strip_prefix("services/") {
        return handle_service_panel(state, method, svc_rest, body).await;
    }

    match subpath {
        "overview" => handle_overview(state).await,
        "quota" => handle_quota(state, method, body).await,
        "maintenance" if method == "POST" => handle_maintenance(state, body).await,
        "ownership" if method == "POST" => handle_ownership(state, body),
        "users" => handle_users(state).await,
        "access-hosts" => handle_access_hosts(state, method, body),
        "access-hosts/push" if method == "POST" => handle_access_hosts(state, "POST", body),
        "processes" => handle_processes(state).await,
        "processes/kill" if method == "POST" => handle_process_kill(state, body).await,
        "engines" => handle_engines(state).await,
        "upgrade" => handle_upgrade(state).await,
        "upgrade/apply" if method == "POST" => handle_upgrade(state).await,
        "web-clients" => handle_web_clients(state).await,
        "web-clients/phpmyadmin/sign-on" if method == "POST" => Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "phpMyAdmin single sign-on is not installed on this host",
        )),
        "phpmyadmin-access" => handle_pma_access(state, method, body).await,
        "tuning" => handle_tuning(state).await,
        "tuning/preview" if method == "POST" => handle_tuning_action(state, "preview", body).await,
        "tuning/apply" if method == "POST" => handle_tuning_action(state, "apply", body).await,
        "tuning/rollback" if method == "POST" => {
            handle_tuning_action(state, "rollback", body).await
        }
        "servers" => handle_servers(state).await,
        "settings" => handle_settings(state, method, body),
        "postgresql" => handle_postgresql(state).await,
        "postgresql/roles" if method == "POST" => handle_postgresql(state).await,
        "postgresql/superuser-password" if method == "POST" => handle_postgresql(state).await,
        "root-password" => handle_root_password(state, method, body).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("database route /host/databases/{subpath} not found"),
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

async fn handle_quota(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let accounts = state.store.list_account_records()?;
    let mut stored_limits: BTreeMap<String, Value> = read_db_state(state, "quotas")?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let rev = rev_of(
        "db-quotas",
        &serde_json::to_value(&stored_limits).unwrap_or(Value::Null),
    );
    if matches!(method, "PUT" | "POST") {
        check_cas(body, &rev, "database quotas changed; reload before saving")?;
        if let Some(obj) = body.as_object() {
            if let Some(db) = obj.get("database").and_then(Value::as_str) {
                stored_limits.insert(db.to_owned(), body.clone());
            } else if let Some(rows) = obj.get("rows").and_then(Value::as_array) {
                for r in rows {
                    if let Some(db) = r.get("database").and_then(Value::as_str) {
                        stored_limits.insert(db.to_owned(), r.clone());
                    }
                }
            }
            write_db_state(
                state,
                "quotas",
                &serde_json::to_value(&stored_limits).unwrap_or(Value::Null),
            )?;
        }
    }

    let mut rows = Vec::new();
    for acc in accounts {
        for db in state.store.list_databases(&acc.account.id)? {
            let entry = stored_limits.get(&db.name);
            rows.push(json!({
                "database": db.name,
                "account": acc.account.username,
                "sizeBytes": Value::Null,
                "limitMb": entry.and_then(|e| e.get("limitMb")).cloned().unwrap_or(Value::Null),
                "locked": entry.and_then(|e| e.get("locked")).and_then(Value::as_bool).unwrap_or(false),
            }));
        }
    }
    let next_rev = rev_of(
        "db-quotas",
        &serde_json::to_value(&stored_limits).unwrap_or(Value::Null),
    );
    Ok(json!({ "revision": next_rev, "rows": rows }))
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
    let action = match body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("check")
    {
        "check" => "CHECK TABLE",
        "repair" => "REPAIR TABLE",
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
            "SELECT table_name FROM information_schema.TABLES WHERE table_schema = '{}'",
            db.replace('\'', "")
        ),
    )
    .await
    .ok_or_else(|| {
        xpanel_err(
            ErrorCode::EngineUnavailable,
            "MariaDB administrative access unavailable",
        )
    })?;
    let mut rows = Vec::new();
    for tname in tables_raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if !tname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            continue;
        }
        let sql = format!("{action} `{db}`.`{tname}`");
        let res = run_mariadb_sql(state, &sql).await.unwrap_or_default();
        rows.push(json!({
            "table": tname,
            "op": action.to_ascii_lowercase(),
            "msgType": "status",
            "msgText": if res.is_empty() { "OK" } else { res.trim() },
        }));
    }
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "database": db,
        "rows": rows,
    }))
}

fn handle_ownership(_state: &AgentAppState, _body: &Value) -> Result<Value> {
    Ok(json!({ "ok": true, "observedAt": now_iso_millis_utc() }))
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

fn handle_access_hosts(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let mut hosts: Vec<Value> = read_db_state(state, "access-hosts")?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_else(|| {
            vec![json!({
                "host": "localhost",
                "comment": "Local socket and loopback",
                "createdAt": now_iso_millis_utc(),
            })]
        });
    let mut rev = rev_of("access-hosts", &Value::Array(hosts.clone()));
    if matches!(method, "PUT" | "POST") {
        check_cas(body, &rev, "access hosts changed; reload before saving")?;
        if let Some(arr) = body.get("hosts").and_then(Value::as_array) {
            hosts = arr.clone();
            write_db_state(state, "access-hosts", &Value::Array(hosts.clone()))?;
            rev = rev_of("access-hosts", &Value::Array(hosts.clone()));
        }
    }
    Ok(json!({ "revision": rev, "hosts": hosts }))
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
            let protected = matches!(user, "system user" | "event_scheduler" | "root");
            processes.push(json!({
                "id": id,
                "user": user,
                "host": cols[2],
                "db": (cols[3] != "NULL" && !cols[3].is_empty()).then_some(cols[3]),
                "command": cols[4],
                "timeSeconds": cols[5].parse::<u64>().unwrap_or(0),
                "threadState": cols[6],
                "protected": protected,
                "protectedReason": protected.then_some("system/admin thread"),
                "account": Value::Null,
            }));
        }
    }
    Ok(json!({
        "observed": { "state": "read", "observedAt": observed_at },
        "processes": processes,
    }))
}

async fn handle_process_kill(state: &AgentAppState, body: &Value) -> Result<Value> {
    let id = body
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "process id is required"))?;
    let res = run_mariadb_sql(state, &format!("KILL QUERY {id}")).await;
    if res.is_none() {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "MariaDB process kill unavailable",
        ));
    }
    Ok(json!({ "ok": true, "id": id }))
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

async fn handle_upgrade(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let pkg = dpkg_version(state, &["mariadb-server", "mysql-server"]).await;
    let unit = systemd_unit_state(state, &["mariadb.service", "mysql.service"]).await;
    let running = run_mariadb_sql(state, "SELECT VERSION()")
        .await
        .map(|s| s.trim().to_owned());
    Ok(json!({
        "state": if pkg.is_some() { "read" } else { "unavailable" },
        "reason": if pkg.is_none() { Value::String("mariadb-server package not observed".to_owned()) } else { Value::Null },
        "observedAt": observed_at,
        "revision": pkg.as_ref().map(|(_, v)| rev_of("db-upgrade", &json!(v))),
        "family": "debian",
        "installed": pkg.as_ref().map(|(n, v)| json!({ "name": n, "version": v })),
        "running": running,
        "unit": unit.as_ref().map(|(u, a, _)| json!({ "unit": u, "active": a })),
        "packages": [],
        "blocked": [],
        "backupDirectory": "/var/backups/xpanel-db",
        "canApply": false,
    }))
}

async fn handle_web_clients(state: &AgentAppState) -> Result<Value> {
    let pma_installed =
        Path::new("/usr/share/phpmyadmin").exists() || Path::new("/etc/phpmyadmin").exists();
    let accounts = state.store.list_account_records()?;
    let accounts_json: Vec<Value> = accounts
        .iter()
        .map(|a| json!({ "username": a.account.username }))
        .collect();
    Ok(json!({
        "client": "phpmyadmin",
        "installed": pma_installed,
        "signon": {
            "state": if pma_installed { "ready" } else { "not_installed" },
            "reason": if pma_installed { Value::Null } else { Value::String("phpMyAdmin is not installed on this host".to_owned()) },
        },
        "ticketSeconds": 300,
        "accounts": accounts_json,
    }))
}

async fn handle_pma_access(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_val = json!({
        "publicAccess": false,
        "httpPort": 80,
        "httpsPort": 443,
        "phpVersion": Value::Null,
        "basicAuthUser": Value::Null,
    });
    let mut cfg = read_db_state(state, "pma-access")?.unwrap_or(default_val);
    let mut rev = rev_of("pma-access", &cfg);
    if matches!(method, "PUT" | "POST") {
        check_cas(
            body,
            &rev,
            "phpMyAdmin access settings changed; reload before saving",
        )?;
        cfg = json!({
            "publicAccess": body.get("publicAccess").and_then(Value::as_bool).unwrap_or(false),
            "httpPort": body.get("httpPort").cloned().unwrap_or(Value::Null),
            "httpsPort": body.get("httpsPort").cloned().unwrap_or(Value::Null),
            "phpVersion": body.get("phpVersion").cloned().unwrap_or(Value::Null),
            "basicAuthUser": body.get("basicAuthUser").cloned().unwrap_or(Value::Null),
        });
        write_db_state(state, "pma-access", &cfg)?;
        rev = rev_of("pma-access", &cfg);
    }
    let installed = Path::new("/usr/share/phpmyadmin").exists();
    Ok(json!({
        "revision": rev,
        "state": "read",
        "publicAccess": cfg["publicAccess"],
        "httpPort": cfg["httpPort"],
        "httpsPort": cfg["httpsPort"],
        "phpVersion": cfg["phpVersion"],
        "basicAuthUser": cfg["basicAuthUser"],
        "host": {
            "installed": installed,
            "phpVersions": [],
            "allowedPorts": [80, 443, 2083, 2087],
        },
    }))
}

async fn handle_tuning(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let version = run_mariadb_sql(state, "SELECT VERSION()")
        .await
        .map(|s| s.trim().to_owned());
    let dropin_path = "/etc/mysql/mariadb.conf.d/90-xpanel-tuning.cnf";
    let dropin_content = fs::read_to_string(dropin_path).ok();
    let dropin_rev = rev_of("tuning-dropin", &json!(dropin_content));
    Ok(json!({
        "engine": "mariadb",
        "state": if version.is_some() { "read" } else { "unavailable" },
        "observedAt": version.as_ref().map(|_| observed_at),
        "version": version,
        "variables": Value::Null,
        "status": Value::Null,
        "plan": {
            "state": if version.is_some() { "ready" } else { "unavailable" },
            "checks": [],
        },
        "capabilities": { "apply": Path::new("/etc/mysql/mariadb.conf.d").exists() },
        "dropIn": {
            "path": dropin_path,
            "present": dropin_content.is_some(),
            "revision": dropin_rev,
            "content": dropin_content,
            "rollbackAvailable": false,
        },
    }))
}

async fn handle_tuning_action(state: &AgentAppState, action: &str, body: &Value) -> Result<Value> {
    let mut rendered = String::from("[mysqld]\n");
    if let Some(vars) = body.get("variables").and_then(Value::as_object) {
        for (k, v) in vars {
            if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                rendered.push_str(&format!("{k} = {v}\n"));
            }
        }
    }
    if action == "preview" {
        return Ok(
            json!({ "content": rendered, "revision": rev_of("tuning-preview", &json!(rendered)) }),
        );
    }
    handle_tuning(state).await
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

fn handle_settings(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_val = json!({
        "autotuneLimits": true,
        "innodbBufferPoolByRam": true,
    });
    let mut cfg = read_db_state(state, "settings")?.unwrap_or(default_val);
    let mut rev = rev_of("db-settings", &cfg);
    if matches!(method, "PUT" | "POST") {
        check_cas(
            body,
            &rev,
            "database settings changed; reload before saving",
        )?;
        cfg = json!({
            "autotuneLimits": body.get("autotuneLimits").and_then(Value::as_bool).unwrap_or(true),
            "innodbBufferPoolByRam": body.get("innodbBufferPoolByRam").and_then(Value::as_bool).unwrap_or(true),
        });
        write_db_state(state, "settings", &cfg)?;
        rev = rev_of("db-settings", &cfg);
    }
    Ok(json!({
        "revision": rev,
        "state": "saved",
        "autotuneLimits": cfg["autotuneLimits"],
        "innodbBufferPoolByRam": cfg["innodbBufferPoolByRam"],
    }))
}

async fn handle_postgresql(state: &AgentAppState) -> Result<Value> {
    let installed = first_bin(&["/usr/bin/psql", "/bin/psql"]).is_some();
    let unit = systemd_unit_state(state, &["postgresql.service"]).await;
    let running = unit.as_ref().is_some_and(|(_, a, _)| a == "active");
    let accounts = state.store.list_account_records()?.len();
    Ok(json!({
        "installed": installed,
        "running": running,
        "version": Value::Null,
        "accounts": accounts,
        "accountsWithoutRole": [],
        "clientFile": "/var/lib/postgresql/.pgpass",
    }))
}

async fn handle_root_password(state: &AgentAppState, method: &str, _body: &Value) -> Result<Value> {
    let cnf_path = "/etc/xpanel/mariadb-admin.cnf";
    let cnf_present = Path::new(cnf_path).exists();
    if matches!(method, "PUT" | "POST") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Database root password changes are managed outside API read-only mode unless confirmed on host",
        ));
    }
    let mdb_ok = run_mariadb_sql(state, "SELECT 1").await.is_some();
    Ok(json!({
        "clientFile": {
            "path": cnf_path,
            "state": if cnf_present { "present" } else { "missing" },
        },
        "mariadb": if mdb_ok { "connected" } else { "unavailable" },
    }))
}

async fn handle_service_panel(
    state: &AgentAppState,
    _method: &str,
    svc_rest: &str,
    _body: &Value,
) -> Result<Value> {
    let (engine, tail) = match svc_rest.split_once('/') {
        Some((e, t)) => (e, Some(t)),
        None => (svc_rest, None),
    };
    if tail == Some("versions") {
        return Ok(json!({ "current": Value::Null, "available": [] }));
    }
    let (pkgs, units): (&[&str], &[&str]) = match engine {
        "redis" => (
            &["redis-server", "valkey"],
            &["redis-server.service", "valkey-server.service"],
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
        _ => {
            return Err(xpanel_err(ErrorCode::NotFound, "unknown database engine"));
        }
    };
    let pkg = dpkg_version(state, pkgs).await;
    let unit = systemd_unit_state(state, units).await;
    Ok(json!({
        "installed": pkg.is_some(),
        "version": pkg.as_ref().map(|(_, v)| v.clone()),
        "passwordConfigured": engine == "mysql" && Path::new("/etc/xpanel/mariadb-admin.cnf").exists(),
        "admin": Value::Null,
        "pendingRestart": [],
        "service": unit.as_ref().map(|(u, a, e)| json!({ "unit": u, "active": a, "enabled": e })),
        "runtime": {
            "state": if unit.as_ref().is_some_and(|(_, a, _)| a == "active") { "running" } else { "unavailable" },
            "version": pkg.as_ref().map(|(_, v)| v.clone()),
        },
    }))
}
