//! Host metrics collector, `/host/info`, `/host/services`, `/host/quota*`,
//! `/host/monitoring/bandwidth`, `/host/account-usage`, and `/host/dkim-*`.

use crate::HostMetricsCollector;
use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{
    AccountRecord, AgentDbPort, HostMetricsObservation, PlanRecord, is_account_home,
    is_valid_domain_name, is_valid_username, now_iso_millis_utc, now_iso_utc,
};
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use xpanel_core::{AccountStatus, ErrorCode, Limit, OsFamily, Result};
use xpanel_os::SupportedOs;

pub const BANDWIDTH_LEDGER_PATH: &str = "/var/lib/xpanel/bandwidth.json";
pub const BANDWIDTH_SITE_READ_BYTES: usize = 1024 * 1024;
pub const BANDWIDTH_TICK_READ_BYTES: usize = 8 * 1024 * 1024;
pub const BANDWIDTH_NEAR_PERCENT: f64 = 80.0;
pub const OPENDKIM_SOCKET_PATH: &str = "/var/spool/postfix/opendkim/opendkim.sock";
const OPENDKIM_SIGNING_PATH: &str = "/etc/opendkim/signing.json";
const OPENDKIM_KEYS_DIR: &str = "/etc/opendkim/keys";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostLoad {
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDisk {
    pub filesystem: String,
    pub mount: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInodes {
    pub filesystem: String,
    pub mount: String,
    pub total: u64,
    pub used: u64,
}

pub fn parse_loadavg(text: &str) -> Result<HostLoad> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 3 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "load average is unreadable",
        ));
    }
    let load1: f64 = parts[0]
        .parse()
        .map_err(|_| xpanel_err(ErrorCode::PreconditionFailed, "load1 unreadable"))?;
    let load5: f64 = parts[1]
        .parse()
        .map_err(|_| xpanel_err(ErrorCode::PreconditionFailed, "load5 unreadable"))?;
    let load15: f64 = parts[2]
        .parse()
        .map_err(|_| xpanel_err(ErrorCode::PreconditionFailed, "load15 unreadable"))?;
    if !load1.is_finite() || !load5.is_finite() || !load15.is_finite() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "load average is non-finite",
        ));
    }
    Ok(HostLoad {
        load1,
        load5,
        load15,
    })
}

fn parse_meminfo_kb(text: &str, key: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key).and_then(|s| s.strip_prefix(':')) {
            let num_str = rest.trim().strip_suffix("kB")?.trim();
            if let Ok(kb) = num_str.parse::<u64>() {
                return kb.checked_mul(1024);
            }
        }
    }
    None
}

pub fn parse_meminfo(text: &str) -> Result<HostMemory> {
    let total_bytes = parse_meminfo_kb(text, "MemTotal").ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "memory figures are unreadable",
        )
    })?;
    let available_bytes = parse_meminfo_kb(text, "MemAvailable").ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "memory figures are unreadable",
        )
    })?;
    Ok(HostMemory {
        total_bytes,
        available_bytes,
    })
}

pub fn parse_df(text: &str) -> Result<HostDisk> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Filesystem") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 6 {
            let total_bytes = parts[1].parse::<u64>().map_err(|_| {
                xpanel_err(ErrorCode::PreconditionFailed, "disk figures unreadable")
            })?;
            let used_bytes = parts[2].parse::<u64>().map_err(|_| {
                xpanel_err(ErrorCode::PreconditionFailed, "disk figures unreadable")
            })?;
            let available_bytes = parts[3].parse::<u64>().map_err(|_| {
                xpanel_err(ErrorCode::PreconditionFailed, "disk figures unreadable")
            })?;
            return Ok(HostDisk {
                filesystem: parts[0].to_string(),
                mount: parts[5].to_string(),
                total_bytes,
                used_bytes,
                available_bytes,
            });
        }
    }
    Err(xpanel_err(
        ErrorCode::PreconditionFailed,
        "disk figures are unreadable",
    ))
}

pub fn parse_df_inodes(text: &str) -> Result<HostInodes> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Filesystem") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 6 {
            let total = parts[1].parse::<u64>().map_err(|_| {
                xpanel_err(ErrorCode::PreconditionFailed, "inode figures unreadable")
            })?;
            let used = parts[2].parse::<u64>().map_err(|_| {
                xpanel_err(ErrorCode::PreconditionFailed, "inode figures unreadable")
            })?;
            let mount = parts[5];
            if mount.starts_with('/') && used <= total {
                return Ok(HostInodes {
                    filesystem: parts[0].to_string(),
                    mount: mount.to_string(),
                    total,
                    used,
                });
            }
        }
    }
    Err(xpanel_err(
        ErrorCode::PreconditionFailed,
        "inode figures are unreadable",
    ))
}

#[derive(Debug, Clone, Copy)]
pub struct CpuTicks {
    pub busy: u64,
    pub total: u64,
}

pub fn parse_cpu_ticks(text: &str) -> Option<CpuTicks> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if vals.len() < 5 {
        return None;
    }
    let total: u64 = vals.iter().copied().sum();
    let idle = vals[3].saturating_add(vals[4]);
    Some(CpuTicks {
        busy: total.saturating_sub(idle),
        total,
    })
}

