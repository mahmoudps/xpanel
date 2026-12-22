//! What each alert source found. A source that cannot be read gives no reading, so nothing
//! fires or resolves on a guess; each pure step here is tested apart from the host.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use time::OffsetDateTime;
use xpanel_core::Limit;
use xpanel_db::repos::{AuditSignal, FailureSignal, LockoutSignal};
use xpanel_state::monitoring_alerts::{Severity, alert_bound};

use super::engine::{Finding, Reading, RuleBook};
use super::model::AlertAccount;
use crate::ports::{AccountRecord, DurableJobRecord, StateSnapshot};
use crate::server_health::{HealthCheck, HealthReport, HealthState};

/// Affected items an alert lists at most.
pub const MAX_MATCHES: usize = 25;
/// Failed sign-ins are counted over this many minutes.
pub const FAILURE_WINDOW_MINUTES: i64 = 15;
const EVIDENCE_CHARS: usize = 1024;

/// The audit actions the event rules read.
pub const AUDIT_ACTIONS: &[&str] = &[
    "auth.2fa_disabled",
    "reconcile.failed",
    "reconcile.rolled_back",
    "upgrade.failed",
    "upgrade.handoff_failed",
    "upgrade.rollback_failed",
    "upgrade.rolled_back",
];

fn evidence(text: &str) -> String {
    text.chars().take(EVIDENCE_CHARS).collect()
}

pub fn account_of(acc: &AccountRecord) -> AlertAccount {
    AlertAccount {
        id: acc.account.id.clone(),
        username: acc.account.username.clone(),
        reseller_id: acc.account.owner_id.clone(),
    }
}

/// `Some(true)` is proven, `Some(false)` is proven clear, `None` could not be verified.
fn probe(check: &HealthCheck, threshold: Option<f64>) -> (Option<bool>, Option<f64>, Vec<String>) {
    let (Some(bound), Some(threshold)) = (alert_bound(&check.id), threshold) else {
        if check.state == HealthState::Unavailable {
            return (None, None, vec![]);
        }
        let matches = check.items.iter().flatten();
        let matches = matches
            .filter(|i| matches!(i.state, HealthState::Problem | HealthState::Warning))
            .map(|i| i.name.clone())
            .collect();
        return (Some(check.state != HealthState::Ok), None, matches);
    };
    let fires = |v: f64| {
        if bound.above {
            v >= threshold
        } else {
            v < threshold
        }
    };
    if matches!(check.id.as_str(), "load" | "memory" | "swap") {
        if check.reason == "swap_none" {
            return (Some(false), None, vec![]);
        }
        return match check.value {
            Some(v) if check.state != HealthState::Unavailable => (Some(fires(v)), Some(v), vec![]),
            _ => (None, None, vec![]),
        };
    }
    let items = check.items.as_deref().unwrap_or_default();
    if check.state == HealthState::Unavailable && items.is_empty() {
        return (None, None, vec![]);
    }
    // Unlisted entries (omitted, or certificates beyond the health window) could match, so only a
    // listed match is proof.
    let mut hidden = check.omitted.unwrap_or(0) > 0
        || (check.id == "certificates"
            && threshold > crate::server_health::CERTIFICATE_EXPIRY_DAYS as f64);
    let (mut values, mut matches) = (Vec::new(), Vec::new());
    for item in items {
        let Some(v) = item
            .value
            .filter(|_| item.state != HealthState::Unavailable)
        else {
            if check.id == "certificates" && item.state == HealthState::Problem {
                matches.push(item.name.clone());
            } else {
                hidden = true;
            }
            continue;
        };
        values.push(v);
        if fires(v) {
            matches.push(item.name.clone());
        }
    }
    let pick = if bound.above { f64::max } else { f64::min };
    let value = values
        .into_iter()
        .reduce(pick)
        .map(|v| (v * 100.0).round() / 100.0);
    let fired = if !matches.is_empty() {
        Some(true)
    } else if hidden {
        None
    } else {
        Some(false)
    };
    (fired, value, matches)
}

