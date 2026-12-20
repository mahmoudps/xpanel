//! Passive analysis of local evidence. Only numeric aggregates leave this module.
mod logs;

use super::dispatch;
use crate::{
    routes::ApiError,
    session::{now_ms, parse_iso_ms},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::Semaphore;
use xpanel_assistant::review::JournalSnapshot;
use xpanel_core::ErrorCode;
use xpanel_db::{Db, errors::SqliteResultExt, repos::metrics::HostMetricsObservation};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const FRESH: i64 = 5 * MINUTE;
static READERS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy)]
enum Analysis {
    Logs,
    Capacity,
    Changes,
    Security,
    Accounts,
    Performance,
}

fn analysis(action: &str) -> Option<Analysis> {
    Some(match action {
        "analyze-logs" => Analysis::Logs,
        "forecast-capacity" => Analysis::Capacity,
        "audit-changes" => Analysis::Changes,
        "review-security" => Analysis::Security,
        "review-accounts" => Analysis::Accounts,
        "assess-performance" => Analysis::Performance,
        _ => return None,
    })
}

pub(super) fn valid(action: &str) -> bool {
    analysis(action).is_some()
}

fn error(reason: &'static str) -> ApiError {
    let code = match reason {
        "evidence_unavailable" => ErrorCode::ServiceUnavailable,
        "unknown_action" => ErrorCode::Forbidden,
        _ => ErrorCode::PreconditionFailed,
    };
    let mut err = ApiError::unchanged(code, "operation unavailable");
    err.detail.insert("reason".into(), json!(reason));
    err
}

pub(super) async fn run(
    state: &crate::AppState,
    actor: &dispatch::Actor<'_>,
    action: &str,
) -> Result<Value, ApiError> {
    let action = analysis(action).ok_or_else(|| error("unknown_action"))?;
    // A timed-out SQLite reader keeps its permit until it really exits.
    let permit = READERS
        .try_acquire()
        .map_err(|_| error("evidence_unavailable"))?;
    let snapshot = if matches!(action, Analysis::Logs) {
        let start = now_ms();
        tokio::time::timeout(
            Duration::from_secs(5),
            dispatch::host(state, actor, "/host/ops/logs", None),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|value| logs::snapshot(value, start, now_ms()))
    } else {
        None
    };
    let db = state
        .require_db()
        .map_err(|_| error("evidence_unavailable"));
    let journal = snapshot.clone();
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        analyze(db?.as_ref(), action, now_ms(), journal.as_ref())
    });
    let result = tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| Err(error("evidence_unavailable")));
    if result.is_err()
        && let Some(snapshot) = snapshot
    {
        return logs::report(None, now_ms(), Some(&snapshot));
    }
    result
}

fn timestamp(at: &str, now: i64) -> Result<i64, ApiError> {
    parse_iso_ms(at)
        .filter(|t| *t > 0 && *t <= now)
        .ok_or_else(|| error("invalid_evidence"))
}

fn fresh(latest: Option<i64>, now: i64, max_age: i64) -> Result<i64, ApiError> {
    let at = latest.ok_or_else(|| error("missing_evidence"))?;
    if now - at > max_age {
        return Err(error("stale_evidence"));
    }
    Ok(at)
}

fn audit_rows(db: &Db) -> Result<Vec<(String, String, String)>, ApiError> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare("SELECT at, action, outcome FROM audit_log ORDER BY id DESC LIMIT 256")
            .map_db()?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_db()?
            .collect::<Result<Vec<_>, _>>()
            .map_db()
    })
    .map_err(|_| error("evidence_unavailable"))
}

fn login_rows(db: &Db) -> Result<Vec<(String, bool)>, ApiError> {
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare("SELECT at, success FROM login_attempts ORDER BY id DESC LIMIT 256")
            .map_db()?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_db()?
            .collect::<Result<Vec<_>, _>>()
            .map_db()
    })
    .map_err(|_| error("evidence_unavailable"))
}

fn analyze(
    db: &Db,
    action: Analysis,
    now: i64,
    journal: Option<&JournalSnapshot>,
) -> Result<Value, ApiError> {
    match action {
        Analysis::Logs => logs::report(Some(db), now, journal),
        Analysis::Changes => changes(&audit_rows(db)?, now),
        Analysis::Security => {
            let rows = login_rows(db)?;
            let (mut attempts, mut failed) = (0, 0);
            for (at, success) in &rows {
                if now - timestamp(at, now)? <= 24 * HOUR {
                    attempts += 1;
                    failed += i32::from(!success);
                }
            }
            if attempts == 0 {
                return Err(error(if rows.is_empty() {
                    "missing_evidence"
                } else {
                    "stale_evidence"
                }));
            }
            Ok(
                json!({"attempts":attempts, "failedLogins":failed, "successfulLogins":attempts-failed,
                "failedPercent":rounded(100.0 * f64::from(failed) / f64::from(attempts))}),
            )
        }
        Analysis::Accounts => accounts(db, now),
        Analysis::Capacity | Analysis::Performance => host(db, action, now),
    }
}

