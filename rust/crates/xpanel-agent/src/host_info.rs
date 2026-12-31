//! Host metrics collector, `/host/info`, `/host/services`, `/host/quota*`,
//! `/host/monitoring/bandwidth`, `/host/account-usage`, and `/host/dkim-*`.

use crate::HostMetricsCollector;
use crate::bandwidth::BandwidthMeterService;
use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{AccountSliceMetrics, CommandResult, LinuxHostExecutor};
use crate::ports::{
    AccountRecord, AgentDbPort, HostMetricsObservation, PlanRecord, is_account_home,
    is_valid_username, now_iso_millis_utc, now_iso_utc,
};
use crate::state_store::FileDesiredStateStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use xpanel_core::{AccountStatus, ErrorCode, Limit, OsFamily, Result};
use xpanel_os::SupportedOs;

mod traffic;

pub const OPENDKIM_SOCKET_PATH: &str = "/var/spool/postfix/opendkim/opendkim.sock";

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

pub(crate) fn parse_meminfo_kb(text: &str, key: &str) -> Option<u64> {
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

/// The size, the used and the available bytes of the filesystem at `mount`, as `df -B1 -P` counts them.
fn disk_space(mount: &str) -> Option<[u64; 3]> {
    let fs = nix::sys::statvfs::statvfs(mount).ok()?;
    let used = fs.blocks().saturating_sub(fs.blocks_free());
    Some([fs.blocks(), used, fs.blocks_available()].map(|blocks| blocks * fs.fragment_size()))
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
    samples: Mutex<BTreeMap<u32, SliceSample>>,
}

/// What an account does in a second; the processor in percent of one processor.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AccountRates {
    pub cpu_percent: f64,
    pub read_bytes: f64,
    pub write_bytes: f64,
    pub read_ops: f64,
    pub write_ops: f64,
}

/// `None` when the counters started again between the two samples.
fn account_rates(
    before: &AccountSliceMetrics,
    now: &AccountSliceMetrics,
    seconds: f64,
) -> Option<AccountRates> {
    let rate = |before: u64, now: u64| now.checked_sub(before).map(|delta| delta as f64 / seconds);
    Some(AccountRates {
        cpu_percent: rate(before.cpu_usage_usec, now.cpu_usage_usec)? / 10_000.0,
        read_bytes: rate(before.io_read_bytes, now.io_read_bytes)?,
        write_bytes: rate(before.io_write_bytes, now.io_write_bytes)?,
        read_ops: rate(before.io_read_ops, now.io_read_ops)?,
        write_ops: rate(before.io_write_ops, now.io_write_ops)?,
    })
}

