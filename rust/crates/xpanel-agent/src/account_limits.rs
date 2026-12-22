//! The resource limits of each account: what the plan sets, what the kernel holds and how much is
//! used now.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use xpanel_core::{AccountStatus, Limit, Result};

use crate::disk_limits::{self, DiskQuota};
use crate::executor::{AccountSliceMetrics, LinuxHostExecutor};
use crate::host_info::{AccountRates, HostMetricsService, SliceSample};
use crate::ports::{AccountRecord, PlanRecord, now_iso_millis_utc};
use crate::state_store::FileDesiredStateStore;

const HIGH_PERCENT: f64 = 85.0;
const MIB: f64 = 1024.0 * 1024.0;

/// One resource of an account, every number in the unit of the plan.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitRow {
    pub id: &'static str,
    pub limit: Option<Limit>,
    pub enforced: Option<Limit>,
    pub usage: Option<f64>,
}

impl LimitRow {
    fn drifts(&self) -> bool {
        matches!((self.limit, self.enforced), (Some(limit), Some(enforced)) if limit != enforced)
    }

    pub fn percent(&self) -> Option<f64> {
        match self.limit {
            Some(Limit::Bounded(limit)) if limit > 0 => Some(self.usage? / limit as f64 * 100.0),
            _ => None,
        }
    }

    fn high(&self) -> bool {
        self.percent().is_some_and(|p| p >= HIGH_PERCENT)
    }

    pub fn json(&self) -> Value {
        let hundredths = |v: f64| (v * 100.0).round() / 100.0;
        json!({
            "id": self.id,
            "limit": self.limit,
            "enforced": self.enforced,
            "enforcement": match (self.limit, self.enforced) {
                (Some(limit), Some(enforced)) if limit == enforced => "match",
                (Some(_), Some(_)) => "drift",
                _ => "unavailable",
            },
            "usage": self.usage.map(hundredths),
            "percent": self.percent().map(hundredths),
        })
    }
}

/// A cgroup file that holds one number or `max`.
fn kernel_limit(raw: Option<&str>, scale: u64) -> Option<Limit> {
    match raw?.trim() {
        "max" => Some(Limit::Unlimited),
        n => Some(Limit::Bounded(n.parse::<u64>().ok()? / scale)),
    }
}

/// `cpu.max` as percent of one processor.
fn kernel_cpu(raw: Option<&str>) -> Option<Limit> {
    let (quota, period) = raw?.trim().split_once(' ')?;
    if quota == "max" {
        return Some(Limit::Unlimited);
    }
    let (quota, period): (u64, u64) = (quota.parse().ok()?, period.parse().ok()?);
    (period > 0).then(|| Limit::Bounded((quota * 100 + period / 2) / period))
}

/// One field of `io.max`. No line means no limit; several devices count as the loosest of them.
fn kernel_io(raw: Option<&str>, field: &str) -> Option<Limit> {
    let mut loosest = None;
    for line in raw?.lines().filter(|l| !l.trim().is_empty()) {
        let value = line
            .split_whitespace()
            .find_map(|t| t.strip_prefix(field)?.strip_prefix('='))?;
        loosest = match (kernel_limit(Some(value), 1)?, loosest) {
            (Limit::Bounded(a), Some(Limit::Bounded(b))) => Some(Limit::Bounded(a.max(b))),
            (_, Some(Limit::Unlimited)) => Some(Limit::Unlimited),
            (limit, _) => Some(limit),
        };
    }
    Some(loosest.unwrap_or(Limit::Unlimited))
}