fn changes(rows: &[(String, String, String)], now: i64) -> Result<Value, ApiError> {
    let mut events = 0;
    let (mut applied, mut failed_changes, mut security, mut approvals) = (0, 0, 0, 0);
    for (at, action, outcome) in rows {
        if now - timestamp(at, now)? > 24 * HOUR {
            continue;
        }
        events += 1;
        // Count only known change events. Requests, reads and approvals are not applied changes.
        let protected = matches!(
            action.as_str(),
            "auth.password_changed"
                | "auth.2fa_enabled"
                | "auth.2fa_disabled"
                | "auth.api_token_created"
                | "team.password_set"
                | "firewall.policy.updated"
                | "firewall.flood.updated"
                | "firewall.flood.reset"
                | "firewall.imported"
                | "firewall.rule.created"
                | "firewall.rule.deleted"
                | "firewall.rule.moved"
                | "firewall.rule.updated"
                | "firewall.staged.applied"
        );
        if protected
            || matches!(
                action.as_str(),
                "reconcile.applied"
                    | "reconcile.recovered"
                    | "server.web_stack.applied"
                    | "dns.dynamic.updated"
                    | "git.repo.deployed"
                    | "backups.retention.applied"
            )
        {
            if outcome == "ok" {
                applied += 1;
                security += i32::from(protected);
            } else if outcome == "failed" {
                failed_changes += 1;
            }
        }
        approvals += i32::from(action == "ops.approved" && outcome == "ok");
    }
    if events == 0 {
        return Err(error(if rows.is_empty() {
            "missing_evidence"
        } else {
            "stale_evidence"
        }));
    }
    Ok(
        json!({"events":events,"changes":applied,"failedChanges":failed_changes,
        "securityChanges":security,"approvals":approvals}),
    )
}

fn accounts(db: &Db, now: i64) -> Result<Value, ApiError> {
    // All slices sampled in one sweep share a timestamp. Limit by insertion order before
    // filtering, so a server with no recent account samples cannot scan its entire history.
    let rows = db
        .with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT at, account_id, memory_mb, processes FROM (
                SELECT id, at, scope, account_id, memory_mb, processes
                FROM metrics_history ORDER BY id DESC LIMIT 1025
             ) WHERE scope = 'account' ORDER BY id DESC",
                )
                .map_db()?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_db()?
            .collect::<Result<Vec<_>, _>>()
            .map_db()
        })
        .map_err(|_| error("evidence_unavailable"))?;
    let at = rows
        .first()
        .ok_or_else(|| error("missing_evidence"))?
        .0
        .as_str();
    fresh(Some(timestamp(at, now)?), now, FRESH)?;
    let mut seen = std::collections::BTreeSet::new();
    let (mut total, mut peak, mut processes) = (0.0, 0.0_f64, 0_i64);
    for (_, id, memory, count) in rows.iter().take_while(|row| row.0 == at) {
        if !seen.insert(id)
            || !(0.0..=17_592_186_044_416.0).contains(memory)
            || !(0..=i64::from(u32::MAX)).contains(count)
        {
            return Err(error("invalid_evidence"));
        }
        if seen.len() > 1024 {
            return Err(error("evidence_unavailable"));
        }
        total += memory;
        peak = peak.max(*memory);
        processes += count;
    }
    // Older samplers stored absent counters as zeros. An entirely zero sweep cannot
    // establish whether all slices were idle or the counters were unavailable.
    if total == 0.0 && processes == 0 {
        return Err(error("missing_evidence"));
    }
    Ok(json!({"accounts":seen.len(),"memoryMb":total,"peakMemoryMb":peak,"processes":processes}))
}

