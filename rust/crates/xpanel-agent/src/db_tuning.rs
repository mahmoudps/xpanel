//! MariaDB tuning: the observed variables and status counters with advisory checks, and the
//! managed drop-in `95-xpanel-tuning.cnf`. It sorts after `90-xpanel.cnf` (Tweak Settings: SQL),
//! so its values win. A change is written, MariaDB restarts, and the effective values are read
//! back; if any step fails the previous file is put back and MariaDB restarts again.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const DROPIN_DEBIAN: &str = "/etc/mysql/mariadb.conf.d/95-xpanel-tuning.cnf";
const DROPIN_RHEL: &str = "/etc/my.cnf.d/95-xpanel-tuning.cnf";
/// The file kept before each change, so a rollback can restore it (under `server/`).
const ROLLBACK_FILE: &str = "panel/database-tuning-rollback.json";

const VARIABLES: [&str; 8] = [
    "innodb_buffer_pool_size",
    "max_connections",
    "tmp_table_size",
    "max_heap_table_size",
    "table_open_cache",
    "thread_cache_size",
    "slow_query_log",
    "long_query_time",
];
const STATUS: [&str; 17] = [
    "Uptime",
    "Uptime_since_flush_status",
    "Threads_connected",
    "Threads_running",
    "Max_used_connections",
    "Connections",
    "Aborted_connects",
    "Connection_errors_max_connections",
    "Slow_queries",
    "Questions",
    "Innodb_buffer_pool_reads",
    "Innodb_buffer_pool_read_requests",
    "Created_tmp_disk_tables",
    "Created_tmp_tables",
    "Open_tables",
    "Opened_tables",
    "Threads_created",
];

/// The settings the drop-in may hold, in file order: (name, minimum, maximum, whole number).
const BOUNDS: [(&str, f64, f64, bool); 10] = [
    (
        "innodb_buffer_pool_size",
        67_108_864.0,
        549_755_813_888.0,
        true,
    ),
    ("max_connections", 10.0, 10_000.0, true),
    ("tmp_table_size", 1_048_576.0, 4_294_967_296.0, true),
    ("max_heap_table_size", 1_048_576.0, 4_294_967_296.0, true),
    ("table_open_cache", 64.0, 524_288.0, true),
    ("thread_cache_size", 0.0, 16_384.0, true),
    ("innodb_log_file_size", 16_777_216.0, 17_179_869_184.0, true),
    ("query_cache_type", 0.0, 2.0, true),
    ("slow_query_log", 0.0, 1.0, true),
    ("long_query_time", 0.1, 3600.0, false),
];

fn show_sql(kind: &str, names: &[&str]) -> String {
    let list: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
    format!(
        "SHOW GLOBAL {kind} WHERE Variable_name IN ({});",
        list.join(", ")
    )
}

fn dropin_path(family: OsFamily) -> &'static str {
    if family == OsFamily::Rhel {
        DROPIN_RHEL
    } else {
        DROPIN_DEBIAN
    }
}

fn revision_of(content: Option<&str>) -> String {
    sha256_hex(content.unwrap_or_default().as_bytes())
}

/// `name\tvalue` rows into a map; a repeated or unexpected name rejects the whole read.
fn rows<'a>(stdout: &'a str, expected: &[&str]) -> Option<BTreeMap<&'a str, &'a str>> {
    let mut out = BTreeMap::new();
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once('\t')?;
        if !expected.contains(&name) || out.insert(name, value).is_some() {
            return None;
        }
    }
    (out.len() == expected.len()).then_some(out)
}

fn whole(raw: &str) -> Option<u64> {
    (raw.len() <= 16 && !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse().ok())
        .flatten()
}

fn decimal(raw: &str) -> Option<f64> {
    let (int, frac) = raw.split_once('.').unwrap_or((raw, "0"));
    (whole(int).is_some() && frac.len() <= 6 && frac.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse().ok())
        .flatten()
}

fn parse_variables(stdout: &str) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (name, raw) in rows(stdout, &VARIABLES)? {
        let value = match name {
            "slow_query_log" => matches!(raw, "ON" | "OFF").then(|| json!(raw))?,
            "long_query_time" => json!(decimal(raw)?),
            _ => json!(whole(raw)?),
        };
        out.insert(name.to_owned(), value);
    }
    (out["max_connections"].as_u64() > Some(0)).then_some(out)
}