pub fn rows(
    account: &AccountRecord,
    plan: Option<&PlanRecord>,
    slice: Option<&AccountSliceMetrics>,
    rates: Option<&AccountRates>,
    disk: Option<&DiskQuota>,
) -> Vec<LimitRow> {
    let limits = plan.map(|p| account.effective_resources(p));
    let limits = limits.as_ref();
    let row = |id, limit, enforced, usage| LimitRow {
        id,
        limit,
        enforced,
        usage,
    };
    let io = |field| kernel_io(slice?.io_max.as_deref(), field);
    vec![
        row(
            "cpu",
            limits.map(|l| l.cpu_percent),
            kernel_cpu(slice.and_then(|s| s.cpu_max.as_deref())),
            rates.map(|r| r.cpu_percent),
        ),
        row(
            "memory",
            limits.map(|l| l.memory_mb),
            kernel_limit(slice.and_then(|s| s.memory_max.as_deref()), MIB as u64),
            slice.map(|s| s.memory_current_bytes as f64 / MIB),
        ),
        row(
            "processes",
            limits.map(|l| l.max_processes),
            kernel_limit(slice.and_then(|s| s.pids_max.as_deref()), 1),
            slice.map(|s| s.pids_current as f64),
        ),
        row(
            "io-read-bps",
            limits.map(|l| l.io_read_bps),
            io("rbps"),
            rates.map(|r| r.read_bytes),
        ),
        row(
            "io-write-bps",
            limits.map(|l| l.io_write_bps),
            io("wbps"),
            rates.map(|r| r.write_bytes),
        ),
        row(
            "io-read-iops",
            limits.map(|l| l.io_read_iops),
            io("riops"),
            rates.map(|r| r.read_ops),
        ),
        row(
            "io-write-iops",
            limits.map(|l| l.io_write_iops),
            io("wiops"),
            rates.map(|r| r.write_ops),
        ),
        row(
            "disk",
            limits.map(|l| l.disk_mb),
            disk.map(|q| match q.hard_kb {
                0 => Limit::Unlimited,
                kb => Limit::Bounded(kb / 1024),
            }),
            disk.map(|q| q.used_kb as f64 / 1024.0),
        ),
    ]
}

fn present(accounts: &[AccountRecord]) -> Vec<&AccountRecord> {
    accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .collect()
}

/// Whether the kernel holds the plan's limits for every account. An account with nothing running
/// has no slice to compare, only its disk limit.
pub async fn observe(executor: &LinuxHostExecutor, store: &FileDesiredStateStore) -> Value {
    let snapshot = store.live().read_snapshot().ok();
    let accounts = snapshot
        .as_ref()
        .map(|s| present(&s.accounts))
        .unwrap_or_default();
    let quotas = disk_limits::read(executor, &accounts).await;
    let mut gaps = BTreeSet::new();
    let mut unread = 0usize;
    for acc in &accounts {
        let slice = executor.read_slice_metrics(acc.account.uid).await;
        let idle = matches!(slice, Ok(None));
        let plan = snapshot
            .iter()
            .flat_map(|s| &s.plans)
            .find(|p| p.id == acc.account.plan_id);
        let rows = rows(
            acc,
            plan,
            slice.ok().flatten().as_ref(),
            None,
            quotas.get(&acc.account.username),
        );
        let mut missing = false;
        for row in rows.iter().filter(|r| r.id == "disk" || !idle) {
            if row.drifts() {
                gaps.insert(match row.id {
                    "processes" => "pids",
                    id if id.starts_with("io-") => "io",
                    id => id,
                });
            }
            missing |= row.limit.is_none()
                || (row.enforced.is_none() && row.limit != Some(Limit::Unlimited));
        }
        unread += usize::from(missing);
    }
    json!({
        "status": if unread > 0 || accounts.is_empty() {
            "unavailable"
        } else if gaps.is_empty() {
            "verified"
        } else {
            "gaps"
        },
        "checkedAccounts": accounts.len() - unread,
        "unavailableAccounts": unread,
        "gaps": gaps,
    })
}