pub fn cpu_percent_between(prev: Option<CpuTicks>, cur: Option<CpuTicks>) -> Option<f64> {
    let (p, c) = (prev?, cur?);
    let total = c.total.checked_sub(p.total)?;
    let busy = c.busy.checked_sub(p.busy)?;
    if total == 0 || busy > total {
        return None;
    }
    Some(((busy as f64 / total as f64) * 10_000.0).round() / 100.0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskDeviceLatency {
    pub name: String,
    pub read_await_ms: Option<f64>,
    pub write_await_ms: Option<f64>,
    pub util_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskLatency {
    pub state: String,
    pub observed_at: Option<String>,
    pub interval_seconds: Option<f64>,
    pub await_ms: Option<f64>,
    pub devices: Vec<DiskDeviceLatency>,
}

impl Default for DiskLatency {
    fn default() -> Self {
        Self {
            state: "unavailable".to_string(),
            observed_at: None,
            interval_seconds: None,
            await_ms: None,
            devices: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DiskCounters {
    pub reads: u64,
    pub read_ms: u64,
    pub writes: u64,
    pub write_ms: u64,
    pub busy_ms: u64,
}

fn is_whole_disk(name: &str) -> bool {
    let prefixes = ["sd", "vd", "xvd", "hd"];
    for p in prefixes {
        if let Some(rest) = name.strip_prefix(p) {
            return !rest.is_empty()
                && rest.len() <= 3
                && rest.bytes().all(|b| b.is_ascii_lowercase());
        }
    }
    if let Some(rest) = name.strip_prefix("nvme")
        && let Some((ctrl, ns)) = rest.split_once('n')
    {
        return !ctrl.is_empty()
            && ctrl.bytes().all(|b| b.is_ascii_digit())
            && !ns.is_empty()
            && ns.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

pub fn parse_diskstats(text: &str) -> BTreeMap<String, DiskCounters> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 14 || !is_whole_disk(fields[2]) {
            continue;
        }
        let Ok(reads) = fields[3].parse::<u64>() else {
            continue;
        };
        let Ok(read_ms) = fields[6].parse::<u64>() else {
            continue;
        };
        let Ok(writes) = fields[7].parse::<u64>() else {
            continue;
        };
        let Ok(write_ms) = fields[10].parse::<u64>() else {
            continue;
        };
        let Ok(busy_ms) = fields[12].parse::<u64>() else {
            continue;
        };
        map.insert(
            fields[2].to_string(),
            DiskCounters {
                reads,
                read_ms,
                writes,
                write_ms,
                busy_ms,
            },
        );
    }
    map
}

pub struct HostMetricsService {
    executor: Arc<LinuxHostExecutor>,
    db: Arc<dyn AgentDbPort>,
    state: Mutex<MetricsCollectorState>,
}

struct MetricsCollectorState {
    prev_cpu: Option<CpuTicks>,
    prev_disks: Option<(Instant, BTreeMap<String, DiskCounters>)>,
    prev_account_io: BTreeMap<u32, (Instant, u64, u64)>,
    latest_disk_latency: DiskLatency,
    last_pruned: Option<Instant>,
}

impl HostMetricsService {
    pub fn new(executor: Arc<LinuxHostExecutor>, db: Arc<dyn AgentDbPort>) -> Self {
        Self {
            executor,
            db,
            state: Mutex::new(MetricsCollectorState {
                prev_cpu: None,
                prev_disks: None,
                prev_account_io: BTreeMap::new(),
                latest_disk_latency: DiskLatency::default(),
                last_pruned: None,
            }),
        }
    }

    pub async fn latest_disk_latency(&self) -> DiskLatency {
        self.state.lock().await.latest_disk_latency.clone()
    }

    pub async fn collect_monitoring_io(
        &self,
        store: &FileDesiredStateStore,
    ) -> Result<serde_json::Value> {
        let obs = self.collect_once().await?;
        let latency = self.latest_disk_latency().await;
        let psi = read_io_psi(&self.executor).await;
        let observed_at = now_iso_millis_utc();
        let (accounts, unmeasured) = self.collect_account_io_ranks(store).await;
        let mem_used = obs
            .memory_total_bytes
            .zip(obs.memory_available_bytes)
            .map(|(t, a)| t.saturating_sub(a));
        let host = serde_json::json!({
            "cpuPercent": obs.cpu_percent,
            "memoryUsedBytes": mem_used,
            "memoryTotalBytes": obs.memory_total_bytes,
            "loadAvg1m": obs.load1,
            "psiSomeAvg10": psi.0,
            "psiFullAvg10": psi.1,
            "awaitMs": latency.await_ms,
        });
        let state_label = if unmeasured > 0 || obs.cpu_percent.is_none() || mem_used.is_none() {
            "partial"
        } else {
            "read"
        };
        Ok(serde_json::json!({
            "state": state_label,
            "reason": serde_json::Value::Null,
            "observedAt": observed_at,
            "host": host,
            "sample": obs,
            "diskLatency": latency,
            "disk": latency,
            "accounts": accounts,
            "unmeasuredAccounts": unmeasured,
        }))
    }

    pub async fn collect_analytics_io(
        &self,
        store: &FileDesiredStateStore,
    ) -> Result<serde_json::Value> {
        let obs = self.collect_once().await?;
        let latency = self.latest_disk_latency().await;
        let psi = read_io_psi(&self.executor).await;
        let at = now_iso_millis_utc();
        let (accounts, unmeasured) = self.collect_account_io_ranks(store).await;
        let sum_u64 = |key: &str| -> u64 {
            accounts
                .iter()
                .filter_map(|row| row.get(key).and_then(|v| v.as_u64()))
                .sum()
        };
        let mem_used = obs
            .memory_total_bytes
            .zip(obs.memory_available_bytes)
            .map(|(t, a)| t.saturating_sub(a))
            .unwrap_or(0);
        let mem_total = obs.memory_total_bytes.unwrap_or(0);
        let current = serde_json::json!({
            "at": at,
            "readBytesPerSec": sum_u64("readBytesPerSec"),
            "writeBytesPerSec": sum_u64("writeBytesPerSec"),
            "readIops": 0,
            "writeIops": 0,
            "cpuPercent": obs.cpu_percent.unwrap_or(0.0),
            "memoryUsedBytes": mem_used,
            "memoryTotalBytes": mem_total,
            "loadAvg1m": obs.load1.unwrap_or(0.0),
            "psiSomeAvg10": psi.0.unwrap_or(0.0),
            "psiFullAvg10": psi.1.unwrap_or(0.0),
            "awaitMs": latency.await_ms.unwrap_or(0.0),
        });
        Ok(serde_json::json!({
            "available": true,
            "at": at,
            "observedAt": at,
            "current": current,
            "history": [current],
            "accounts": accounts,
            "unmeasuredAccounts": unmeasured,
            "sample": obs,
            "diskLatency": latency,
        }))
    }

    async fn collect_account_io_ranks(
        &self,
        store: &FileDesiredStateStore,
    ) -> (Vec<serde_json::Value>, usize) {
        let Ok(snap) = store.read_snapshot() else {
            return (Vec::new(), 0);
        };
        let plans: BTreeMap<String, PlanRecord> = snap
            .plans
            .iter()
            .map(|p| (p.id.clone(), p.clone()))
            .collect();
        let now_inst = Instant::now();
        let mut rows = Vec::new();
        let mut unmeasured = 0usize;
        let mut prev_map = self.state.lock().await;

        for acc in snap
            .accounts
            .iter()
            .filter(|a| a.account.status == AccountStatus::Active)
        {
            let Ok(Some(slice)) = self.executor.read_slice_metrics(acc.account.uid).await else {
                unmeasured += 1;
                continue;
            };
            let (read_bps, write_bps) = match prev_map.prev_account_io.get(&acc.account.uid) {
                Some(&(prev_inst, prev_r, prev_w)) => {
                    let dt = now_inst.duration_since(prev_inst).as_secs_f64();
                    if dt > 0.05 && slice.io_read_bytes >= prev_r && slice.io_write_bytes >= prev_w
                    {
                        (
                            ((slice.io_read_bytes - prev_r) as f64 / dt).round() as u64,
                            ((slice.io_write_bytes - prev_w) as f64 / dt).round() as u64,
                        )
                    } else {
                        (0, 0)
                    }
                }
                None => (0, 0),
            };
            prev_map.prev_account_io.insert(
                acc.account.uid,
                (now_inst, slice.io_read_bytes, slice.io_write_bytes),
            );
            let eff = plans
                .get(&acc.account.plan_id)
                .map(|p| acc.effective_resources(p));
            let memory_limit_mb = eff
                .as_ref()
                .map(|r| {
                    serde_json::to_value(r.memory_mb).unwrap_or(serde_json::json!("unlimited"))
                })
                .unwrap_or_else(|| serde_json::json!("unlimited"));
            let pids_limit = eff
                .as_ref()
                .map(|r| {
                    serde_json::to_value(r.max_processes).unwrap_or(serde_json::json!("unlimited"))
                })
                .unwrap_or_else(|| serde_json::json!("unlimited"));

            rows.push(serde_json::json!({
                "accountId": acc.account.id,
                "username": acc.account.username,
                "uid": acc.account.uid,
                "readBytesPerSec": read_bps,
                "writeBytesPerSec": write_bps,
                "readBytesTotal": slice.io_read_bytes,
                "writeBytesTotal": slice.io_write_bytes,
                "readIops": 0,
                "writeIops": 0,
                "cpuPercent": 0.0,
                "cpuUsageUsec": slice.cpu_usage_usec,
                "memoryCurrentBytes": slice.memory_current_bytes,
                "memoryLimitMb": memory_limit_mb,
                "pidsCurrent": slice.pids_current,
                "pidsLimit": pids_limit,
                "statusLevel": "ok",
            }));
        }
        rows.sort_by(|a, b| {
            let ta = a["readBytesPerSec"].as_u64().unwrap_or(0)
                + a["writeBytesPerSec"].as_u64().unwrap_or(0);
            let tb = b["readBytesPerSec"].as_u64().unwrap_or(0)
                + b["writeBytesPerSec"].as_u64().unwrap_or(0);
            tb.cmp(&ta)
        });
        (rows, unmeasured)
    }

    pub async fn collect_once(&self) -> Result<HostMetricsObservation> {
        let df_cmd = vec![
            "/usr/bin/df".to_string(),
            "-B1".to_string(),
            "-P".to_string(),
            "/".to_string(),
        ];
        let (load_res, mem_res, df_res, stat_res, diskstats_res, proc_count) = tokio::join!(
            self.executor.read_file("/proc/loadavg"),
            self.executor.read_file("/proc/meminfo"),
            self.executor.run_command(&df_cmd),
            self.executor.read_file("/proc/stat"),
            self.executor.read_file("/proc/diskstats"),
            tokio::task::spawn_blocking(|| {
                fs::read_dir("/proc").ok().map(|entries| {
                    entries
                        .flatten()
                        .filter(|e| {
                            e.file_name().to_str().is_some_and(|s| {
                                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
                            })
                        })
                        .count() as u64
                })
            }),
        );

        let mut obs = HostMetricsObservation::default();
        if let Ok(Some(load_text)) = load_res
            && let Ok(l) = parse_loadavg(&load_text)
        {
            obs.load1 = Some(l.load1);
            obs.load5 = Some(l.load5);
            obs.load15 = Some(l.load15);
        }
        if let Ok(Some(mem_text)) = mem_res {
            if let Ok(m) = parse_meminfo(&mem_text) {
                obs.memory_total_bytes = Some(m.total_bytes);
                obs.memory_available_bytes = Some(m.available_bytes);
            }
            if let (Some(st), Some(sf)) = (
                parse_meminfo_kb(&mem_text, "SwapTotal"),
                parse_meminfo_kb(&mem_text, "SwapFree"),
            ) && sf <= st
            {
                obs.swap_total_bytes = Some(st);
                obs.swap_free_bytes = Some(sf);
            }
        }
        if let Ok(df) = df_res
            && df.ok
            && let Ok(parsed) = parse_df(&df.stdout)
            && parsed.mount == "/"
        {
            obs.disk_total_bytes = Some(parsed.total_bytes);
            obs.disk_used_bytes = Some(parsed.used_bytes);
            obs.disk_available_bytes = Some(parsed.available_bytes);
        }
        if let Ok(Some(cnt)) = proc_count
            && cnt > 0
        {
            obs.processes = Some(cnt);
        }

        let cpu_ticks = stat_res.ok().flatten().and_then(|s| parse_cpu_ticks(&s));
        let disk_map = diskstats_res
            .ok()
            .flatten()
            .map(|s| parse_diskstats(&s))
            .unwrap_or_default();

        let now_inst = Instant::now();
        let now_str = now_iso_utc();
        let mut st = self.state.lock().await;
        obs.cpu_percent = cpu_percent_between(st.prev_cpu, cpu_ticks);
        st.prev_cpu = cpu_ticks;

        if !disk_map.is_empty() {
            if let Some((prev_t, ref prev_map)) = st.prev_disks {
                let elapsed_ms = now_inst.duration_since(prev_t).as_millis() as f64;
                if elapsed_ms > 0.0 {
                    let mut devices = Vec::new();
                    let mut total_ops = 0u64;
                    let mut total_wait_ms = 0u64;
                    for (name, cur) in &disk_map {
                        if let Some(prev) = prev_map.get(name)
                            && let (
                                Some(reads),
                                Some(writes),
                                Some(read_ms),
                                Some(write_ms),
                                Some(busy_ms),
                            ) = (
                                cur.reads.checked_sub(prev.reads),
                                cur.writes.checked_sub(prev.writes),
                                cur.read_ms.checked_sub(prev.read_ms),
                                cur.write_ms.checked_sub(prev.write_ms),
                                cur.busy_ms.checked_sub(prev.busy_ms),
                            )
                        {
                            total_ops = total_ops.saturating_add(reads + writes);
                            total_wait_ms = total_wait_ms.saturating_add(read_ms + write_ms);
                            let round2 = |v: f64| (v * 100.0).round() / 100.0;
                            devices.push(DiskDeviceLatency {
                                name: name.clone(),
                                read_await_ms: if reads > 0 {
                                    Some(round2(read_ms as f64 / reads as f64))
                                } else {
                                    None
                                },
                                write_await_ms: if writes > 0 {
                                    Some(round2(write_ms as f64 / writes as f64))
                                } else {
                                    None
                                },
                                util_percent: round2(
                                    ((busy_ms as f64 / elapsed_ms) * 100.0).min(100.0),
                                ),
                            });
                        }
                    }
                    if !devices.is_empty() {
                        let round2 = |v: f64| (v * 100.0).round() / 100.0;
                        st.latest_disk_latency = DiskLatency {
                            state: if total_ops > 0 {
                                "read".to_string()
                            } else {
                                "idle".to_string()
                            },
                            observed_at: Some(now_str.clone()),
                            interval_seconds: Some(round2(elapsed_ms / 1000.0)),
                            await_ms: if total_ops > 0 {
                                Some(round2(total_wait_ms as f64 / total_ops as f64))
                            } else {
                                None
                            },
                            devices,
                        };
                    }
                }
            }
            st.prev_disks = Some((now_inst, disk_map));
        }

        let should_prune = st
            .last_pruned
            .is_none_or(|p| now_inst.duration_since(p) >= Duration::from_secs(3600));
        if should_prune {
            st.last_pruned = Some(now_inst);
        }
        drop(st);

        if obs.has_any() {
            let _ = self.db.record_host_metrics(&now_str, &obs).await;
        }
        if should_prune {
            let cutoff = (time::OffsetDateTime::now_utc() - time::Duration::days(8))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| now_str.clone());
            let _ = self.db.prune_metrics_history(&cutoff).await;
        }

        Ok(obs)
    }
}

impl HostMetricsCollector for HostMetricsService {
    fn sample_host(&self) -> Result<serde_json::Value> {
        let fut = self.collect_once();
        let obs = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                let handle = scope.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            xpanel_err(
                                ErrorCode::ServiceUnavailable,
                                format!("tokio runtime error: {e}"),
                            )
                        })?;
                    rt.block_on(fut)
                });
                handle.join().map_err(|_| {
                    xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        "metrics worker thread panicked",
                    )
                })?
            })?
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| {
                    xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        format!("tokio runtime error: {e}"),
                    )
                })?;
            rt.block_on(fut)?
        };
        serde_json::to_value(obs).map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("serialize error: {e}"),
            )
        })
    }
}

