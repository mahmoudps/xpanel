//! The error log and the slow query log of MariaDB and PostgreSQL for xWHM Logs, read from where
//! the running server says it writes them. A server that logs to standard error has its lines in
//! the journal of its unit. The caller names an engine and a log, never a path.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::host_databases::{
    newest_log, postgres_setting, postgresql_log_path, redact_log_line, reviewed_log,
    systemd_unit_state,
};
use crate::log_security::read_tail;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 200;
const JOURNAL_LINES: &str = "500";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Engine {
    Mariadb,
    Postgresql,
}

impl Engine {
    fn name(self) -> &'static str {
        match self {
            Self::Mariadb => "mariadb",
            Self::Postgresql => "postgresql",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mariadb => "the MariaDB server",
            Self::Postgresql => "the PostgreSQL server",
        }
    }

    /// The units whose journal holds the server's own lines; on Debian PostgreSQL's server runs
    /// in an instance of `postgresql@.service`.
    fn units(self) -> &'static [&'static str] {
        match self {
            Self::Mariadb => &["mariadb.service"],
            Self::Postgresql => &["postgresql.service", "postgresql@*.service"],
        }
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("reviewed pattern")
}

/// What the running server says about one of its logs. `offset` is its log clock's distance from
/// UTC in seconds.
struct Settings {
    slow_enabled: bool,
    slow_seconds: Option<f64>,
    /// The slow log goes to a file and not only to a table.
    in_file: bool,
    path: Option<String>,
    offset: i64,
}

fn iso(local: &str, offset: i64) -> Option<String> {
    let text = format!(
        "{}T{}Z",
        local.get(..10)?,
        local.get(11..19)?.replace(' ', "0")
    );
    let at = OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339).ok()?;
    Some(crate::server_health::iso_millis(
        at - time::Duration::seconds(offset),
    ))
}

static MARIADB_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(\d{4}-\d{2}-\d{2} [ \d]\d:\d{2}:\d{2}) (?:\d+ )?\[(Note|Warning|ERROR)\] (.*)$")
});

/// One MariaDB error log line; a line without the usual head (a crash report) keeps its text.
fn mariadb_error(line: &str, offset: i64) -> Value {
    match MARIADB_ERROR.captures(line) {
        Some(c) => json!({ "at": iso(&c[1], offset), "level": c[2].to_ascii_lowercase(),
                           "message": redact_log_line(&c[3]) }),
        None => json!({ "at": null, "level": null, "message": redact_log_line(line) }),
    }
}

fn field(line: &str, name: &str) -> Option<f64> {
    let rest = &line[line.find(&format!("{name}: "))? + name.len() + 2..];
    rest.split_whitespace().next()?.parse().ok()
}

/// MariaDB slow log entries, oldest first: `#` lines open an entry, `SET timestamp` carries its
/// time, and the rest is the statement. MariaDB writes a statement as it came, so one that holds
/// such a line itself can show an entry that never ran; the list is read, nothing acts on it.
fn mariadb_slow(text: &str) -> Vec<Value> {
    let mut entries: Vec<(Value, Vec<&str>)> = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        if let Some(user) = line.strip_prefix("# User@Host: ") {
            entries.push((
                json!({ "at": null, "user": redact_log_line(user), "schema": null,
                        "queryTime": null, "lockTime": null, "rowsSent": null, "rowsExamined": null }),
                Vec::new(),
            ));
            continue;
        }
        let Some((entry, sql)) = entries.last_mut() else {
            continue;
        };
        if line.starts_with('#') {
            for (key, name) in [
                ("queryTime", "Query_time"),
                ("lockTime", "Lock_time"),
                ("rowsSent", "Rows_sent"),
                ("rowsExamined", "Rows_examined"),
            ] {
                if let Some(v) = field(line, name) {
                    entry[key] = json!(v);
                }
            }
            if let Some((_, schema)) = line.split_once("Schema: ") {
                entry["schema"] = json!(schema.split("  ").next().filter(|s| !s.is_empty()));
            }
        } else if let Some(at) = line
            .strip_prefix("SET timestamp=")
            .and_then(|v| v.trim_end_matches(';').split('.').next())
            .and_then(|v| v.parse().ok())
            .and_then(|v| OffsetDateTime::from_unix_timestamp(v).ok())
        {
            entry["at"] = json!(crate::server_health::iso_millis(at));
        } else if !(sql.is_empty() && line.starts_with("use ") && line.ends_with(';')) {
            sql.push(line);
        }
    }
    entries
        .into_iter()
        .filter(|(_, sql)| !sql.is_empty())
        .map(|(mut entry, sql)| {
            entry["sql"] = json!(redact_log_line(&sql.join(" ")));
            entry
        })
        .collect()
}

