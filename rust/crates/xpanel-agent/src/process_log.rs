//! Daily process log (cPanel): a sample of every user's CPU, memory and database connections each
//! five minutes, shown as averages over the day. The file only holds samples and can be lost.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::Result;

use crate::host_call::{self as call, HostCall, invalid};
use crate::host_monitoring::{PsRow, ps_rows};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const LOG_PATH: &str = "/var/lib/xpanel/svc/daily-process-log.json";
pub const INTERVAL_SECS: u64 = 300;
const DAYS_KEPT: usize = 2;
const USERS_PER_DAY: usize = 2000;
const TOP_PER_DAY: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserDay {
    cpu: f64,
    memory: f64,
    db_processes: u64,
    domain: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TopProcess {
    user: String,
    comm: String,
    peak_cpu: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LogDay {
    samples: u64,
    users: BTreeMap<String, UserDay>,
    top: Vec<TopProcess>,
}

/// Days by their UTC date.
type ProcessLog = BTreeMap<String, LogDay>;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route("/host/services/process-log", call::get(view))
}

/// The saved samples. Damaged samples start again; a report never depends on one file.
fn saved(path: &Path) -> ProcessLog {
    read_json_if_exists(path).ok().flatten().unwrap_or_default()
}

/// Adds one sample. A user with no process in a sample adds nothing to the day's average.
fn add_sample(
    log: &mut ProcessLog,
    day: &str,
    rows: &[PsRow],
    domains: &BTreeMap<String, String>,
    connections: &BTreeMap<String, u64>,
) {
    let entry = log.entry(day.to_owned()).or_default();
    entry.samples += 1;
    let users = &mut entry.users;
    let mut add = |user: &str, cpu: f64, memory: f64, db: u64| {
        if users.len() < USERS_PER_DAY || users.contains_key(user) {
            let row = users.entry(user.to_owned()).or_insert_with(|| UserDay {
                domain: domains.get(user).cloned(),
                ..Default::default()
            });
            row.cpu += cpu;
            row.memory += memory;
            row.db_processes += db;
        }
    };
    for row in rows {
        add(&row.user, row.cpu_percent, row.memory_percent, 0);
        match entry
            .top
            .iter_mut()
            .find(|t| t.user == row.user && t.comm == row.comm)
        {
            Some(top) => top.peak_cpu = top.peak_cpu.max(row.cpu_percent),
            None => entry.top.push(TopProcess {
                user: row.user.clone(),
                comm: row.comm.clone(),
                peak_cpu: row.cpu_percent,
            }),
        }
    }
    for (user, count) in connections {
        add(user, 0.0, 0.0, *count);
    }
    entry
        .top
        .sort_by(|a, b| b.peak_cpu.total_cmp(&a.peak_cpu).then(a.user.cmp(&b.user)));
    entry.top.truncate(TOP_PER_DAY);
    while log.len() > DAYS_KEPT {
        log.pop_first();
    }
}

fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn report(day: &LogDay) -> Value {
    let samples = day.samples.max(1) as f64;
    let mut users: Vec<(&String, &UserDay)> = day.users.iter().collect();
    users.sort_by(|a, b| b.1.cpu.total_cmp(&a.1.cpu).then(a.0.cmp(b.0)));
    json!({
        "samples": day.samples,
        "sampleMinutes": INTERVAL_SECS / 60,
        "users": users.iter().map(|(user, row)| json!({
            "user": user,
            "domain": row.domain,
            "cpuPercent": round(row.cpu / samples),
            "memoryPercent": round(row.memory / samples),
            "dbProcesses": round(row.db_processes as f64 / samples),
        })).collect::<Vec<_>>(),
        "top": day.top.iter().map(|row| json!({
            "user": row.user,
            "domain": day.users.get(&row.user).and_then(|u| u.domain.clone()),
            "comm": row.comm,
            "peakCpuPercent": round(row.peak_cpu),
        })).collect::<Vec<_>>(),
    })
}

/// `GET /host/services/process-log?day=today|yesterday`; `report` is null for a day without samples.
async fn view(op: HostCall) -> Result<Value> {
    let today = OffsetDateTime::now_utc().date();
    let day = match op.query.get("day").map(String::as_str) {
        None | Some("today") => Some(today),
        Some("yesterday") => today.previous_day(),
        Some(_) => None,
    }
    .ok_or_else(|| invalid("process_log_day", "the day is today or yesterday"))?
    .to_string();
    let log = saved(Path::new(LOG_PATH));
    Ok(json!({ "day": day, "report": log.get(&day).map(report) }))
}

/// Connections by account: `owners` names the account of each saved database user.
fn connections_by_account(
    listing: &str,
    owners: &BTreeMap<String, String>,
) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for line in listing.lines() {
        if let Some((user, count)) = line.split_once('\t')
            && let Some(owner) = owners.get(user)
        {
            *counts.entry(owner.clone()).or_insert(0) += count.trim().parse().unwrap_or(0);
        }
    }
    counts
}