/// The health rules applied to one report: a problem check is critical, a warning one warning.
pub fn health_readings(report: &HealthReport, book: &RuleBook<'_>) -> Vec<Reading> {
    let mut out = Vec::new();
    for id in xpanel_state::monitoring_alerts::HEALTH_RULE_IDS {
        let Some(check) = report.checks.iter().find(|c| c.id == id) else {
            continue;
        };
        let threshold = book.threshold(id);
        match probe(check, threshold) {
            (Some(true), value, mut matches) => {
                matches.truncate(MAX_MATCHES);
                let severity = if check.state == HealthState::Problem {
                    Severity::Critical
                } else {
                    Severity::Warning
                };
                out.push(Reading::Firing(Finding {
                    value,
                    threshold,
                    matches,
                    evidence: evidence(&check.evidence),
                    ..Finding::new(id, severity, "")
                }));
            }
            (Some(false), ..) => out.push(Reading::Clear {
                rule: id,
                account: None,
            }),
            (None, ..) => {}
        }
    }
    out
}

/// Each new sign-in by user and address; repeats inside the window join one alert.
pub fn login_readings(logins: &[crate::ssh_login_alarm::SshLogin]) -> Vec<Reading> {
    logins
        .iter()
        .map(|l| {
            Reading::Event(Finding {
                matches: vec![
                    l.username.clone(),
                    l.address.clone(),
                    l.port.to_string(),
                    l.method.clone(),
                ],
                evidence: format!(
                    "Accepted {} for {} from {} port {} at {}",
                    l.method, l.username, l.address, l.port, l.at
                ),
                ..Finding::new(
                    "ssh-login",
                    Severity::Warning,
                    format!("{}@{}", l.username, l.address),
                )
            })
        })
        .collect()
}

/// Addresses at or past the threshold of failed panel sign-ins; the others are clear.
pub fn failure_readings(failures: &[FailureSignal], threshold: Option<f64>) -> Vec<Reading> {
    let Some(threshold) = threshold else {
        return vec![];
    };
    let mut out: Vec<Reading> = failures
        .iter()
        .filter(|f| f.count as f64 >= threshold)
        .map(|f| {
            Reading::Firing(Finding {
                value: Some(f.count as f64),
                threshold: Some(threshold),
                matches: f.usernames.clone(),
                evidence: format!(
                    "{} failed sign-ins from {} in {FAILURE_WINDOW_MINUTES} minutes",
                    f.count, f.ip
                ),
                ..Finding::new("panel-login-failures", Severity::Warning, f.ip.clone())
            })
        })
        .collect();
    out.push(Reading::Clear {
        rule: "panel-login-failures",
        account: None,
    });
    out
}

pub fn lockout_readings(lockouts: &[LockoutSignal]) -> Vec<Reading> {
    lockouts
        .iter()
        .filter_map(|l| {
            let subject = l.username.clone().or_else(|| l.ip.clone())?;
            Some(Reading::Event(Finding {
                value: Some(l.failures as f64),
                evidence: format!(
                    "locked at {} until {} after {} failures",
                    l.created_at, l.locked_until, l.failures
                ),
                ..Finding::new("panel-lockout", Severity::Warning, subject)
            }))
        })
        .collect()
}

pub fn audit_readings(rows: &[AuditSignal]) -> Vec<Reading> {
    rows.iter()
        .filter_map(|r| {
            let (rule, severity) = match r.action.as_str() {
                "auth.2fa_disabled" => ("two-factor-disabled", Severity::Warning),
                "reconcile.failed" | "reconcile.rolled_back" => {
                    ("config-apply-failed", Severity::Critical)
                }
                a if a.starts_with("upgrade.") => ("upgrade-failed", Severity::Critical),
                _ => return None,
            };
            let subject = if rule == "two-factor-disabled" {
                r.target.clone()
            } else {
                String::new()
            };
            Some(Reading::Event(Finding {
                matches: vec![r.action.clone()],
                evidence: evidence(&format!(
                    "{} by {} on {} at {}",
                    r.action, r.actor, r.target, r.at
                )),
                ..Finding::new(rule, severity, subject)
            }))
        })
        .collect()
}

/// Bans that started after `after` (unix seconds), and the newest start read.
pub fn ban_readings(ledger: &Value, after: i64) -> (Vec<Reading>, i64) {
    let mut newest = after;
    let mut out = Vec::new();
    for ban in ledger["bans"].as_array().into_iter().flatten() {
        let (Some(address), Some(since)) = (ban["address"].as_str(), ban["since"].as_i64()) else {
            continue;
        };
        if since <= after {
            continue;
        }
        newest = newest.max(since);
        let failures = ban["failures"].as_u64().unwrap_or(0);
        out.push(Reading::Event(Finding {
            value: Some(failures as f64),
            evidence: format!("{address} banned after {failures} failed SSH sign-ins"),
            ..Finding::new("ssh-ban", Severity::Info, address)
        }));
    }
    (out, newest)
}