fn parse_psi_avg10(line: &str) -> Option<f64> {
    for part in line.split_whitespace() {
        if let Some(raw) = part.strip_prefix("avg10=")
            && let Ok(v) = raw.parse::<f64>()
            && v.is_finite()
            && v >= 0.0
        {
            return Some(v);
        }
    }
    None
}

async fn read_io_psi(executor: &LinuxHostExecutor) -> (Option<f64>, Option<f64>) {
    let Ok(Some(raw)) = executor.read_file("/proc/pressure/io").await else {
        return (None, None);
    };
    let mut some_v = None;
    let mut full_v = None;
    for line in raw.lines() {
        if line.starts_with("some ") {
            some_v = parse_psi_avg10(line);
        } else if line.starts_with("full ") {
            full_v = parse_psi_avg10(line);
        }
    }
    (some_v, full_v)
}

pub async fn build_host_info(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
) -> Result<serde_json::Value> {
    let df_root_args = [
        "/usr/bin/df".to_string(),
        "-B1".to_string(),
        "-P".to_string(),
        "/".to_string(),
    ];
    let (load_res, mem_res, df_root_res) = tokio::join!(
        executor.read_file("/proc/loadavg"),
        executor.read_file("/proc/meminfo"),
        executor.run_command(&df_root_args),
    );
    let load_text = load_res?.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "host measurements could not be read",
        )
    })?;
    let mem_text = mem_res?.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "host measurements could not be read",
        )
    })?;
    let df_root = df_root_res?;
    if !df_root.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "host measurements could not be read",
        ));
    }
    let load = parse_loadavg(&load_text)?;
    let memory = parse_meminfo(&mem_text)?;
    let disk = parse_df(&df_root.stdout)?;

    let home_df_args = [
        "/usr/bin/df".to_string(),
        "-B1".to_string(),
        "-P".to_string(),
        "/home".to_string(),
    ];
    let inode_df_args = [
        "/usr/bin/df".to_string(),
        "-P".to_string(),
        "-i".to_string(),
        "/home".to_string(),
    ];
    let ((disks, disk_coverage), identity, config_checks, home_df, inode_df) = tokio::join!(
        read_host_disk_inventory(executor),
        read_host_identity(executor, store),
        read_host_config_checks(executor),
        executor.run_command(&home_df_args),
        executor.run_command(&inode_df_args),
    );

    let mut home_on_root = false;
    if let Ok(res) = home_df
        && res.ok
        && let Ok(parsed) = parse_df(&res.stdout)
    {
        home_on_root = parsed.mount == "/" || parsed.filesystem == disk.filesystem;
    }

    let mut inodes: Option<HostInodes> = None;
    if let Ok(res) = inode_df
        && res.ok
        && let Ok(parsed) = parse_df_inodes(&res.stdout)
    {
        if parsed.mount == "/" {
            home_on_root = true;
        }
        inodes = Some(parsed);
    }

    let mut body = serde_json::json!({
        "load": load,
        "memory": memory,
        "disk": disk,
        "disks": disks,
        "diskCoverage": disk_coverage,
        "identity": identity,
        "sampledAt": now_iso_utc(),
    });
    if let Some(map) = body.as_object_mut() {
        if let Some(ino) = inodes {
            map.insert(
                "inodes".into(),
                serde_json::to_value(ino).unwrap_or_default(),
            );
        }
        if home_on_root {
            map.insert("homeOnRoot".into(), serde_json::Value::Bool(true));
        }
        if let Some(certs) = identity.get("certificates").cloned() {
            map.insert("certificates".into(), certs);
        }
        if config_checks.as_object().is_some_and(|o| !o.is_empty()) {
            map.insert("configChecks".into(), config_checks);
        }
    }
    Ok(body)
}

async fn read_host_disk_inventory(
    executor: &LinuxHostExecutor,
) -> (Vec<HostDisk>, serde_json::Value) {
    let sampled_at = now_iso_utc();
    let mountinfo = executor
        .read_file("/proc/self/mountinfo")
        .await
        .ok()
        .flatten();
    let Some(before) = mountinfo else {
        return (
            Vec::new(),
            serde_json::json!({
                "status": "unavailable",
                "source": "df",
                "inventorySource": "proc-self-mountinfo",
                "mounts": [],
                "unavailableMounts": [],
                "unexpectedMounts": [],
                "mountInfoSha256": null,
                "sampledAt": sampled_at,
                "reason": "mount_inventory_unavailable"
            }),
        );
    };
    let mut expected_mounts = BTreeSet::new();
    for line in before.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        if fields.len() >= 5 && fields[4].starts_with('/') {
            expected_mounts.insert(fields[4].replace("\\040", " "));
        }
    }
    let mount_sha = sha256_hex(before.as_bytes());
    let df_res = executor
        .run_command(&[
            "/usr/bin/df".to_string(),
            "--all".to_string(),
            "-B1".to_string(),
            "-P".to_string(),
        ])
        .await;
    let Ok(res) = df_res else {
        return (
            Vec::new(),
            serde_json::json!({
                "status": "unavailable",
                "source": "df",
                "inventorySource": "proc-self-mountinfo",
                "mounts": expected_mounts.into_iter().collect::<Vec<_>>(),
                "unavailableMounts": [],
                "unexpectedMounts": [],
                "mountInfoSha256": mount_sha,
                "sampledAt": sampled_at,
                "reason": "df_unavailable"
            }),
        );
    };

    let mut disks_by_mount = BTreeMap::<String, HostDisk>::new();
    for line in res.stdout.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 6 || parts[1] == "-" {
            continue;
        }
        let (Ok(total), Ok(used), Ok(avail)) = (
            parts[1].parse::<u64>(),
            parts[2].parse::<u64>(),
            parts[3].parse::<u64>(),
        ) else {
            continue;
        };
        let mount = parts[5..].join(" ");
        disks_by_mount.entry(mount.clone()).or_insert(HostDisk {
            filesystem: parts[0].to_string(),
            mount,
            total_bytes: total,
            used_bytes: used,
            available_bytes: avail,
        });
    }
    let disks: Vec<HostDisk> = disks_by_mount.values().cloned().collect();
    let mounts: Vec<String> = expected_mounts.iter().cloned().collect();
    let unavailable: Vec<String> = expected_mounts
        .iter()
        .filter(|m| !disks_by_mount.contains_key(*m))
        .cloned()
        .collect();
    let status = if res.ok && unavailable.is_empty() {
        "complete"
    } else if !disks.is_empty() {
        "incomplete"
    } else {
        "unavailable"
    };
    (
        disks,
        serde_json::json!({
            "status": status,
            "source": "df",
            "inventorySource": "proc-self-mountinfo",
            "mounts": mounts,
            "unavailableMounts": unavailable,
            "unexpectedMounts": [],
            "mountInfoSha256": mount_sha,
            "sampledAt": now_iso_utc(),
        }),
    )
}

async fn read_host_identity(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Ok(Some(os_rel)) = executor.read_file("/etc/os-release").await {
        for line in os_rel.lines() {
            if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
                map.insert(
                    "system".into(),
                    serde_json::Value::String(val.trim_matches('"').to_string()),
                );
                break;
            }
        }
    }
    if let Ok(Some(up)) = executor.read_file("/proc/uptime").await
        && let Some(secs) = up
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
        && secs.is_finite()
        && secs >= 0.0
    {
        map.insert(
            "uptimeSeconds".into(),
            serde_json::json!(secs.floor() as u64),
        );
    }
    if let Ok(u) = executor
        .run_command(&["/usr/bin/uname".to_string(), "-r".to_string()])
        .await
    {
        let k = u.stdout.trim();
        if !k.is_empty() {
            map.insert("kernel".into(), serde_json::json!(k));
        }
    }
    for bin in ["/usr/bin/hostname", "/bin/hostname"] {
        if Path::new(bin).exists()
            && let Ok(h) = executor
                .run_command(&[bin.to_string(), "-f".to_string()])
                .await
        {
            let name = h.stdout.trim();
            if !name.is_empty() {
                map.insert("hostname".into(), serde_json::json!(name));
                break;
            }
        }
    }
    if let Ok(Some(cpu)) = executor.read_file("/proc/cpuinfo").await {
        let cores = cpu.lines().filter(|l| l.starts_with("processor")).count();
        if cores > 0 {
            map.insert("cores".into(), serde_json::json!(cores));
        }
        if let Some(model) = cpu
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_string())
            && !model.is_empty()
        {
            map.insert("model".into(), serde_json::json!(model));
        }
    }
    if let Ok(Some(ver)) = executor.read_file("/opt/xpanel/VERSION").await {
        let v = ver.trim();
        if !v.is_empty() {
            map.insert("version".into(), serde_json::json!(v));
        }
    } else if let Ok(v) = std::env::var("XPANEL_VERSION")
        && !v.trim().is_empty()
    {
        map.insert("version".into(), serde_json::json!(v.trim()));
    }
    for path in [
        "/sys/fs/cgroup/xpanel.slice/cgroup.subtree_control",
        "/sys/fs/cgroup/cgroup.subtree_control",
    ] {
        if let Ok(Some(sub)) = executor.read_file(path).await {
            let ctrls: BTreeSet<&str> = sub.split_whitespace().collect();
            map.insert(
                "enforcedLimits".into(),
                serde_json::json!({
                    "cpu": ctrls.contains("cpu"),
                    "memory": ctrls.contains("memory"),
                    "io": ctrls.contains("io"),
                    "pids": ctrls.contains("pids"),
                }),
            );
            break;
        }
    }
    let observed_limits = observe_host_limits(executor, store, "/home").await;
    map.insert("observedLimits".into(), observed_limits);
    serde_json::Value::Object(map)
}