fn parse_status(stdout: &str) -> Option<Map<String, Value>> {
    rows(stdout, &STATUS)?
        .into_iter()
        .map(|(name, raw)| Some((name.to_owned(), json!(whole(raw)?))))
        .collect()
}

/// Advisory checks: counters describe the current status interval, not a workload-specific
/// optimum, so a check only says what to review or sample next.
fn checks(
    variables: Option<&Map<String, Value>>,
    status: Option<&Map<String, Value>>,
) -> Vec<Value> {
    let get = |key: &str| {
        variables
            .and_then(|v| v.get(key))
            .or_else(|| status.and_then(|s| s.get(key)))
    };
    let num = |key: &str| get(key).and_then(Value::as_u64).unwrap_or(0);
    let check = |id: &str, next: &str, keys: &[&str], review: bool| {
        let available = keys.iter().all(|k| get(k).is_some());
        let evidence: Vec<Value> = if available {
            keys.iter()
                .map(|k| json!({ "name": k, "value": get(k) }))
                .collect()
        } else {
            Vec::new()
        };
        json!({
            "id": id,
            "state": if !available { "unavailable" } else if review { "review" } else { "observe" },
            "evidence": evidence,
            "next": if available { next } else { "read-again" },
        })
    };
    vec![
        check(
            "connections",
            "review-connections",
            &[
                "max_connections",
                "Threads_connected",
                "Max_used_connections",
                "Connection_errors_max_connections",
                "Aborted_connects",
            ],
            num("Connection_errors_max_connections") > 0,
        ),
        check(
            "buffer-pool",
            "sample-buffer-pool",
            &[
                "innodb_buffer_pool_size",
                "Innodb_buffer_pool_reads",
                "Innodb_buffer_pool_read_requests",
            ],
            false,
        ),
        check(
            "temporary-tables",
            "sample-temporary-tables",
            &[
                "tmp_table_size",
                "max_heap_table_size",
                "Created_tmp_disk_tables",
                "Created_tmp_tables",
            ],
            num("Created_tmp_disk_tables") > 0,
        ),
        check(
            "slow-log",
            "review-slow-log",
            &["slow_query_log", "long_query_time", "Slow_queries"],
            get("slow_query_log") == Some(&json!("OFF")),
        ),
        check(
            "table-cache",
            "sample-table-cache",
            &["table_open_cache", "Open_tables", "Opened_tables"],
            false,
        ),
        check(
            "thread-cache",
            "sample-thread-cache",
            &["thread_cache_size", "Threads_created", "Connections"],
            false,
        ),
    ]
}

/// Validated settings, keyed and ordered as the drop-in writes them.
pub fn validate_settings(raw: &Value) -> Result<Vec<(&'static str, f64)>> {
    let obj = raw
        .as_object()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "tuning settings must be an object"))?;
    if obj.is_empty() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "at least one tuning setting is required",
        ));
    }
    if let Some(unknown) = obj
        .keys()
        .find(|k| !BOUNDS.iter().any(|b| b.0 == k.as_str()))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("unsupported tuning setting: {unknown}"),
        ));
    }
    let mut out = Vec::new();
    for (name, min, max, integer) in BOUNDS {
        let Some(value) = obj.get(name) else {
            continue;
        };
        let n = value
            .as_f64()
            .filter(|n| n.is_finite() && (!integer || n.fract() == 0.0))
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    format!(
                        "{name} must be {}",
                        if integer {
                            "a whole number"
                        } else {
                            "a number"
                        }
                    ),
                )
            })?;
        if !(min..=max).contains(&n) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("{name} must be between {min} and {max}"),
            ));
        }
        out.push((
            name,
            if integer {
                n
            } else {
                (n * 1000.0).round() / 1000.0
            },
        ));
    }
    Ok(out)
}

pub fn render_dropin(settings: &[(&str, f64)]) -> String {
    let mut out =
        String::from("# Managed by xPanel Database Tuning (95-xpanel-tuning.cnf).\n[mysqld]\n");
    for (name, value) in settings {
        out.push_str(&format!("{name} = {value}\n"));
    }
    out
}

