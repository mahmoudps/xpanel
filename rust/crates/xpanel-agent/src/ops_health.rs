//! A single numeric snapshot of Linux, without the host identity, mount list,
//! unit names or diagnostics included in the administrative inventory.
use crate::{
    executor::{CommandResult, LinuxHostExecutor},
    host_info::{logical_cpus, parse_loadavg, parse_meminfo_kb, parse_psi_avg10, uptime_seconds},
    ports::now_iso_utc,
};
use serde_json::{Value, json};
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, time::Duration};

const MIB: u64 = 1024 * 1024;
const FAILED_SERVICES: [&str; 8] = [
    "/usr/bin/systemctl",
    "list-units",
    "--type=service",
    "--state=failed",
    "--plain",
    "--no-legend",
    "--no-pager",
    "--full",
];

fn failed_services(output: &CommandResult, limit: usize) -> Option<usize> {
    // The executor truncates at its output limit. A partial list is not a count.
    if !output.ok || !output.stderr.trim().is_empty() || output.stdout.len() >= limit {
        return None;
    }
    let mut count = 0;
    for row in output.stdout.lines().filter(|row| !row.trim().is_empty()) {
        let mut fields = row.split_ascii_whitespace();
        if !fields.next()?.ends_with(".service") || fields.nth(1)? != "failed" {
            return None;
        }
        fields.next()?;
        count += 1;
    }
    Some(count)
}

