//! The disk limit of every account: the user quota on the filesystem that holds its home. The
//! kernel is read first, so a limit is written only where it differs. A filesystem whose quotas
//! are off is left alone: a limit there is not in force, and the change that set it says so.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use xpanel_core::{AccountStatus, Limit};

use crate::executor::LinuxHostExecutor;
use crate::host_info::observe_user_quota;
use crate::ports::{AccountRecord, StateSnapshot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskQuota {
    pub filesystem: String,
    pub used_kb: u64,
    pub hard_kb: u64,
}

/// Why an account's disk limit is not in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskLimitGap {
    pub username: String,
    /// `quota_off`: the filesystem enforces no quota, or its state could not be read.
    /// `quota_not_set`: `setquota` refused the limit, for the reason in `message`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

fn gap(user: &str, reason: &str, message: Option<String>) -> DiskLimitGap {
    DiskLimitGap {
        username: user.to_owned(),
        reason: reason.to_owned(),
        message,
    }
}

/// The accounts with a limit no filesystem can hold.
fn unheld(accounts: &[(&str, Limit)], quotas: &BTreeMap<String, DiskQuota>) -> Vec<DiskLimitGap> {
    accounts
        .iter()
        .filter(|(user, limit)| *limit != Limit::Unlimited && !quotas.contains_key(*user))
        .map(|(user, _)| gap(user, "quota_off", None))
        .collect()
}

/// User to used and hard-limit KiB. `None` when the report is not `repquota`'s plain table.
pub(crate) fn parse_repquota(stdout: &str) -> Option<BTreeMap<String, (u64, u64)>> {
    let lower = stdout.to_ascii_lowercase();
    if !lower.contains("block limits")
        || ["(mb)", "(gb)", "(mib)", "(gib)", "mbytes", "gbytes"]
            .iter()
            .any(|unit| lower.contains(unit))
    {
        return None;
    }
    let mut users = BTreeMap::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [user, flags, used, _soft, hard, ..] = parts.as_slice() else {
            continue;
        };
        if flags.len() != 2 || !flags.bytes().all(|b| b == b'+' || b == b'-') {
            continue;
        }
        let (Ok(used), Ok(hard)) = (used.parse(), hard.parse()) else {
            continue;
        };
        if users.insert((*user).to_owned(), (used, hard)).is_some() {
            return None;
        }
    }
    Some(users)
}

/// The quota of each account whose home is on a filesystem that enforces quotas, by user name. A
/// user the filesystem does not know yet owns nothing there and has no limit.
pub async fn read(
    executor: &LinuxHostExecutor,
    accounts: &[&AccountRecord],
) -> BTreeMap<String, DiskQuota> {
    let mut bases: BTreeMap<&Path, Vec<&str>> = BTreeMap::new();
    for acc in accounts {
        if let Some(base) = Path::new(&acc.account.home).parent() {
            bases.entry(base).or_default().push(&acc.account.username);
        }
    }
    let mut out = BTreeMap::new();
    for (base, users) in bases {
        let Ok(state) = observe_user_quota(executor, &base.to_string_lossy()).await else {
            continue;
        };
        let (Some("enabled"), Some(filesystem)) =
            (state["status"].as_str(), state["filesystem"].as_str())
        else {
            continue;
        };
        let report = executor
            .run_command(&["/usr/sbin/repquota", "-u", filesystem].map(str::to_owned))
            .await
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| parse_repquota(&r.stdout));
        let Some(report) = report else { continue };
        for user in users {
            let (used_kb, hard_kb) = report.get(user).copied().unwrap_or_default();
            out.insert(
                user.to_owned(),
                DiskQuota {
                    filesystem: filesystem.to_owned(),
                    used_kb,
                    hard_kb,
                },
            );
        }
    }
    out
}

