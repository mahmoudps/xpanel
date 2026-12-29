//! Real Linux host monitoring handlers for `/host/monitoring/{disk,history,logs,benchmark*,processes*,traffic}`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use xpanel_core::progress::{Outcome, Tracker};

use crate::host_jobs::job_summary;
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result, StoredMessage};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::host_info::resolve_home_quota_filesystem;
use crate::ports::{DurableJobRecord, now_iso_millis_utc, now_iso_utc};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(q) = query else { return out };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = url_decode(parts.next().unwrap_or(""));
        let v = url_decode(parts.next().unwrap_or(""));
        if !k.is_empty() {
            out.insert(k, v);
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let fixed = s.replace('+', " ");
    let b = fixed.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push(((h << 4) | l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn first_bin(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

pub async fn host_monitoring_disk(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let df_bin = first_bin(&["/usr/bin/df", "/bin/df"]);
    let mut fs_items = Vec::new();
    let mut fs_state = "unavailable";
    let mut inodes_state = "unavailable";
    let mut fs_reason: Option<String> = None;

    if let Some(ref bin) = df_bin {
        let mut inode_map: HashMap<String, Value> = HashMap::new();
        if let Ok(ino_res) = state
            .executor
            .run_command(&[bin.clone(), "-i".to_owned(), "-P".to_owned()])
            .await
            && ino_res.ok
        {
            inodes_state = "read";
            for line in ino_res.stdout.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 6
                    && let (Ok(total), Ok(used), Ok(free)) = (
                        cols[1].parse::<u64>(),
                        cols[2].parse::<u64>(),
                        cols[3].parse::<u64>(),
                    )
                {
                    inode_map.insert(
                        cols[5].to_owned(),
                        json!({ "total": total, "used": used, "free": free }),
                    );
                }
            }
        }

        match state
            .executor
            .run_command(&[
                bin.clone(),
                "-B1".to_owned(),
                "-P".to_owned(),
                "-T".to_owned(),
            ])
            .await
        {
            Ok(res) if res.ok => {
                fs_state = "read";
                for line in res.stdout.lines().skip(1) {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    if cols.len() < 7 {
                        continue;
                    }
                    let fstype = cols[1];
                    if matches!(fstype, "tmpfs" | "devtmpfs" | "squashfs" | "overlay") {
                        continue;
                    }
                    let total_b = cols[2].parse::<u64>().unwrap_or(0);
                    let used_b = cols[3].parse::<u64>().unwrap_or(0);
                    let avail_b = cols[4].parse::<u64>().unwrap_or(0);
                    let mount = cols[6];
                    let inodes = inode_map.get(mount).cloned().unwrap_or(Value::Null);
                    fs_items.push(json!({
                        "filesystem": cols[0],
                        "type": fstype,
                        "mount": mount,
                        "totalBytes": total_b,
                        "usedBytes": used_b,
                        "availableBytes": avail_b,
                        "inodes": inodes,
                    }));
                }
            }
            Ok(res) => {
                fs_reason = Some(res.stderr.trim().to_owned());
            }
            Err(e) => {
                fs_reason = Some(e.to_string());
            }
        }
    } else {
        fs_reason = Some("df binary not found".to_owned());
    }

    let records = state.store.live().list_account_records()?;
    let mount = resolve_home_quota_filesystem(&state.executor, "/home")
        .await
        .ok();
    let quotas =
        crate::disk_limits::read(&state.executor, &records.iter().collect::<Vec<_>>()).await;
    let measured = !quotas.is_empty() || records.is_empty();
    let items: Vec<Value> = quotas
        .iter()
        .map(|(username, quota)| {
            json!({
                "username": username,
                "usedBytes": quota.used_kb * 1024,
                "limitBytes": (quota.hard_kb > 0).then_some(quota.hard_kb * 1024),
            })
        })
        .collect();

    Ok(json!({
        "observedAt": observed_at,
        "filesystems": {
            "state": fs_state,
            "inodes": inodes_state,
            "reason": fs_reason,
            "items": fs_items,
        },
        "accounts": {
            "state": if measured { "read" } else { "unavailable" },
            "source": "repquota",
            "mount": mount,
            "reason": (!measured)
                .then_some("disk quotas are not enabled on the filesystem that holds the account homes"),
            "items": items,
        },
    }))
}

fn read_proc_net_dev() -> Vec<(String, u64, u64)> {
    let Ok(txt) = fs::read_to_string("/proc/net/dev") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in txt.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        let name = iface.trim();
        if name == "lo" || name.is_empty() {
            continue;
        }
        let cols: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if cols.len() >= 9 {
            out.push((name.to_owned(), cols[0], cols[8]));
        }
    }
    out
}

fn read_proc_disk_totals() -> (u64, u64, u64) {
    let Ok(txt) = fs::read_to_string("/proc/diskstats") else {
        return (0, 0, 0);
    };
    let mut r_ops = 0u64;
    let mut w_ops = 0u64;
    let mut r_sec = 0u64;
    let mut w_sec = 0u64;
    for line in txt.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 10 {
            let name = cols[2];
            if name.starts_with("loop") || name.starts_with("ram") {
                continue;
            }
            if name.ends_with(|c: char| c.is_ascii_digit())
                && !name.starts_with("nvme")
                && !name.starts_with("mmcblk")
            {
                continue;
            }
            r_ops = r_ops.saturating_add(cols[3].parse::<u64>().unwrap_or(0));
            r_sec = r_sec.saturating_add(cols[5].parse::<u64>().unwrap_or(0));
            w_ops = w_ops.saturating_add(cols[7].parse::<u64>().unwrap_or(0));
            w_sec = w_sec.saturating_add(cols[9].parse::<u64>().unwrap_or(0));
        }
    }
    (
        r_sec.saturating_mul(512),
        w_sec.saturating_mul(512),
        r_ops.saturating_add(w_ops),
    )
}

pub async fn host_monitoring_history(state: &AgentAppState, query: Option<&str>) -> Result<Value> {
    let q = parse_query_map(query);
    let kind = match q.get("kind").map(String::as_str).unwrap_or("io") {
        "traffic" => "traffic",
        "io" => "io",
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "kind must be io or traffic",
            ));
        }
    };
    let ring_path = state
        .store
        .root_dir()
        .join(xpanel_state::paths::SERVER_DIR)
        .join("monitoring")
        .join(format!("history-{kind}.json"));
    let mut samples: Vec<Value> =
        read_json_if_exists::<Vec<Value>>(&ring_path)?.unwrap_or_default();

    let observed_at = now_iso_millis_utc();
    let sample = if kind == "traffic" {
        let a = read_proc_net_dev();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let b = read_proc_net_dev();
        let map_a: HashMap<String, (u64, u64)> =
            a.into_iter().map(|(n, rx, tx)| (n, (rx, tx))).collect();
        let mut rx_bps = 0u64;
        let mut tx_bps = 0u64;
        for (n, rx2, tx2) in b {
            if let Some((rx1, tx1)) = map_a.get(&n) {
                if rx2 >= *rx1 {
                    rx_bps = rx_bps.saturating_add(((rx2 - rx1) as f64 / 0.08) as u64);
                }
                if tx2 >= *tx1 {
                    tx_bps = tx_bps.saturating_add(((tx2 - tx1) as f64 / 0.08) as u64);
                }
            }
        }
        json!({
            "observedAt": observed_at,
            "rxBps": rx_bps,
            "txBps": tx_bps,
            "summary": format!("RX {rx_bps} B/s / TX {tx_bps} B/s"),
        })
    } else {
        let (r1, w1, ops1) = read_proc_disk_totals();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let (r2, w2, ops2) = read_proc_disk_totals();
        let read_bps = ((r2.saturating_sub(r1)) as f64 / 0.08) as u64;
        let write_bps = ((w2.saturating_sub(w1)) as f64 / 0.08) as u64;
        let iops = ((ops2.saturating_sub(ops1)) as f64 / 0.08) as u64;
        json!({
            "observedAt": observed_at,
            "readBps": read_bps,
            "writeBps": write_bps,
            "iops": iops,
            "summary": format!("R {read_bps} B/s / W {write_bps} B/s"),
        })
    };

    samples.push(sample);
    if samples.len() > 120 {
        let drain_count = samples.len() - 120;
        samples.drain(0..drain_count);
    }
    let _ = atomic_write_json(&ring_path, &samples, 0o600);

    Ok(json!({
        "kind": kind,
        "capacity": 120,
        "count": samples.len(),
        "observedAt": observed_at,
        "samples": samples,
    }))
}

