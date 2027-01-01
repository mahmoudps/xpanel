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
use crate::account_runtime::UnitState;
use crate::front_certificates::Shown;
use crate::ports::{AccountRecord, DurableJobRecord, StateSnapshot};
use crate::server_health::{HealthCheck, HealthState};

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

/// The health rules applied to the checks of one report: a problem check is critical, a warning one warning.
pub fn health_readings(checks: &[HealthCheck], book: &RuleBook<'_>) -> Vec<Reading> {
    let mut out = Vec::new();
    for id in xpanel_state::monitoring_alerts::HEALTH_RULE_IDS {
        let Some(check) = checks.iter().find(|c| c.id == id) else {
            continue;
        };
        let threshold = book.threshold(id);
        match probe(check, threshold) {
            (Some(true), value, mut matches) => {
                // One service can have two reasons, each on its own line of the health page.
                let mut named = BTreeSet::new();
                matches.retain(|name| named.insert(name.clone()));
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

/// Bans that started after `after` and up to `now` (unix seconds), and the newest start read.
pub fn ban_readings(ledger: &Value, after: i64, now: i64) -> (Vec<Reading>, i64) {
    let mut newest = after;
    let mut out = Vec::new();
    for ban in ledger["bans"].as_array().into_iter().flatten() {
        let (Some(address), Some(since)) = (ban["address"].as_str(), ban["since"].as_i64()) else {
            continue;
        };
        if since <= after || since > now {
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

/// Failed, partial and cut backup runs that finished after `after` and up to `now`, and the newest
/// finish read.
pub fn backup_readings(ledger: &Value, after: &str, now: &str) -> (Vec<Reading>, String) {
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for run in ledger["runs"].as_array().into_iter().flatten() {
        let (Some(state), Some(finished)) = (run["state"].as_str(), run["finishedAt"].as_str())
        else {
            continue;
        };
        if finished <= after || finished > now {
            continue;
        }
        if finished > newest.as_str() {
            newest = finished.to_owned();
        }
        let severity = match state {
            "failed" | "interrupted" => Severity::Critical,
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

/// What the archives on this server say: accounts whose newest good one is older than `since`,
/// and archives dated after the clock. `accounts` holds the username, when the account was made and
/// when its newest good archive was; `ahead` names those.
pub fn archive_readings(
    accounts: &[(String, OffsetDateTime, Option<OffsetDateTime>)],
    since: OffsetDateTime,
    mut ahead: Vec<String>,
) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut overdue: Vec<String> = accounts
        .iter()
        .filter(|(_, made, newest)| newest.unwrap_or(*made) < since)
        .map(|(username, ..)| username.clone())
        .collect();
    if !overdue.is_empty() {
        let evidence = format!(
            "{} of {} accounts have no good backup since {}",
            overdue.len(),
            accounts.len(),
            crate::server_health::iso_millis(since)
        );
        overdue.truncate(MAX_MATCHES);
        out.push(Reading::Event(Finding {
            matches: overdue,
            evidence,
            ..Finding::new("backup-failed", Severity::Critical, "overdue")
        }));
    }
    if !ahead.is_empty() {
        let evidence = format!(
            "{} backup archives are dated later than the server's clock; it ran ahead, or it is behind now",
            ahead.len()
        );
        ahead.truncate(MAX_MATCHES);
        out.push(Reading::Event(Finding {
            matches: ahead,
            evidence,
            ..Finding::new("backup-failed", Severity::Warning, "clock")
        }));
    }
    out
}

/// Jobs that failed, and malware scans that found infected files, finished after `after` and up to
/// `now`.
pub fn job_readings(
    jobs: &[DurableJobRecord],
    after: &str,
    now: &str,
    accounts: &BTreeMap<String, AlertAccount>,
) -> (Vec<Reading>, String) {
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for job in jobs {
        let finished = job.updated_at.as_str();
        if finished <= after || finished > now {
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
                    "{} ({}) failed at {finished}: {}",
                    job.kind,
                    job.summary.as_deref().unwrap_or("no summary"),
                    job.error.as_deref().unwrap_or("no error recorded")
                )),
                ..Finding::new("job-failed", Severity::Warning, job.kind.clone())
            }));
        }
    }
    (out, newest)
}

/// Websites in which the site cleaner found something new after `after` and up to `now`.
pub(crate) fn cleaner_readings(
    notices: &[crate::site_cleaner::Notice],
    after: &str,
    now: &str,
    accounts: &BTreeMap<String, AlertAccount>,
) -> (Vec<Reading>, String) {
    let due = |n: &&crate::site_cleaner::Notice| n.at.as_str() > after && n.at.as_str() <= now;
    let mut newest = after.to_owned();
    let mut out = Vec::new();
    for notice in notices.iter().filter(due) {
        newest = newest.max(notice.at.clone());
        let account = accounts.get(&notice.account).cloned();
        let name = account
            .as_ref()
            .map_or("", |a| a.username.as_str())
            .to_owned();
        out.push(Reading::Event(Finding {
            account,
            matches: notice.files.iter().take(MAX_MATCHES).cloned().collect(),
            evidence: evidence(&format!(
                "the site cleaner found {} harmful files in the websites of {name}",
                notice.files.len()
            )),
            ..Finding::new("malware-found", Severity::Critical, name)
        }));
    }
    (out, newest)
}

/// Staged panel releases not yet tried; an unread ledger gives no reading.
pub fn update_readings(ledger: Option<&crate::updater::UpdaterLedger>) -> Vec<Reading> {
    let Some(ledger) = ledger else {
        return vec![];
    };
    let running = ledger.current.as_deref().unwrap_or("-");
    // A fix that was tried and went back still leaves the server without it.
    let listed = ledger.published.iter();
    let fixes: Vec<String> = listed
        .filter(|v| ledger.security.contains(*v))
        .cloned()
        .collect();
    // One alert for one update: the security one says it all.
    let mut waiting: Vec<String> = Vec::new();
    if fixes.is_empty() {
        let untried = |v: &&String| !ledger.tried.contains(*v);
        waiting.extend(ledger.published.iter().filter(untried).cloned());
        let staged = ledger.available.iter().filter(untried);
        waiting.extend(staged.filter(|v| !ledger.published.contains(v)).cloned());
        waiting.sort_by_key(|v| std::cmp::Reverse(xpanel_state::update_policy::version(v)));
    }
    // Both rules always clear: what fires below stays open, and an alert about a release that has
    // been installed or passed by closes.
    let mut out: Vec<Reading> = ["security-update", "update-available"]
        .map(|rule| Reading::Clear {
            rule,
            account: None,
        })
        .into();
    // One alert for each fix: it closes when that fix runs here, not when a newer one is out.
    out.extend(fixes.into_iter().map(|fix| {
        Reading::Firing(Finding {
            evidence: format!("running {running}; security fixes in {fix}"),
            matches: vec![fix.clone()],
            ..Finding::new("security-update", Severity::Warning, fix)
        })
    }));
    if let Some(newest) = waiting.first() {
        out.push(Reading::Firing(Finding {
            evidence: format!("running {running}; newer releases {}", waiting.join(", ")),
            matches: waiting.clone(),
            ..Finding::new("update-available", Severity::Info, newest.clone())
        }));
    }
    out
}

/// What the repair center found that customers feel now, as area and thing.
pub(crate) fn repair_readings(needs: &[(&'static str, String)]) -> Vec<Reading> {
    let Some((area, _)) = needs.first() else {
        return vec![Reading::Clear {
            rule: "repair-needed",
            account: None,
        }];
    };
    let named = needs.iter().map(|(area, what)| format!("{area}: {what}"));
    vec![Reading::Firing(Finding {
        matches: named.take(MAX_MATCHES).collect(),
        evidence: evidence(&format!("the repair center found {} things", needs.len())),
        ..Finding::new("repair-needed", Severity::Warning, *area)
    })]
}

/// The addresses mail leaves from that a block list holds; nothing before the first look.
pub(crate) fn listed_readings(listed: Option<Vec<String>>) -> Vec<Reading> {
    let Some(mut listed) = listed else {
        return vec![];
    };
    if listed.is_empty() {
        return vec![Reading::Clear {
            rule: "address-listed",
            account: None,
        }];
    }
    let names = evidence(&format!("on a block list: {}", listed.join(", ")));
    listed.truncate(MAX_MATCHES);
    vec![Reading::Firing(Finding {
        matches: listed,
        evidence: names,
        ..Finding::new("address-listed", Severity::Warning, "")
    })]
}

/// Domains whose enforced mail policy did not hold at the last look.
pub(crate) fn mail_policy_reading(mut broken: Vec<String>) -> Reading {
    let rule = "mail-tls-policy";
    if broken.is_empty() {
        return Reading::Clear {
            rule,
            account: None,
        };
    }
    let names = evidence(&format!(
        "other mail servers may hold back mail for: {}",
        broken.join(", ")
    ));
    broken.truncate(MAX_MATCHES);
    Reading::Firing(Finding {
        matches: broken,
        evidence: names,
        ..Finding::new(rule, Severity::Warning, "")
    })
}

/// Domains whose registration ends within `threshold` days, per account. One that ended long ago
/// is somebody's decision and no news.
pub(crate) fn domain_readings(
    snapshot: &StateSnapshot,
    ends: &BTreeMap<String, OffsetDateTime>,
    threshold: Option<f64>,
    now: OffsetDateTime,
) -> Vec<Reading> {
    let Some(days) = threshold else {
        return vec![];
    };
    let mut near: BTreeMap<&str, Vec<(f64, &str)>> = BTreeMap::new();
    for domain in &snapshot.domains {
        let Some(end) = ends.get(&domain.name) else {
            continue;
        };
        let left = ((*end - now).as_seconds_f64() / 86_400.0 * 10.0).round() / 10.0;
        if (-30.0..days).contains(&left) {
            let of = near.entry(domain.account_id.as_str()).or_default();
            of.push((left, &domain.name));
        }
    }
    let mut out = Vec::new();
    for acc in &snapshot.accounts {
        let account = account_of(acc);
        let Some(mut names) = near.remove(account.id.as_str()) else {
            out.push(Reading::Clear {
                rule: "account-domain",
                account: Some(account.id),
            });
            continue;
        };
        names.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.push(Reading::Firing(Finding {
            account: Some(account),
            value: names.first().map(|n| n.0),
            threshold: Some(days),
            evidence: format!(
                "the registration of {} domains ends within {days} days",
                names.len()
            ),
            matches: names
                .iter()
                .take(MAX_MATCHES)
                .map(|n| n.1.to_owned())
                .collect(),
            ..Finding::new("account-domain", Severity::Warning, "")
        }));
    }
    out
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

/// Mail that waits to go out. Held messages wait for a person, so they do not count; an unread
/// queue gives no reading.
pub fn mail_queue_reading(queue: &Value, threshold: Option<f64>) -> Option<Reading> {
    let threshold = threshold?;
    if queue["state"] != "read" {
        return None;
    }
    let waiting: u64 = queue["counts"]
        .as_object()?
        .iter()
        .filter(|(name, _)| *name != "hold")
        .filter_map(|(_, count)| count.as_u64())
        .sum();
    Some(if waiting as f64 >= threshold {
        Reading::Firing(Finding {
            value: Some(waiting as f64),
            threshold: Some(threshold),
            evidence: format!("{waiting} messages wait in the mail queue"),
            ..Finding::new("mail-queue", Severity::Warning, "")
        })
    } else {
        Reading::Clear {
            rule: "mail-queue",
            account: None,
        }
    })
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

/// Starts between two passes after which an application that stops again and again counts as
/// stopped.
/// shortcut: Evaluate now cuts a pass short, so an application that starts slowly can look well for
/// that one pass; count per minute when that closes an alert too early.
const APP_RESTARTS: u64 = 3;

/// Makes the count of each unit the one since the pass before, `seen`, and gives the new counts.
/// systemd counts from the last start by hand, which can lie months back; a unit that was not
/// seen before has no count yet.
pub fn restarts_since(
    states: &mut BTreeMap<String, UnitState>,
    seen: &BTreeMap<String, u64>,
) -> BTreeMap<String, u64> {
    let mut now = BTreeMap::new();
    for (unit, state) in states {
        let Some(total) = state.restarts else {
            continue;
        };
        now.insert(unit.clone(), total);
        // A start by hand begins at 0 again.
        state.restarts = seen
            .get(unit)
            .map(|before| total.checked_sub(*before).unwrap_or(total));
    }
    now
}

/// One alert for each application and container of the account that is switched on and does not
/// run; `units` pairs what the panel calls each with its state. A state that could not be read
/// leaves the account's open alerts as they are.
pub fn app_readings(
    account: &AlertAccount,
    units: &[(String, Option<&UnitState>)],
    now: OffsetDateTime,
) -> Vec<Reading> {
    let mut out: Vec<Reading> = units
        .iter()
        .filter_map(|(name, unit)| {
            let unit = unit.filter(|u| u.load == "loaded")?;
            let restarts = unit.restarts.unwrap_or(0);
            let young = unit.since.is_none_or(|s| now.unix_timestamp() - s < 60);
            let evidence = match unit.active.as_str() {
                "failed" => "it stopped with an error and is not started again".to_owned(),
                // A container that did its work ends by itself.
                "inactive" if name.starts_with("app:") => "it ended by itself".to_owned(),
                "activating" | "active" if restarts >= APP_RESTARTS && young => {
                    format!("it stops soon after each start; started again {restarts} times since the last check")
                }
                _ => return None,
            };
            Some(Reading::Firing(Finding {
                account: Some(account.clone()),
                evidence,
                ..Finding::new("account-app", Severity::Warning, name.clone())
            }))
        })
        .collect();
    if units.iter().all(|(_, unit)| unit.is_some()) {
        out.push(Reading::Clear {
            rule: "account-app",
            account: Some(account.id.clone()),
        });
    }
    out
}

/// Certificates of each account that expire within the threshold, with those the server in `front`
/// shows for its sites (`None` while they are not read); an unreadable date leaves that account
/// unread.
pub fn certificate_readings(
    snapshot: &StateSnapshot,
    front: Option<&[Shown]>,
    threshold: Option<f64>,
    now: OffsetDateTime,
) -> Vec<Reading> {
    let Some(days) = threshold else {
        return vec![];
    };
    let own = snapshot.certificates.iter().filter_map(|cert| {
        let id = cert.account_id.as_deref()?;
        let name = cert.names.first().cloned().unwrap_or_default();
        Some((id, name, &cert.not_after))
    });
    let in_front = front.unwrap_or_default().iter().map(|shown| {
        // The renewed one is here already: it is that server that needs it.
        let name = format!("{} (on the server in front)", shown.name);
        (shown.account_id.as_str(), name, &shown.not_after)
    });
    let mut by_account: BTreeMap<&str, (Vec<String>, Option<f64>, bool)> = BTreeMap::new();
    for (id, name, not_after) in own.chain(in_front) {
        let entry = by_account.entry(id).or_default();
        let Ok(not_after) =
            OffsetDateTime::parse(not_after, &time::format_description::well_known::Rfc3339)
        else {
            entry.2 = true;
            continue;
        };
        let left = ((not_after - now).as_seconds_f64() / 86_400.0 * 10.0).round() / 10.0;
        if left < days {
            entry.0.push(name);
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
            _ if front.is_none() => {}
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
    use crate::server_health::{HealthItem, HealthReport};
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
    fn a_listed_address_fires_and_an_unasked_list_says_nothing() {
        assert!(listed_readings(None).is_empty());
        assert!(matches!(
            listed_readings(Some(vec![]))[..],
            [Reading::Clear { account: None, .. }]
        ));
        assert!(matches!(mail_policy_reading(vec![]), Reading::Clear { .. }));
        let broken = mail_policy_reading(vec!["a.test".into()]);
        assert!(matches!(broken, Reading::Firing(f) if f.evidence.contains("a.test")));
        let out = listed_readings(Some(vec!["192.0.2.25".into()]));
        assert_eq!(firing(&out)[0].matches, ["192.0.2.25"]);
    }

    #[test]
    fn a_domain_near_its_end_fires_for_its_own_account_only() {
        let account = |id: &str| {
            json!({ "id": id, "username": id, "uid": 1001, "gid": 1001, "home": "/home/x",
                "primaryDomain": "x.test", "planId": "p1", "ownerId": null, "status": "active",
                "suspendReason": null, "contactEmail": "x@x.test", "ipv4": "192.0.2.1",
                "shell": "none", "createdAt": "2026-01-01T00:00:00Z" })
        };
        let domain = |account: &str, name: &str| {
            json!({ "id": name, "accountId": account, "name": name, "kind": "addon",
                "docRoot": "/home/x/public_html", "siteType": "php" })
        };
        let snapshot: StateSnapshot = serde_json::from_value(json!({
            "accounts": [account("a1"), account("a2")],
            "domains": [
                domain("a1", "later.test"), domain("a1", "soon.test"), domain("a1", "given-up.test"),
                domain("a2", "far.test"), domain("a2", "unknown.test"),
            ],
        }))
        .unwrap();
        let now = time::macros::datetime!(2026-10-01 0:00 UTC);
        let ends = [
            ("later.test", 20),
            ("soon.test", 5),
            ("given-up.test", -90),
            ("far.test", 200),
        ]
        .map(|(name, days)| (name.to_owned(), now + time::Duration::days(days)))
        .into();
        let out = domain_readings(&snapshot, &ends, Some(30.0), now);
        let [Reading::Firing(near), Reading::Clear { account, .. }] = &out[..] else {
            panic!("one account is warned and one is clear");
        };
        assert_eq!(near.matches, ["soon.test", "later.test"]);
        assert_eq!(near.value, Some(5.0));
        assert_eq!(account.as_deref(), Some("a2"));
        assert!(domain_readings(&snapshot, &ends, None, now).is_empty());
    }

    #[test]
    fn the_starts_of_an_application_count_from_the_pass_before() {
        let mut states: BTreeMap<String, UnitState> = [("old", 40), ("new", 9), ("reset", 2)]
            .map(|(unit, n)| {
                let state = UnitState {
                    restarts: Some(n),
                    ..UnitState::default()
                };
                (unit.to_owned(), state)
            })
            .into();
        let seen = [("old".to_owned(), 39), ("reset".to_owned(), 7)].into();
        let now = restarts_since(&mut states, &seen);
        assert_eq!(states["old"].restarts, Some(1));
        assert_eq!(states["new"].restarts, None);
        assert_eq!(states["reset"].restarts, Some(2));
        assert_eq!(now["old"], 40);
    }

    #[test]
    fn an_application_that_is_on_and_does_not_run_fires_under_its_own_name() {
        let now = OffsetDateTime::from_unix_timestamp(1_765_000_000).unwrap();
        let unit = |active: &str, restarts: u64, ago: Option<i64>| UnitState {
            load: "loaded".into(),
            active: active.into(),
            memory_bytes: None,
            restarts: Some(restarts),
            since: ago.map(|s| now.unix_timestamp() - s),
        };
        let states = [
            ("app:broken", unit("failed", 5, Some(900))),
            ("app:ended", unit("inactive", 0, Some(900))),
            ("app:loops", unit("activating", 40, Some(3))),
            ("app:steady", unit("active", 7, Some(86_400))),
            ("app:first", unit("activating", 0, None)),
            ("container:done", unit("inactive", 0, Some(60))),
            ("container:broken", unit("failed", 4, None)),
        ];
        let mut units: Vec<(String, Option<&UnitState>)> = states
            .iter()
            .map(|(name, u)| ((*name).to_owned(), Some(u)))
            .collect();
        let readings = app_readings(&account(), &units, now);
        let named: Vec<&str> = firing(&readings)
            .iter()
            .map(|f| f.subject.as_str())
            .collect();
        assert_eq!(
            named,
            ["app:broken", "app:ended", "app:loops", "container:broken"]
        );
        let clear = Reading::Clear {
            rule: "account-app",
            account: Some("acc-1".into()),
        };
        assert!(readings.contains(&clear));
        units.push(("app:unread".to_owned(), None));
        assert!(!app_readings(&account(), &units, now).contains(&clear));
        assert_eq!(app_readings(&account(), &[], now), [clear]);
    }

    #[test]
    fn a_growing_mail_queue_fires_without_the_held_messages() {
        let line = |queue: &str, id: &str| {
            json!({ "queue_name": queue, "queue_id": id, "arrival_time": 1_765_000_000,
                "message_size": 900, "forced_expire": false, "sender": "shop@example.test",
                "recipients": [{ "address": "a@example.net", "delay_reason": "timed out" }] })
            .to_string()
        };
        let queue =
            |rows: &[String]| crate::mail_queue::tests::parse_queue(&rows.join("\n"), 1 << 20);
        let full = queue(&[
            line("active", "A1A1A1"),
            line("deferred", "B2B2B2"),
            line("deferred", "C3C3C3"),
            line("hold", "D4D4D4"),
        ])
        .expect("a queue");
        let grown = mail_queue_reading(&full, Some(3.0));
        assert_eq!(firing(grown.as_slice())[0].value, Some(3.0));
        assert!(matches!(
            mail_queue_reading(&full, Some(4.0)),
            Some(Reading::Clear { .. })
        ));
        let unread = json!({ "state": "unavailable", "counts": { "active": 0 } });
        assert!(mail_queue_reading(&unread, Some(1.0)).is_none());
        assert!(mail_queue_reading(&full, None).is_none());
    }

    #[test]
    fn the_certificate_a_server_in_front_shows_counts_as_the_accounts_own() {
        let snapshot: StateSnapshot = serde_json::from_value(json!({
            "accounts": [{
                "id": "a1", "username": "alice", "uid": 1001, "gid": 1001, "home": "/home/alice",
                "primaryDomain": "alice.test", "planId": "p1", "ownerId": null,
                "status": "active", "suspendReason": null, "contactEmail": "a@alice.test",
                "ipv4": "192.0.2.1", "shell": "none", "createdAt": "2026-01-01T00:00:00Z"
            }],
            "certificates": [{
                "id": "c1", "accountId": "a1", "names": ["alice.test"], "notAfter": "2026-12-31T00:00:00Z"
            }],
        }))
        .unwrap();
        let now = time::macros::datetime!(2026-10-01 0:00 UTC);
        let shown = Shown {
            account_id: "a1".into(),
            name: "alice.test".into(),
            not_after: "2026-10-11T00:00:00Z".into(),
        };
        let read =
            |front: Option<&[Shown]>| certificate_readings(&snapshot, front, Some(14.0), now);
        let fired = read(Some(std::slice::from_ref(&shown)));
        assert_eq!(
            firing(&fired)[0].matches,
            ["alice.test (on the server in front)"]
        );
        assert_eq!(firing(&fired)[0].value, Some(10.0));
        assert!(matches!(read(Some(&[]))[..], [Reading::Clear { .. }]));
        // Not read yet: an alert that is open stays open.
        assert!(read(None).is_empty());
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
        let mut services = check("services", HealthState::Warning, None);
        services.items = Some(
            ["MariaDB", "nginx", "MariaDB"]
                .map(|name| HealthItem {
                    name: name.into(),
                    state: HealthState::Problem,
                    reason: String::new(),
                    facts: json!({}),
                    evidence: String::new(),
                    value: None,
                })
                .to_vec(),
        );
        let report = HealthReport {
            observed_at: String::new(),
            host: "x",
            thresholds: json!({}),
            counts: json!({}),
            checks: vec![
                check("load", HealthState::Problem, Some(3.5)),
                check("memory", HealthState::Ok, Some(60.0)),
                check("swap", HealthState::Unavailable, None),
                services,
            ],
        };
        let readings = health_readings(&report.checks, &book);
        let fired = firing(&readings);
        assert_eq!(fired.len(), 2);
        assert_eq!(
            (fired[0].rule, fired[0].severity),
            ("load", Severity::Critical)
        );
        assert_eq!(fired[0].value, Some(3.5));
        assert_eq!(fired[1].rule, "services");
        assert_eq!(fired[1].matches, ["MariaDB", "nginx"]);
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
        let (r, newest) = ban_readings(&ledger, 60, 100);
        assert_eq!(firing(&r)[0].subject, "198.51.100.1");
        assert_eq!(newest, 100);
        assert_eq!(ban_readings(&ledger, 60, 99).1, 60);
    }

    #[test]
    fn backups_jobs_and_updates_read_after_their_cursors() {
        let ledger = json!({ "runs": [
            { "id": "r2", "trigger": "scheduled", "state": "partial", "finishedAt": "2026-12-21T02:00:00.000Z",
              "accounts": [ { "username": "a", "outcome": "created" }, { "username": "b", "outcome": "failed" } ] },
            { "id": "r1", "state": "failed", "finishedAt": "2026-12-20T02:00:00.000Z", "accounts": [] },
        ] });
        let (after, now) = ("2026-12-20T02:00:00.000Z", "2026-12-21T02:00:00.000Z");
        // A run dated after the clock is read when that time comes, and moves no cursor.
        let ahead = backup_readings(&ledger, after, "2026-12-21T01:59:59.999Z");
        assert_eq!((ahead.0.len(), ahead.1.as_str()), (0, after));
        let (r, newest) = backup_readings(&ledger, after, now);
        let f = firing(&r);
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].severity, f[0].matches.clone()),
            (Severity::Warning, vec!["b".to_owned()])
        );
        assert_eq!(newest, "2026-12-21T02:00:00.000Z");
        let found = |updater: &crate::updater::UpdaterLedger| {
            let readings = update_readings(Some(updater));
            let clears = readings
                .iter()
                .filter(|r| matches!(r, Reading::Clear { .. }));
            assert_eq!(clears.count(), 2, "what no longer waits closes");
            firing(&readings)
                .into_iter()
                .map(|f| (f.rule, f.subject.clone(), f.matches.join(" ")))
                .collect::<Vec<_>>()
        };
        let mut updater = crate::updater::UpdaterLedger {
            available: vec!["0.10.0".into(), "0.2.0".into()],
            published: vec!["0.10.0".into(), "0.9.0".into()],
            ..Default::default()
        };
        let row = |rule, newest: &str, all: &str| vec![(rule, newest.to_owned(), all.to_owned())];
        assert_eq!(
            found(&updater),
            row("update-available", "0.10.0", "0.10.0 0.9.0 0.2.0")
        );
        // A security fix is one alert of its own, and stays while a rollback left it out.
        updater.security = ["0.9.0".to_owned()].into();
        assert_eq!(found(&updater), row("security-update", "0.9.0", "0.9.0"));
        updater.tried = ["0.10.0", "0.9.0", "0.2.0"].map(String::from).into();
        assert_eq!(found(&updater), row("security-update", "0.9.0", "0.9.0"));
        // A newer fix has an alert of its own beside it.
        updater.security.insert("0.10.0".to_owned());
        let both = ["0.10.0", "0.9.0"].map(|v| row("security-update", v, v));
        assert_eq!(found(&updater), both.concat());
        updater.security.clear();
        assert_eq!(found(&updater), []);
        assert!(update_readings(None).is_empty());
    }

    #[test]
    fn a_cut_run_a_missing_backup_and_a_clock_that_ran_ahead_are_told() {
        let ledger = json!({ "runs": [
            { "id": "r1", "trigger": "scheduled", "state": "interrupted", "finishedAt": "2026-12-21T02:00:00.000Z",
              "accounts": [ { "username": "a", "outcome": "created" }, { "username": "b", "outcome": "interrupted" } ] },
        ] });
        let (r, _) = backup_readings(&ledger, "", "2026-12-21T02:00:00.000Z");
        assert_eq!(
            (firing(&r)[0].severity, firing(&r)[0].matches.clone()),
            (Severity::Critical, vec!["b".to_owned()])
        );

        let day = |d: u8| {
            time::macros::datetime!(2026-12-01 0:00 UTC)
                .replace_day(d)
                .unwrap()
        };
        let accounts = [
            ("backed-up".to_owned(), day(1), Some(day(14))),
            ("stale".to_owned(), day(1), Some(day(3))),
            ("never".to_owned(), day(2), None),
            ("new".to_owned(), day(15), None),
        ];
        let r = archive_readings(&accounts, day(13), vec![]);
        let f = firing(&r);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].rule, f[0].matches.len()), ("backup-failed", 2));
        assert!(
            f[0].evidence
                .starts_with("2 of 4 accounts have no good backup since 2026-12-13")
        );
        assert!(archive_readings(&accounts[..1], day(13), vec![]).is_empty());

        let r = archive_readings(
            &accounts[..1],
            day(13),
            vec!["the last scheduled run".into()],
        );
        assert_eq!(firing(&r)[0].subject, "clock");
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

    #[test]
    fn the_repair_center_tells_until_nothing_is_left() {
        let needs = [
            ("databases", "shop.orders".to_owned()),
            ("sites", "a.example".to_owned()),
        ];
        let read = repair_readings(&needs);
        let [Reading::Firing(found)] = &read[..] else {
            panic!("one finding");
        };
        assert_eq!(
            found.matches,
            ["databases: shop.orders", "sites: a.example"]
        );
        assert!(matches!(
            repair_readings(&[])[..],
            [Reading::Clear {
                rule: "repair-needed",
                ..
            }]
        ));
    }

    #[test]
    fn a_new_finding_of_the_site_cleaner_is_told_once() {
        let notice = |at: &str| crate::site_cleaner::Notice {
            account: "gone".to_owned(),
            at: at.to_owned(),
            files: vec!["www/a.php".to_owned()],
        };
        let all = [
            notice("2026-12-30T02:10:00.000Z"),
            notice("2026-12-30T09:00:00.000Z"),
        ];
        let read = |after: &str| {
            cleaner_readings(&all, after, "2026-12-30T03:00:00.000Z", &BTreeMap::new())
        };
        let (found, newest) = read("2026-12-30T02:00:00.000Z");
        assert_eq!(
            (found.len(), newest.as_str()),
            (1, "2026-12-30T02:10:00.000Z")
        );
        assert!(read(&newest).0.is_empty());
    }
}