fn rounded(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn host(db: &Db, action: Analysis, now: i64) -> Result<Value, ApiError> {
    // Use the nullable observation, never the default-zero compatibility columns.
    let rows = db
        .with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT at, substr(host_observation_json,1,4096)
             FROM metrics_history WHERE scope = 'host' AND account_id IS NULL
             ORDER BY at DESC LIMIT 60",
                )
                .map_db()?;
            stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_db()?
            .collect::<Result<Vec<_>, _>>()
            .map_db()
        })
        .map_err(|_| error("evidence_unavailable"))?;
    let mut points = Vec::new();
    let mut latest = None;
    for (at, raw) in rows {
        let at = timestamp(&at, now)?;
        latest.get_or_insert(at);
        if now - at > HOUR {
            break;
        }
        let Some(raw) = raw else { continue };
        let obs: HostMetricsObservation =
            serde_json::from_str(&raw).map_err(|_| error("invalid_evidence"))?;
        let value = if matches!(action, Analysis::Performance) {
            obs.cpu_percent
        } else {
            // Exclude reserved blocks, as in the server health report.
            match (obs.disk_used_bytes, obs.disk_available_bytes) {
                (Some(used), Some(available)) => {
                    let total = used
                        .checked_add(available)
                        .filter(|n| *n > 0)
                        .ok_or_else(|| error("invalid_evidence"))?;
                    Some(100.0 * used as f64 / total as f64)
                }
                _ => None,
            }
        };
        if let Some(value) = value {
            if !(0.0..=100.0).contains(&value) {
                return Err(error("invalid_evidence"));
            }
            points.push((at, value));
        }
    }
    fresh(latest, now, FRESH)?;
    let latest = fresh(points.first().map(|p| p.0), now, FRESH)?;
    if matches!(action, Analysis::Performance) {
        let mean = points.iter().map(|p| p.1).sum::<f64>() / points.len() as f64;
        let peak = points.iter().map(|p| p.1).fold(0.0_f64, f64::max);
        return Ok(
            json!({"samples":points.len(),"avgCpuPercent":rounded(mean),"peakCpuPercent":rounded(peak),
                "performanceAt":latest.div_euclid(1000)}),
        );
    }
    let span = latest - points[points.len() - 1].0;
    if points.len() < 6
        || span < FRESH
        || points
            .windows(2)
            .any(|p| !(1..=FRESH).contains(&(p[0].0 - p[1].0)))
    {
        return Err(error("missing_evidence"));
    }
    // Least-squares slope against actual elapsed hours, projected from the latest reading.
    let hours = |t: i64| (t - latest) as f64 / HOUR as f64;
    let mean = points.iter().map(|p| hours(p.0)).sum::<f64>() / points.len() as f64;
    let (mut numerator, mut denominator) = (0.0, 0.0);
    for (at, value) in &points {
        let delta = hours(*at) - mean;
        numerator += delta * value;
        denominator += delta * delta;
    }
    let disk = points[0].1;
    let forecast = (disk + numerator / denominator).clamp(0.0, 100.0);
    Ok(
        json!({"samples":points.len(),"spanMinutes":rounded(span as f64 / MINUTE as f64),
        "diskPercent":rounded(disk),"projectedDiskPercent":rounded(forecast)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::format_ms_iso;
    use xpanel_db::repos::metrics::record_host_metrics_sample;

    const NOW: i64 = 1_800_000_000_000;
    const ACTIONS: [&str; 6] = [
        "analyze-logs",
        "forecast-capacity",
        "audit-changes",
        "review-security",
        "review-accounts",
        "assess-performance",
    ];

    fn report(db: &Db, action: &str, now: i64) -> Result<Value, ApiError> {
        analyze(db, analysis(action).unwrap(), now, None)
    }

    fn assert_missing(result: Result<Value, ApiError>, reason: &str) {
        let err = result.unwrap_err();
        assert_eq!(err.detail["stateChanged"], false);
        assert_eq!(err.detail["reason"], reason);
    }

    #[test]
    fn only_fixed_analysis_ids_and_no_optimistic_results_without_data() {
        let db = Db::open_test().unwrap();
        for action in ACTIONS {
            assert!(valid(action));
            assert_missing(report(&db, action, NOW), "missing_evidence");
        }
        for action in [
            "",
            "backup",
            "shell",
            "analyze-logs:custom",
            "review-security ",
            "../audit",
        ] {
            assert!(!valid(action));
        }
    }

    #[test]
    fn audit_and_security_project_only_counts_from_the_time_window() {
        let db = Db::open_test().unwrap();
        db.with_conn(|conn| {
            for (age, action, outcome) in [
                (25 * HOUR, "git.repo.deployed", "ok"),
                (0, "private.action", "failed"),
                (0, "private.action", "failed"),
                (0, "firewall.rule.updated", "failed"),
                (0, "firewall.flood.updated", "ok"),
                (0, "auth.password_changed", "ok"),
                (0, "agent.access_denied", "denied"),
                (0, "ops.approved", "ok"),
                (0, "reconcile.applied", "ok"),
                (0, "auth.login", "ok"),
            ] {
                conn.execute("INSERT INTO audit_log(at, actor, action, target, outcome) VALUES (?1,'private',?2,'private',?3)",
                    (format_ms_iso(NOW-age),action,outcome)).map_db()?;
            }
            for (age, success) in [(25*HOUR, false), (0, true), (0, false), (0, false)] {
                conn.execute("INSERT INTO login_attempts(at,username,ip,success) VALUES (?1,'private','192.0.2.1',?2)",
                    (format_ms_iso(NOW-age),success)).map_db()?;
            }
            Ok(())
        }).unwrap();
        let logs = report(&db, "analyze-logs", NOW).unwrap();
        assert_eq!(logs["events"], 9);
        assert_eq!(logs["failed"], 3);
        assert_eq!(logs["denied"], 1);
        assert_eq!(logs["failingActions"], 2);
        assert_eq!(logs["largestFailureGroup"], 2);
        assert_eq!(logs["failedLogins"], 2);
        assert_eq!(logs["sourcesComplete"], 2);
        assert_eq!(logs["sourcesAvailable"], 2);
        assert_eq!(logs["journalCoverage"], 0);
        assert!(logs.get("journalErrors").is_none());
        assert!(!logs.to_string().contains("private"));
        assert_eq!(
            report(&db, "audit-changes", NOW).unwrap(),
            json!({"events":9,"changes":3,"failedChanges":1,"securityChanges":2,"approvals":1})
        );
        assert_eq!(
            report(&db, "review-security", NOW).unwrap(),
            json!({"attempts":3,"failedLogins":2,"successfulLogins":1,"failedPercent":66.67})
        );
        for action in ["review-security", "analyze-logs", "audit-changes"] {
            assert_missing(report(&db, action, NOW + 25 * HOUR), "stale_evidence");
            assert_missing(report(&db, action, NOW - 1), "invalid_evidence");
        }
    }

    #[test]
    fn log_analysis_caps_the_sample_before_grouping() {
        let db = Db::open_test().unwrap();
        db.with_conn(|conn| {
            conn.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<257)
                INSERT INTO audit_log(at, actor, action, target, outcome)
                SELECT ?1,'private','ops.approved','private',CASE WHEN i=1 THEN 'failed' ELSE 'ok' END FROM n",
                [format_ms_iso(NOW)]).map_db()?;
            Ok(())
        }).unwrap();
        let data = report(&db, "analyze-logs", NOW).unwrap();
        assert_eq!(data["events"], 256);
        assert_eq!(data["failed"], 0);
        assert_eq!(data["auditCoverage"], 1);
        assert!(data.get("previousFailed").is_none());
        assert!(data.get("auditRising").is_none());
    }

    #[test]
    fn account_review_uses_one_observed_sweep_and_rejects_placeholder_zeros() {
        let db = Db::open_test().unwrap();
        let add = |age, memory: f64, processes: i64| {
            db.with_conn(|conn| {
                conn.execute("INSERT INTO metrics_history(at,scope,account_id,memory_mb,processes) VALUES (?1,'account',?2,?3,?4)",
                    (format_ms_iso(NOW-age), uuid::Uuid::new_v4().to_string(), memory, processes)).map_db()?;
                Ok(())
            }).unwrap();
        };
        add(2 * MINUTE, 100.0, 5);
        add(MINUTE, 0.0, 0);
        assert_missing(report(&db, "review-accounts", NOW), "missing_evidence");
        add(0, 2.5, 2);
        add(0, 5.0, 3);
        assert_eq!(
            report(&db, "review-accounts", NOW).unwrap(),
            json!({"accounts":2,"memoryMb":7.5,"peakMemoryMb":5.0,"processes":5})
        );
        assert_missing(
            report(&db, "review-accounts", NOW + FRESH + 1),
            "stale_evidence",
        );
    }

    #[test]
    fn forecast_tracks_real_sample_intervals_and_cpu_requires_observations() {
        let db = Db::open_test().unwrap();
        for m in [10_i64, 8, 6, 4, 2, 0] {
            let used = 500 - m as u64;
            record_host_metrics_sample(
                &db,
                Some(&format_ms_iso(NOW - m * MINUTE)),
                &HostMetricsObservation {
                    disk_total_bytes: Some(1100),
                    disk_used_bytes: Some(used),
                    disk_available_bytes: Some(1000 - used),
                    cpu_percent: (m < 10).then_some(m as f64),
                    ..Default::default()
                },
            )
            .unwrap();
            if m == 10 {
                assert_missing(
                    report(&db, "forecast-capacity", NOW - 10 * MINUTE),
                    "missing_evidence",
                );
                assert_missing(
                    report(&db, "assess-performance", NOW - 10 * MINUTE),
                    "missing_evidence",
                );
            }
        }
        assert_eq!(
            report(&db, "forecast-capacity", NOW).unwrap(),
            json!({"samples":6,"spanMinutes":10.0,"diskPercent":50.0,"projectedDiskPercent":56.0})
        );
        assert_eq!(
            report(&db, "assess-performance", NOW).unwrap(),
            json!({"samples":5,"avgCpuPercent":4.0,"peakCpuPercent":8.0,"performanceAt":NOW / 1000})
        );
        for action in ["forecast-capacity", "assess-performance"] {
            assert_missing(report(&db, action, NOW + FRESH + 1), "stale_evidence");
            assert_missing(report(&db, action, NOW - 1), "invalid_evidence");
        }
    }
}