/// How much of a log line's message the page shows, in bytes.
const MESSAGE_SHOWN: usize = 2048;

/// The first part of a message, cut between two letters.
fn shown_message(mut message: String) -> String {
    message.truncate(message.floor_char_boundary(MESSAGE_SHOWN));
    message
}

pub async fn host_monitoring_logs(state: &AgentAppState, query: Option<&str>) -> Result<Value> {
    let q = parse_query_map(query);
    let unit = q.get("unit").map(String::as_str).unwrap_or("all").trim();
    if !unit.is_empty()
        && !unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid systemd unit selector",
        ));
    }
    let lines = q
        .get("lines")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let priority = q
        .get("priority")
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|p| *p <= 7);
    let since = q
        .get("since")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);

    let observed_at = now_iso_millis_utc();
    let Some(journal_bin) = first_bin(&["/usr/bin/journalctl", "/bin/journalctl"]) else {
        return Ok(json!({
            "state": "unavailable",
            "unit": unit,
            "lines": lines,
            "since": since,
            "priority": priority,
            "observedAt": observed_at,
            "order": "newest-first",
            "truncated": false,
            "reason": "journalctl binary not found",
            "items": [],
        }));
    };

    let mut argv = vec![
        journal_bin,
        "-o".to_owned(),
        "json".to_owned(),
        "--no-pager".to_owned(),
        "-r".to_owned(),
        "-n".to_owned(),
        lines.to_string(),
    ];
    if !unit.is_empty() && unit != "all" {
        argv.push("-u".to_owned());
        argv.push(unit.to_owned());
    }
    if let Some(p) = priority {
        argv.push("-p".to_owned());
        argv.push(p.to_string());
    }
    if let Some(ref s) = since {
        argv.push("--since".to_owned());
        argv.push(s.clone());
    }

    match state.executor.run_command(&argv).await {
        Ok(res) if res.ok => {
            let mut items = Vec::new();
            for line in res.stdout.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let msg_raw = match v.get("MESSAGE") {
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) if !other.is_null() => Some(other.to_string()),
                    _ => None,
                };
                let truncated_msg = msg_raw.as_ref().is_some_and(|m| m.len() > MESSAGE_SHOWN);
                let message = msg_raw.map(shown_message);
                let prio_num = v
                    .get("PRIORITY")
                    .and_then(|p| {
                        p.as_u64()
                            .or_else(|| p.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                    .map(|p| p as u8);
                let pid_num = v.get("_PID").and_then(|p| {
                    p.as_u64()
                        .or_else(|| p.as_str().and_then(|s| s.parse::<u64>().ok()))
                });
                let ts = v
                    .get("__REALTIME_TIMESTAMP")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<i64>().ok())
                    .and_then(|us| {
                        time::OffsetDateTime::from_unix_timestamp_nanos((us as i128) * 1000).ok()
                    })
                    .and_then(|dt| {
                        dt.format(&time::format_description::well_known::Rfc3339)
                            .ok()
                    })
                    .unwrap_or_else(now_iso_millis_utc);
                items.push(json!({
                    "at": ts,
                    "priority": prio_num,
                    "unit": v.get("_SYSTEMD_UNIT").or_else(|| v.get("SYSLOG_IDENTIFIER")).and_then(Value::as_str),
                    "pid": pid_num,
                    "message": message,
                    "messageTruncated": truncated_msg,
                }));
            }
            Ok(json!({
                "state": "read",
                "unit": unit,
                "lines": lines,
                "since": since,
                "priority": priority,
                "observedAt": observed_at,
                "order": "newest-first",
                "truncated": items.len() >= lines,
                "items": items,
            }))
        }
        Ok(res) => Ok(json!({
            "state": "unavailable",
            "unit": unit,
            "lines": lines,
            "since": since,
            "priority": priority,
            "observedAt": observed_at,
            "order": "newest-first",
            "truncated": false,
            "reason": res.stderr.trim(),
            "items": [],
        })),
        Err(e) => Ok(json!({
            "state": "unavailable",
            "unit": unit,
            "lines": lines,
            "since": since,
            "priority": priority,
            "observedAt": observed_at,
            "order": "newest-first",
            "truncated": false,
            "reason": e.to_string(),
            "items": [],
        })),
    }
}