/// `log_line_prefix` of both families: `%m [%p] `, on Debian followed by `user@database `.
static POSTGRESQL_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})(?:\.\d+)? \S+ \[(\d+)\] (?:(\S+)@(\S+) )?([A-Z]+[1-5]?):  (.*)$",
    )
});
static POSTGRESQL_SLOW: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^duration: ([0-9.]+) ms(?:  (?:statement|parse [^:]*|bind [^:]*|execute [^:]*): (.*))?$")
});

/// PostgreSQL's one log as entries, oldest first: the slow statements, or everything else. Lines
/// that continue a message, and its DETAIL, HINT, CONTEXT and STATEMENT, join it.
fn postgresql_entries(text: &str, slow: bool, offset: i64) -> Vec<Value> {
    struct Entry {
        at: Option<String>,
        pid: String,
        user: Option<String>,
        schema: Option<String>,
        level: Option<&'static str>,
        text: String,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Some(c) = POSTGRESQL_LINE.captures(line) else {
            match entries.last_mut() {
                Some(last) => last.text = format!("{} {}", last.text, line.trim()),
                None => entries.push(Entry {
                    at: None,
                    pid: String::new(),
                    user: None,
                    schema: None,
                    level: None,
                    text: line.to_owned(),
                }),
            }
            continue;
        };
        if matches!(
            &c[5],
            "DETAIL" | "HINT" | "CONTEXT" | "STATEMENT" | "QUERY" | "LOCATION"
        ) {
            if let Some(of) = entries.iter_mut().rev().take(50).find(|e| e.pid == c[2]) {
                of.text = format!("{} {}: {}", of.text, &c[5], &c[6]);
            }
            continue;
        }
        entries.push(Entry {
            at: iso(&c[1], offset),
            pid: c[2].to_owned(),
            user: c.get(3).map(|m| m.as_str().to_owned()),
            schema: c.get(4).map(|m| m.as_str().to_owned()),
            level: Some(match &c[5] {
                "ERROR" | "FATAL" | "PANIC" => "error",
                "WARNING" => "warning",
                _ => "note",
            }),
            text: c[6].to_owned(),
        });
    }
    entries
        .into_iter()
        .filter_map(|e| {
            let timed = POSTGRESQL_SLOW.captures(&e.text);
            match (slow, timed) {
                (true, Some(t)) => Some(json!({
                    "at": e.at, "user": e.user, "schema": e.schema,
                    "queryTime": t[1].parse::<f64>().ok().map(|ms| ms / 1000.0),
                    "lockTime": null, "rowsSent": null, "rowsExamined": null,
                    "sql": redact_log_line(t.get(2).map_or("", |m| m.as_str())),
                })),
                (false, None) => Some(json!({ "at": e.at, "level": e.level,
                                              "message": redact_log_line(&e.text) })),
                _ => None,
            }
        })
        .collect()
}

async fn mariadb_settings(state: &AgentAppState, slow: bool) -> Option<Settings> {
    // The session clock is set to the one the error log uses, the system's.
    let out = state
        .executor
        .run_mariadb(
            "SET time_zone = 'SYSTEM';\n\
             SELECT @@slow_query_log, @@long_query_time, @@log_output, @@datadir, @@slow_query_log_file, @@log_error, TIMESTAMPDIFF(SECOND, UTC_TIMESTAMP(), NOW());\n",
        )
        .await
        .ok()?;
    mariadb_answer(out.trim_end_matches('\n'), slow)
}