/// One reading of an account's slice. A slice that is not active holds nothing and uses nothing.
#[derive(Debug, Clone)]
pub struct SliceSample {
    at: Instant,
    pub active: bool,
    pub slice: AccountSliceMetrics,
    pub rates: Option<AccountRates>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountIoRow {
    account_id: String,
    username: String,
    uid: u32,
    read_bytes_per_sec: f64,
    write_bytes_per_sec: f64,
    read_bytes_total: u64,
    write_bytes_total: u64,
    read_iops: f64,
    write_iops: f64,
    cpu_percent: f64,
    cpu_usage_usec: u64,
    memory_current_bytes: u64,
    memory_limit_mb: Limit,
    pids_current: u64,
    pids_limit: Limit,
    status_level: &'static str,
}

const RATE_WINDOW: Duration = Duration::from_secs(1);
const RATE_MAX_AGE: Duration = Duration::from_secs(60);

struct MetricsCollectorState {
    prev_cpu: Option<CpuTicks>,
    prev_disks: Option<(Instant, BTreeMap<String, DiskCounters>)>,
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
                latest_disk_latency: DiskLatency::default(),
                last_pruned: None,
            }),
            samples: Mutex::new(BTreeMap::new()),
        }
    }

    /// The slice of each account with its rates since the previous sample. An account without a
    /// recent one is read twice a second apart, so the first reading has rates too. An account
    /// whose slice could not be read is left out.
    pub async fn sample_accounts(&self, uids: &[u32]) -> BTreeMap<u32, SliceSample> {
        let mut samples = self.samples.lock().await;
        samples.retain(|_, s| s.at.elapsed() <= RATE_MAX_AGE);
        let mut first = false;
        for uid in uids {
            if !samples.contains_key(uid)
                && let Ok(Some(slice)) = self.executor.read_slice_metrics(*uid).await
            {
                first = true;
                samples.insert(
                    *uid,
                    SliceSample {
                        at: Instant::now(),
                        active: true,
                        slice,
                        rates: None,
                    },
                );
            }
        }
        if first {
            tokio::time::sleep(RATE_WINDOW).await;
        }
        let mut out = BTreeMap::new();
        for uid in uids {
            let before = samples.get(uid);
            if let Some(recent) =
                before.filter(|s| s.rates.is_some() && s.at.elapsed() < RATE_WINDOW)
            {
                out.insert(*uid, recent.clone());
                continue;
            }
            let Ok(slice) = self.executor.read_slice_metrics(*uid).await else {
                continue;
            };
            let at = Instant::now();
            let sample = match slice {
                Some(slice) => SliceSample {
                    at,
                    active: true,
                    rates: before.and_then(|s| {
                        account_rates(&s.slice, &slice, at.duration_since(s.at).as_secs_f64())
                    }),
                    slice,
                },
                None => SliceSample {
                    at,
                    active: false,
                    slice: AccountSliceMetrics::default(),
                    rates: Some(AccountRates::default()),
                },
            };
            samples.insert(*uid, sample.clone());
            out.insert(*uid, sample);
        }
        out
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
        let sum = |of: fn(&AccountIoRow) -> f64| accounts.iter().map(of).sum::<f64>();
        let mem_used = obs
            .memory_total_bytes
            .zip(obs.memory_available_bytes)
            .map(|(t, a)| t.saturating_sub(a));
        let current = serde_json::json!({
            "at": at,
            "readBytesPerSec": sum(|r| r.read_bytes_per_sec),
            "writeBytesPerSec": sum(|r| r.write_bytes_per_sec),
            "readIops": sum(|r| r.read_iops),
            "writeIops": sum(|r| r.write_iops),
            "cpuPercent": obs.cpu_percent,
            "memoryUsedBytes": mem_used,
            "memoryTotalBytes": obs.memory_total_bytes,
            "loadAvg1m": obs.load1,
            "psiSomeAvg10": psi.0,
            "psiFullAvg10": psi.1,
            "awaitMs": latency.await_ms,
        });
        Ok(serde_json::json!({
            "available": true,
            "at": at,
            "observedAt": at,
            "current": current,
            "accounts": accounts,
            "unmeasuredAccounts": unmeasured,
            "sample": obs,
            "diskLatency": latency,
        }))
    }

    async fn collect_account_io_ranks(
        &self,
        store: &FileDesiredStateStore,
    ) -> (Vec<AccountIoRow>, usize) {
        let Ok(snap) = store.read_snapshot() else {
            return (Vec::new(), 0);
        };
        let active: Vec<&AccountRecord> = snap
            .accounts
            .iter()
            .filter(|a| a.account.status == AccountStatus::Active)
            .collect();
        let uids: Vec<u32> = active.iter().map(|a| a.account.uid).collect();
        let samples = self.sample_accounts(&uids).await;
        let mut rows: Vec<AccountIoRow> = active
            .iter()
            .filter_map(|acc| {
                let sample = samples.get(&acc.account.uid)?;
                let rates = sample.rates?;
                let plan = snap.plans.iter().find(|p| p.id == acc.account.plan_id);
                let limits = plan.map(|p| acc.effective_resources(p));
                let limit = |of: fn(&xpanel_core::ResourceLimits) -> Limit| {
                    limits.as_ref().map_or(Limit::Unlimited, of)
                };
                Some(AccountIoRow {
                    account_id: acc.account.id.clone(),
                    username: acc.account.username.clone(),
                    uid: acc.account.uid,
                    read_bytes_per_sec: rates.read_bytes.round(),
                    write_bytes_per_sec: rates.write_bytes.round(),
                    read_bytes_total: sample.slice.io_read_bytes,
                    write_bytes_total: sample.slice.io_write_bytes,
                    read_iops: (rates.read_ops * 10.0).round() / 10.0,
                    write_iops: (rates.write_ops * 10.0).round() / 10.0,
                    cpu_percent: (rates.cpu_percent * 10.0).round() / 10.0,
                    cpu_usage_usec: sample.slice.cpu_usage_usec,
                    memory_current_bytes: sample.slice.memory_current_bytes,
                    memory_limit_mb: limit(|l| l.memory_mb),
                    pids_current: sample.slice.pids_current,
                    pids_limit: limit(|l| l.max_processes),
                    status_level: crate::account_limits::level(
                        &crate::account_limits::sampled_rows(acc, plan, Some(sample), None),
                    ),
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            (b.read_bytes_per_sec + b.write_bytes_per_sec)
                .total_cmp(&(a.read_bytes_per_sec + a.write_bytes_per_sec))
        });
        let unmeasured = active.len() - rows.len();
        (rows, unmeasured)
    }

    pub async fn collect_once(&self) -> Result<HostMetricsObservation> {
        self.collect(None).await
    }

    pub(crate) async fn collect_scheduled(&self) -> Result<HostMetricsObservation> {
        self.collect(Some(traffic::counters(&self.executor).await))
            .await
    }

    async fn collect(
        &self,
        traffic: Option<xpanel_db::repos::metrics::TrafficCounters>,
    ) -> Result<HostMetricsObservation> {
        let (load_res, mem_res, disk, stat_res, diskstats_res, proc_count) = tokio::join!(
            self.executor.read_file("/proc/loadavg"),
            self.executor.read_file("/proc/meminfo"),
            tokio::task::spawn_blocking(|| disk_space("/")),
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

        let mut obs = HostMetricsObservation {
            traffic,
            ..Default::default()
        };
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
        if let Ok(Some([total, used, available])) = disk {
            obs.disk_total_bytes = Some(total);
            obs.disk_used_bytes = Some(used);
            obs.disk_available_bytes = Some(available);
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
            let days_ago = |days| {
                (time::OffsetDateTime::now_utc() - time::Duration::days(days))
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_else(|_| now_str.clone())
            };
            if let Err(err) = self
                .db
                .prune_metrics_history(&days_ago(8), &days_ago(1))
                .await
            {
                tracing::warn!(error = %err.message, "old usage samples were not removed");
            }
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

pub(crate) fn parse_psi_avg10(line: &str) -> Option<f64> {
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

pub(crate) fn uptime_seconds(text: &str) -> Option<u64> {
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    (0.0..u64::MAX as f64)
        .contains(&secs)
        .then_some(secs as u64)
}

pub(crate) fn logical_cpus(text: &str) -> Option<usize> {
    let count = text
        .lines()
        .filter(|line| {
            line.split_once(':').is_some_and(|(key, value)| {
                key.trim() == "processor" && value.trim().parse::<u32>().is_ok()
            })
        })
        .count();
    (count > 0).then_some(count)
}

async fn read_host_identity(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Ok(Some(os_rel)) = executor.read_file(crate::executor::OS_RELEASE).await {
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
        && let Some(secs) = uptime_seconds(&up)
    {
        map.insert("uptimeSeconds".into(), serde_json::json!(secs));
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
        if let Some(cores) = logical_cpus(&cpu) {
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
    if let Some(version) = xpanel_os::panel_release::installed() {
        map.insert("version".into(), serde_json::json!(version));
    }
    if let Ok(Some(settings)) = store.get_server_settings() {
        map.insert("engine".into(), serde_json::json!(settings.engine));
    }
    if let Some(domain) = crate::panel_binding::panel_domain() {
        map.insert("panelDomain".into(), serde_json::json!(domain));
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
    let observed_limits = crate::account_limits::observe(executor, store).await;
    map.insert("observedLimits".into(), observed_limits);
    serde_json::Value::Object(map)
}

/// Where nginx and Apache read their configuration, the accounts' sites included.
const WEB_CONFIG_ROOTS: [&str; 4] = [
    "/etc/nginx",
    "/etc/apache2",
    "/etc/httpd",
    xpanel_os::account_config::ACCOUNTS_ROOT,
];

/// A test also reads what the configuration names elsewhere, such as certificates, so one of
/// unchanged files runs again after this long.
const CONFIG_CHECKS_MAX_AGE: Duration = Duration::from_secs(300);

struct ConfigChecks {
    files: u64,
    ran: Instant,
    result: serde_json::Value,
}

impl ConfigChecks {
    fn holds_for(&self, files: u64, now: Instant) -> bool {
        self.files == files && now.duration_since(self.ran) < CONFIG_CHECKS_MAX_AGE
    }
}

static CONFIG_CHECKS: Mutex<Option<ConfigChecks>> = Mutex::const_new(None);

/// The path, inode, size and change time of every file under `roots`. A linked file counts as
/// what it points to; a linked folder (Apache's `logs` and `modules`) is not entered.
fn config_fingerprint(roots: &[&Path]) -> u64 {
    fn walk(dir: &Path, seen: &mut BTreeSet<(std::path::PathBuf, u64, u64, i64, i64)>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&path, seen);
            } else if let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
            {
                seen.insert((
                    path,
                    meta.ino(),
                    meta.len(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                ));
            }
        }
    }
    let mut seen = BTreeSet::new();
    for root in roots {
        walk(root, &mut seen);
    }
    let mut hash = std::hash::DefaultHasher::new();
    seen.hash(&mut hash);
    hash.finish()
}

/// The last web configuration tests while no configuration file changed. Their cost grows with
/// the hosted sites and every overview refresh asks for them; `at` says when they ran.
async fn read_host_config_checks(executor: &LinuxHostExecutor) -> serde_json::Value {
    let Ok(files) =
        tokio::task::spawn_blocking(|| config_fingerprint(&WEB_CONFIG_ROOTS.map(Path::new))).await
    else {
        return run_host_config_checks(executor).await;
    };
    let mut last = CONFIG_CHECKS.lock().await;
    if let Some(checks) = last.as_ref().filter(|c| c.holds_for(files, Instant::now())) {
        return checks.result.clone();
    }
    let result = run_host_config_checks(executor).await;
    *last = Some(ConfigChecks {
        files,
        ran: Instant::now(),
        result: result.clone(),
    });
    result
}

async fn run_host_config_checks(executor: &LinuxHostExecutor) -> serde_json::Value {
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

/// `state` is `active`, `inactive`, `failed`, `unused` (a PHP version no site uses),
/// `not-installed` or `unchecked`.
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

impl HostServiceStatus {
    /// Whether the row stands for `unit`: by its name, or by the pattern of several.
    pub(crate) fn names(&self, unit: &str) -> bool {
        self.unit
            .as_deref()
            .is_some_and(|own| match own.split_once('*') {
                Some((start, end)) => unit.starts_with(start) && unit.ends_with(end),
                None => own == unit,
            })
    }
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
    (
        "cron",
        "cron",
        &["cron.service", "cronie.service", "crond.service"],
    ),
    ("ssh", "ssh", &["ssh.service", "sshd.service"]),
];

/// Debian's units of these services only start their instances, and stay active whatever becomes
/// of them.
const INSTANCES: [(&str, &str); 2] = [
    ("postgresql.service", "postgresql@"),
    ("postfix.service", "postfix@"),
];

/// What systemd has in memory of `units`, names or patterns, a line each: `unit load active sub`. It is one
/// question however many they are; `systemctl show` asks again for every unit.
async fn list_units(executor: &LinuxHostExecutor, units: Vec<String>) -> Result<CommandResult> {
    let mut argv: Vec<String> = [
        "/usr/bin/systemctl",
        "list-units",
        "--type=service",
        "--all",
        "--plain",
        "--no-legend",
        "--no-pager",
        "--",
    ]
    .map(str::to_owned)
    .into();
    argv.extend(units);
    executor.run_command(&argv).await
}

fn instance_patterns() -> impl Iterator<Item = String> {
    INSTANCES
        .iter()
        .map(|(_, prefix)| format!("{prefix}*.service"))
}

/// The instance of `unit` that does not run, with its state, from [`list_units`]: one that
/// failed, or the first when none runs.
fn down_instance<'a>(unit: &str, listed: &'a str) -> Option<(&'a str, &'a str)> {
    let (_, prefix) = INSTANCES.iter().find(|(frame, _)| *frame == unit)?;
    let instances: Vec<(&str, &str)> = listed
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?, words.nth(1)?))
        })
        .filter(|(instance, _)| instance.starts_with(prefix))
        .collect();
    let runs = |state: &str| matches!(state, "active" | "reloading");
    let failed = instances.iter().find(|(_, state)| *state == "failed");
    let none_runs = instances.iter().all(|(_, state)| !runs(state));
    failed
        .or_else(|| instances.first().filter(|_| none_runs))
        .copied()
}

/// [`down_instance`] of a unit that says it is active, as the server is now.
pub(crate) async fn read_down_instance(
    executor: &LinuxHostExecutor,
    unit: &str,
) -> Option<(String, String)> {
    INSTANCES.iter().find(|(frame, _)| *frame == unit)?;
    let listed = list_units(executor, instance_patterns().collect())
        .await
        .ok()?;
    down_instance(unit, &listed.stdout).map(|(unit, state)| (unit.to_owned(), state.to_owned()))
}

/// Every PHP version a host may run, newest first.
fn php_versions_newest_first() -> impl Iterator<Item = &'static str> {
    xpanel_os::validate::SUPPORTED_PHP_VERSIONS
        .iter()
        .rev()
        .copied()
}

/// The load and active state of each unit in a [`list_units`] answer.
fn listed_states(listed: &str) -> BTreeMap<&str, [&str; 2]> {
    listed
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?, [words.next()?, words.next()?]))
        })
        .collect()
}