pub fn diff_dropin(current: Option<&str>, proposed: &str) -> (String, bool) {
    if current.unwrap_or_default() == proposed {
        return (String::new(), false);
    }
    let before: Vec<&str> = current.map(|c| c.lines().collect()).unwrap_or_default();
    let after: Vec<&str> = proposed.lines().collect();
    let mut out = vec![
        "--- current/95-xpanel-tuning.cnf".to_owned(),
        "+++ proposed/95-xpanel-tuning.cnf".to_owned(),
    ];
    out.extend(
        before
            .iter()
            .filter(|l| !after.contains(l))
            .map(|l| format!("- {l}")),
    );
    out.extend(
        after
            .iter()
            .filter(|l| !before.contains(l))
            .map(|l| format!("+ {l}")),
    );
    (out.join("\n"), true)
}

/// Compares the values MariaDB reports after the restart with the requested ones, allowing
/// for the rounding the server applies to sizes.
pub fn verify_effective(settings: &[(&str, f64)], stdout: &str) -> std::result::Result<(), String> {
    let observed: BTreeMap<&str, &str> =
        stdout.lines().filter_map(|l| l.split_once('\t')).collect();
    let chunk = observed
        .get("innodb_buffer_pool_chunk_size")
        .and_then(|v| whole(v))
        .filter(|c| *c > 0);
    for (name, expected) in settings {
        let actual = observed
            .get(name)
            .ok_or_else(|| format!("MariaDB did not report the effective value of {name}"))?;
        let ok = match *name {
            "slow_query_log" => matches!(
                (*expected as u64, *actual),
                (1, "ON" | "1") | (0, "OFF" | "0")
            ),
            "query_cache_type" => matches!(
                (*expected as u64, *actual),
                (0, "OFF" | "0") | (1, "ON" | "1") | (2, "DEMAND" | "2")
            ),
            "long_query_time" => decimal(actual).is_some_and(|a| (a - expected).abs() <= 0.001),
            _ => whole(actual).is_some_and(|a| {
                let e = *expected as u64;
                a == e
                    || match *name {
                        "innodb_buffer_pool_size" => chunk.is_some_and(|c| a == e.div_ceil(c) * c),
                        "tmp_table_size" | "max_heap_table_size" => a == e / 1024 * 1024,
                        "innodb_log_file_size" => a == e / 4096 * 4096,
                        _ => false,
                    }
            }),
        };
        if !ok {
            return Err(format!(
                "MariaDB reports {name}={actual} after the restart, not {expected}; another option file may override 95-xpanel-tuning.cnf"
            ));
        }
    }
    Ok(())
}

async fn dropin_state(state: &AgentAppState) -> Result<(String, Option<String>, Option<Value>)> {
    let path = dropin_path(state.os.family).to_owned();
    let content = state.executor.read_file(&path).await?;
    let record = crate::autossl::open_store(state)
        .server_settings()
        .read_value_if_exists(ROLLBACK_FILE)?
        .filter(|r| r["path"] == json!(path));
    Ok((path, content, record))
}

pub async fn read(state: &AgentAppState) -> Result<Value> {
    let sql = |q: String| async move { state.executor.run_mariadb(&q).await.ok() };
    let version = sql("SELECT VERSION();".to_owned())
        .await
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let variables = sql(show_sql("VARIABLES", &VARIABLES))
        .await
        .and_then(|o| parse_variables(&o));
    let status = sql(show_sql("STATUS", &STATUS))
        .await
        .and_then(|o| parse_status(&o));
    let parts = [version.is_some(), variables.is_some(), status.is_some()];
    let read_state = if parts.iter().all(|p| *p) {
        "read"
    } else if parts.iter().any(|p| *p) {
        "partial"
    } else {
        "unavailable"
    };
    let checks = checks(variables.as_ref(), status.as_ref());
    let plan_ready = checks.iter().any(|c| c["state"] != "unavailable");
    let (path, content, record) = dropin_state(state).await?;
    Ok(json!({
        "engine": "mariadb",
        "state": read_state,
        "observedAt": now_iso_millis_utc(),
        "version": version,
        "variables": variables,
        "status": status,
        "plan": {
            "kind": "advisory",
            "state": if plan_ready { "ready" } else { "unavailable" },
            "checks": checks,
        },
        "capabilities": { "apply": read_state != "unavailable" },
        "dropIn": {
            "path": path,
            "present": content.is_some(),
            "revision": revision_of(content.as_deref()),
            "content": content,
            "rollbackAvailable": record.is_some(),
        },
    }))
}