/// Failed and partial backup runs that finished after `after`, and the newest finish read.
pub fn backup_readings(ledger: &Value, after: &str) -> (Vec<Reading>, String) {
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for run in ledger["runs"].as_array().into_iter().flatten() {
        let (Some(state), Some(finished)) = (run["state"].as_str(), run["finishedAt"].as_str())
        else {
            continue;
        };
        if finished <= after {
            continue;
        }
        if finished > newest.as_str() {
            newest = finished.to_owned();
        }
        let severity = match state {
            "failed" => Severity::Critical,
            "partial" => Severity::Warning,
            _ => continue,
        };
        let mut matches: Vec<String> = run["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["outcome"] != "created")
            .filter_map(|r| r["username"].as_str().map(str::to_owned))
            .collect();
        matches.truncate(MAX_MATCHES);
        out.push(Reading::Event(Finding {
            matches,
            evidence: format!(
                "{} backup run {} {state} at {finished}",
                run["trigger"].as_str().unwrap_or("manual"),
                run["id"].as_str().unwrap_or("-"),
            ),
            ..Finding::new("backup-failed", severity, "")
        }));
    }
    (out, newest)
}

/// Jobs that failed, and malware scans that found infected files, finished after `after`.
pub fn job_readings(
    jobs: &[DurableJobRecord],
    after: &str,
    accounts: &BTreeMap<String, AlertAccount>,
) -> (Vec<Reading>, String) {
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for job in jobs {
        let finished = job.updated_at.as_str();
        if finished <= after {
            continue;
        }
        if finished > newest.as_str() {
            newest = finished.to_owned();
        }
        if crate::antivirus::is_scan_kind(&job.kind) {
            if crate::antivirus::scan_result(job) != "infected" {
                continue;
            }
            let account = job
                .account_id
                .as_ref()
                .and_then(|id| accounts.get(id))
                .cloned();
            let target = job.detail["target"].as_str().unwrap_or_default();
            out.push(Reading::Event(Finding {
                account,
                matches: vec![target.to_owned()],
                evidence: evidence(&format!(
                    "ClamAV scan {} of {target} found infected files",
                    job.id
                )),
                ..Finding::new("malware-found", Severity::Critical, target)
            }));
        } else if job.status == "failed" {
            out.push(Reading::Event(Finding {
                matches: vec![job.id.clone()],
                evidence: evidence(&format!(
                    "{} failed at {finished}: {}",
                    job.kind,
                    job.error.as_deref().unwrap_or("no error recorded")
                )),
                ..Finding::new("job-failed", Severity::Warning, job.kind.clone())
            }));
        }
    }
    (out, newest)
}

/// Staged panel releases not yet tried; an unread ledger gives no reading.
pub fn update_readings(ledger: Option<&crate::updater::UpdaterLedger>) -> Vec<Reading> {
    let Some(ledger) = ledger else {
        return vec![];
    };
    let waiting: Vec<String> = ledger
        .available
        .iter()
        .filter(|v| !ledger.tried.contains(*v))
        .cloned()
        .collect();
    match waiting.last() {
        Some(newest) => vec![Reading::Firing(Finding {
            matches: waiting.clone(),
            evidence: format!(
                "running {}; staged {}",
                ledger.current.as_deref().unwrap_or("-"),
                waiting.join(", ")
            ),
            ..Finding::new("update-available", Severity::Info, newest.clone())
        })],
        None => vec![Reading::Clear {
            rule: "update-available",
            account: None,
        }],
    }
}

/// Disk used against the plan limit, per account; `None` usage is an unread account.
pub fn disk_reading(
    account: &AlertAccount,
    limit: Option<Limit>,
    used_bytes: Option<u64>,
    threshold: Option<f64>,
) -> Vec<Reading> {
    let (Some(limit), Some(used), Some(threshold)) = (limit, used_bytes, threshold) else {
        return vec![];
    };
    let clear = Reading::Clear {
        rule: "account-disk",
        account: Some(account.id.clone()),
    };
    let Limit::Bounded(mb) = limit else {
        return vec![clear];
    };
    if mb == 0 {
        return vec![clear];
    }
    let used_mib = used.div_ceil(1024 * 1024);
    let percent = (used_mib as f64 * 1000.0 / mb as f64).round() / 10.0;
    if percent < threshold {
        return vec![clear];
    }
    vec![Reading::Firing(Finding {
        account: Some(account.clone()),
        value: Some(percent),
        threshold: Some(threshold),
        evidence: format!("{used_mib} MiB used of {mb} MiB"),
        ..Finding::new("account-disk", Severity::Warning, "")
    })]
}

pub fn bandwidth_reading(acc: &AccountRecord) -> Reading {
    let account = account_of(acc);
    match &acc.extra.bandwidth_limited_month {
        Some(month) => Reading::Firing(Finding {
            account: Some(account),
            matches: vec![month.clone()],
            evidence: format!("over the plan bandwidth for {month}; sites show the limit page"),
            ..Finding::new("account-bandwidth", Severity::Critical, "")
        }),
        None => Reading::Clear {
            rule: "account-bandwidth",
            account: Some(account.id),
        },
    }
}

/// Certificates of each account that expire within the threshold; an unreadable date leaves
/// that account unread.
pub fn certificate_readings(
    snapshot: &StateSnapshot,
    threshold: Option<f64>,
    now: OffsetDateTime,
) -> Vec<Reading> {
    let Some(days) = threshold else {
        return vec![];
    };
    let mut by_account: BTreeMap<&str, (Vec<String>, Option<f64>, bool)> = BTreeMap::new();
    for cert in &snapshot.certificates {
        let Some(id) = cert.account_id.as_deref() else {
            continue;
        };
        let entry = by_account.entry(id).or_default();
        let Ok(not_after) = OffsetDateTime::parse(
            &cert.not_after,
            &time::format_description::well_known::Rfc3339,
        ) else {
            entry.2 = true;
            continue;
        };
        let left = ((not_after - now).as_seconds_f64() / 86_400.0 * 10.0).round() / 10.0;
        if left < days {
            entry
                .0
                .push(cert.names.first().cloned().unwrap_or_default());
            entry.1 = Some(entry.1.map_or(left, |v: f64| v.min(left)));
        }
    }
    let mut out = Vec::new();
    for acc in &snapshot.accounts {
        let account = account_of(acc);
        match by_account.remove(account.id.as_str()) {
            Some((mut names, value, _)) if !names.is_empty() => {
                names.truncate(MAX_MATCHES);
                out.push(Reading::Firing(Finding {
                    account: Some(account),
                    value,
                    threshold: Some(days),
                    evidence: format!("{} certificates expire within {days} days", names.len()),
                    matches: names,
                    ..Finding::new("account-certificate", Severity::Warning, "")
                }));
            }
            Some((_, _, true)) => {}
            _ => out.push(Reading::Clear {
                rule: "account-certificate",
                account: Some(account.id),
            }),
        }
    }
    out
}

/// The accounts by id, as alerts name them.
pub fn accounts_by_id(snapshot: &StateSnapshot) -> BTreeMap<String, AlertAccount> {
    snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.clone(), account_of(a)))
        .collect()
}