/// One sample. A database that does not answer adds no connections; processes still count.
pub(crate) async fn tick(state: &AgentAppState) -> Result<String> {
    let Some(rows) = ps_rows(state).await? else {
        return Ok("the process list was not readable".to_owned());
    };
    let snap = state.store.read_snapshot()?;
    let owners: BTreeMap<String, String> = snap
        .database_users
        .iter()
        .filter(|u| u.engine.is_empty() || u.engine == "mariadb")
        .filter_map(|u| {
            let acc = snap
                .accounts
                .iter()
                .find(|a| a.account.id == u.account_id)?;
            Some((u.name.clone(), acc.account.username.clone()))
        })
        .collect();
    let domains: BTreeMap<String, String> = snap
        .accounts
        .into_iter()
        .map(|a| (a.account.username, a.account.primary_domain))
        .collect();
    let listing = state
        .executor
        .run_mariadb("SELECT USER, COUNT(*) FROM information_schema.PROCESSLIST GROUP BY USER")
        .await
        .unwrap_or_default();
    let path = Path::new(LOG_PATH);
    let mut log = saved(path);
    let day = OffsetDateTime::now_utc().date().to_string();
    let connections = connections_by_account(&listing, &owners);
    add_sample(&mut log, &day, &rows, &domains, &connections);
    atomic_write_json(path, &log, 0o600)?;
    Ok(format!("{} processes", rows.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_monitoring::account_process;

    #[test]
    fn a_file_in_another_shape_reads_as_no_samples() {
        let dir = crate::test_dir::TestDir::new("xpanel-process-log");
        let file = dir.join("log.json");
        std::fs::write(&file, r#"{"days":[{"day":"2026-01-01","samples":2}]}"#).unwrap();
        assert!(saved(&file).is_empty());
    }

    #[test]
    fn a_day_shows_averages_over_its_samples_and_keeps_two_days() {
        let domains = BTreeMap::from([("alice".to_owned(), "alice.test".to_owned())]);
        let rows = [
            account_process(10, "alice", 1001, "php-fpm"),
            account_process(11, "alice", 1001, "php-fpm"),
        ];
        // Whose a connection is comes from the saved users: a kept name counts, and a name
        // that only looks like an account's does not.
        let owners = BTreeMap::from([
            ("alice_wp".to_owned(), "alice".to_owned()),
            ("psrc1_shopuser".to_owned(), "alice".to_owned()),
        ]);
        let listing = "alice_wp\t3\nroot\t1\nbob_x\t9\npsrc1_shopuser\t2\nalice_gone\t4\n";
        let db = connections_by_account(listing, &owners);
        assert_eq!(db, BTreeMap::from([("alice".to_owned(), 5)]));
        let mut log = ProcessLog::new();
        add_sample(&mut log, "2026-01-01", &rows, &domains, &db);
        add_sample(&mut log, "2026-01-01", &[], &domains, &BTreeMap::new());
        let seen = report(&log["2026-01-01"]);
        assert_eq!(seen["users"][0]["cpuPercent"], 1.5);
        assert_eq!(seen["users"][0]["dbProcesses"], 2.5);
        assert_eq!(seen["users"][0]["domain"], "alice.test");
        assert_eq!(seen["top"].as_array().unwrap().len(), 1);
        add_sample(&mut log, "2026-01-02", &rows, &domains, &db);
        add_sample(&mut log, "2026-01-03", &rows, &domains, &db);
        assert_eq!(log.keys().next().unwrap(), "2026-01-02");
    }
}