/// What a `systemctl show` says of each unit in `units`: a block for each in the order asked, with a
/// blank line between two. `None` when a block is missing.
fn unit_blocks(shown: &str, units: &[&str]) -> Option<Vec<(String, String)>> {
    let blocks: Vec<&str> = shown.trim().split("\n\n").collect();
    (blocks.len() == units.len()).then(|| {
        let pairs = units.iter().zip(blocks);
        pairs.map(|(u, b)| ((*u).into(), b.into())).collect()
    })
}

/// The value of `key` in a unit's block of a `systemctl show`, empty when it has none.
pub(crate) fn unit_property<'a>(block: &'a str, key: &str) -> &'a str {
    block
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or("")
}

/// The rows of the fixed services, each on the first of its units the host has, or on the instance
/// of it that does not run (`instances`, from [`list_units`]). Without unit states every row is
/// `unchecked`.
fn service_rows(
    states: Option<&BTreeMap<&str, [&str; 2]>>,
    instances: &str,
) -> Vec<HostServiceStatus> {
    HOST_SERVICES
        .iter()
        .map(|&(id, label, units)| {
            let loaded = states.and_then(|states| {
                units.iter().find_map(|unit| match states.get(unit) {
                    Some(["loaded", "active"]) => {
                        Some(down_instance(unit, instances).unwrap_or((unit, "active")))
                    }
                    Some(["loaded", active]) => Some((unit, *active)),
                    _ => None,
                })
            });
            let state = match (loaded, states) {
                (Some((_, "active")), _) => "active",
                (Some((_, "failed")), _) => "failed",
                (Some(_), _) => "inactive",
                (None, Some(_)) => "not-installed",
                (None, None) => "unchecked",
            };
            HostServiceStatus {
                id: id.to_string(),
                label: label.to_string(),
                unit: loaded.map(|(unit, _)| unit.to_string()),
                state: state.to_string(),
                fpm: None,
            }
        })
        .collect()
}