/// The limits that differ from the plans: user, filesystem and hard-limit KiB, 0 for unlimited.
fn changes<'a>(
    accounts: &[(&'a str, Limit)],
    quotas: &'a BTreeMap<String, DiskQuota>,
) -> Vec<(&'a str, &'a str, u64)> {
    accounts
        .iter()
        .filter_map(|(user, limit)| {
            let quota = quotas.get(*user)?;
            let kb = match limit {
                Limit::Bounded(mb) => mb.saturating_mul(1024),
                Limit::Unlimited => 0,
            };
            (quota.hard_kb != kb).then_some((*user, quota.filesystem.as_str(), kb))
        })
        .collect()
}

/// Writes the plans' disk limits where the kernel holds another value, and names every limit that
/// is not in force afterwards.
pub async fn apply(executor: &LinuxHostExecutor, snapshot: &StateSnapshot) -> Vec<DiskLimitGap> {
    let accounts: Vec<&AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .collect();
    let limits: Vec<(&str, Limit)> = accounts
        .iter()
        .filter_map(|a| {
            let plan = snapshot.plans.iter().find(|p| p.id == a.account.plan_id)?;
            Some((
                a.account.username.as_str(),
                a.effective_resources(plan).disk_mb,
            ))
        })
        .collect();
    let quotas = read(executor, &accounts).await;
    let mut gaps = unheld(&limits, &quotas);
    for (user, filesystem, kb) in changes(&limits, &quotas) {
        let kb = kb.to_string();
        let res = executor
            .run_command(
                &[
                    "/usr/sbin/setquota",
                    "-u",
                    user,
                    &kb,
                    &kb,
                    "0",
                    "0",
                    filesystem,
                ]
                .map(str::to_owned),
            )
            .await;
        let refused = match res {
            Ok(res) if res.ok => {
                tracing::info!(user, kb, "disk limit applied");
                continue;
            }
            Ok(res) => res.stderr.trim().to_owned(),
            Err(e) => e.message,
        };
        tracing::warn!(user, error = %refused, "the disk limit was not applied");
        gaps.push(gap(user, "quota_not_set", Some(refused)));
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "*** Report for user quotas on device /dev/sdb\n\
Block grace time: 7days; Inode grace time: 7days\n\
                        Block limits                File limits\n\
User            used    soft    hard  grace    used  soft  hard  grace\n\
----------------------------------------------------------------------\n\
root      --       0       0       0              6     0     0       \n\
alice     --     256       0       0             31     0     0       \n\
bob       +-    2048    1024    1024  6days      19     0     0       \n";

    #[test]
    fn the_report_gives_use_and_limit_in_kib() {
        let users = parse_repquota(REPORT).unwrap();
        assert_eq!(users["alice"], (256, 0));
        assert_eq!(users["bob"], (2048, 1024));
        assert!(parse_repquota("quota is off").is_none());
        assert!(parse_repquota(&REPORT.replace("used ", "used(MB) ")).is_none());
        assert!(parse_repquota(&format!("{REPORT}bob -- 1 0 0 1 0 0\n")).is_none());
    }

    #[test]
    fn only_a_limit_that_differs_is_written() {
        let quota = |hard_kb| DiskQuota {
            filesystem: "/home".into(),
            used_kb: 1,
            hard_kb,
        };
        let quotas = BTreeMap::from([
            ("missing".to_owned(), quota(0)),
            ("right".to_owned(), quota(10_240)),
            ("raised".to_owned(), quota(10_240)),
            ("free".to_owned(), quota(10_240)),
        ]);
        let limits = [
            ("missing", Limit::Bounded(10)),
            ("right", Limit::Bounded(10)),
            ("raised", Limit::Bounded(20)),
            ("free", Limit::Unlimited),
            // Its filesystem has no quotas.
            ("elsewhere", Limit::Bounded(10)),
        ];
        assert_eq!(
            changes(&limits, &quotas),
            [
                ("missing", "/home", 10_240),
                ("raised", "/home", 20_480),
                ("free", "/home", 0),
            ]
        );
        // A limit there is not in force; an account without a limit loses nothing.
        assert_eq!(
            unheld(&limits, &quotas),
            [gap("elsewhere", "quota_off", None)]
        );
        assert!(unheld(&[("elsewhere", Limit::Unlimited)], &quotas).is_empty());
    }
}