pub async fn report(
    executor: &LinuxHostExecutor,
    metrics: &HostMetricsService,
    store: &FileDesiredStateStore,
) -> Result<Value> {
    let snapshot = store.live().read_snapshot()?;
    let accounts = present(&snapshot.accounts);
    let quotas = disk_limits::read(executor, &accounts).await;
    let uids: Vec<u32> = accounts.iter().map(|a| a.account.uid).collect();
    let samples = metrics.sample_accounts(&uids).await;
    let items: Vec<Value> = accounts
        .into_iter()
        .map(|acc| {
            let plan = snapshot.plans.iter().find(|p| p.id == acc.account.plan_id);
            let sample = samples.get(&acc.account.uid);
            let quota = quotas.get(&acc.account.username);
            let rows = sampled_rows(acc, plan, sample, quota);
            json!({
                "accountId": acc.account.id,
                "username": acc.account.username,
                "uid": acc.account.uid,
                "status": acc.account.status,
                "plan": plan.map(|p| &p.name),
                "slice": match sample {
                    None => "unavailable",
                    Some(s) if s.active => "read",
                    Some(_) => "not-active",
                },
                "quota": if quota.is_some() { "read" } else { "unavailable" },
                "high": rows.iter().filter(|r| r.high()).count(),
                "drift": rows.iter().filter(|r| r.drifts()).count(),
                "rows": rows.iter().map(LimitRow::json).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "highPercent": HIGH_PERCENT,
        "accounts": items,
    }))
}

pub fn sampled_rows(
    account: &AccountRecord,
    plan: Option<&PlanRecord>,
    sample: Option<&SliceSample>,
    disk: Option<&DiskQuota>,
) -> Vec<LimitRow> {
    rows(
        account,
        plan,
        sample.map(|s| &s.slice),
        sample.and_then(|s| s.rates.as_ref()),
        disk,
    )
}

/// How close an account is to its tightest limit.
pub fn level(rows: &[LimitRow]) -> &'static str {
    let top = rows
        .iter()
        .filter_map(LimitRow::percent)
        .fold(0.0, f64::max);
    if top >= 95.0 {
        "critical"
    } else if top >= HIGH_PERCENT {
        "warn"
    } else {
        "ok"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_limits_read_in_the_units_of_a_plan() {
        assert_eq!(kernel_limit(Some("max\n"), 1), Some(Limit::Unlimited));
        assert_eq!(
            kernel_limit(Some("2147483648"), 1024 * 1024),
            Some(Limit::Bounded(2048))
        );
        assert_eq!(kernel_limit(None, 1), None);
        assert_eq!(kernel_cpu(Some("max 100000")), Some(Limit::Unlimited));
        assert_eq!(kernel_cpu(Some("150000 100000")), Some(Limit::Bounded(150)));
        assert_eq!(kernel_cpu(Some("33000 100000")), Some(Limit::Bounded(33)));
        assert_eq!(kernel_io(Some(""), "rbps"), Some(Limit::Unlimited));
        let two =
            "8:0 rbps=1000 wbps=max riops=5 wiops=max\n8:16 rbps=2000 wbps=9 riops=5 wiops=max";
        assert_eq!(kernel_io(Some(two), "rbps"), Some(Limit::Bounded(2000)));
        assert_eq!(kernel_io(Some(two), "wbps"), Some(Limit::Unlimited));
        assert_eq!(kernel_io(Some(two), "riops"), Some(Limit::Bounded(5)));
        assert_eq!(kernel_io(None, "rbps"), None);
    }

    #[test]
    fn a_row_tells_drift_use_and_level() {
        let row = |limit, enforced, usage| LimitRow {
            id: "memory",
            limit: Some(limit),
            enforced,
            usage,
        };
        let near = row(Limit::Bounded(200), Some(Limit::Bounded(200)), Some(180.0));
        assert!(near.high() && !near.drifts());
        assert_eq!(near.json()["percent"], 90.0);
        assert_eq!(near.json()["enforcement"], "match");
        // The case the disk limits were in: the plan has one and the kernel has none.
        let loose = row(Limit::Bounded(200), Some(Limit::Unlimited), Some(1.0));
        assert_eq!(loose.json()["enforcement"], "drift");
        assert_eq!(loose.json()["enforced"], "unlimited");
        let unread = row(Limit::Bounded(200), None, None);
        assert_eq!(unread.json()["enforcement"], "unavailable");
        assert_eq!(unread.percent(), None);
        assert_eq!(row(Limit::Unlimited, None, Some(5.0)).percent(), None);
        assert_eq!(level(&[loose.clone(), unread]), "ok");
        assert_eq!(level(&[loose, near]), "warn");
        let full = row(Limit::Bounded(10), None, Some(10.0));
        assert_eq!(level(&[full]), "critical");
    }
}