async fn read_host_config_checks(executor: &LinuxHostExecutor) -> serde_json::Value {
    let at = now_iso_utc();
    let nginx_fut = async {
        for bin in ["/usr/sbin/nginx", "/usr/bin/nginx"] {
            if Path::new(bin).exists()
                && let Ok(res) = executor
                    .run_command(&[bin.to_string(), "-t".to_string()])
                    .await
            {
                return Some(serde_json::json!({ "ok": res.ok, "at": at }));
            }
        }
        None
    };
    let apache_fut = async {
        for bin in ["/usr/sbin/apachectl", "/usr/sbin/apache2ctl"] {
            if Path::new(bin).exists()
                && let Ok(res) = executor
                    .run_command(&[bin.to_string(), "configtest".to_string()])
                    .await
            {
                return Some(serde_json::json!({ "ok": res.ok, "at": at }));
            }
        }
        None
    };
    let (nginx_res, apache_res) = tokio::join!(nginx_fut, apache_fut);
    let mut map = serde_json::Map::new();
    if let Some(v) = nginx_res {
        map.insert("nginx".into(), v);
    }
    if let Some(v) = apache_res {
        map.insert("apache".into(), v);
    }
    serde_json::Value::Object(map)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFpmVersion {
    pub version: String,
    pub masters: usize,
    pub running: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostServiceStatus {
    pub id: String,
    pub label: String,
    pub unit: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fpm: Option<HostFpmVersion>,
}

const HOST_SERVICES: &[(&str, &str, &[&str])] = &[
    ("nginx", "nginx", &["nginx.service"]),
    ("apache", "Apache", &["apache2.service", "httpd.service"]),
    ("mariadb", "MariaDB", &["mariadb.service", "mysql.service"]),
    ("postgresql", "PostgreSQL", &["postgresql.service"]),
    (
        "redis",
        "Redis",
        &["redis-server.service", "redis.service", "valkey.service"],
    ),
    ("postfix", "Postfix", &["postfix.service"]),
    ("dovecot", "Dovecot", &["dovecot.service"]),
    ("pure-ftpd", "pure-ftpd", &["pure-ftpd.service"]),
    ("pdns", "PowerDNS", &["pdns.service"]),
    ("opendkim", "OpenDKIM", &["opendkim.service"]),
    ("xpanel-api", "xpanel-api", &["xpanel-api.service"]),
    ("xpanel-agent", "xpanel-agent", &["xpanel-agent.service"]),
    ("cron", "cron", &["cron.service", "cronie.service"]),
    ("ssh", "ssh", &["ssh.service", "sshd.service"]),
];

const SUPPORTED_PHP_VERSIONS: &[&str] = &["8.5", "8.4", "8.3", "8.2", "8.1", "8.0", "7.4"];

pub async fn read_host_services(executor: &LinuxHostExecutor) -> Result<Vec<HostServiceStatus>> {
    let service_futs = HOST_SERVICES.iter().map(|&(id, label, units)| async move {
        let mut chosen = HostServiceStatus {
            id: id.to_string(),
            label: label.to_string(),
            unit: None,
            state: "unchecked".to_string(),
            fpm: None,
        };
        let mut probed = false;
        for &unit in units {
            let res = executor
                .run_command(&[
                    "/usr/bin/systemctl".to_string(),
                    "show".to_string(),
                    "-p".to_string(),
                    "LoadState".to_string(),
                    "-p".to_string(),
                    "ActiveState".to_string(),
                    "--value".to_string(),
                    "--".to_string(),
                    unit.to_string(),
                ])
                .await?;
            if !res.ok {
                continue;
            }
            probed = true;
            let mut lines = res.stdout.trim().lines();
            let load = lines.next().unwrap_or("");
            let active = lines.next().unwrap_or("");
            if load != "loaded" {
                continue;
            }
            chosen = HostServiceStatus {
                id: id.to_string(),
                label: label.to_string(),
                unit: Some(unit.to_string()),
                state: match active {
                    "active" => "active",
                    "failed" => "failed",
                    _ => "inactive",
                }
                .to_string(),
                fpm: None,
            };
            break;
        }
        if chosen.unit.is_none() {
            chosen.state = if probed {
                "not-installed".to_string()
            } else {
                "unchecked".to_string()
            };
        }
        Ok::<HostServiceStatus, xpanel_core::XpanelError>(chosen)
    });

    let (service_results, fpm_rows) = tokio::join!(
        futures::future::join_all(service_futs),
        read_fpm_version_rows(executor),
    );
    let mut rows = Vec::with_capacity(service_results.len() + fpm_rows.len());
    for item in service_results {
        rows.push(item?);
    }
    if let Some(apache_idx) = rows.iter().position(|r| r.id == "apache") {
        let mut tail = rows.split_off(apache_idx + 1);
        rows.extend(fpm_rows);
        rows.append(&mut tail);
    } else {
        rows.extend(fpm_rows);
    }
    Ok(rows)
}

async fn read_fpm_version_rows(executor: &LinuxHostExecutor) -> Vec<HostServiceStatus> {
    let units_args = [
        "/usr/bin/systemctl".to_string(),
        "list-units".to_string(),
        "--type=service".to_string(),
        "--all".to_string(),
        "--plain".to_string(),
        "--no-legend".to_string(),
        "--no-pager".to_string(),
    ];
    let files_args = [
        "/usr/bin/systemctl".to_string(),
        "list-unit-files".to_string(),
        "--type=service".to_string(),
        "--plain".to_string(),
        "--no-legend".to_string(),
        "--no-pager".to_string(),
    ];
    let (units_res, files_res) = tokio::join!(
        executor.run_command(&units_args),
        executor.run_command(&files_args),
    );
    let (Ok(u), Ok(f)) = (units_res, files_res) else {
        return vec![HostServiceStatus {
            id: "php-fpm".to_string(),
            label: "PHP-FPM".to_string(),
            unit: None,
            state: "unchecked".to_string(),
            fpm: None,
        }];
    };
    if !u.ok || !f.ok {
        return vec![HostServiceStatus {
            id: "php-fpm".to_string(),
            label: "PHP-FPM".to_string(),
            unit: None,
            state: "unchecked".to_string(),
            fpm: None,
        }];
    }
    let mut unit_states = BTreeMap::<String, String>::new();
    for line in u.stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 {
            unit_states.insert(parts[0].to_string(), parts[2].to_string());
        }
    }
    let mut unit_boot = BTreeMap::<String, String>::new();
    for line in f.stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            unit_boot.insert(parts[0].to_string(), parts[1].to_string());
        }
    }

    let mut out = Vec::new();
    for &ver in SUPPORTED_PHP_VERSIONS {
        let compact = ver.replace('.', "");
        let distro_units = [
            format!("php{ver}-fpm.service"),
            format!("php{compact}-php-fpm.service"),
        ];
        let masters: Vec<(&String, &String)> = unit_states
            .iter()
            .filter(|(unit, _)| {
                unit.starts_with("xpanel-php-fpm-") && unit.ends_with(&format!("-{ver}.service"))
            })
            .collect();
        let distro_present = distro_units
            .iter()
            .any(|du| unit_states.contains_key(du) || unit_boot.contains_key(du));
        if masters.is_empty() && !distro_present {
            continue;
        }
        let running = masters.iter().filter(|(_, s)| *s == "active").count();
        let failed = masters.iter().filter(|(_, s)| *s == "failed").count();
        let state = if !masters.is_empty() && running == masters.len() {
            "active"
        } else if failed > 0 {
            "failed"
        } else {
            "inactive"
        };
        out.push(HostServiceStatus {
            id: format!("php-fpm-{compact}"),
            label: format!("PHP-FPM {ver}"),
            unit: None,
            state: state.to_string(),
            fpm: Some(HostFpmVersion {
                version: ver.to_string(),
                masters: masters.len(),
                running,
                failed,
            }),
        });
    }
    if out.is_empty() {
        out.push(HostServiceStatus {
            id: "php-fpm".to_string(),
            label: "PHP-FPM".to_string(),
            unit: None,
            state: "not-installed".to_string(),
            fpm: None,
        });
    }
    out
}

pub async fn restart_host_service(
    executor: &LinuxHostExecutor,
    id: &str,
    os: &SupportedOs,
) -> Result<HostServiceStatus> {
    let services = read_host_services(executor).await?;
    let current = services.into_iter().find(|s| s.id == id).ok_or_else(|| {
        xpanel_err(
            ErrorCode::NotFound,
            "that service is not one of the services this panel restarts",
        )
    })?;
    let Some(unit) = current.unit.as_deref() else {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!(
                "{} is not installed or unchecked on this server",
                current.label
            ),
        ));
    };

    let test_argv: Option<Vec<String>> = match id {
        "nginx" => Some(vec![
            if Path::new("/usr/sbin/nginx").exists() {
                "/usr/sbin/nginx"
            } else {
                "/usr/bin/nginx"
            }
            .to_string(),
            "-t".to_string(),
        ]),
        "apache" => Some(vec![
            if os.family == OsFamily::Debian {
                "/usr/sbin/apache2ctl"
            } else {
                "/usr/sbin/apachectl"
            }
            .to_string(),
            "configtest".to_string(),
        ]),
        "postfix" => Some(vec!["/usr/sbin/postfix".to_string(), "check".to_string()]),
        "dovecot" => Some(vec!["/usr/bin/doveconf".to_string(), "-n".to_string()]),
        "ssh" => Some(vec!["/usr/sbin/sshd".to_string(), "-t".to_string()]),
        _ => None,
    };

    if let Some(argv) = test_argv {
        let checked = executor.run_command(&argv).await?;
        if !checked.ok {
            return Err(xpanel_err_detail(
                ErrorCode::ConfigTestFailed,
                format!(
                    "{} was not restarted: its configuration test failed ({})",
                    current.label,
                    checked.stderr.trim()
                ),
                &[
                    ("stateChanged", serde_json::json!(false)),
                    ("reason", serde_json::json!("config_test_failed")),
                    ("unit", serde_json::json!(unit)),
                ],
            ));
        }
    }

    let restarted = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "restart".to_string(),
            "--".to_string(),
            unit.to_string(),
        ])
        .await?;
    if !restarted.ok {
        return Err(xpanel_err(
            ErrorCode::ConfigTestFailed,
            format!(
                "{} did not restart ({})",
                current.label,
                restarted.stderr.trim()
            ),
        ));
    }
    let after = read_host_services(executor)
        .await?
        .into_iter()
        .find(|s| s.id == id);
    Ok(after.unwrap_or(current))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaUserRow {
    pub username: String,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaUsageRead {
    pub state: String,
    pub reason: Option<String>,
    pub observed_at: String,
    pub users: Vec<QuotaUserRow>,
}

pub fn parse_repquota_usage(stdout: &str) -> Option<Vec<QuotaUserRow>> {
    if !stdout.to_ascii_lowercase().contains("block limits") {
        return None;
    }
    let lower = stdout.to_ascii_lowercase();
    if lower.contains("(mb)")
        || lower.contains("(gb)")
        || lower.contains("(mib)")
        || lower.contains("(gib)")
        || lower.contains("mbytes")
        || lower.contains("gbytes")
    {
        return None;
    }
    let mut users = BTreeMap::<String, u64>::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let user = parts[0];
        let flags = parts[1];
        if flags.len() != 2 || !flags.bytes().all(|b| b == b'+' || b == b'-') {
            continue;
        }
        let Ok(used_kb) = parts[2].parse::<u64>() else {
            continue;
        };
        if users.contains_key(user) {
            return None;
        }
        users.insert(user.to_string(), used_kb.saturating_mul(1024));
    }
    Some(
        users
            .into_iter()
            .map(|(username, used_bytes)| QuotaUserRow {
                username,
                used_bytes,
            })
            .collect(),
    )
}