pub async fn host_monitoring_benchmark_get(state: &AgentAppState) -> Result<Value> {
    let path = state
        .store
        .root_dir()
        .join(xpanel_state::paths::SERVER_DIR)
        .join("monitoring")
        .join("benchmarks.json");
    let results: Vec<Value> = read_json_if_exists(&path)?.unwrap_or_default();
    Ok(json!({
        "history": {
            "state": "read",
            "results": results,
        },
        "jobsAvailable": true,
        "limits": {
            "cpuSeconds": 5,
            "diskBytes": 67108864,
            "maxRuntimeSeconds": 60,
        },
        "network": "not_measured",
    }))
}

/// Queues one bounded benchmark as a durable job the jobs API reads; the run records its result
/// in the history and settles the job.
pub async fn host_monitoring_benchmark_job(
    state: &AgentAppState,
    actor: &str,
    body: &Value,
) -> Result<Value> {
    if !body.as_object().is_some_and(serde_json::Map::is_empty) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a benchmark starts with an empty object",
        ));
    }
    let now = now_iso_utc();
    // The benchmark measures no share while it runs: its meter shows work going on and its time.
    let meter = Tracker::new(&[], time::OffsetDateTime::now_utc());
    let (summary, detail) = job_summary(
        &StoredMessage::new("Server benchmark", json!({})),
        json!({ "meter": meter.progress() }),
    );
    let job = DurableJobRecord {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "monitoring.benchmark".to_owned(),
        reference_code: None,
        status: "running".to_owned(),
        actor: actor.to_owned(),
        account_id: None,
        attempt: 1,
        max_attempts: 1,
        idempotency_key: None,
        request_fingerprint: None,
        summary,
        detail,
        checkpoint: None,
        fencing_token: None,
        lease_owner: Some("xpanel-agent".to_owned()),
        lease_expires_at: None,
        needs_attention: false,
        cancel_requested: false,
        error: None,
        failure_class: None,
        created_at: now.clone(),
        updated_at: now,
    };
    let (job, _) = state.db.enqueue_durable_job(job).await?;
    let db = state.db.clone();
    let path = state
        .store
        .root_dir()
        .join(xpanel_state::paths::SERVER_DIR)
        .join("monitoring")
        .join("benchmarks.json");
    let mut running = job.clone();
    tokio::spawn(async move {
        let started_at = now_iso_millis_utc();
        let bench_id = running.id.clone();
        let measured = tokio::task::spawn_blocking(move || run_bounded_benchmark(&bench_id)).await;
        let recorded = measured.map_err(|_| "the benchmark task stopped").and_then(
            |(cpu_bps, write_bps, read_bps, cleanup_ok)| {
                let result = json!({
                    "startedAt": started_at,
                    "finishedAt": now_iso_millis_utc(),
                    "state": "measured",
                    "cpuBytesPerSecond": cpu_bps,
                    "diskWriteBytesPerSecond": write_bps,
                    "diskReadBytesPerSecond": read_bps,
                    "cleanup": if cleanup_ok { "verified" } else { "unknown" },
                    "network": "not_measured",
                });
                let mut results: Vec<Value> = read_json_if_exists(&path)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                results.insert(0, result.clone());
                results.truncate(25);
                atomic_write_json(&path, &results, 0o600)
                    .map(|_| result)
                    .map_err(|_| "the benchmark result could not be saved")
            },
        );
        let mut meter = meter;
        meter.finish(
            if recorded.is_ok() {
                Outcome::Succeeded
            } else {
                Outcome::Failed
            },
            time::OffsetDateTime::now_utc(),
        );
        running.detail["meter"] = json!(meter.progress());
        match recorded {
            Ok(result) => {
                running.status = "succeeded".to_owned();
                running.checkpoint = Some(result);
            }
            Err(message) => {
                running.status = "failed".to_owned();
                running.error = Some(message.to_owned());
            }
        }
        running.updated_at = now_iso_utc();
        let _ = db.update_durable_job(running).await;
    });
    Ok(json!({ "job": { "id": job.id, "kind": job.kind, "status": job.status } }))
}