pub async fn preview(state: &AgentAppState, body: &Value) -> Result<Value> {
    let settings = validate_settings(body.get("settings").unwrap_or(&Value::Null))?;
    let (path, content, record) = dropin_state(state).await?;
    let proposed = render_dropin(&settings);
    let (diff, changed) = diff_dropin(content.as_deref(), &proposed);
    Ok(json!({
        "path": path,
        "currentRevision": revision_of(content.as_deref()),
        "currentContent": content,
        "proposedContent": proposed,
        "diff": diff,
        "changed": changed,
        "settings": settings.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect::<Map<_, _>>(),
        "rollbackAvailable": record.is_some(),
    }))
}

fn expected_revision(body: &Value, keys: &[&str]) -> Result<String> {
    body.as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .and_then(|o| o["expectedRevision"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("exactly {} are required", keys.join(" and ")),
            )
        })
}

async fn write_dropin(state: &AgentAppState, path: &str, content: Option<&str>) -> Result<()> {
    match content {
        Some(text) => {
            state
                .executor
                .write_file(path, text, 0o644, "root", "root")
                .await
        }
        None => state.executor.remove_path(path).await,
    }
}

/// Config test, restart and a health check; with `expected`, also the effective values.
async fn restart_and_verify(
    state: &AgentAppState,
    expected: Option<&[(&str, f64)]>,
) -> std::result::Result<(), String> {
    // Like the compiler's config test: where the server binary is elsewhere, the restart and
    // the read-back below are the check.
    let binary = crate::compiler::MARIADB_SERVER_BINARY;
    if Path::new(binary).exists() {
        let test = state
            .executor
            .run_command(&[binary.to_owned(), "--verbose".into(), "--help".into()])
            .await
            .map_err(|e| e.message)?;
        if !test.ok {
            let first = test.stderr.lines().next().unwrap_or("").chars().take(200);
            return Err(format!(
                "MariaDB rejected the configuration: {}",
                first.collect::<String>()
            ));
        }
    }
    let unit =
        crate::host_databases::systemd_unit_state(state, &["mariadb.service", "mysql.service"])
            .await
            .map_or_else(|| "mariadb.service".to_owned(), |(u, _, _)| u);
    let restarted = state
        .executor
        .for_unit_job()
        .run_command(&[
            "/usr/bin/systemctl".into(),
            "restart".into(),
            "--".into(),
            unit,
        ])
        .await
        .is_ok_and(|r| r.ok);
    if !restarted {
        return Err("MariaDB failed to restart".to_owned());
    }
    let mut answered = false;
    for _ in 0..20 {
        if state
            .executor
            .run_mariadb("SELECT 1;")
            .await
            .is_ok_and(|o| o.trim() == "1")
        {
            answered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    if !answered {
        return Err("MariaDB did not answer after the restart".to_owned());
    }
    let Some(settings) = expected else {
        return Ok(());
    };
    let mut names: Vec<&str> = BOUNDS.iter().map(|b| b.0).collect();
    names.push("innodb_buffer_pool_chunk_size");
    let out = state
        .executor
        .run_mariadb(&show_sql("VARIABLES", &names))
        .await
        .map_err(|_| "the effective MariaDB values could not be read".to_owned())?;
    verify_effective(settings, &out)
}

/// A failed change: the previous file goes back; the reply says whether MariaDB came back.
async fn restore_after(
    state: &AgentAppState,
    path: &str,
    previous: Option<&str>,
    reason: String,
) -> XpanelError {
    let restored = write_dropin(state, path, previous).await.is_ok()
        && restart_and_verify(state, None).await.is_ok();
    let mut detail = BTreeMap::new();
    detail.insert("restored".to_owned(), json!(restored));
    detail.insert("stateChanged".to_owned(), json!(!restored));
    if !restored {
        detail.insert("verificationRequired".to_owned(), json!(true));
    }
    XpanelError::with_detail(ErrorCode::ConfigTestFailed, reason, detail)
}

pub async fn apply(state: &AgentAppState, body: &Value) -> Result<Value> {
    let expected = expected_revision(body, &["settings", "expectedRevision"])?;
    let settings = validate_settings(&body["settings"])?;
    state.executor.run_mariadb("SELECT 1;").await.map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "MariaDB administration is not available on this server; nothing was changed",
        )
    })?;
    let (path, current, _) = dropin_state(state).await?;
    if expected != revision_of(current.as_deref()) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the tuning configuration changed since it was read",
        ));
    }
    crate::autossl::open_store(state)
        .server_settings()
        .write_json_with_mode(
            ROLLBACK_FILE,
            &json!({ "path": path, "content": current, "savedAt": now_iso_millis_utc() }),
            0o600,
        )?;
    let proposed = render_dropin(&settings);
    write_dropin(state, &path, Some(&proposed)).await?;
    if let Err(reason) = restart_and_verify(state, Some(&settings)).await {
        return Err(restore_after(state, &path, current.as_deref(), reason).await);
    }
    Ok(json!({
        "applied": true,
        "path": path,
        "revision": revision_of(Some(&proposed)),
        "content": proposed,
        "rollbackAvailable": true,
        "observedAt": now_iso_millis_utc(),
        "settings": settings.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect::<Map<_, _>>(),
    }))
}