fn mariadb_answer(row: &str, slow: bool) -> Option<Settings> {
    let cols: Vec<&str> = row.split('\t').collect();
    let [
        enabled,
        seconds,
        output,
        datadir,
        slow_path,
        error_path,
        offset,
    ] = cols[..]
    else {
        return None;
    };
    let path = if slow { slow_path } else { error_path };
    Some(Settings {
        slow_enabled: enabled == "1",
        slow_seconds: seconds.parse().ok(),
        in_file: !slow || output.split(',').any(|o| o == "FILE"),
        // A relative name is under the data directory; an empty one means standard error.
        path: (!path.is_empty()).then(|| Path::new(datadir).join(path).display().to_string()),
        offset: offset.parse().ok()?,
    })
}

async fn postgresql_settings(state: &AgentAppState) -> Option<Settings> {
    let out = postgres_setting(
        state,
        "SELECT set_config('TimeZone', current_setting('log_timezone'), false);\n\
         SELECT setting, extract(timezone FROM now())::int FROM pg_settings WHERE name = 'log_min_duration_statement';\n",
    )
    .await?;
    let (threshold, offset) = out.lines().last()?.split_once('\t')?;
    let millis: f64 = threshold.parse().ok()?;
    Some(Settings {
        slow_enabled: millis >= 0.0,
        slow_seconds: (millis >= 0.0).then_some(millis / 1000.0),
        in_file: true,
        path: postgresql_log_path(state).await,
        offset: offset.parse().ok()?,
    })
}

/// The server's last lines in the journal, oldest first, each with the time journald gave it.
async fn journal(state: &AgentAppState, engine: Engine) -> Option<Vec<(String, String)>> {
    let mut argv: Vec<String> = [
        "/usr/bin/journalctl",
        "--system",
        "--no-pager",
        "--quiet",
        "-o",
        "json",
        "--output-fields=MESSAGE",
        "-n",
        JOURNAL_LINES,
    ]
    .map(str::to_owned)
    .into();
    for unit in engine.units() {
        argv.extend(["-u".to_owned(), (*unit).to_owned()]);
    }
    let out = state.executor.run_command(&argv).await.ok()?;
    out.ok.then(|| {
        out.stdout
            .lines()
            .filter_map(|line| {
                let v: Value = serde_json::from_str(line).ok()?;
                let micros: i128 = v["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
                let at = OffsetDateTime::from_unix_timestamp_nanos(micros * 1000).ok()?;
                let message = v["MESSAGE"].as_str()?.to_owned();
                Some((crate::server_health::iso_millis(at), message))
            })
            .collect()
    })
}

fn newest(mut entries: Vec<Value>) -> (Vec<Value>, bool) {
    let more = entries.len() > MAX_ENTRIES;
    entries.reverse();
    entries.truncate(MAX_ENTRIES);
    (entries, more)
}

/// The newest part of MariaDB's slow log, for those who look for what to make faster.
pub(crate) enum SlowLog {
    Off,
    Unavailable,
    /// The entries oldest first, and from how many seconds on a statement is written down.
    Read {
        seconds: Option<f64>,
        entries: Vec<Value>,
    },
}

const SLOW_LOG_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) async fn mariadb_slow_log(state: &AgentAppState) -> Result<SlowLog> {
    let Some(settings) = mariadb_settings(state, true).await else {
        return Ok(SlowLog::Unavailable);
    };
    if !settings.slow_enabled {
        return Ok(SlowLog::Off);
    }
    let Some(path) = settings
        .path
        .filter(|path| settings.in_file && reviewed_log(path))
    else {
        return Ok(SlowLog::Unavailable);
    };
    let tail = read_tail(Path::new(&path), Engine::Mariadb.label(), SLOW_LOG_BYTES)?;
    if !tail.exists {
        return Ok(SlowLog::Unavailable);
    }
    Ok(SlowLog::Read {
        seconds: settings.slow_seconds,
        entries: mariadb_slow(&tail.text),
    })
}