fn run_bounded_benchmark(id: &str) -> (u64, u64, u64, bool) {
    let block = vec![0xA5u8; 1024 * 1024];
    let cpu_start = Instant::now();
    let mut cpu_bytes = 0u64;
    let mut last_hex = String::new();
    while cpu_start.elapsed() < Duration::from_millis(250) {
        last_hex = sha256_hex(&block);
        cpu_bytes = cpu_bytes.saturating_add(block.len() as u64);
    }
    let _ = last_hex;
    let cpu_secs = cpu_start.elapsed().as_secs_f64().max(0.001);
    let cpu_bps = (cpu_bytes as f64 / cpu_secs) as u64;

    let tmp_path = std::env::temp_dir().join(format!("xpanel-bench-{id}.tmp"));
    let total_disk_bytes = 16usize * 1024 * 1024;
    let w_start = Instant::now();
    let mut write_ok = false;
    if let Ok(mut f) = File::create(&tmp_path) {
        write_ok = true;
        for _ in 0..16 {
            if f.write_all(&block).is_err() {
                write_ok = false;
                break;
            }
        }
        let _ = f.sync_all();
    }
    let w_secs = w_start.elapsed().as_secs_f64().max(0.001);
    let write_bps = if write_ok {
        (total_disk_bytes as f64 / w_secs) as u64
    } else {
        0
    };

    let r_start = Instant::now();
    let mut r_bytes = 0u64;
    if let Ok(mut f) = File::open(&tmp_path) {
        let mut buf = vec![0u8; 1024 * 1024];
        while let Ok(n) = f.read(&mut buf) {
            if n == 0 {
                break;
            }
            r_bytes = r_bytes.saturating_add(n as u64);
        }
    }
    let r_secs = r_start.elapsed().as_secs_f64().max(0.001);
    let read_bps = (r_bytes as f64 / r_secs) as u64;

    let _ = fs::remove_file(&tmp_path);
    let cleanup_ok = !tmp_path.exists();
    (cpu_bps, write_bps, read_bps, cleanup_ok)
}