/// The services, and what systemd says of the units among them that do not run.
pub(crate) struct HostServices {
    pub rows: Vec<HostServiceStatus>,
    /// Each of those units with its [`DOWN_PROPERTIES`].
    pub down: Vec<(String, String)>,
}

/// What tells a service that stopped from one that is off: `server_health::stopped_services`.
const DOWN_PROPERTIES: &str = "--property=LoadState,ActiveState,UnitFileState,WantedBy,TriggeredBy,\
     NRestarts,InactiveEnterTimestampMonotonic,ActiveExitTimestampMonotonic";

/// The units whose state the listing leaves open: one that does not run, and one that is installed
/// and not loaded, which may be another name of a unit that runs.
fn open_units<'a>(
    states: &BTreeMap<&'a str, [&'a str; 2]>,
    listed: &'a str,
    installed: &dyn Fn(&str) -> bool,
) -> Vec<&'a str> {
    let mut open = Vec::new();
    for &(_, _, units) in HOST_SERVICES {
        for &unit in units {
            match states.get(unit) {
                Some(["loaded", "active"]) => {
                    open.extend(down_instance(unit, listed).map(|(instance, _)| instance));
                    break;
                }
                Some(["loaded", active]) => {
                    open.extend((*active != "failed").then_some(unit));
                    break;
                }
                _ if installed(unit) => open.push(unit),
                _ => {}
            }
        }
    }
    let pools = states.iter().filter(|(unit, [_, active])| {
        unit.starts_with("xpanel-php-fpm-") && !matches!(*active, "active" | "failed")
    });
    open.extend(pools.map(|(unit, _)| *unit));
    open
}

/// Whether systemd could load `unit`: a masked one is a link to nothing.
fn unit_loads(unit: &str) -> bool {
    let masked = |folder: &str| {
        fs::read_link(Path::new(folder).join(unit)).is_ok_and(|to| to == Path::new("/dev/null"))
    };
    crate::mail_policy::unit_installed(unit)
        && !masked("/etc/systemd/system")
        && !masked("/run/systemd/system")
}