pub async fn rollback(state: &AgentAppState, body: &Value) -> Result<Value> {
    let expected = expected_revision(body, &["expectedRevision"])?;
    let (path, current, record) = dropin_state(state).await?;
    let record = record.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "no previous tuning configuration is available to roll back",
        )
    })?;
    if expected != revision_of(current.as_deref()) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the tuning configuration changed since it was read",
        ));
    }
    let previous = record["content"].as_str();
    write_dropin(state, &path, previous).await?;
    if let Err(reason) = restart_and_verify(state, None).await {
        return Err(restore_after(state, &path, current.as_deref(), reason).await);
    }
    crate::autossl::open_store(state)
        .server_settings()
        .remove(ROLLBACK_FILE)?;
    Ok(json!({
        "rolledBack": true,
        "path": path,
        "revision": revision_of(previous),
        "restoredExisted": previous.is_some(),
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_bounded_known_and_rendered_in_file_order() {
        let s = validate_settings(&json!({ "long_query_time": 1.23456, "max_connections": 200 }))
            .unwrap();
        assert_eq!(
            s,
            vec![("max_connections", 200.0), ("long_query_time", 1.235)]
        );
        assert_eq!(
            render_dropin(&s),
            "# Managed by xPanel Database Tuning (95-xpanel-tuning.cnf).\n[mysqld]\nmax_connections = 200\nlong_query_time = 1.235\n"
        );
        for bad in [
            json!({}),
            json!({ "max_connections": 9 }),
            json!({ "max_connections": 10.5 }),
            json!({ "datadir": 1 }),
            json!({ "slow_query_log": "ON" }),
            json!([1]),
        ] {
            assert!(validate_settings(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn diff_lists_removed_and_added_lines() {
        let (diff, changed) = diff_dropin(Some("[mysqld]\na = 1\n"), "[mysqld]\na = 2\n");
        assert!(changed);
        assert!(diff.contains("- a = 1") && diff.contains("+ a = 2"));
        assert_eq!(diff_dropin(Some("x\n"), "x\n"), (String::new(), false));
    }

    #[test]
    fn effective_values_allow_server_rounding_only() {
        let s = [
            ("innodb_buffer_pool_size", 200_000_000.0),
            ("tmp_table_size", 1_049_000.0),
            ("slow_query_log", 1.0),
        ];
        let out = "innodb_buffer_pool_chunk_size\t134217728\ninnodb_buffer_pool_size\t268435456\ntmp_table_size\t1048576\nslow_query_log\tON\n";
        assert_eq!(verify_effective(&s, out), Ok(()));
        let overridden = out.replace("slow_query_log\tON", "slow_query_log\tOFF");
        assert!(verify_effective(&s, &overridden).is_err());
        assert!(verify_effective(&[("max_connections", 100.0)], out).is_err());
    }

    #[test]
    fn observations_parse_exactly_and_drive_the_checks() {
        let vars = "innodb_buffer_pool_size\t134217728\nmax_connections\t151\ntmp_table_size\t16777216\nmax_heap_table_size\t16777216\ntable_open_cache\t2000\nthread_cache_size\t151\nslow_query_log\tOFF\nlong_query_time\t10.000000\n";
        let v = parse_variables(vars).unwrap();
        assert_eq!(v["long_query_time"], json!(10.0));
        assert!(parse_variables(&format!("{vars}max_connections\t1\n")).is_none());
        let c = checks(Some(&v), None);
        assert_eq!(c[3]["id"], "slow-log");
        assert_eq!(c[3]["state"], "unavailable", "Slow_queries was not read");
        assert_eq!(c[0]["next"], "read-again");
    }
}