pub(crate) fn classify_protection(
    pid: u32,
    ppid: u32,
    uid: u32,
    comm: &str,
) -> Option<&'static str> {
    if pid <= 1 {
        return Some("init");
    }
    if ppid == 2 || pid == 2 || (comm.starts_with('[') && comm.ends_with(']')) {
        return Some("kernel");
    }
    if comm.contains("xpanel-agent") || comm.contains("xpanel-lifecyc") {
        return Some("agent");
    }
    if comm.contains("xpanel-api") || comm == "nginx" || comm == "caddy" || comm == "systemd" {
        return Some("panel");
    }
    if uid == 0 {
        return Some("root");
    }
    None
}

/// One `ps` row; `startedAt` is the observation time minus `etimes`, to the second.
#[derive(Debug, Clone, PartialEq)]
pub struct PsRow {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub user: String,
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub rss_bytes: u64,
    pub elapsed_seconds: u64,
    pub started_at: String,
    pub stat: String,
    pub comm: String,
}

/// A running process for the tests of the process tools.
#[cfg(test)]
pub(crate) fn account_process(pid: u32, user: &str, uid: u32, comm: &str) -> PsRow {
    PsRow {
        pid,
        ppid: 1,
        uid,
        user: user.to_owned(),
        cpu_percent: 1.5,
        memory_percent: 1.0,
        rss_bytes: 1024 * 1024,
        elapsed_seconds: 60,
        started_at: "2026-01-01T00:00:00.000Z".to_owned(),
        stat: "S".to_owned(),
        comm: comm.to_owned(),
    }
}

const PS_FORMAT: &str = "pid=,ppid=,uid=,user:32=,pcpu=,pmem=,rss=,etimes=,stat=,comm=";
/// `etimes` is whole seconds and two reads straddle a tick, so starts within 2 s are the same.
const IDENTITY_START_TOLERANCE_SECS: i64 = 2;

fn iso_seconds(unix: i64) -> Option<String> {
    let at = time::OffsetDateTime::from_unix_timestamp(unix).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        at.year(),
        at.month() as u8,
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

pub fn parse_ps_rows(stdout: &str, now_unix: i64) -> Vec<PsRow> {
    stdout
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                return None;
            }
            let elapsed_seconds = cols[7].parse::<u64>().ok()?;
            Some(PsRow {
                pid: cols[0].parse().ok()?,
                ppid: cols[1].parse().unwrap_or(0),
                uid: cols[2].parse().ok()?,
                user: cols[3].to_owned(),
                cpu_percent: cols[4].parse().unwrap_or(0.0),
                memory_percent: cols[5].parse().unwrap_or(0.0),
                rss_bytes: cols[6].parse::<u64>().unwrap_or(0).saturating_mul(1024),
                elapsed_seconds,
                started_at: iso_seconds(now_unix - i64::try_from(elapsed_seconds).ok()?)?,
                stat: cols[8].to_owned(),
                comm: cols[9..].join(" "),
            })
        })
        .collect()
}

pub fn same_process(row: &PsRow, uid: u32, comm: &str, started_at: &str) -> bool {
    let at = |s: &str| xpanel_state::autossl::parse_iso_ms(s).map(|ms| ms / 1000);
    row.uid == uid
        && row.comm == comm
        && matches!((at(&row.started_at), at(started_at)), (Some(a), Some(b)) if (a - b).abs() <= IDENTITY_START_TOLERANCE_SECS)
}