pub(crate) async fn read_services(executor: &LinuxHostExecutor) -> Result<HostServices> {
    let units = HOST_SERVICES
        .iter()
        .flat_map(|(_, _, units)| units.iter().copied())
        .chain(FPM_UNIT_PATTERNS)
        .map(str::to_owned)
        .chain(instance_patterns());
    let listed = list_units(executor, units.collect()).await?;
    let mut states = listed_states(&listed.stdout);
    let open = open_units(&states, &listed.stdout, &unit_loads);
    let mut down = listed.ok.then(Vec::new);
    if listed.ok && !open.is_empty() {
        let argv: Vec<String> = ["/usr/bin/systemctl", "show", DOWN_PROPERTIES, "--"]
            .iter()
            .chain(&open)
            .map(|a| (*a).to_owned())
            .collect();
        let shown = executor.run_command(&argv).await?;
        down = shown
            .ok
            .then(|| unit_blocks(&shown.stdout, &open))
            .flatten();
    }
    for (unit, block) in down.iter().flatten() {
        let state = ["LoadState", "ActiveState"].map(|key| unit_property(block, key));
        states.insert(unit, state);
    }
    let mut rows = service_rows(down.is_some().then_some(&states), &listed.stdout);
    let versions = match &down {
        Some(down) => fpm_version_rows(&states, down, &crate::mail_policy::unit_installed),
        None => fpm_row("unchecked"),
    };
    let after_apache = rows
        .iter()
        .position(|r| r.id == "apache")
        .map_or(rows.len(), |i| i + 1);
    rows.splice(after_apache..after_apache, versions);
    Ok(HostServices {
        rows,
        down: down.unwrap_or_default(),
    })
}

pub async fn read_host_services(executor: &LinuxHostExecutor) -> Result<Vec<HostServiceStatus>> {
    Ok(read_services(executor).await?.rows)
}

/// The PHP-FPM units the rows read: the distro's (`php8.3-fpm`, Remi's `php83-php-fpm`) and the
/// per-account pools.
const FPM_UNIT_PATTERNS: [&str; 2] = ["php*-fpm.service", "xpanel-php-fpm-*.service"];

/// The one row that stands for PHP-FPM when no version has a row of its own.
fn fpm_row(state: &str) -> Vec<HostServiceStatus> {
    vec![HostServiceStatus {
        id: "php-fpm".to_string(),
        label: "PHP-FPM".to_string(),
        unit: None,
        state: state.to_string(),
        fpm: None,
    }]
}

/// A row for every PHP version installed or in use, from the states of the units in memory and what
/// systemd says of those that are `down`. The sites run in the accounts' own units, so an installed
/// version without one is `unused`: it has nothing to run. A version with several names them by the
/// pattern systemctl reads.
fn fpm_version_rows(
    states: &BTreeMap<&str, [&str; 2]>,
    down: &[(String, String)],
    installed: &dyn Fn(&str) -> bool,
) -> Vec<HostServiceStatus> {
    // The pool of a suspended account, stopped on purpose; systemd may still list it.
    let stopped = |unit: &str, state: &str| {
        let off = |block: &str| unit_property(block, "UnitFileState") == "disabled";
        state == "inactive" && down.iter().any(|(u, block)| u == unit && off(block))
    };
    let mut rows = Vec::new();
    for ver in php_versions_newest_first() {
        let compact = ver.replace('.', "");
        let packaged = [
            format!("php{ver}-fpm.service"),
            format!("php{compact}-php-fpm.service"),
        ]
        .into_iter()
        .find(|unit| states.contains_key(unit.as_str()) || installed(unit));
        let suffix = format!("-{ver}.service");
        let masters: Vec<(&str, &str)> = states
            .iter()
            .filter(|(unit, _)| unit.starts_with("xpanel-php-fpm-") && unit.ends_with(&suffix))
            .map(|(unit, [_, state])| (*unit, *state))
            .filter(|(unit, state)| !stopped(unit, state))
            .collect();
        let count = |wanted: &str| masters.iter().filter(|(_, s)| *s == wanted).count();
        let (running, failed) = (count("active"), count("failed"));
        let (unit, state) = match (masters.as_slice(), packaged) {
            ([], None) => continue,
            ([], Some(unit)) => {
                let running = states.get(unit.as_str()).is_some_and(|s| s[1] == "active");
                (unit, if running { "active" } else { "unused" })
            }
            (some, _) => {
                let unit = match some {
                    [(unit, _)] => (*unit).to_string(),
                    _ => format!("xpanel-php-fpm-*{suffix}"),
                };
                let state = if failed > 0 {
                    "failed"
                } else if running == some.len() {
                    "active"
                } else {
                    "inactive"
                };
                (unit, state)
            }
        };
        rows.push(HostServiceStatus {
            id: format!("php-fpm-{compact}"),
            label: format!("PHP-FPM {ver}"),
            unit: Some(unit),
            state: state.to_string(),
            fpm: Some(HostFpmVersion {
                version: ver.to_string(),
                masters: masters.len(),
                running,
                failed,
            }),
        });
    }
    if rows.is_empty() {
        return fpm_row("not-installed");
    }
    rows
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
    if current.state == "unused" {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{} serves no site, so it has nothing to run", current.label),
        ));
    }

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
        .for_unit_job()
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
    /// Whether the filesystem holds its users to a limit; `None` when that could not be read.
    pub enforced: Option<bool>,
    pub users: Vec<QuotaUserRow>,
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

/// Whether a filesystem holds its users to a limit; `None` when that could not be read.
fn quota_enforced(observed: &serde_json::Value) -> Option<bool> {
    match (observed["status"].as_str(), observed["reason"].as_str()) {
        (Some("enabled"), _) => Some(true),
        (Some("disabled"), _) | (_, Some("filesystem_not_supported")) => Some(false),
        _ => None,
    }
}

pub async fn read_quota_usage(executor: &LinuxHostExecutor, home: &str) -> QuotaUsageRead {
    let mut usage = QuotaUsageRead {
        state: "unavailable".to_string(),
        reason: Some("quota_unavailable".to_string()),
        observed_at: now_iso_utc(),
        enforced: None,
        users: Vec::new(),
    };
    let Ok(mount) = resolve_home_quota_filesystem(executor, home).await else {
        return usage;
    };
    usage.enforced = observe_user_quota(executor, &mount)
        .await
        .ok()
        .and_then(|observed| quota_enforced(&observed));
    let report = executor
        .run_command(&["/usr/sbin/repquota".to_string(), "-u".to_string(), mount])
        .await;
    if let Ok(report) = report
        && report.ok
    {
        match crate::disk_limits::parse_repquota(&report.stdout) {
            Some(users) => {
                usage.state = "read".to_string();
                usage.reason = None;
                usage.users = users
                    .into_iter()
                    .map(|(username, (used_kb, _))| QuotaUserRow {
                        username,
                        used_bytes: used_kb.saturating_mul(1024),
                    })
                    .collect();
            }
            None => usage.reason = Some("report_unreadable".to_string()),
        }
    }
    usage
}