fn read_proc(path: &'static str) -> Option<String> {
    // procfs reports a nominal size of zero. Limit the actual bytes read.
    let limit = if path == "/proc/cpuinfo" {
        4 * MIB
    } else {
        64 * 1024
    };
    let mut text = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?
        .take(limit + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

#[derive(Clone, Copy)]
struct Capacity {
    total: u64,
    available: u64,
}

impl Capacity {
    fn new(total: u64, available: u64) -> Option<Self> {
        (available <= total).then_some(Self { total, available })
    }

    fn used_percent(self) -> Option<f64> {
        (self.total > 0).then(|| {
            ((self.total - self.available) as f64 / self.total as f64 * 10_000.0).round() / 100.0
        })
    }
}

#[derive(Default)]
struct RootUsage {
    disk: Option<Capacity>,
    inodes: Option<Capacity>,
}

fn root_usage() -> Option<RootUsage> {
    let fs = nix::sys::statvfs::statvfs("/").ok()?;
    // Reserve administrative blocks. Report usage against what ordinary
    // processes can still allocate, on the root filesystem only.
    let bytes = |n: u64| n.checked_mul(fs.fragment_size());
    Some(RootUsage {
        disk: Capacity::new(bytes(fs.blocks())?, bytes(fs.blocks_available())?),
        inodes: Capacity::new(fs.files(), fs.files_available()),
    })
}

fn snapshot(
    read: impl Fn(&'static str) -> Option<String>,
    root: RootUsage,
    failed: Option<usize>,
    observed_at: &str,
) -> Value {
    let load = read("/proc/loadavg")
        .and_then(|s| parse_loadavg(&s).ok())
        .filter(|l| l.load1 >= 0.0 && l.load5 >= 0.0 && l.load15 >= 0.0);
    let meminfo = read("/proc/meminfo");
    let bytes = |key| parse_meminfo_kb(meminfo.as_deref()?, key);
    let memory = bytes("MemTotal")
        .zip(bytes("MemAvailable"))
        .and_then(|(total, free)| Capacity::new(total, free))
        .filter(|c| c.total > 0);
    let swap = bytes("SwapTotal")
        .zip(bytes("SwapFree"))
        .and_then(|(total, free)| Capacity::new(total, free));
    let disk = root.disk.filter(|c| c.total > 0);
    let pressure = |path| {
        let text = read(path)?;
        let some = text.lines().find(|line| line.starts_with("some "))?;
        parse_psi_avg10(some).filter(|v| *v <= 100.0)
    };
    json!({
        "observedAt": observed_at,
        "logicalCpus": read("/proc/cpuinfo").as_deref().and_then(logical_cpus),
        "load1": load.as_ref().map(|l| l.load1),
        "load5": load.as_ref().map(|l| l.load5),
        "load15": load.as_ref().map(|l| l.load15),
        "memoryTotalMiB": memory.map(|c| c.total / MIB),
        "memoryAvailableMiB": memory.map(|c| c.available / MIB),
        "memoryUsedPercent": memory.and_then(Capacity::used_percent),
        "swapTotalMiB": swap.map(|c| c.total / MIB),
        "swapUsedMiB": swap.map(|c| (c.total - c.available) / MIB),
        "swapUsedPercent": swap.and_then(Capacity::used_percent),
        "diskTotalMiB": disk.map(|c| c.total / MIB),
        "diskAvailableMiB": disk.map(|c| c.available / MIB),
        "diskUsedPercent": disk.and_then(Capacity::used_percent),
        "inodesUsedPercent": root.inodes.and_then(Capacity::used_percent),
        "cpuPressurePercent": pressure("/proc/pressure/cpu"),
        "memoryPressurePercent": pressure("/proc/pressure/memory"),
        "ioPressurePercent": pressure("/proc/pressure/io"),
        "failedServices": failed,
        "uptimeSeconds": read("/proc/uptime").as_deref().and_then(uptime_seconds),
    })
}

pub(crate) async fn observe(executor: &LinuxHostExecutor) -> Value {
    let mut probe = executor.clone();
    probe.timeout = probe.timeout.min(Duration::from_secs(2));
    probe.max_output_bytes = probe.max_output_bytes.min(128 * 1024);
    let failed = probe
        .run_command(&FAILED_SERVICES.map(str::to_owned))
        .await
        .ok()
        .and_then(|output| failed_services(&output, probe.max_output_bytes));
    let at = now_iso_utc();
    tokio::task::spawn_blocking(move || {
        snapshot(read_proc, root_usage().unwrap_or_default(), failed, &at)
    })
    .await
    .unwrap_or_else(|_| snapshot(|_| None, RootUsage::default(), failed, &now_iso_utc()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: &str = "2026-01-02T03:04:05Z";

    fn services(output: &str) -> CommandResult {
        CommandResult {
            ok: true,
            code: 0,
            stdout: output.into(),
            stderr: String::new(),
        }
    }

    #[test]
    fn whole_host_snapshot_contains_only_allowlisted_measurements() {
        let failed = failed_services(
            &services(
                "worker@private.service loaded failed failed example description\nother.service loaded failed failed\n",
            ),
            1024,
        );
        let root = RootUsage {
            disk: Capacity::new(2048 * MIB, 512 * MIB),
            inodes: Capacity::new(1000, 900),
        };
        let result = snapshot(
            |path| {
                let raw = match path {
                    "/proc/loadavg" => "0.12 3.50 0.01 1/300 23",
                    "/proc/meminfo" => concat!(
                        "MemTotal: 8192 kB\nMemAvailable: 3072 kB\n",
                        "SwapTotal: 2048 kB\nSwapFree: 1024 kB"
                    ),
                    "/proc/cpuinfo" => "processor : 0\nmodel name : private\nprocessor : 3",
                    "/proc/uptime" => "86400.73 102400.01",
                    "/proc/pressure/cpu" => "some avg10=51.50 avg60=2.00",
                    "/proc/pressure/memory" => "some avg10=1.25\nfull avg10=0.25",
                    "/proc/pressure/io" => "some avg10=0.00",
                    _ => panic!("unexpected source"),
                };
                Some(raw.into())
            },
            root,
            failed,
            AT,
        );
        assert_eq!(
            result,
            json!({
                "observedAt": AT,
                "logicalCpus": 2, "load1": 0.12, "load5": 3.5, "load15": 0.01,
                "memoryTotalMiB": 8, "memoryAvailableMiB": 3, "memoryUsedPercent": 62.5,
                "swapTotalMiB": 2, "swapUsedMiB": 1, "swapUsedPercent": 50.0,
                "diskTotalMiB": 2048, "diskAvailableMiB": 512, "diskUsedPercent": 75.0,
                "inodesUsedPercent": 10.0, "cpuPressurePercent": 51.5,
                "memoryPressurePercent": 1.25, "ioPressurePercent": 0.0,
                "failedServices": 2, "uptimeSeconds": 86400
            })
        );
    }

    #[test]
    fn unreadable_and_inconsistent_sources_are_unknown_not_zero() {
        for load in ["NaN 1 1", "1 inf 0", "0 1 -2"] {
            let result = snapshot(
                |path| {
                    let raw = match path {
                        "/proc/loadavg" => load,
                        "/proc/meminfo" => concat!(
                            "MemTotal: 1024 kB\nMemAvailable: 2048 kB\n",
                            "SwapTotal: 9999999999999999999 kB\nSwapFree: 0 kB"
                        ),
                        "/proc/cpuinfo" => "processor: unknown",
                        "/proc/uptime" => "-1",
                        "/proc/pressure/cpu" => "some avg10=101",
                        "/proc/pressure/memory" => "some avg10=NaN",
                        _ => return None,
                    };
                    Some(raw.into())
                },
                RootUsage {
                    disk: Capacity::new(1, 2),
                    inodes: Capacity::new(0, 0),
                },
                None,
                AT,
            );
            assert!(result.as_object().unwrap().iter().all(|(k, v)| {
                if k == "observedAt" {
                    v == AT
                } else {
                    v.is_null()
                }
            }));
        }
        let result = snapshot(
            |p| (p == "/proc/meminfo").then(|| "SwapTotal: 0 kB\nSwapFree: 0 kB".into()),
            RootUsage::default(),
            Some(0),
            AT,
        );
        assert_eq!(result["swapTotalMiB"], 0);
        assert_eq!(result["swapUsedMiB"], 0);
        assert!(result["swapUsedPercent"].is_null());
        assert_eq!(result["failedServices"], 0);
        assert!(result["memoryUsedPercent"].is_null());
    }

    #[test]
    fn failed_unit_count_requires_a_complete_successful_systemd_read() {
        assert_eq!(failed_services(&services(""), 512), Some(0));
        let output = services("example.service loaded failed failed");
        assert_eq!(failed_services(&output, output.stdout.len()), None);
        for line in [
            "truncated",
            "unit.service loaded failed",
            "unit.service loaded active running",
            "x.socket loaded failed failed",
        ] {
            assert_eq!(failed_services(&services(line), 512), None);
        }
        let mut result = services("");
        result.stderr = "manager unavailable".into();
        assert_eq!(failed_services(&result, 512), None);
        result.stderr.clear();
        result.ok = false;
        assert_eq!(failed_services(&result, 512), None);
    }
}