/// Every process now, or `None` when `ps` is missing or fails.
pub(crate) async fn ps_rows(state: &AgentAppState) -> Result<Option<Vec<PsRow>>> {
    let Some(ps_bin) = first_bin(&["/usr/bin/ps", "/bin/ps"]) else {
        return Ok(None);
    };
    let res = state
        .executor
        .run_command(&[
            ps_bin,
            "-eo".to_owned(),
            PS_FORMAT.to_owned(),
            "--sort=-pcpu,-rss".to_owned(),
        ])
        .await?;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    Ok(res.ok.then(|| parse_ps_rows(&res.stdout, now)))
}

pub async fn host_monitoring_processes(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let Some(ps_bin) = first_bin(&["/usr/bin/ps", "/bin/ps"]) else {
        return Ok(json!({
            "state": "unavailable",
            "observedAt": observed_at,
            "total": 0,
            "truncated": false,
            "items": [],
            "accounts": [],
            "reason": "ps binary not found",
        }));
    };

    let account_users: HashSet<String> = state
        .store
        .list_account_records()?
        .into_iter()
        .map(|a| a.account.username)
        .collect();

    let res = state
        .executor
        .run_command(&[
            ps_bin,
            "-eo".to_owned(),
            PS_FORMAT.to_owned(),
            "--sort=-pcpu,-rss".to_owned(),
        ])
        .await?;

    if !res.ok {
        return Ok(json!({
            "state": "unavailable",
            "observedAt": observed_at,
            "total": 0,
            "truncated": false,
            "items": [],
            "accounts": [],
            "reason": res.stderr.trim(),
        }));
    }

    let mut items = Vec::new();
    let mut by_acc: BTreeMap<String, (usize, f64, u64)> = BTreeMap::new();
    let mut total = 0usize;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();

    let reader = std::process::id();
    // The `ps` that made this list is not a process of the server.
    for row in parse_ps_rows(&res.stdout, now)
        .into_iter()
        .filter(|r| !(r.ppid == reader && r.comm == "ps"))
    {
        total += 1;
        let hosted_acc = account_users.contains(&row.user).then(|| row.user.clone());
        if let Some(ref acc_name) = hosted_acc {
            let entry = by_acc.entry(acc_name.clone()).or_insert((0, 0.0, 0));
            entry.0 += 1;
            entry.1 += row.cpu_percent;
            entry.2 = entry.2.saturating_add(row.rss_bytes);
        }

        if items.len() < 300 {
            let protection = classify_protection(row.pid, row.ppid, row.uid, &row.comm);
            items.push(json!({
                "pid": row.pid,
                "ppid": row.ppid,
                "uid": row.uid,
                "user": row.user,
                "cpuPercent": row.cpu_percent,
                "memoryPercent": row.memory_percent,
                "rssBytes": row.rss_bytes,
                "elapsedSeconds": row.elapsed_seconds,
                "startedAt": row.started_at,
                "stat": row.stat,
                "comm": row.comm,
                "account": hosted_acc,
                "protection": protection,
            }));
        }
    }

    let accounts: Vec<Value> = by_acc
        .into_iter()
        .map(|(username, (processes, cpu_percent, rss_bytes))| {
            json!({
                "username": username,
                "processes": processes,
                "cpuPercent": cpu_percent,
                "rssBytes": rss_bytes,
            })
        })
        .collect();

    Ok(json!({
        "state": "read",
        "observedAt": observed_at,
        "total": total,
        "truncated": total > 300,
        "items": items,
        "accounts": accounts,
    }))
}