/// `diskBytes` is what the kernel counts against the account's disk limit, the figure xWHM shows
/// too; without disk quotas it is the size of the home.
pub async fn read_account_usage(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    bandwidth: &BandwidthMeterService,
) -> serde_json::Value {
    let username = account.account.username.as_str();
    let home = account.account.home.as_str();
    let mut php_version: Option<String> = None;
    let mut disk_bytes: Option<u64> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut process_count: Option<u64> = None;

    if is_valid_username(username) && is_account_home(home, username) {
        for ver in php_versions_newest_first() {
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
        disk_bytes = crate::disk_limits::read(executor, &[account])
            .await
            .get(username)
            .map(|quota| quota.used_kb * 1024)
            .filter(|used| *used > 0);
        if disk_bytes.is_none()
            && let Ok(du) = executor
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
        if let Ok(Some(slice)) = executor.read_slice_metrics(account.account.uid).await {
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
                let ok =
                    xpanel_os::access_probe_argv("postfix", &["-r", "-w"], OPENDKIM_SOCKET_PATH)
                        .ok()
                        .and_then(|argv| {
                            std::process::Command::new(&argv[0])
                                .args(&argv[1..])
                                .status()
                                .ok()
                        })
                        .is_some_and(|status| status.success());
                if ok { "signing" } else { "refused" }
            }
            Err(_) => "refused",
        }
    } else {
        "unknown"
    };
    serde_json::json!({ "status": status })
}

/// One address bound to a host interface, as `ip -j addr` reports it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceAddress {
    pub address: String,
    pub prefix_length: u8,
    pub interface_name: String,
}

pub async fn read_interface_addresses(executor: &LinuxHostExecutor) -> Vec<InterfaceAddress> {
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
    parse_interface_addresses(&res.stdout)
}

/// The IPv4 address the host sends from by default: the source of the route to a TEST-NET address.
/// `ip route get` only looks the route up; nothing is sent.
pub async fn read_default_ipv4(executor: &LinuxHostExecutor) -> Option<String> {
    let res = executor
        .run_command(&[
            "/usr/sbin/ip".to_string(),
            "-j".to_string(),
            "route".to_string(),
            "get".to_string(),
            "192.0.2.1".to_string(),
        ])
        .await
        .ok()
        .filter(|r| r.ok)?;
    parse_default_ipv4(&res.stdout)
}

pub fn parse_default_ipv4(stdout: &str) -> Option<String> {
    let routes = serde_json::from_str::<Vec<serde_json::Value>>(stdout).ok()?;
    routes
        .iter()
        .find_map(|r| r.get("prefsrc").and_then(|v| v.as_str()))
        .filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
        .map(str::to_owned)
}