pub fn validate_quota_filesystem(raw: &str) -> Result<String> {
    if !raw.starts_with('/')
        || raw.len() > 1024
        || raw.contains("..")
        || raw.contains('\0')
        || (raw != "/" && raw.ends_with('/'))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "quota filesystem must be a canonical absolute mount path",
        ));
    }
    Ok(raw.to_string())
}

pub async fn resolve_home_quota_filesystem(
    executor: &LinuxHostExecutor,
    home_base: &str,
) -> Result<String> {
    let target = validate_quota_filesystem(home_base)?;
    let res = executor
        .run_command(&[
            "/usr/bin/findmnt".to_string(),
            "--noheadings".to_string(),
            "--raw".to_string(),
            "--output".to_string(),
            "TARGET".to_string(),
            "--target".to_string(),
            target,
        ])
        .await?;
    let trimmed = res.stdout.trim();
    if !res.ok || trimmed.is_empty() || trimmed.contains('\n') {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the filesystem holding account homes could not be observed",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    validate_quota_filesystem(trimmed)
}

pub async fn observe_user_quota(
    executor: &LinuxHostExecutor,
    path: &str,
) -> Result<serde_json::Value> {
    let fs_path = resolve_home_quota_filesystem(executor, path).await?;
    let mut fields = BTreeMap::new();
    for field in ["TARGET", "SOURCE", "FSTYPE"] {
        let res = executor
            .run_command(&[
                "/usr/bin/findmnt".to_string(),
                "--noheadings".to_string(),
                "--raw".to_string(),
                "--output".to_string(),
                field.to_string(),
                "--target".to_string(),
                fs_path.clone(),
            ])
            .await?;
        if !res.ok || res.stdout.trim().is_empty() {
            return Ok(serde_json::json!({
                "filesystem": fs_path,
                "source": null,
                "filesystemType": null,
                "status": "unavailable",
                "reason": "mount_observation_failed",
            }));
        }
        fields.insert(field, res.stdout.trim().to_string());
    }
    let source = fields.get("SOURCE").cloned().unwrap_or_default();
    let fstype = fields.get("FSTYPE").cloned().unwrap_or_default();
    if fstype != "ext4" && fstype != "xfs" {
        return Ok(serde_json::json!({
            "filesystem": fs_path,
            "source": source,
            "filesystemType": fstype,
            "status": "unavailable",
            "reason": "filesystem_not_supported",
        }));
    }
    let q = executor
        .run_command(&[
            "/usr/sbin/quotaon".to_string(),
            "--print-state".to_string(),
            "--verbose".to_string(),
            "--user".to_string(),
            fs_path.clone(),
        ])
        .await?;
    let line = q.stdout.trim();
    let status =
        if line.ends_with("is on (enforced)") || (fstype != "xfs" && line.ends_with("is on")) {
            "enabled"
        } else if line.ends_with("is off") || line.ends_with("is on (accounting)") {
            "disabled"
        } else {
            "unavailable"
        };
    Ok(serde_json::json!({
        "filesystem": fs_path,
        "source": source,
        "filesystemType": fstype,
        "status": status,
        "reason": if status == "unavailable" { serde_json::json!("quota_state_unconfirmed") } else { serde_json::Value::Null },
    }))
}

pub async fn read_quota_usage(executor: &LinuxHostExecutor, home: &str) -> QuotaUsageRead {
    let observed_at = now_iso_utc();
    let Ok(mount) = resolve_home_quota_filesystem(executor, home).await else {
        return QuotaUsageRead {
            state: "unavailable".to_string(),
            reason: Some("quota_unavailable".to_string()),
            observed_at,
            users: Vec::new(),
        };
    };
    let Ok(report) = executor
        .run_command(&["/usr/sbin/repquota".to_string(), "-u".to_string(), mount])
        .await
    else {
        return QuotaUsageRead {
            state: "unavailable".to_string(),
            reason: Some("quota_unavailable".to_string()),
            observed_at,
            users: Vec::new(),
        };
    };
    if !report.ok {
        return QuotaUsageRead {
            state: "unavailable".to_string(),
            reason: Some("quota_unavailable".to_string()),
            observed_at,
            users: Vec::new(),
        };
    }
    match parse_repquota_usage(&report.stdout) {
        Some(users) => QuotaUsageRead {
            state: "read".to_string(),
            reason: None,
            observed_at,
            users,
        },
        None => QuotaUsageRead {
            state: "unavailable".to_string(),
            reason: Some("report_unreadable".to_string()),
            observed_at,
            users: Vec::new(),
        },
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthTotals {
    pub count: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthMonthEntry {
    pub web: BandwidthTotals,
    pub mail: BandwidthTotals,
    pub ftp: BandwidthTotals,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthLedger {
    pub since: String,
    pub updated_at: Option<String>,
    #[serde(default)]
    pub pending_bytes: u64,
    #[serde(default)]
    pub unavailable_sites: u64,
    #[serde(default)]
    pub skipped_lines: u64,
    #[serde(default)]
    pub cursors: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub months: BTreeMap<String, BTreeMap<String, BandwidthMonthEntry>>,
}

pub struct BandwidthMeterService {
    store: Arc<FileDesiredStateStore>,
    ledger_path: PathBuf,
    lock: Mutex<()>,
}

impl BandwidthMeterService {
    pub fn new(store: Arc<FileDesiredStateStore>) -> Self {
        Self {
            store,
            ledger_path: PathBuf::from(BANDWIDTH_LEDGER_PATH),
            lock: Mutex::new(()),
        }
    }

    pub async fn report(&self) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let now = time::OffsetDateTime::now_utc();
        let month = format!("{:04}-{:02}", now.year(), now.month() as u8);
        let today = format!(
            "{:04}-{:02}-{:02}",
            now.year(),
            now.month() as u8,
            now.day()
        );
        let snapshot = self.store.read_snapshot()?;
        let plans_by_id: BTreeMap<&str, &crate::ports::PlanRecord> =
            snapshot.plans.iter().map(|p| (p.id.as_str(), p)).collect();
        let ledger: Option<BandwidthLedger> = read_json_if_exists(&self.ledger_path).ok().flatten();

        let mut accounts_out = Vec::with_capacity(snapshot.accounts.len());
        for acc in &snapshot.accounts {
            let plan = plans_by_id.get(acc.account.plan_id.as_str()).copied();
            let limit_mb = plan.map(|p| acc.effective_resources(p).bandwidth_mb_month);
            let limit_bytes = match limit_mb {
                Some(Limit::Bounded(mb)) => Some(mb.saturating_mul(1024 * 1024)),
                _ => None,
            };
            let entry = ledger
                .as_ref()
                .and_then(|l| l.months.get(&month))
                .and_then(|m| m.get(&acc.account.id));
            let (web, mail, ftp, total_bytes) = if let (Some(l), Some(e)) = (&ledger, entry) {
                if l.updated_at.is_some() {
                    let sum = e.web.received_bytes
                        + e.web.sent_bytes
                        + e.mail.received_bytes
                        + e.mail.sent_bytes
                        + e.ftp.received_bytes
                        + e.ftp.sent_bytes;
                    (
                        Some(e.web.clone()),
                        Some(e.mail.clone()),
                        Some(e.ftp.clone()),
                        Some(sum),
                    )
                } else {
                    (None, None, None, None)
                }
            } else if ledger
                .as_ref()
                .and_then(|l| l.updated_at.as_ref())
                .is_some()
            {
                (
                    Some(BandwidthTotals::default()),
                    Some(BandwidthTotals::default()),
                    Some(BandwidthTotals::default()),
                    Some(0),
                )
            } else {
                (None, None, None, None)
            };
            let used_percent = match (total_bytes, limit_bytes) {
                (Some(t), Some(lim)) if lim > 0 => {
                    Some(((t as f64 / lim as f64) * 1000.0).round() / 10.0)
                }
                _ => None,
            };
            let limit_state = match (total_bytes, limit_bytes, used_percent) {
                (None, _, _) => "unmeasured",
                (Some(_), None, _) => "unlimited",
                (Some(_), Some(_), Some(pct)) if pct >= 100.0 => "over",
                (Some(_), Some(_), Some(pct)) if pct >= BANDWIDTH_NEAR_PERCENT => "near",
                _ => "within",
            };
            let relief = acc
                .extra
                .bandwidth_relief_date
                .as_deref()
                .filter(|d| *d >= today.as_str())
                .map(str::to_string);
            accounts_out.push(serde_json::json!({
                "username": acc.account.username,
                "domain": acc.account.primary_domain,
                "status": acc.account.status,
                "month": {
                    "web": web,
                    "mail": mail,
                    "ftp": ftp,
                },
                "totalBytes": total_bytes,
                "limitBytes": limit_bytes,
                "usedPercent": used_percent,
                "limitState": limit_state,
                "enforced": plan.is_some_and(|p| p.enforce_bandwidth),
                "limited": acc.extra.bandwidth_limited_month.is_some(),
                "customLimit": acc.extra.limits.as_ref().and_then(|l| l.resources.as_ref()).and_then(|r| r.bandwidth_mb_month).is_some(),
                "reliefThrough": relief,
            }));
        }

        let state = match &ledger {
            Some(l) if l.updated_at.is_some() => {
                if l.pending_bytes > 0 || l.unavailable_sites > 0 || l.skipped_lines > 0 {
                    "partial"
                } else {
                    "read"
                }
            }
            _ => "unavailable",
        };
        let since = ledger.as_ref().map(|l| l.since.clone());
        let updated_at = ledger.as_ref().and_then(|l| l.updated_at.clone());
        Ok(serde_json::json!({
            "state": state,
            "month": month,
            "since": since,
            "updatedAt": updated_at,
            "sources": {
                "web": { "state": state, "since": since },
                "mail": { "state": state, "since": since },
                "ftp": { "state": state, "since": since },
            },
            "pendingBytes": ledger.as_ref().map(|l| l.pending_bytes).unwrap_or(0),
            "unavailableSites": ledger.as_ref().map(|l| l.unavailable_sites).unwrap_or(0),
            "skippedLines": ledger.as_ref().map(|l| l.skipped_lines).unwrap_or(0),
            "accounts": accounts_out,
        }))
    }

    pub async fn collect_once(&self) -> Result<()> {
        let _guard = self.lock.lock().await;
        let now_str = now_iso_utc();
        let mut ledger: BandwidthLedger =
            read_json_if_exists(&self.ledger_path)?.unwrap_or_else(|| BandwidthLedger {
                since: now_str.clone(),
                updated_at: None,
                ..Default::default()
            });
        ledger.updated_at = Some(now_str);
        if ledger_writable(&self.ledger_path) {
            atomic_write_json(&self.ledger_path, &ledger, 0o600)?;
        }
        Ok(())
    }
}

fn ledger_writable(path: &Path) -> bool {
    path.parent().is_some_and(|p| p.exists())
}

pub async fn read_account_usage(
    executor: &LinuxHostExecutor,
    username: &str,
    uid: u32,
    home: &str,
    bandwidth: &BandwidthMeterService,
) -> serde_json::Value {
    let mut php_version: Option<String> = None;
    let mut disk_bytes: Option<u64> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut process_count: Option<u64> = None;

    if is_valid_username(username) && is_account_home(home, username) {
        for ver in SUPPORTED_PHP_VERSIONS {
            let unit = format!("xpanel-php-fpm-{username}-{ver}.service");
            if let Ok(res) = executor
                .run_command(&[
                    "/usr/bin/systemctl".to_string(),
                    "is-active".to_string(),
                    unit,
                ])
                .await
                && res.ok
                && res.stdout.trim() == "active"
            {
                php_version = Some((*ver).to_string());
                break;
            }
        }
        if let Ok(du) = executor
            .run_command(&[
                "/usr/bin/du".to_string(),
                "-s".to_string(),
                "-B1".to_string(),
                home.to_string(),
            ])
            .await
            && du.ok
            && let Some(bytes) = du
                .stdout
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
        {
            disk_bytes = Some(bytes);
        }
        if let Ok(Some(slice)) = executor.read_slice_metrics(uid).await {
            memory_bytes = Some(slice.memory_current_bytes);
            process_count = Some(slice.pids_current);
        }
    }

    let mut out = serde_json::json!({
        "phpVersion": php_version,
        "diskBytes": disk_bytes,
        "memoryBytes": memory_bytes,
        "processCount": process_count,
        "bandwidth": "unmeasured",
        "ioEnforced": null,
    });

    if let Ok(report) = bandwidth.report().await
        && report.get("state").and_then(|v| v.as_str()) != Some("unavailable")
        && let Some(accounts) = report.get("accounts").and_then(|v| v.as_array())
        && let Some(row) = accounts
            .iter()
            .find(|r| r.get("username").and_then(|u| u.as_str()) == Some(username))
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert(
            "bandwidthMonth".into(),
            serde_json::json!({
                "month": report.get("month").cloned().unwrap_or_default(),
                "totalBytes": row.get("totalBytes").cloned().unwrap_or(serde_json::Value::Null),
                "limitBytes": row.get("limitBytes").cloned().unwrap_or(serde_json::Value::Null),
                "usedPercent": row.get("usedPercent").cloned().unwrap_or(serde_json::Value::Null),
                "enforced": row.get("enforced").cloned().unwrap_or(serde_json::Value::Bool(false)),
                "limited": row.get("limited").cloned().unwrap_or(serde_json::Value::Bool(false)),
            }),
        );
    }
    out
}

pub fn probe_dkim_outcome() -> serde_json::Value {
    let read_tail = |path: &str| -> String {
        let Ok(mut f) = File::open(path) else {
            return String::new();
        };
        let Ok(meta) = f.metadata() else {
            return String::new();
        };
        let size = meta.len();
        let take = size.min(512 * 1024);
        if size > take {
            let _ = f.seek(SeekFrom::Start(size - take));
        }
        let mut buf = vec![0u8; take as usize];
        let n = f.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };

    let combined = format!(
        "{}\n{}",
        read_tail("/var/log/mail.log"),
        read_tail("/var/log/maillog")
    );
    let mut found: Option<(String, Option<String>)> = None;
    for line in combined.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("dkim-signature field added")
            || lower.contains("dkim-signature header added")
            || (lower.contains("opendkim[") && lower.contains("dkim-signature"))
        {
            let selector = line.split_whitespace().find_map(|tok| {
                tok.strip_prefix("s=")
                    .map(|s| {
                        s.trim_matches(|c: char| {
                            !c.is_ascii_alphanumeric() && c != '.' && c != '_' && c != '-'
                        })
                        .to_string()
                    })
                    .filter(|s| !s.is_empty())
            });
            found = Some(("signing".to_string(), selector));
        } else if lower.contains("milter")
            && (lower.contains("permission denied")
                || lower.contains("connection refused")
                || lower.contains("no such file"))
        {
            found = Some(("refused".to_string(), None));
        }
    }
    if let Some((status, selector)) = found {
        return match selector {
            Some(sel) => serde_json::json!({ "status": status, "selector": sel }),
            None => serde_json::json!({ "status": status }),
        };
    }

    // Live socket probe as postfix (matching apps/agent/src/services/dkim-probe.ts).
    let status = if Path::new(OPENDKIM_SOCKET_PATH).exists() {
        match UnixStream::connect(OPENDKIM_SOCKET_PATH) {
            Ok(_) => "signing",
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                // Check via runuser -u postfix if available
                let mut ok = false;
                for bin in ["/usr/sbin/runuser", "/usr/bin/runuser"] {
                    if Path::new(bin).exists()
                        && let Ok(out) = std::process::Command::new(bin)
                            .args([
                                "-u",
                                "postfix",
                                "--",
                                "/usr/bin/test",
                                "-r",
                                OPENDKIM_SOCKET_PATH,
                                "-a",
                                "-w",
                                OPENDKIM_SOCKET_PATH,
                            ])
                            .status()
                    {
                        ok = out.success();
                        break;
                    }
                }
                if ok { "signing" } else { "refused" }
            }
            Err(_) => "refused",
        }
    } else {
        "unknown"
    };
    serde_json::json!({ "status": status })
}

pub async fn read_opendkim_public_material(
    executor: &LinuxHostExecutor,
    raw_domain: &str,
) -> Result<Option<serde_json::Value>> {
    let domain = is_valid_domain_name(raw_domain)?;
    let Some(signing_raw) = executor.read_file(OPENDKIM_SIGNING_PATH).await? else {
        return Ok(None);
    };
    let parsed: serde_json::Value = serde_json::from_str(&signing_raw).unwrap_or_default();
    let Some(mat) = parsed.get("domains").and_then(|d| d.get(&domain)) else {
        return Ok(None);
    };
    let Some(selector) = mat.get("selector").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    let Some(pub_pem) = mat.get("publicKeyPem").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if pub_pem.contains("PRIVATE KEY") {
        return Ok(None);
    }
    let key_path = format!("{OPENDKIM_KEYS_DIR}/{domain}/{selector}.private");
    if executor.read_file(&key_path).await?.is_none() {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "selector": selector,
        "publicKeyPem": pub_pem,
    })))
}