/// Identity-bound signal: the reviewed `pid`, `uid`, `comm` and `startedAt` must still name the
/// same process, it must not be protected, and success means a later read no longer shows it.
pub async fn host_monitoring_process_signal(state: &AgentAppState, body: &Value) -> Result<Value> {
    let pid = body
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "pid is required"))?;
    if pid <= 1 {
        return Err(xpanel_err(ErrorCode::Forbidden, "cannot signal init/PID 1"));
    }
    let sig_name = body
        .get("signal")
        .and_then(Value::as_str)
        .unwrap_or("TERM")
        .to_ascii_uppercase();
    let sig = match sig_name.as_str() {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "signal must be TERM or KILL",
            ));
        }
    };
    if sig == libc::SIGKILL && body.get("killConfirmed").and_then(Value::as_bool) != Some(true) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "killConfirmed=true is required",
        ));
    }
    let uid = body
        .get("uid")
        .and_then(Value::as_u64)
        .and_then(|u| u32::try_from(u).ok())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the reviewed process uid is required",
            )
        })?;
    let comm = body
        .get("comm")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the reviewed process name is required",
            )
        })?;
    let started_at = body
        .get("startedAt")
        .and_then(Value::as_str)
        .filter(|s| xpanel_state::autossl::parse_iso_ms(s).is_some())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the reviewed process start time is required",
            )
        })?;

    let before = ps_rows(state).await?.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the process list could not be read before signalling",
        )
    })?;
    let row = before
        .iter()
        .find(|r| r.pid == pid && same_process(r, uid, comm, started_at))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Conflict,
                "the reviewed process changed or exited before signalling",
            )
        })?;
    if let Some(protection) = classify_protection(row.pid, row.ppid, row.uid, &row.comm) {
        return Err(xpanel_err_detail(
            ErrorCode::Forbidden,
            "this process is protected from panel signals",
            &[("protection", json!(protection))],
        ));
    }

    // SAFETY: kill(2) takes plain integers and has no memory effects.
    let rc = unsafe { libc::kill(pid as libc::pid_t, sig) };
    let command_ok = rc == 0;
    let mut outcome = "unknown";
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        match ps_rows(state).await.ok().flatten() {
            None => outcome = "unknown",
            Some(after)
                if !after
                    .iter()
                    .any(|r| r.pid == pid && same_process(r, uid, comm, started_at)) =>
            {
                outcome = "confirmed";
                break;
            }
            Some(_) => outcome = "attempted",
        }
    }
    Ok(json!({
        "state": outcome,
        "signal": sig_name,
        "pid": pid,
        "commandOk": command_ok,
        "observedAt": now_iso_millis_utc(),
        "verificationRequired": outcome != "confirmed",
    }))
}

pub async fn host_monitoring_kill_user(state: &AgentAppState, body: &Value) -> Result<Value> {
    if body.get("killConfirmed").and_then(Value::as_bool) != Some(true) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "killConfirmed=true is required",
        ));
    }
    let username = body
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "username is required"))?;
    let acc = state
        .store
        .get_account_by_username(username)?
        .ok_or_else(|| xpanel_err(ErrorCode::Forbidden, "target must be a hosted account"))?;
    if acc.account.uid < 1000 {
        return Err(xpanel_err(ErrorCode::Forbidden, "cannot signal system UID"));
    }

    let (uid, active) = (acc.account.uid, acc.account.status == AccountStatus::Active);
    let (signalled, remaining) = tokio::task::spawn_blocking(move || end_processes(uid, active))
        .await
        .map_err(|e| xpanel_err(ErrorCode::EngineUnavailable, e.to_string()))?;
    let state = if remaining == 0 {
        "confirmed"
    } else {
        "attempted"
    };
    Ok(
        json!({ "state": state, "username": username, "signalled": signalled, "remaining": remaining }),
    )
}

/// The processes that run as `uid`, by real or effective user. One that has ended and waits for
/// its parent is none, and neither is the panel's own work as the account, such as a backup.
fn processes_of(uid: u32) -> Vec<libc::pid_t> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|pid| {
            let read = |file: &str| fs::read_to_string(format!("/proc/{pid}/{file}"));
            read("status").is_ok_and(|s| runs_as(&s, uid))
                && !read("cgroup").is_ok_and(|c| c.contains("/xpanel-agent.service"))
        })
        .collect()
}

fn runs_as(status: &str, uid: u32) -> bool {
    let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name));
    !field("State:").is_some_and(|s| s.trim_start().starts_with('Z'))
        && field("Uid:").is_some_and(|ids| {
            let mut ids = ids.split_whitespace().map(str::parse::<u32>);
            ids.next() == Some(Ok(uid)) || ids.next() == Some(Ok(uid))
        })
}

