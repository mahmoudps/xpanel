use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::repos::util::clamp_limit;
use crate::validation::{assert_id, assert_id_or_null, assert_int_range, assert_iso_date, now_iso};
use rusqlite::{Transaction, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use xpanel_core::{Id, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetricsScope {
    Host,
    Account,
}

impl MetricsScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Account => "account",
        }
    }
}

/// Cumulative host counters from scheduled samples only. No peer or request data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficCounters {
    pub echo: Option<u64>,
    pub tcp: Option<u64>,
    pub udp: Option<u64>,
    pub web: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostMetricsObservation {
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub load15: Option<f64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub swap_free_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub disk_used_bytes: Option<u64>,
    pub disk_available_bytes: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub processes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<TrafficCounters>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsSample {
    pub id: i64,
    pub at: String,
    pub scope: MetricsScope,
    pub account_id: Option<Id>,
    pub cpu_percent: f64,
    pub memory_mb: f64,
    pub disk_mb: f64,
    pub bandwidth_bytes: i64,
    pub io_read_bps: i64,
    pub io_write_bps: i64,
    pub processes: i64,
    pub load1: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_observation: Option<HostMetricsObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsCursor {
    pub at: String,
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsHistoryPage {
    pub items: Vec<MetricsSample>,
    pub next_cursor: Option<MetricsCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityCursor {
    pub created_at: String,
    pub id: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedAccountSummary {
    pub id: Id,
    pub username: String,
    pub uid: i64,
    pub owner_id: Option<Id>,
    pub plan_id: Id,
    pub primary_domain: String,
    pub status: String,
    pub contact_email: String,
    pub ipv4: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedDomainSummary {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: String,
    pub parent_domain_id: Option<Id>,
    pub php_version: String,
    pub site_type: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedAccountsPage {
    pub items: Vec<IndexedAccountSummary>,
    pub next_cursor: Option<EntityCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedDomainsPage {
    pub items: Vec<IndexedDomainSummary>,
    pub next_cursor: Option<EntityCursor>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewMetricsSample {
    pub at: Option<String>,
    pub scope: MetricsScope,
    pub account_id: Option<Id>,
    pub cpu_percent: f64,
    pub memory_mb: f64,
    pub disk_mb: f64,
    pub bandwidth_bytes: i64,
    pub io_read_bps: i64,
    pub io_write_bps: i64,
    pub processes: i64,
    pub load1: f64,
}

const METRICS_COLS: &str = "id, at, scope, account_id, cpu_percent, memory_mb, disk_mb, bandwidth_bytes, io_read_bps, io_write_bps, processes, load1, host_observation_json";

fn check_non_neg_f64(v: Option<f64>, max: Option<f64>, what: &str) -> Result<()> {
    if let Some(n) = v
        && (!n.is_finite() || n < 0.0 || max.is_some_and(|m| n > m))
    {
        return Err(fail_validation(format!("invalid host {what}")));
    }
    Ok(())
}

fn validate_host_observation(obs: &HostMetricsObservation) -> Result<HostMetricsObservation> {
    check_non_neg_f64(obs.load1, None, "load1")?;
    check_non_neg_f64(obs.load5, None, "load5")?;
    check_non_neg_f64(obs.load15, None, "load15")?;
    check_non_neg_f64(obs.cpu_percent, Some(100.0), "cpuPercent")?;

    let checks: &[(Option<u64>, &[Option<u64>])] = &[
        (obs.memory_total_bytes, &[obs.memory_available_bytes]),
        (obs.swap_total_bytes, &[obs.swap_free_bytes]),
        (
            obs.disk_total_bytes,
            &[obs.disk_used_bytes, obs.disk_available_bytes],
        ),
    ];
    for &(total, parts) in checks {
        for &part in parts {
            if let Some(p) = part
                && total.is_none_or(|t| p > t)
            {
                return Err(fail_validation("invalid host measurement bounds"));
            }
        }
    }
    Ok(obs.clone())
}

fn is_empty_host_observation(o: &HostMetricsObservation) -> bool {
    o.load1.is_none()
        && o.load5.is_none()
        && o.load15.is_none()
        && o.memory_total_bytes.is_none()
        && o.memory_available_bytes.is_none()
        && o.swap_total_bytes.is_none()
        && o.swap_free_bytes.is_none()
        && o.disk_total_bytes.is_none()
        && o.disk_used_bytes.is_none()
        && o.disk_available_bytes.is_none()
        && o.cpu_percent.is_none()
        && o.processes.is_none()
        && o.traffic.is_none()
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MetricsSample> {
    let scope_s: String = row.get(2)?;
    let scope = if scope_s == "account" {
        MetricsScope::Account
    } else {
        MetricsScope::Host
    };
    let obs_s: Option<String> = row.get(12)?;
    let host_observation = obs_s.and_then(|s| serde_json::from_str(&s).ok());
    Ok(MetricsSample {
        id: row.get(0)?,
        at: row.get(1)?,
        scope,
        account_id: row.get(3)?,
        cpu_percent: row.get(4)?,
        memory_mb: row.get(5)?,
        disk_mb: row.get(6)?,
        bandwidth_bytes: row.get(7)?,
        io_read_bps: row.get(8)?,
        io_write_bps: row.get(9)?,
        processes: row.get(10)?,
        load1: row.get(11)?,
        host_observation,
    })
}

pub fn record_host_metrics_sample(
    db: &Db,
    at: Option<&str>,
    observation: &HostMetricsObservation,
) -> Result<Option<MetricsSample>> {
    let obs = validate_host_observation(observation)?;
    if is_empty_host_observation(&obs) {
        return Ok(None);
    }
    let stamp = match at {
        Some(s) => assert_iso_date(s, "at")?,
        None => now_iso(),
    };
    let obs_json = serde_json::to_string(&obs)
        .map_err(|e| fail_validation(format!("cannot serialize host observation: {e}")))?;

    db.transaction(|tx| {
        let sample = tx
            .query_row(
                &format!(
                    "INSERT INTO metrics_history (at, scope, host_observation_json)
                     VALUES (?1, 'host', ?2) RETURNING {METRICS_COLS}"
                ),
                params![stamp, obs_json],
                from_row,
            )
            .map_db()?;
        Ok(Some(sample))
    })
}

fn assert_non_neg_num(v: f64, what: &str) -> Result<f64> {
    if v.is_finite() && v >= 0.0 {
        Ok(v)
    } else {
        Err(fail_validation(format!("{what} must be >= 0")))
    }
}

pub fn record_metrics_sample(db: &Db, input: &NewMetricsSample) -> Result<MetricsSample> {
    db.transaction(|tx| insert_sample(tx, input))
}

/// Records the samples of one pass in one transaction, so a pass costs one write to the disk
/// however many accounts it covers.
pub fn record_metrics_samples(db: &Db, inputs: &[NewMetricsSample]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    db.transaction(|tx| {
        inputs
            .iter()
            .try_for_each(|input| insert_sample(tx, input).map(drop))
    })
}

fn insert_sample(tx: &Transaction<'_>, input: &NewMetricsSample) -> Result<MetricsSample> {
    let account_id = assert_id_or_null(input.account_id.as_deref(), "accountId")?;
    if input.scope == MetricsScope::Host && account_id.is_some() {
        return Err(fail_validation(
            "host metrics sample must not have accountId",
        ));
    }
    if input.scope == MetricsScope::Account && account_id.is_none() {
        return Err(fail_validation("account metrics sample requires accountId"));
    }
    let at = match input.at.as_deref() {
        Some(s) => assert_iso_date(s, "at")?,
        None => now_iso(),
    };
    let cpu_percent = assert_non_neg_num(input.cpu_percent, "cpuPercent")?;
    let memory_mb = assert_non_neg_num(input.memory_mb, "memoryMb")?;
    let disk_mb = assert_non_neg_num(input.disk_mb, "diskMb")?;
    let bandwidth_bytes = assert_int_range(input.bandwidth_bytes, 0, i64::MAX, "bandwidthBytes")?;
    let io_read_bps = assert_int_range(input.io_read_bps, 0, i64::MAX, "ioReadBps")?;
    let io_write_bps = assert_int_range(input.io_write_bps, 0, i64::MAX, "ioWriteBps")?;
    let processes = assert_int_range(input.processes, 0, 1_000_000, "processes")?;
    let load1 = assert_non_neg_num(input.load1, "load1")?;

    tx.query_row(
        &format!(
            "INSERT INTO metrics_history (
               at, scope, account_id, cpu_percent, memory_mb, disk_mb,
               bandwidth_bytes, io_read_bps, io_write_bps, processes, load1
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             RETURNING {METRICS_COLS}"
        ),
        params![
            at,
            input.scope.as_str(),
            account_id,
            cpu_percent,
            memory_mb,
            disk_mb,
            bandwidth_bytes,
            io_read_bps,
            io_write_bps,
            processes,
            load1,
        ],
        from_row,
    )
    .map_db()
}

pub fn list_metrics_history(
    db: &Db,
    scope: MetricsScope,
    account_id: Option<&str>,
    since: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&MetricsCursor>,
) -> Result<Vec<MetricsSample>> {
    let lim = clamp_limit(limit, 120, 2000)?;
    let mut clauses = vec!["scope = ?1".to_string()];
    let mut params: Vec<Value> = vec![Value::Text(scope.as_str().to_string())];

    if scope == MetricsScope::Account {
        let aid = assert_id(account_id.unwrap_or(""), "accountId")?;
        params.push(Value::Text(aid));
        clauses.push(format!("account_id = ?{}", params.len()));
    }
    if let Some(s) = since {
        params.push(Value::Text(assert_iso_date(s, "since")?));
        clauses.push(format!("at >= ?{}", params.len()));
    }
    if let Some(c) = cursor {
        let cat = assert_iso_date(&c.at, "cursor.at")?;
        let cid = assert_int_range(c.id, 1, i64::MAX, "cursor.id")?;
        params.push(Value::Text(cat));
        let at_idx = params.len();
        params.push(Value::Integer(cid));
        let id_idx = params.len();
        clauses.push(format!(
            "(at < ?{at_idx} OR (at = ?{at_idx} AND id < ?{id_idx}))"
        ));
    }
    params.push(Value::Integer(lim as i64));
    let sql = format!(
        "SELECT {METRICS_COLS} FROM metrics_history WHERE {} ORDER BY at DESC, id DESC LIMIT ?{}",
        clauses.join(" AND "),
        params.len()
    );
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), from_row)
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })
}

pub fn prune_metrics_history(
    db: &Db,
    older_than_iso: &str,
    scope: Option<MetricsScope>,
) -> Result<usize> {
    let cutoff = assert_iso_date(older_than_iso, "olderThanIso")?;
    db.transaction(|tx| match scope {
        Some(sc) => tx
            .execute(
                "DELETE FROM metrics_history WHERE at < ?1 AND scope = ?2",
                params![cutoff, sc.as_str()],
            )
            .map_db(),
        None => tx
            .execute("DELETE FROM metrics_history WHERE at < ?1", params![cutoff])
            .map_db(),
    })
}

/// Keeps, of the samples of each account from before `before_iso`, the newest of every quarter of
/// an hour. One transaction an account, so nothing waits long for the database.
pub fn thin_account_samples(db: &Db, before_iso: &str) -> Result<usize> {
    let before = assert_iso_date(before_iso, "beforeIso")?;
    let accounts: Vec<String> = db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT account_id FROM metrics_history
                 WHERE scope = 'account' AND at < ?1",
            )
            .map_db()?;
        let ids = stmt.query_map([&before], |r| r.get(0)).map_db()?;
        ids.collect::<rusqlite::Result<_>>().map_db()
    })?;
    let mut removed = 0;
    for account in accounts {
        removed += db.transaction(|tx| {
            tx.execute(
                "DELETE FROM metrics_history
                 WHERE scope = 'account' AND account_id = ?1 AND at < ?2 AND id NOT IN (
                   SELECT max(id) FROM metrics_history
                   WHERE scope = 'account' AND account_id = ?1 AND at < ?2
                   GROUP BY strftime('%s', at) / 900)",
                params![account, before],
            )
            .map_db()
        })?;
    }
    Ok(removed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupMonotonicCounters {
    pub monotonic_ms: u64,
    pub cpu_usage_usec: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub io_read_ops: Option<u64>,
    pub io_write_ops: Option<u64>,
    pub bandwidth_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonotonicDeltaResult {
    pub rate_available: bool,
    pub first_sample: bool,
    pub counter_reset: bool,
    pub elapsed_sec: f64,
    pub cpu_percent: f64,
    pub io_read_bps: i64,
    pub io_write_bps: i64,
    pub read_iops: i64,
    pub write_iops: i64,
    pub bandwidth_delta_bytes: i64,
}

#[derive(Debug, Default)]
pub struct MonotonicMetricsTracker {
    baselines: HashMap<String, CgroupMonotonicCounters>,
}

impl MonotonicMetricsTracker {
    pub fn new() -> Self {
        Self {
            baselines: HashMap::new(),
        }
    }

    pub fn reset(&mut self, key: Option<&str>) {
        match key {
            Some(k) => {
                self.baselines.remove(k);
            }
            None => self.baselines.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_account_samples_keep_one_a_quarter_of_an_hour_and_recent_ones_all() {
        let db = Db::open_test().unwrap();
        let id = |n: u8| format!("00000000-0000-4000-8000-0000000000{n:02}");
        let sample = |scope, account_id, at: String| NewMetricsSample {
            at: Some(at),
            scope,
            account_id,
            cpu_percent: 0.0,
            memory_mb: 1.0,
            disk_mb: 0.0,
            bandwidth_bytes: 0,
            io_read_bps: 0,
            io_write_bps: 0,
            processes: 1,
            load1: 0.0,
        };
        for day in ["20", "21"] {
            for minute in 0..60 {
                let at = format!("2026-12-{day}T10:{minute:02}:00.000Z");
                let of = |n| sample(MetricsScope::Account, Some(id(n)), at.clone());
                record_metrics_samples(&db, &[of(1), of(2)]).unwrap();
                record_metrics_sample(&db, &sample(MetricsScope::Host, None, at)).unwrap();
            }
        }
        assert_eq!(
            thin_account_samples(&db, "2026-12-21T00:00:00Z").unwrap(),
            112
        );
        assert_eq!(
            thin_account_samples(&db, "2026-12-21T00:00:00Z").unwrap(),
            0
        );
        let count = |scope, account: Option<&str>| {
            list_metrics_history(&db, scope, account, None, Some(2000), None)
                .unwrap()
                .len()
        };
        for n in [1, 2] {
            assert_eq!(count(MetricsScope::Account, Some(&id(n))), 4 + 60);
        }
        assert_eq!(count(MetricsScope::Host, None), 120);
    }
}