pub async fn read_host_addresses(executor: &LinuxHostExecutor) -> Vec<String> {
    let primary = executor
        .run_command(&[
            "/usr/sbin/ip".to_string(),
            "-j".to_string(),
            "addr".to_string(),
        ])
        .await;
    let res = match primary {
        Ok(r) if r.ok => r,
        _ => match executor
            .run_command(&[
                "/usr/bin/ip".to_string(),
                "-j".to_string(),
                "addr".to_string(),
            ])
            .await
        {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        },
    };
    let mut addresses = Vec::new();
    if let Ok(parsed) = serde_json::from_str::<Vec<serde_json::Value>>(&res.stdout) {
        for iface in parsed {
            if let Some(infos) = iface.get("addr_info").and_then(|v| v.as_array()) {
                for info in infos {
                    if let Some(local) = info.get("local").and_then(|v| v.as_str())
                        && !local.is_empty()
                    {
                        addresses.push(local.to_string());
                    }
                }
            }
        }
    }
    addresses
}

#[derive(Debug, Clone, Default)]
pub struct HostProbeMeasurements {
    pub host_info: bool,
    pub audit_log: bool,
    pub acme_reachable: bool,
    pub host_jobs: bool,
    pub network_counters: bool,
    pub awstats_ok: bool,
    pub webalizer_ok: bool,
}

pub fn probe_host_capabilities_with_evidence(
    files_ready: bool,
    evidence: &HostProbeMeasurements,
    os_family: OsFamily,
) -> serde_json::Value {
    let present = |p: &str| Path::new(p).exists();
    let any = |paths: &[&str]| paths.iter().any(|p| present(p));
    let all = |paths: &[&str]| paths.iter().all(|p| present(p));
    let pass = |b: bool| if b { "passed" } else { "failed" };

    let pkg_ok = match os_family {
        OsFamily::Debian => all(&[
            "/usr/bin/apt-get",
            "/usr/bin/apt-mark",
            "/usr/bin/apt-cache",
            "/usr/bin/dpkg",
            "/usr/bin/dpkg-query",
        ]),
        OsFamily::Rhel => all(&["/usr/bin/dnf", "/usr/bin/rpm"]),
    };

    let awstats_bins = [
        "/usr/lib/cgi-bin/awstats.pl",
        "/usr/share/awstats/wwwroot/cgi-bin/awstats.pl",
        "/usr/local/awstats/wwwroot/cgi-bin/awstats.pl",
    ];
    let webalizer_bin = "/usr/bin/webalizer";
    let stats_runner = [
        "/usr/bin/nice",
        "/usr/bin/ionice",
        "/usr/sbin/runuser",
        "/usr/bin/mkdir",
        "/usr/bin/touch",
        "/usr/bin/cat",
    ];
    let dav_mods = [
        "/usr/lib/lighttpd/mod_webdav.so",
        "/usr/lib64/lighttpd/mod_webdav.so",
    ];
    let radicale_paths = [
        "/usr/lib/python3/dist-packages/radicale/__init__.py",
        "/usr/lib/python3.9/site-packages/radicale/__init__.py",
        "/usr/lib/python3.12/site-packages/radicale/__init__.py",
    ];

    let awstats_ready =
        any(&awstats_bins) && present("/usr/bin/perl") && evidence.awstats_ok && all(&stats_runner);
    let webalizer_ready = present(webalizer_bin) && evidence.webalizer_ok && all(&stats_runner);

    let acme_present = Path::new("/var/lib/xpanel/acme").is_dir()
        || any(&[
            "/usr/bin/certbot",
            "/usr/bin/lego",
            "/usr/local/bin/acme.sh",
            "/root/.acme.sh/acme.sh",
        ]);

    serde_json::json!({
        "linux-account": pass(present("/usr/sbin/useradd")),
        "apache": pass(any(&["/usr/sbin/apachectl", "/usr/sbin/apache2", "/usr/sbin/httpd"])),
        "mariadb": pass(any(&["/usr/bin/mariadb", "/usr/bin/mysql"])),
        "mail": pass(present("/usr/sbin/postfix") && any(&["/usr/sbin/dovecot", "/usr/bin/doveadm"])),
        "files": pass(files_ready),
        "acme": pass(acme_present && evidence.acme_reachable),
        "pdns": pass(any(&["/usr/bin/pdnsutil", "/usr/bin/pdns_control", "/usr/sbin/pdns_server"])),
        "backups": pass(present("/var/lib/xpanel")),
        "systemd": pass(present("/usr/bin/systemctl")),
        "host-info": pass(evidence.host_info),
        "audit_log": pass(evidence.audit_log),
        "host-jobs": pass(evidence.host_jobs),
        "packages": pass(pkg_ok),
        "mail-queue": pass(all(&["/usr/sbin/postqueue", "/usr/sbin/postsuper"])),
        "journal": pass(present("/usr/bin/journalctl")),
        "procps": pass(all(&["/usr/bin/ps", "/usr/bin/kill", "/usr/bin/df"])),
        "mail-config": pass(all(&["/usr/sbin/postconf", "/usr/bin/doveconf"])),
        "iproute": pass(present("/usr/sbin/ip")),
        "mariadb-admin": pass(present("/usr/bin/mariadb")),
        "fail2ban": pass(present("/usr/bin/fail2ban-client")),
        "clamav": pass(all(&["/usr/bin/clamscan", "/usr/bin/freshclam", "/usr/bin/nice"])),
        "getent": pass(present("/usr/bin/getent")),
        "iputils": pass(present("/usr/bin/ping")),
        "benchmark": pass(all(&["/usr/bin/nice", "/usr/bin/ionice", "/usr/bin/openssl", "/usr/bin/dd", "/usr/bin/rm"])),
        "network-counters": pass(evidence.network_counters),
        "openssl": pass(present("/usr/bin/openssl")),
        "awstats": pass(awstats_ready),
        "webalizer": pass(webalizer_ready),
        "web-stats": pass(awstats_ready || webalizer_ready),
        "dav": pass(all(&["/usr/sbin/lighttpd", "/usr/bin/python3", "/usr/lib/systemd/systemd-socket-proxyd"]) && any(&dav_mods) && any(&radicale_paths)),
    })
}