pub fn account_ids(snapshot: &StateSnapshot) -> BTreeSet<String> {
    snapshot
        .accounts
        .iter()
        .map(|a| a.account.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xpanel_state::monitoring_alerts::default_rules;

    fn account() -> AlertAccount {
        AlertAccount {
            id: "acc-1".into(),
            username: "alice".into(),
            reseller_id: Some("res-1".into()),
        }
    }

    fn firing(r: &[Reading]) -> Vec<&Finding> {
        r.iter()
            .filter_map(|r| match r {
                Reading::Firing(f) | Reading::Event(f) => Some(f),
                Reading::Clear { .. } => None,
            })
            .collect()
    }

    #[test]
    fn health_checks_fire_on_their_threshold_and_unread_checks_give_nothing() {
        let rules = default_rules();
        let book = RuleBook {
            rules: &rules,
            ssh_login: false,
        };
        let check = |id: &str, state, value| HealthCheck {
            id: id.into(),
            state,
            reason: String::new(),
            facts: json!({}),
            evidence: format!("{id} evidence"),
            items: None,
            omitted: None,
            value,
        };
        let report = HealthReport {
            observed_at: String::new(),
            host: "x",
            thresholds: json!({}),
            counts: json!({}),
            checks: vec![
                check("load", HealthState::Problem, Some(3.5)),
                check("memory", HealthState::Ok, Some(60.0)),
                check("swap", HealthState::Unavailable, None),
                check("services", HealthState::Warning, None),
            ],
        };
        let readings = health_readings(&report, &book);
        let fired = firing(&readings);
        assert_eq!(fired.len(), 2);
        assert_eq!(
            (fired[0].rule, fired[0].severity),
            ("load", Severity::Critical)
        );
        assert_eq!(fired[0].value, Some(3.5));
        assert_eq!(fired[1].rule, "services");
        assert!(readings.contains(&Reading::Clear {
            rule: "memory",
            account: None
        }));
        assert!(
            !readings
                .iter()
                .any(|r| matches!(r, Reading::Clear { rule: "swap", .. }))
        );
    }

    #[test]
    fn security_sources_name_their_subjects() {
        let failures = [
            FailureSignal {
                ip: "203.0.113.5".into(),
                count: 40,
                usernames: vec!["root".into()],
            },
            FailureSignal {
                ip: "203.0.113.6".into(),
                count: 3,
                usernames: vec![],
            },
        ];
        let r = failure_readings(&failures, Some(20.0));
        assert_eq!(firing(&r).len(), 1);
        assert_eq!(firing(&r)[0].subject, "203.0.113.5");
        assert!(matches!(r.last(), Some(Reading::Clear { .. })));
        let audit = [
            AuditSignal {
                id: 1,
                at: "t".into(),
                actor: "alice".into(),
                action: "auth.2fa_disabled".into(),
                target: "alice".into(),
            },
            AuditSignal {
                id: 2,
                at: "t".into(),
                actor: "system".into(),
                action: "upgrade.handoff_failed".into(),
                target: "0.2.0".into(),
            },
        ];
        let r = audit_readings(&audit);
        let f = firing(&r);
        assert_eq!(
            (f[0].rule, f[0].subject.as_str()),
            ("two-factor-disabled", "alice")
        );
        assert_eq!(
            (f[1].rule, f[1].severity),
            ("upgrade-failed", Severity::Critical)
        );
        let ledger = json!({ "bans": [
            { "address": "198.51.100.1", "since": 100, "until": 200, "failures": 9 },
            { "address": "198.51.100.2", "since": 50, "until": 200, "failures": 9 },
        ] });
        let (r, newest) = ban_readings(&ledger, 60);
        assert_eq!(firing(&r)[0].subject, "198.51.100.1");
        assert_eq!(newest, 100);
    }

    #[test]
    fn backups_jobs_and_updates_read_after_their_cursors() {
        let ledger = json!({ "runs": [
            { "id": "r2", "trigger": "scheduled", "state": "partial", "finishedAt": "2026-12-21T02:00:00.000Z",
              "accounts": [ { "username": "a", "outcome": "created" }, { "username": "b", "outcome": "failed" } ] },
            { "id": "r1", "state": "failed", "finishedAt": "2026-12-20T02:00:00.000Z", "accounts": [] },
        ] });
        let (r, newest) = backup_readings(&ledger, "2026-12-20T02:00:00.000Z");
        let f = firing(&r);
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].severity, f[0].matches.clone()),
            (Severity::Warning, vec!["b".to_owned()])
        );
        assert_eq!(newest, "2026-12-21T02:00:00.000Z");
        let mut updater = crate::updater::UpdaterLedger {
            available: vec!["0.2.0".into()],
            ..Default::default()
        };
        assert_eq!(firing(&update_readings(Some(&updater)))[0].subject, "0.2.0");
        updater.tried.insert("0.2.0".into());
        assert!(matches!(
            update_readings(Some(&updater))[..],
            [Reading::Clear { .. }]
        ));
        assert!(update_readings(None).is_empty());
    }

    #[test]
    fn account_disk_compares_usage_with_the_plan() {
        let a = account();
        let mib = 1024 * 1024;
        let fired = disk_reading(&a, Some(Limit::Bounded(1000)), Some(950 * mib), Some(90.0));
        let f = firing(&fired);
        assert_eq!(f[0].value, Some(95.0));
        assert_eq!(f[0].account.as_ref(), Some(&a));
        let clear = disk_reading(&a, Some(Limit::Bounded(1000)), Some(100 * mib), Some(90.0));
        assert!(matches!(clear[..], [Reading::Clear { .. }]));
        assert!(matches!(
            disk_reading(&a, Some(Limit::Unlimited), Some(mib), Some(90.0))[..],
            [Reading::Clear { .. }]
        ));
        assert!(disk_reading(&a, None, Some(mib), Some(90.0)).is_empty());
        assert!(disk_reading(&a, Some(Limit::Bounded(10)), None, Some(90.0)).is_empty());
    }
}