/// `GET /host/logs/database?engine=mariadb|postgresql&log=error|slow`.
pub async fn view(state: &AgentAppState, engine: &str, log: &str) -> Result<Value> {
    let engine = match engine {
        "mariadb" => Engine::Mariadb,
        "postgresql" => Engine::Postgresql,
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "engine must be mariadb or postgresql",
            ));
        }
    };
    let slow = match log {
        "slow" => true,
        "error" => false,
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "choose the slow or the error log",
            ));
        }
    };
    let mut view = json!({
        "engine": engine.name(), "log": log, "state": "unavailable", "reason": null,
        "observedAt": now_iso_millis_utc(), "source": null, "path": null, "sizeBytes": null,
        "truncated": false, "recording": null, "entries": [],
    });
    let unavailable = |mut view: Value, reason: &str| {
        view["reason"] = json!(reason);
        Ok(view)
    };
    if systemd_unit_state(state, &engine.units()[..1])
        .await
        .is_none()
    {
        return unavailable(view, "not_installed");
    }
    let settings = match engine {
        Engine::Mariadb => mariadb_settings(state, slow).await,
        Engine::Postgresql => postgresql_settings(state).await,
    };
    if let Some(s) = &settings {
        view["recording"] =
            json!({ "slowQueryLog": s.slow_enabled, "longQueryTime": s.slow_seconds });
        if !s.in_file {
            return unavailable(view, "slow_log_not_in_a_file");
        }
    } else if slow {
        return unavailable(view, "server_unreachable");
    }
    let offset = settings.as_ref().map_or(0, |s| s.offset);
    let path = match (settings, engine) {
        (Some(s), _) => s.path,
        // A server that is down is when its error log matters most: look where it usually is.
        (None, Engine::Mariadb) => {
            newest_log("/var/log/mariadb").or_else(|| newest_log("/var/log/mysql"))
        }
        (None, Engine::Postgresql) => postgresql_log_path(state).await,
    };
    let parse = |text: &str| match (engine, slow) {
        (Engine::Mariadb, true) => mariadb_slow(text),
        (Engine::Mariadb, false) => text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| mariadb_error(l, offset))
            .collect(),
        (Engine::Postgresql, _) => postgresql_entries(text, slow, offset),
    };
    let Some(path) = path else {
        let Some(lines) = journal(state, engine).await else {
            return unavailable(view, "journal_unavailable");
        };
        let full = lines.len().to_string() == JOURNAL_LINES;
        let entries = match engine {
            Engine::Mariadb => lines
                .iter()
                .map(|(at, text)| {
                    let mut entry = mariadb_error(text, offset);
                    entry["at"] = json!(at);
                    entry
                })
                .collect(),
            Engine::Postgresql => {
                let text: Vec<&str> = lines.iter().map(|(_, t)| t.as_str()).collect();
                parse(&text.join("\n"))
            }
        };
        let (entries, more) = newest(entries);
        view["state"] = json!("read");
        view["source"] = json!("journal");
        view["truncated"] = json!(full || more);
        view["entries"] = json!(entries);
        return Ok(view);
    };
    if !reviewed_log(&path) {
        return unavailable(view, "log_path_not_reviewed");
    }
    let tail = read_tail(Path::new(&path), engine.label(), MAX_BYTES)?;
    // MariaDB makes the file when it opens the log; one that could not be opened stays closed.
    let recorded = view["recording"]["slowQueryLog"] == json!(true);
    if slow && recorded && engine == Engine::Mariadb && !tail.exists {
        return unavailable(view, "slow_log_not_opened");
    }
    let (entries, more) = newest(parse(&tail.text));
    view["state"] = json!("read");
    view["source"] = json!("file");
    view["path"] = json!(path);
    view["sizeBytes"] = json!(tail.size);
    view["truncated"] = json!(more || !tail.complete);
    view["entries"] = json!(entries);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mariadb_error_lines_get_utc_times() {
        let e = mariadb_error(
            "2026-12-18 12:30:05 0 [Warning] Aborted connection",
            2 * 3600,
        );
        assert_eq!(e["at"], "2026-12-18T10:30:05.000Z");
        assert_eq!(
            (e["level"].as_str(), e["message"].as_str()),
            (Some("warning"), Some("Aborted connection"))
        );
        assert_eq!(
            mariadb_error("2026-12-18  9:00:00 3 [ERROR] x", 0)["at"],
            "2026-12-18T09:00:00.000Z"
        );
        let crash = mariadb_error("stack_bottom = 0x0", 0);
        assert_eq!(
            (&crash["at"], &crash["level"]),
            (&Value::Null, &Value::Null)
        );
    }

    #[test]
    fn mariadb_slow_entries_keep_their_figures_and_hide_passwords() {
        let text = "/usr/sbin/mariadbd, Version: 11.8.3. started with:\n\
            # Time: 261218 10:00:00\n# User@Host: shop_app[shop_app] @ localhost []\n\
            # Thread_id: 9  Schema: shop_db  QC_hit: No\n\
            # Query_time: 3.500000  Lock_time: 0.000100  Rows_sent: 1  Rows_examined: 90000\n\
            use shop_db;\nSET timestamp=1797588000;\nSELECT *\nFROM orders;\n\
            # User@Host: root[root] @ localhost []\n# Thread_id: 9  Schema:   QC_hit: No\n# Query_time: 2.0  Lock_time: 0.0\n\
            SET timestamp=1797588001;\nCREATE USER a IDENTIFIED BY 'hunter2';\n";
        let e = mariadb_slow(text);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0]["at"], "2026-12-18T10:00:00.000Z");
        assert_eq!(
            (&e[0]["schema"], &e[0]["queryTime"], &e[0]["rowsExamined"]),
            (&json!("shop_db"), &json!(3.5), &json!(90000.0))
        );
        assert_eq!(e[0]["sql"], "SELECT * FROM orders;");
        assert_eq!(
            (&e[1]["schema"], &e[1]["rowsSent"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(e[1]["sql"], "CREATE USER a IDENTIFIED BY '[REDACTED]';");
    }

    #[test]
    fn postgresql_log_splits_into_errors_and_slow_statements() {
        let text = "\tcut line\n\
            2026-12-18 10:00:00.123 UTC [12] app@shop ERROR:  relation \"x\" does not exist at character 15\n\
            2026-12-18 10:00:00.123 UTC [12] app@shop STATEMENT:  SELECT *\n\tFROM x\n\
            2026-12-18 10:00:01.500 UTC [13] LOG:  checkpoint starting: time\n\
            2026-12-18 10:00:02.000 UTC [12] app@shop LOG:  duration: 2500.000 ms  execute <unnamed>: SELECT pg_sleep(2.5)\n";
        let errors = postgresql_entries(text, false, 0);
        assert_eq!(errors.len(), 3);
        assert_eq!(errors[1]["level"], "error");
        assert_eq!(errors[1]["at"], "2026-12-18T10:00:00.000Z");
        assert_eq!(
            errors[1]["message"],
            "relation \"x\" does not exist at character 15 STATEMENT: SELECT * FROM x"
        );
        let slow = postgresql_entries(text, true, 0);
        assert_eq!(slow.len(), 1);
        assert_eq!(
            (&slow[0]["queryTime"], &slow[0]["user"], &slow[0]["schema"]),
            (&json!(2.5), &json!("app"), &json!("shop"))
        );
        assert_eq!(slow[0]["sql"], "SELECT pg_sleep(2.5)");
    }

    #[test]
    fn the_server_names_its_own_log() {
        let row = "1\t2.000000\tFILE\t/var/lib/mysql/\thost-slow.log\t\t7200";
        let slow = mariadb_answer(row, true).unwrap();
        assert_eq!(slow.path.as_deref(), Some("/var/lib/mysql/host-slow.log"));
        assert_eq!((slow.offset, slow.slow_seconds), (7200, Some(2.0)));
        assert!(mariadb_answer(row, false).unwrap().path.is_none());
        let table = row.replace("FILE", "TABLE");
        assert!(!mariadb_answer(&table, true).unwrap().in_file);
        assert!(mariadb_answer(&table, false).unwrap().in_file);
    }
}