/// Asks what runs as `uid` to end and kills what is still there after five seconds; how many were
/// asked, and how many of them are left. An active account's services start new processes, which
/// stay; a suspended one has none, so what a process started meanwhile ends too.
fn end_processes(uid: u32, active: bool) -> (usize, usize) {
    let send = |pids: &[libc::pid_t], signal| {
        for pid in pids {
            unsafe { libc::kill(*pid, signal) };
        }
    };
    let left_of = |asked: &[libc::pid_t], wait: Duration| {
        let deadline = Instant::now() + wait;
        loop {
            let mut now = processes_of(uid);
            now.retain(|pid| !active || asked.contains(pid));
            if now.is_empty() || Instant::now() >= deadline {
                return now;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let asked = processes_of(uid);
    send(&asked, libc::SIGTERM);
    let left = left_of(&asked, Duration::from_secs(5));
    send(&left, libc::SIGKILL);
    (asked.len(), left_of(&asked, Duration::from_secs(1)).len())
}

pub async fn host_monitoring_traffic(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let sample_a = read_proc_net_dev();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sample_b = read_proc_net_dev();
    let map_a: HashMap<String, (u64, u64)> = sample_a
        .into_iter()
        .map(|(n, rx, tx)| (n, (rx, tx)))
        .collect();

    let mut if_items = Vec::new();
    for (name, rx2, tx2) in sample_b {
        if let Some((rx1, tx1)) = map_a.get(&name) {
            if rx2 >= *rx1 && tx2 >= *tx1 {
                if_items.push(json!({
                    "name": name,
                    "state": "read",
                    "receivedBps": ((rx2 - rx1) as f64 / 0.1) as u64,
                    "sentBps": ((tx2 - tx1) as f64 / 0.1) as u64,
                }));
            } else {
                if_items.push(json!({
                    "name": name,
                    "state": "counter_reset",
                    "receivedBps": Value::Null,
                    "sentBps": Value::Null,
                }));
            }
        }
    }

    let http = state
        .bandwidth
        .traffic()
        .await
        .unwrap_or_else(|_| json!({ "state": "unavailable", "rows": [], "accounts": [] }));
    let if_state = if if_items.is_empty() {
        "unavailable"
    } else {
        "read"
    };
    Ok(json!({
        "scope": "server",
        "observedAt": observed_at,
        "interfaces": {
            "state": if_state,
            "intervalMs": 100,
            "skipped": 0,
            "items": if_items,
        },
        "http": http,
    }))
}

#[cfg(test)]
mod tests {
    use super::{MESSAGE_SHOWN, parse_ps_rows, runs_as, same_process, shown_message};

    #[test]
    fn a_long_message_is_cut_between_two_letters() {
        let long = format!("{}é tail", "x".repeat(MESSAGE_SHOWN - 1));
        assert_eq!(shown_message(long), "x".repeat(MESSAGE_SHOWN - 1));
        assert_eq!(shown_message("ملف".to_owned()), "ملف");
    }

    #[test]
    fn a_process_is_the_accounts_by_its_real_or_effective_user_until_it_has_ended() {
        let status = |state: &str, uids: &str| {
            format!("Name:\tsleep\nState:\t{state}\nTgid:\t7\nUid:\t{uids}\nGid:\t20005\n")
        };
        for (state, uids, its) in [
            ("S (sleeping)", "20005\t20005\t20005\t20005", true),
            ("D (disk sleep)", "20005\t0\t0\t0", true),
            ("R (running)", "0\t20005\t0\t20005", true),
            ("Z (zombie)", "20005\t20005\t20005\t20005", false),
            ("S (sleeping)", "200050\t0\t20005\t20005", false),
        ] {
            assert_eq!(runs_as(&status(state, uids), 20005), its, "{state} {uids}");
        }
        assert!(!runs_as("", 20005));
    }

    #[test]
    fn ps_rows_carry_a_start_time_that_binds_the_signal() {
        // 2026-12-16T10:00:00Z
        let now = 1_797_415_200;
        let rows = parse_ps_rows(
            "  4321     1  1001 alice      2.5  1.0  2048   600 S    php-fpm: pool www\n junk\n",
            now,
        );
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.pid, row.uid, row.rss_bytes), (4321, 1001, 2048 * 1024));
        assert_eq!(row.comm, "php-fpm: pool www");
        assert_eq!(row.started_at, "2026-12-16T09:50:00.000Z");
        assert!(same_process(
            row,
            1001,
            "php-fpm: pool www",
            "2026-12-16T09:50:01.000Z"
        ));
        assert!(!same_process(
            row,
            1001,
            "php-fpm: pool www",
            "2026-12-16T09:50:05.000Z"
        ));
        assert!(!same_process(
            row,
            1002,
            "php-fpm: pool www",
            "2026-12-16T09:50:00.000Z"
        ));
        assert!(!same_process(row, 1001, "bash", "2026-12-16T09:50:00.000Z"));
    }
}