pub fn parse_interface_addresses(stdout: &str) -> Vec<InterfaceAddress> {
    let mut addresses = Vec::new();
    let Ok(parsed) = serde_json::from_str::<Vec<serde_json::Value>>(stdout) else {
        return addresses;
    };
    for iface in parsed {
        let name = iface.get("ifname").and_then(|v| v.as_str()).unwrap_or("");
        for info in iface
            .get("addr_info")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let local = info.get("local").and_then(|v| v.as_str()).unwrap_or("");
            let prefix = info.get("prefixlen").and_then(|v| v.as_u64());
            if let (false, Some(prefix)) = (local.is_empty(), prefix) {
                addresses.push(InterfaceAddress {
                    address: local.to_string(),
                    prefix_length: prefix.min(128) as u8,
                    interface_name: name.to_string(),
                });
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

    serde_json::json!({
        "linux-account": pass(present("/usr/sbin/useradd")),
        "apache": pass(any(&["/usr/sbin/apachectl", "/usr/sbin/apache2", "/usr/sbin/httpd"])),
        "mariadb": pass(any(&["/usr/bin/mariadb", "/usr/bin/mysql"])),
        "mail": pass(present("/usr/sbin/postfix") && any(&["/usr/sbin/dovecot", "/usr/bin/doveadm"])),
        "files": pass(files_ready),
        "acme": pass(evidence.acme_reachable),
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

pub async fn probe_host_capabilities_measured(
    executor: &LinuxHostExecutor,
    db: &dyn AgentDbPort,
    files_ready: bool,
    os: &xpanel_os::SupportedOs,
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

    // The installer grants the ACME webroot ACL to the profile's nginx user on every system.
    let mut acme_reachable = false;
    if Path::new("/var/lib/xpanel/acme").is_dir()
        && let Ok(profile) = xpanel_os::profile_for_supported_os(os)
        && let Ok(argv_list) =
            xpanel_os::profiles::acme_traverse_probe_argv(&profile.paths.nginx_user)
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
        os.family,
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
    metrics: &HostMetricsService,
    account: &AccountRecord,
    plan: Option<&PlanRecord>,
    bandwidth: &BandwidthMeterService,
) -> serde_json::Value {
    let uid = account.account.uid;
    let usage = read_account_usage(executor, account, bandwidth).await;
    let sample = metrics.sample_accounts(&[uid]).await;
    let quotas = crate::disk_limits::read(executor, &[account]).await;
    let limits = crate::account_limits::sampled_rows(
        account,
        plan,
        sample.get(&uid),
        quotas.get(&account.account.username),
    );
    serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "usage": usage,
        "limits": limits.iter().map(crate::account_limits::LimitRow::json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_configuration_is_tested_again_only_when_a_file_changed_or_the_test_is_old() {
        let dir = crate::test_dir::TestDir::new("xpanel-config-checks");
        let site = dir.join("sites/alice.conf");
        fs::create_dir_all(site.parent().unwrap()).unwrap();
        fs::write(&site, "listen 80;").unwrap();
        let read = || config_fingerprint(&[&*dir, Path::new("/nonexistent")]);
        let files = read();
        assert_eq!(files, read());
        let ran = Instant::now();
        let checks = ConfigChecks {
            files,
            ran,
            result: serde_json::json!({}),
        };
        assert!(checks.holds_for(files, ran + Duration::from_secs(299)));
        assert!(!checks.holds_for(files, ran + CONFIG_CHECKS_MAX_AGE));
        fs::write(&site, "listen 8080;").unwrap();
        let edited = read();
        assert!(!checks.holds_for(edited, ran));
        fs::write(dir.join("sites/bob.conf"), "").unwrap();
        assert_ne!(edited, read());
        fs::remove_file(dir.join("sites/bob.conf")).unwrap();
        assert_eq!(edited, read());
    }

    #[test]
    fn one_unit_read_gives_every_service_row() {
        let listed = "nginx.service loaded active running nginx\n\
            apache2.service not-found inactive dead apache2.service\n\
            httpd.service loaded failed failed Apache\n\
            mariadb.service masked inactive dead mariadb.service\n";
        let states = listed_states(listed);
        let rows = service_rows(Some(&states), listed);
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row("nginx").state, "active");
        assert_eq!(row("apache").state, "failed");
        assert_eq!(row("apache").unit.as_deref(), Some("httpd.service"));
        assert_eq!(row("mariadb").state, "not-installed");
        assert!(
            service_rows(None, "")
                .iter()
                .all(|r| r.state == "unchecked")
        );
    }

    /// Every minute asks this: a server where all runs must cost one question.
    #[test]
    fn only_what_does_not_run_is_asked_about_again() {
        let runs = "nginx.service loaded active running nginx\n\
            httpd.service loaded failed failed Apache\n\
            mariadb.service loaded active running MariaDB\n\
            postfix.service loaded active exited Postfix\n\
            postfix@-.service loaded active running Postfix\n\
            sshd.service not-found inactive dead sshd.service\n";
        let open = |listed: &str, installed: &[&str]| -> Vec<String> {
            let states = listed_states(listed);
            let installed = |unit: &str| installed.contains(&unit);
            let open = open_units(&states, listed, &installed);
            open.into_iter().map(str::to_owned).collect()
        };
        assert!(open(runs, &["nginx.service", "mysql.service"]).is_empty());
        // Installed and never started, or another name of a unit that runs.
        assert_eq!(open(runs, &["redis.service"]), ["redis.service"]);
        let down = runs
            .replace("active running MariaDB", "inactive dead MariaDB")
            .replace("active running Postfix", "inactive dead Postfix");
        assert_eq!(open(&down, &[]), ["mariadb.service", "postfix@-.service"]);

        let shown =
            "LoadState=loaded\nActiveState=inactive\n\nActiveState=active\nLoadState=loaded\n";
        let blocks = unit_blocks(shown, &["a.service", "b.service"]).unwrap();
        assert_eq!(blocks[1].0, "b.service");
        assert_eq!(unit_property(&blocks[1].1, "ActiveState"), "active");
        assert_eq!(unit_property(&blocks[1].1, "WantedBy"), "");
        assert!(unit_blocks(shown, &["a.service"]).is_none());
    }

    #[test]
    fn a_unit_that_only_starts_its_instances_is_as_they_are() {
        let states = listed_states(
            "postfix.service loaded active exited x\npostgresql.service loaded active exited x\n",
        );
        let postgresql = |instances: &str| {
            let rows = service_rows(Some(&states), instances);
            let state = |id: &str| rows.iter().find(|r| r.id == id).unwrap().clone();
            assert_eq!(state("postfix").state, "active");
            let row = state("postgresql");
            (row.unit.unwrap(), row.state)
        };
        let is = |unit: &str, state: &str| (unit.to_owned(), state.to_owned());
        let postfix = "postfix@-.service loaded active running Postfix Mail Transport Agent\n";
        // One unit for the daemon itself, as on Enterprise Linux.
        assert_eq!(postgresql(""), is("postgresql.service", "active"));
        let runs = format!("{postfix}postgresql@15-main.service loaded active running Cluster\n");
        assert_eq!(postgresql(&runs), is("postgresql.service", "active"));
        let failed = runs.replace("active running Cluster", "failed failed Cluster");
        assert_eq!(
            postgresql(&failed),
            is("postgresql@15-main.service", "failed")
        );
        let ended = runs.replace("active running Cluster", "inactive dead Cluster");
        assert_eq!(
            postgresql(&ended),
            is("postgresql@15-main.service", "inactive")
        );
        // An older cluster left off beside the one in use.
        let beside = format!("postgresql@14-main.service loaded inactive dead Cluster\n{runs}");
        assert_eq!(postgresql(&beside), is("postgresql.service", "active"));
    }

    #[test]
    fn disk_space_is_what_df_counts() {
        let df = std::process::Command::new("df")
            .args(["-B1", "-P", "/"])
            .output()
            .unwrap();
        let df = parse_df(&String::from_utf8(df.stdout).unwrap()).unwrap();
        let [total, used, available] = disk_space("/").unwrap();
        assert_eq!(total, df.total_bytes);
        // Other programs write meanwhile.
        let near = |a: u64, b: u64| a.abs_diff(b) < total / 50;
        assert!(near(used, df.used_bytes) && near(available, df.available_bytes));
        assert_eq!(disk_space("/no/such/folder"), None);
    }

    #[test]
    fn account_rates_come_from_two_samples() {
        let sample = |cpu_usage_usec, io_read_bytes, io_read_ops| AccountSliceMetrics {
            cpu_usage_usec,
            io_read_bytes,
            io_read_ops,
            ..AccountSliceMetrics::default()
        };
        let before = sample(1_000_000, 4096, 10);
        let rates = account_rates(&before, &sample(2_000_000, 12_288, 30), 2.0).unwrap();
        assert_eq!(rates.cpu_percent, 50.0);
        assert_eq!(rates.read_bytes, 4096.0);
        assert_eq!(rates.read_ops, 10.0);
        assert_eq!(rates.write_ops, 0.0);
        // A slice that stopped and started counts from zero again.
        assert_eq!(account_rates(&before, &sample(5, 0, 0), 2.0), None);
    }

    #[test]
    fn the_default_ipv4_is_the_route_source_address() {
        let natted = r#"[{"dst":"192.0.2.1","gateway":"172.30.194.1","dev":"eth0","prefsrc":"172.30.194.2","flags":[],"uid":0,"cache":[]}]"#;
        assert_eq!(parse_default_ipv4(natted).as_deref(), Some("172.30.194.2"));
        assert_eq!(parse_default_ipv4("[]"), None);
        assert_eq!(parse_default_ipv4("not json"), None);
    }

    #[test]
    fn fpm_unit_patterns_name_every_unit_the_rows_read() {
        // systemd glob with one `*`, as the patterns use
        let matches = |p: &str, n: &str| {
            let (a, b) = p.split_once('*').unwrap();
            n.len() >= a.len() + b.len() && n.starts_with(a) && n.ends_with(b)
        };
        for ver in php_versions_newest_first() {
            let compact = ver.replace('.', "");
            for unit in [
                format!("php{ver}-fpm.service"),
                format!("php{compact}-php-fpm.service"),
                format!("xpanel-php-fpm-alice-{ver}.service"),
            ] {
                assert!(
                    FPM_UNIT_PATTERNS.iter().any(|p| matches(p, &unit)),
                    "{unit}"
                );
            }
        }
        assert!(
            !FPM_UNIT_PATTERNS
                .iter()
                .any(|p| matches(p, "nginx.service"))
        );
    }

    #[test]
    fn a_php_version_no_site_uses_is_unused_and_every_row_names_its_units() {
        let listed = "php8.3-fpm.service loaded inactive dead The PHP 8.3 FastCGI Process Manager\n\
            xpanel-php-fpm-alice-8.3.service loaded active running x\n\
            xpanel-php-fpm-bob-8.3.service loaded active running x\n\
            xpanel-php-fpm-carol-8.4.service loaded failed failed x\n";
        let installed = |unit: &str| ["php8.1-fpm.service", "php8.3-fpm.service"].contains(&unit);
        let rows = fpm_version_rows(&listed_states(listed), &[], &installed);
        let seen: Vec<_> = rows
            .iter()
            .map(|r| (r.label.as_str(), r.state.as_str(), r.unit.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "PHP-FPM 8.4",
                    "failed",
                    Some("xpanel-php-fpm-carol-8.4.service")
                ),
                (
                    "PHP-FPM 8.3",
                    "active",
                    Some("xpanel-php-fpm-*-8.3.service")
                ),
                ("PHP-FPM 8.1", "unused", Some("php8.1-fpm.service")),
            ]
        );
        assert_eq!(rows[1].fpm.as_ref().unwrap().masters, 2);
        assert!(rows[1].names("xpanel-php-fpm-bob-8.3.service"));
        assert!(!rows[1].names("xpanel-php-fpm-carol-8.4.service"));
        let none = fpm_version_rows(&BTreeMap::new(), &[], &|_| false);
        assert_eq!(none[0].state, "not-installed");
    }

    /// A suspended account's pool is stopped and disabled; systemd may keep listing it.
    #[test]
    fn a_pool_stopped_with_its_account_does_not_make_a_php_version_inactive() {
        let listed = "xpanel-php-fpm-alice-8.3.service loaded active running x\n\
            xpanel-php-fpm-bob-8.3.service loaded inactive dead x\n";
        let states = listed_states(listed);
        let bob = "xpanel-php-fpm-bob-8.3.service";
        // It is the one unit systemd is asked more about.
        assert_eq!(open_units(&states, listed, &|_| false), [bob]);
        let state = |file: &str| {
            let down = [(bob.to_owned(), format!("UnitFileState={file}"))];
            let row = fpm_version_rows(&states, &down, &|_| false).remove(0);
            (row.state, row.fpm.unwrap().masters)
        };
        assert_eq!(state("disabled"), ("active".to_string(), 1));
        assert_eq!(state("enabled"), ("inactive".to_string(), 2));
    }

    #[test]
    fn interface_addresses_carry_their_prefix_and_interface() {
        let out = r#"[{"ifname":"lo","addr_info":[{"local":"127.0.0.1","prefixlen":8}]},
            {"ifname":"eth0","addr_info":[{"local":"192.0.2.10","prefixlen":24},{"local":"2001:db8::10","prefixlen":64},{"prefixlen":64}]}]"#;
        let parsed = parse_interface_addresses(out);
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[1],
            InterfaceAddress {
                address: "192.0.2.10".into(),
                prefix_length: 24,
                interface_name: "eth0".into(),
            }
        );
        assert!(parse_interface_addresses("not json").is_empty());
    }
}
