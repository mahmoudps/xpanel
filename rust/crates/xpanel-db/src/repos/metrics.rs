use crate::client::Db;
use crate::errors::{SqliteResultExt, fail_validation};
use crate::repos::util::clamp_limit;
use crate::validation::{assert_id, assert_id_or_null, assert_int_range, assert_iso_date, now_iso};
use rusqlite::{params, params_from_iter, types::Value};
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

    db.transaction(|tx| {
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
    })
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

pub fn list_metrics_history_page(
    db: &Db,
    scope: MetricsScope,
    account_id: Option<&str>,
    since: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&MetricsCursor>,
) -> Result<MetricsHistoryPage> {
    let page_size = clamp_limit(limit, 50, 500)?;
    let mut fetched =
        list_metrics_history(db, scope, account_id, since, Some(page_size + 1), cursor)?;
    let has_more = fetched.len() > page_size;
    if has_more {
        fetched.truncate(page_size);
    }
    let next_cursor = if has_more {
        fetched.last().map(|last| MetricsCursor {
            at: last.at.clone(),
            id: last.id,
        })
    } else {
        None
    };
    Ok(MetricsHistoryPage {
        items: fetched,
        next_cursor,
        has_more,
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

pub fn list_indexed_accounts_page(
    db: &Db,
    owner_id: Option<&str>,
    status: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&EntityCursor>,
) -> Result<IndexedAccountsPage> {
    let page_size = clamp_limit(limit, 50, 500)?;
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(oid) = owner_id {
        params.push(Value::Text(assert_id(oid, "ownerId")?));
        clauses.push(format!("owner_id = ?{}", params.len()));
    }
    if let Some(st) = status {
        params.push(Value::Text(st.to_string()));
        clauses.push(format!("status = ?{}", params.len()));
    }
    if let Some(c) = cursor {
        let cat = assert_iso_date(&c.created_at, "cursor.createdAt")?;
        let cid = assert_id(&c.id, "cursor.id")?;
        params.push(Value::Text(cat));
        let at_idx = params.len();
        params.push(Value::Text(cid));
        let id_idx = params.len();
        clauses.push(format!(
            "(created_at < ?{at_idx} OR (created_at = ?{at_idx} AND id < ?{id_idx}))"
        ));
    }
    params.push(Value::Integer((page_size + 1) as i64));
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, username, uid, owner_id, plan_id, primary_domain, status, contact_email, ipv4, created_at
         FROM idx_accounts {where_sql} ORDER BY created_at DESC, id DESC LIMIT ?{}",
        params.len()
    );
    let mut items = db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| {
                Ok(IndexedAccountSummary {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    uid: r.get(2)?,
                    owner_id: r.get(3)?,
                    plan_id: r.get(4)?,
                    primary_domain: r.get(5)?,
                    status: r.get(6)?,
                    contact_email: r.get(7)?,
                    ipv4: r.get(8)?,
                    created_at: r.get(9)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })?;

    let has_more = items.len() > page_size;
    if has_more {
        items.truncate(page_size);
    }
    let next_cursor = if has_more {
        items.last().map(|last| EntityCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(IndexedAccountsPage {
        items,
        next_cursor,
        has_more,
    })
}

pub fn list_indexed_domains_page(
    db: &Db,
    account_id: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&EntityCursor>,
) -> Result<IndexedDomainsPage> {
    let page_size = clamp_limit(limit, 50, 500)?;
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(aid) = account_id {
        params.push(Value::Text(assert_id(aid, "accountId")?));
        clauses.push(format!("account_id = ?{}", params.len()));
    }
    if let Some(c) = cursor {
        let cat = assert_iso_date(&c.created_at, "cursor.createdAt")?;
        let cid = assert_id(&c.id, "cursor.id")?;
        params.push(Value::Text(cat));
        let at_idx = params.len();
        params.push(Value::Text(cid));
        let id_idx = params.len();
        clauses.push(format!(
            "(created_at < ?{at_idx} OR (created_at = ?{at_idx} AND id < ?{id_idx}))"
        ));
    }
    params.push(Value::Integer((page_size + 1) as i64));
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, account_id, name, kind, parent_id, php_version, site_type, created_at
         FROM idx_domains {where_sql} ORDER BY created_at DESC, id DESC LIMIT ?{}",
        params.len()
    );
    let mut items = db.with_conn(|conn| {
        let mut stmt = conn.prepare(&sql).map_db()?;
        let rows = stmt
            .query_map(params_from_iter(params), |r| {
                Ok(IndexedDomainSummary {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                    parent_domain_id: r.get(4)?,
                    php_version: r.get(5)?,
                    site_type: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })
            .map_db()?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_db()?);
        }
        Ok(out)
    })?;

    let has_more = items.len() > page_size;
    if has_more {
        items.truncate(page_size);
    }
    let next_cursor = if has_more {
        items.last().map(|last| EntityCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(IndexedDomainsPage {
        items,
        next_cursor,
        has_more,
    })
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

    pub fn compute_delta(
        &mut self,
        key: &str,
        curr: CgroupMonotonicCounters,
        cpu_cores: Option<f64>,
        max_cpu_percent: Option<f64>,
    ) -> MonotonicDeltaResult {
        let Some(prev) = self.baselines.insert(key.to_string(), curr.clone()) else {
            return MonotonicDeltaResult {
                rate_available: false,
                first_sample: true,
                counter_reset: false,
                elapsed_sec: 0.0,
                cpu_percent: 0.0,
                io_read_bps: 0,
                io_write_bps: 0,
                read_iops: 0,
                write_iops: 0,
                bandwidth_delta_bytes: 0,
            };
        };

        let elapsed_ms = curr.monotonic_ms.saturating_sub(prev.monotonic_ms);
        let counter_reset = curr.monotonic_ms <= prev.monotonic_ms
            || curr.cpu_usage_usec < prev.cpu_usage_usec
            || curr.io_read_bytes < prev.io_read_bytes
            || curr.io_write_bytes < prev.io_write_bytes
            || curr
                .io_read_ops
                .zip(prev.io_read_ops)
                .is_some_and(|(c, p)| c < p)
            || curr
                .io_write_ops
                .zip(prev.io_write_ops)
                .is_some_and(|(c, p)| c < p)
            || curr
                .bandwidth_bytes
                .zip(prev.bandwidth_bytes)
                .is_some_and(|(c, p)| c < p);

        if elapsed_ms == 0 || counter_reset {
            return MonotonicDeltaResult {
                rate_available: false,
                first_sample: false,
                counter_reset,
                elapsed_sec: 0.0,
                cpu_percent: 0.0,
                io_read_bps: 0,
                io_write_bps: 0,
                read_iops: 0,
                write_iops: 0,
                bandwidth_delta_bytes: 0,
            };
        }

        let elapsed_sec = (elapsed_ms as f64) / 1000.0;
        let cpu_delta_usec = (curr.cpu_usage_usec - prev.cpu_usage_usec) as f64;
        let cores = cpu_cores.filter(|&c| c > 0.0).unwrap_or(1.0);
        let max_cpu = max_cpu_percent.unwrap_or(cores * 100.0);
        let raw_cpu = (cpu_delta_usec / (elapsed_sec * 1_000_000.0 * cores)) * (cores * 100.0);
        let cpu_percent = (raw_cpu.clamp(0.0, max_cpu) * 10.0).round() / 10.0;

        let io_read_bps =
            (((curr.io_read_bytes - prev.io_read_bytes) as f64) / elapsed_sec).round() as i64;
        let io_write_bps =
            (((curr.io_write_bytes - prev.io_write_bytes) as f64) / elapsed_sec).round() as i64;
        let read_iops = curr
            .io_read_ops
            .zip(prev.io_read_ops)
            .map(|(c, p)| (((c - p) as f64) / elapsed_sec).round() as i64)
            .unwrap_or(0);
        let write_iops = curr
            .io_write_ops
            .zip(prev.io_write_ops)
            .map(|(c, p)| (((c - p) as f64) / elapsed_sec).round() as i64)
            .unwrap_or(0);
        let bandwidth_delta_bytes = curr
            .bandwidth_bytes
            .zip(prev.bandwidth_bytes)
            .map(|(c, p)| (c - p) as i64)
            .unwrap_or(0);

        MonotonicDeltaResult {
            rate_available: true,
            first_sample: false,
            counter_reset: false,
            elapsed_sec,
            cpu_percent,
            io_read_bps,
            io_write_bps,
            read_iops,
            write_iops,
            bandwidth_delta_bytes,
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