pub fn probe_host_capabilities(
    files_ready: bool,
    audit_log_ok: bool,
    host_info_ok: bool,
    os_family: OsFamily,
) -> serde_json::Value {
    let net_ok = fs::read_to_string("/proc/net/dev")
        .ok()
        .is_some_and(|raw| parse_net_dev_has_counters(&raw));
    let acme_reachable = Path::new("/var/lib/xpanel/acme").is_dir();
    let host_jobs =
        Path::new("/usr/bin/systemctl").exists() && Path::new("/var/lib/xpanel").is_dir();
    probe_host_capabilities_with_evidence(
        files_ready,
        &HostProbeMeasurements {
            host_info: host_info_ok,
            audit_log: audit_log_ok,
            acme_reachable,
            host_jobs,
            network_counters: net_ok,
            awstats_ok: true,
            webalizer_ok: Path::new("/usr/bin/webalizer").exists(),
        },
        os_family,
    )
}

pub async fn probe_host_capabilities_measured(
    executor: &LinuxHostExecutor,
    db: &dyn AgentDbPort,
    files_ready: bool,
    os_family: OsFamily,
) -> serde_json::Value {
    let load_ok = executor
        .read_file("/proc/loadavg")
        .await
        .ok()
        .flatten()
        .is_some_and(|s| parse_loadavg(&s).is_ok());
    let mem_ok = executor
        .read_file("/proc/meminfo")
        .await
        .ok()
        .flatten()
        .is_some_and(|s| parse_meminfo(&s).is_ok());
    let host_info = load_ok && mem_ok;

    let net_ok = executor
        .read_file("/proc/net/dev")
        .await
        .ok()
        .flatten()
        .is_some_and(|raw| parse_net_dev_has_counters(&raw));

    let audit_log = db.audit_log_readable().await;
    let host_jobs = Path::new("/usr/bin/systemctl").exists()
        && Path::new("/var/lib/xpanel").is_dir()
        && db.host_operation_in_flight().await.is_ok();

    let nginx_user = match os_family {
        OsFamily::Debian => "www-data",
        OsFamily::Rhel => "nginx",
    };
    let mut acme_reachable = false;
    if Path::new("/var/lib/xpanel/acme").is_dir()
        && let Ok(argv_list) = xpanel_os::profiles::acme_traverse_probe_argv(nginx_user)
    {
        acme_reachable = true;
        for argv in argv_list {
            match executor.run_command(&argv).await {
                Ok(res) if res.ok => {}
                _ => {
                    acme_reachable = false;
                    break;
                }
            }
        }
    }

    let awstats_bin = [
        "/usr/lib/cgi-bin/awstats.pl",
        "/usr/share/awstats/wwwroot/cgi-bin/awstats.pl",
        "/usr/local/awstats/wwwroot/cgi-bin/awstats.pl",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists());
    let awstats_ok = match awstats_bin {
        None => true,
        Some(bin) => executor
            .run_command(&[
                "/usr/bin/perl".to_string(),
                "-c".to_string(),
                bin.to_string(),
            ])
            .await
            .is_ok_and(|r| r.ok),
    };
    let webalizer_ok = if Path::new("/usr/bin/webalizer").exists() {
        executor
            .run_command(&["/usr/bin/webalizer".to_string(), "-V".to_string()])
            .await
            .is_ok_and(|r| r.stdout.starts_with("Webalizer V"))
    } else {
        true
    };

    probe_host_capabilities_with_evidence(
        files_ready,
        &HostProbeMeasurements {
            host_info,
            audit_log,
            acme_reachable,
            host_jobs,
            network_counters: net_ok,
            awstats_ok,
            webalizer_ok,
        },
        os_family,
    )
}

fn parse_net_dev_has_counters(raw: &str) -> bool {
    let mut valid_ifaces = 0usize;
    for line in raw.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface.trim();
        if iface.is_empty() {
            continue;
        }
        let cols: Vec<&str> = rest.split_whitespace().collect();
        if cols.len() >= 9 && cols[0].parse::<u64>().is_ok() && cols[8].parse::<u64>().is_ok() {
            valid_ifaces += 1;
        }
    }
    valid_ifaces > 0
}

fn parse_repquota_hard_kb(stdout: &str) -> Option<BTreeMap<String, u64>> {
    if !stdout.to_ascii_lowercase().contains("block limits") {
        return None;
    }
    let lower = stdout.to_ascii_lowercase();
    if lower.contains("(mb)")
        || lower.contains("(gb)")
        || lower.contains("(mib)")
        || lower.contains("(gib)")
        || lower.contains("mbytes")
        || lower.contains("gbytes")
    {
        return None;
    }
    let mut hard_map = BTreeMap::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 5 {
            continue;
        }
        let user = parts[0];
        let flags = parts[1];
        if flags.len() != 2 || !flags.bytes().all(|b| b == b'+' || b == b'-') {
            continue;
        }
        let Ok(hard_kb) = parts[4].parse::<u64>() else {
            continue;
        };
        if hard_map.contains_key(user) {
            return None;
        }
        hard_map.insert(user.to_string(), hard_kb);
    }
    if hard_map.is_empty() {
        None
    } else {
        Some(hard_map)
    }
}

fn parse_io_max_rows(io_max: &str) -> Option<BTreeMap<String, BTreeMap<String, String>>> {
    let mut rows = BTreeMap::new();
    for line in io_max.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(dev) = parts.next() else { continue };
        let (maj, min) = dev.split_once(':')?;
        if maj.is_empty()
            || !maj.bytes().all(|b| b.is_ascii_digit())
            || min.is_empty()
            || !min.bytes().all(|b| b.is_ascii_digit())
            || rows.contains_key(dev)
        {
            return None;
        }
        let mut kv = BTreeMap::new();
        for tok in parts {
            let (k, v) = tok.split_once('=')?;
            if !matches!(k, "rbps" | "wbps" | "riops" | "wiops") || kv.contains_key(k) {
                return None;
            }
            if v != "max" && v.parse::<u64>().is_err() {
                return None;
            }
            kv.insert(k.to_string(), v.to_string());
        }
        rows.insert(dev.to_string(), kv);
    }
    Some(rows)
}

fn compare_account_limits(
    account: &AccountRecord,
    plan: &PlanRecord,
    slice: Option<&crate::executor::AccountSliceMetrics>,
    disk_hard_kb: Option<u64>,
) -> (Vec<&'static str>, bool) {
    let Some(slice) = slice else {
        return (Vec::new(), true);
    };
    let limits = account.effective_resources(plan);
    let mut gaps = BTreeSet::new();
    let mut unavailable = false;

    let mut check_u64_cap = |key: &'static str, expected: Limit, raw: Option<&str>, scale: u64| {
        if let Limit::Bounded(val) = expected {
            match raw.and_then(|s| s.trim().parse::<u64>().ok()) {
                None => unavailable = true,
                Some(obs) if obs != val.saturating_mul(scale) => {
                    gaps.insert(key);
                }
                _ => {}
            }
        }
    };

    check_u64_cap(
        "memory",
        limits.memory_mb,
        slice.memory_max.as_deref(),
        1024 * 1024,
    );
    check_u64_cap("pids", limits.max_processes, slice.pids_max.as_deref(), 1);

    if let Limit::Bounded(pct) = limits.cpu_percent {
        match slice.cpu_max.as_deref() {
            None => unavailable = true,
            Some(raw) => {
                let parts: Vec<&str> = raw.split_whitespace().collect();
                let parsed = if parts.len() == 2 {
                    parts[0]
                        .parse::<u64>()
                        .ok()
                        .zip(parts[1].parse::<u64>().ok())
                } else {
                    None
                };
                match parsed {
                    Some((quota, period)) if period > 0 => {
                        if quota.saturating_mul(100) != pct.saturating_mul(period) {
                            gaps.insert("cpu");
                        }
                    }
                    _ => {
                        gaps.insert("cpu");
                    }
                }
            }
        }
    }

    let io_caps = [
        ("rbps", limits.io_read_bps),
        ("wbps", limits.io_write_bps),
        ("riops", limits.io_read_iops),
        ("wiops", limits.io_write_iops),
    ];
    if io_caps.iter().any(|(_, l)| matches!(l, Limit::Bounded(_))) {
        match slice.io_max.as_deref().and_then(parse_io_max_rows) {
            None => unavailable = true,
            Some(rows) if rows.is_empty() => unavailable = true,
            Some(rows) => {
                let missing_match = rows.values().any(|kv| {
                    io_caps.iter().any(|(k, l)| match l {
                        Limit::Bounded(expected) => {
                            kv.get(*k).and_then(|s| s.parse::<u64>().ok()) != Some(*expected)
                        }
                        Limit::Unlimited => false,
                    })
                });
                if missing_match {
                    gaps.insert("io");
                }
            }
        }
    }

    if let Limit::Bounded(disk_mb) = limits.disk_mb {
        match disk_hard_kb {
            None => unavailable = true,
            Some(obs_kb) if obs_kb != disk_mb.saturating_mul(1024) => {
                gaps.insert("disk");
            }
            _ => {}
        }
    }

    let ordered: Vec<&'static str> = ["memory", "pids", "io", "cpu", "disk"]
        .into_iter()
        .filter(|k| gaps.contains(k))
        .collect();
    (ordered, unavailable)
}

pub async fn observe_host_limits(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    quota_fs_fallback: &str,
) -> serde_json::Value {
    let Ok(snapshot) = store.read_snapshot() else {
        return serde_json::json!({
            "status": "unavailable",
            "checkedAccounts": 0,
            "unavailableAccounts": 0,
            "gaps": [],
        });
    };
    let active: Vec<&AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .collect();
    if active.is_empty() {
        return serde_json::json!({
            "status": "unavailable",
            "checkedAccounts": 0,
            "unavailableAccounts": 0,
            "gaps": [],
        });
    }

    let quota_fs = resolve_home_quota_filesystem(executor, quota_fs_fallback)
        .await
        .unwrap_or_else(|_| quota_fs_fallback.to_string());
    let hard_quotas = executor
        .run_command(&["/usr/sbin/repquota".to_string(), "-u".to_string(), quota_fs])
        .await
        .ok()
        .filter(|r| r.ok)
        .and_then(|r| parse_repquota_hard_kb(&r.stdout));

    let mut all_gaps = BTreeSet::new();
    let mut checked_accounts = 0usize;
    let mut unavailable_accounts = 0usize;

    for account in active {
        let Some(plan) = snapshot
            .plans
            .iter()
            .find(|p| p.id == account.account.plan_id)
        else {
            unavailable_accounts += 1;
            continue;
        };
        let slice = executor
            .read_slice_metrics(account.account.uid)
            .await
            .ok()
            .flatten();
        let disk_kb = hard_quotas
            .as_ref()
            .and_then(|m| m.get(&account.account.username).copied());
        let (gaps, unavail) = compare_account_limits(account, plan, slice.as_ref(), disk_kb);
        for g in gaps {
            all_gaps.insert(g);
        }
        if unavail {
            unavailable_accounts += 1;
        } else {
            checked_accounts += 1;
        }
    }

    let gaps: Vec<&'static str> = ["memory", "pids", "io", "cpu", "disk"]
        .into_iter()
        .filter(|k| all_gaps.contains(k))
        .collect();
    let status = if unavailable_accounts > 0 {
        "unavailable"
    } else if !gaps.is_empty() {
        "gaps"
    } else {
        "verified"
    };

    serde_json::json!({
        "status": status,
        "checkedAccounts": checked_accounts,
        "unavailableAccounts": unavailable_accounts,
        "gaps": gaps,
    })
}

pub async fn read_server_limits(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    usernames: &[String],
) -> Result<serde_json::Value> {
    let snapshot = store.read_snapshot()?;
    let selected: Vec<&AccountRecord> = if usernames.is_empty() {
        snapshot
            .accounts
            .iter()
            .filter(|a| a.account.status != AccountStatus::Terminating)
            .collect()
    } else {
        let mut out = Vec::with_capacity(usernames.len());
        for uname in usernames {
            let acc = snapshot
                .accounts
                .iter()
                .find(|a| a.account.username == *uname)
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::NotFound, format!("Account '{uname}' not found"))
                })?;
            out.push(acc);
        }
        out
    };

    let quota_fs = resolve_home_quota_filesystem(executor, "/home")
        .await
        .unwrap_or_else(|_| "/home".to_string());
    let hard_quotas = executor
        .run_command(&["/usr/sbin/repquota".to_string(), "-u".to_string(), quota_fs])
        .await
        .ok()
        .filter(|r| r.ok)
        .and_then(|r| parse_repquota_hard_kb(&r.stdout));

    let mut rows = Vec::with_capacity(selected.len());
    for acc in selected {
        let plan = snapshot.plans.iter().find(|p| p.id == acc.account.plan_id);
        let slice = executor
            .read_slice_metrics(acc.account.uid)
            .await
            .ok()
            .flatten();
        let disk_kb = hard_quotas
            .as_ref()
            .and_then(|m| m.get(&acc.account.username).copied());
        let (gaps, unavail) = match plan {
            Some(p) => compare_account_limits(acc, p, slice.as_ref(), disk_kb),
            None => (Vec::new(), true),
        };
        let eff = plan.map(|p| acc.effective_resources(p));
        let make_row = |id: &str, lim: Option<Limit>, gap_key: &str, measured: bool| {
            let limit_val = match lim {
                Some(Limit::Unlimited) => serde_json::json!("unlimited"),
                Some(Limit::Bounded(n)) => serde_json::json!(n),
                None => serde_json::Value::Null,
            };
            let enforcement = if !measured {
                "unavailable"
            } else if gaps.contains(&gap_key) {
                "drift"
            } else {
                "match"
            };
            serde_json::json!({
                "id": id,
                "limit": limit_val,
                "enforced": serde_json::Value::Null,
                "enforcement": enforcement,
                "usage": serde_json::Value::Null,
                "percent": serde_json::Value::Null,
                "usageState": if matches!(lim, Some(Limit::Unlimited)) { "unlimited" } else { "unavailable" },
            })
        };
        let slice_ok = slice.is_some();
        let disk_ok = disk_kb.is_some();
        let limit_rows = vec![
            make_row("cpu", eff.as_ref().map(|r| r.cpu_percent), "cpu", slice_ok),
            make_row(
                "memory",
                eff.as_ref().map(|r| r.memory_mb),
                "memory",
                slice_ok,
            ),
            make_row(
                "processes",
                eff.as_ref().map(|r| r.max_processes),
                "pids",
                slice_ok,
            ),
            make_row(
                "io-read-bps",
                eff.as_ref().map(|r| r.io_read_bps),
                "io",
                slice_ok,
            ),
            make_row(
                "io-write-bps",
                eff.as_ref().map(|r| r.io_write_bps),
                "io",
                slice_ok,
            ),
            make_row(
                "io-read-iops",
                eff.as_ref().map(|r| r.io_read_iops),
                "io",
                slice_ok,
            ),
            make_row(
                "io-write-iops",
                eff.as_ref().map(|r| r.io_write_iops),
                "io",
                slice_ok,
            ),
            make_row("disk", eff.as_ref().map(|r| r.disk_mb), "disk", disk_ok),
        ];
        let drift_count = limit_rows
            .iter()
            .filter(|r| r.get("enforcement").and_then(|v| v.as_str()) == Some("drift"))
            .count();
        let unavail_count = limit_rows
            .iter()
            .filter(|r| r.get("enforcement").and_then(|v| v.as_str()) == Some("unavailable"))
            .count();
        let status_str = match acc.account.status {
            AccountStatus::Active => "active",
            AccountStatus::Suspended => "suspended",
            AccountStatus::Terminating => "terminating",
        };
        rows.push(serde_json::json!({
            "accountId": acc.account.id,
            "username": acc.account.username,
            "uid": acc.account.uid,
            "status": status_str,
            "plan": plan.map(|p| p.name.clone()),
            "slice": if slice_ok { "read" } else { "unavailable" },
            "quota": if disk_ok { "read" } else { "unavailable" },
            "high": 0,
            "drift": drift_count,
            "unavailable": unavail_count,
            "rows": limit_rows,
            "gaps": gaps,
            "summaryStatus": if unavail { "unavailable" } else if !gaps.is_empty() { "gaps" } else { "verified" },
        }));
    }
    let observed = now_iso_millis_utc();
    Ok(serde_json::json!({
        "observedAt": observed,
        "host": "read",
        "highPercent": 85,
        "sample": { "state": "read", "observedAt": observed, "reason": serde_json::Value::Null },
        "accounts": rows,
        "pending": [],
        "truncated": false,
    }))
}

pub async fn evaluate_server_health(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    reconciler: &crate::reconciler::HostReconciler,
) -> Result<serde_json::Value> {
    let info = build_host_info(executor, store).await?;
    let services = read_host_services(executor).await.unwrap_or_default();
    let drift = reconciler.check_drift().await.ok();
    let mut checks = Vec::new();
    let mut failing = 0usize;
    let mut warnings = 0usize;

    let load1 = info
        .get("load")
        .and_then(|l| l.get("load1"))
        .and_then(|v| v.as_f64());
    let cores = info.get("cores").and_then(|v| v.as_f64()).unwrap_or(1.0);
    if let Some(l1) = load1 {
        let high = l1 > cores * 2.0;
        if high {
            warnings += 1;
        }
        checks.push(serde_json::json!({
            "id": "cpu_load",
            "status": if high { "warning" } else { "ok" },
            "load1": l1,
            "cores": cores,
        }));
    }
    if let Some(cfg_checks) = info.get("configChecks").and_then(|v| v.as_object()) {
        for (name, val) in cfg_checks {
            let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if !ok {
                failing += 1;
            }
            checks.push(serde_json::json!({
                "id": format!("config_{name}"),
                "status": if ok { "ok" } else { "failed" },
                "detail": val,
            }));
        }
    }
    let failed_svcs: Vec<&HostServiceStatus> =
        services.iter().filter(|s| s.state == "failed").collect();
    failing += failed_svcs.len();
    checks.push(serde_json::json!({
        "id": "services",
        "status": if failed_svcs.is_empty() { "ok" } else { "failed" },
        "total": services.len(),
        "failed": failed_svcs.iter().map(|s| &s.id).collect::<Vec<_>>(),
    }));
    if let Some(ref d) = drift {
        let drift_count = d.items.len();
        if drift_count > 0 {
            warnings += 1;
        }
        checks.push(serde_json::json!({
            "id": "host_drift",
            "status": if drift_count == 0 { "ok" } else { "warning" },
            "driftedItems": drift_count,
        }));
    }

    let overall = if failing > 0 {
        "critical"
    } else if warnings > 0 {
        "warning"
    } else {
        "healthy"
    };

    Ok(serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "host": "read",
        "status": overall,
        "counts": {
            "checks": checks.len(),
            "failing": failing,
            "warnings": warnings,
        },
        "checks": checks,
        "info": info,
    }))
}

pub async fn read_monitoring_metrics(
    metrics: &HostMetricsService,
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
) -> Result<serde_json::Value> {
    let host = metrics.collect_once().await?;
    let latency = metrics.latest_disk_latency().await;
    let info = build_host_info(executor, store).await.ok();
    Ok(serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "host": host,
        "diskLatency": latency,
        "info": info,
    }))
}

pub async fn read_account_live_resources(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    plan: Option<&PlanRecord>,
    bandwidth: &BandwidthMeterService,
) -> serde_json::Value {
    let usage = read_account_usage(
        executor,
        &account.account.username,
        account.account.uid,
        &account.account.home,
        bandwidth,
    )
    .await;
    let slice = executor
        .read_slice_metrics(account.account.uid)
        .await
        .ok()
        .flatten();
    let limits = plan.map(|p| account.effective_resources(p));
    serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "accountId": account.account.id,
        "username": account.account.username,
        "uid": account.account.uid,
        "usage": usage,
        "slice": slice,
        "limits": limits,
    })
}
