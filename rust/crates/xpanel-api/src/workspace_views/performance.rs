//! One bounded host series for the dashboard, performance history and operator checks.
use crate::session::{format_ms_iso, parse_iso_ms};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_db::{Db, errors::SqliteResultExt, repos::metrics::HostMetricsObservation};

pub(crate) const WINDOW_ERROR: &str =
    "performance history accepts one window of 1h, 6h, 24h, 7d or 30d";
// Eight days of scheduled minute samples plus headroom for on-demand reads.
const MAX_ROWS: i64 = 16_384;
const METRICS: [&str; 5] = ["cpuPercent", "memoryMb", "load1", "processes", "diskMb"];

#[derive(Default)]
struct Metric {
    count: usize,
    sum: f64,
    peak: f64,
    latest: i64,
}

impl Metric {
    fn value(self) -> Value {
        if self.count == 0 {
            return Value::Null;
        }
        json!({"avg": self.sum / self.count as f64, "max": self.peak,
            "observedAt": format_ms_iso(self.latest)})
    }
}

#[derive(Default)]
struct Bucket {
    samples: usize,
    values: [Metric; METRICS.len()],
}

fn readings(obs: HostMetricsObservation) -> [Option<f64>; METRICS.len()] {
    let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
    let memory = obs
        .memory_total_bytes
        .zip(obs.memory_available_bytes)
        .and_then(|(total, free)| total.checked_sub(free))
        .map(mib);
    [
        obs.cpu_percent.filter(|n| (0.0..=100.0).contains(n)),
        memory,
        obs.load1.filter(|n| *n >= 0.0),
        obs.processes.map(|n| n as f64),
        obs.disk_used_bytes.map(mib),
    ]
}

pub(crate) fn history(db: &Db, window: &str, now: i64) -> Result<Value> {
    let (hours, seconds) = match window {
        "1h" => (1, 60),
        "6h" => (6, 300),
        "24h" => (24, 300),
        "7d" => (168, 1800),
        "30d" => (720, 7200),
        _ => return Err(XpanelError::new(ErrorCode::Validation, WINDOW_ERROR)),
    };
    let start = now - hours * 3_600_000;
    let interval = seconds * 1000;
    let mut buckets = BTreeMap::<i64, Bucket>::new();
    let mut truncated = false;
    let mut samples = 0;
    let mut observed = None;
    db.with_conn(|conn| {
        // Use the (scope, account_id, at) index. The scalar host columns default
        // to zero even when the nullable observation contains real measurements.
        let mut stmt = conn
            .prepare(
                "SELECT at, substr(host_observation_json,1,4096)
             FROM metrics_history WHERE scope='host' AND account_id IS NULL
             AND at >= ?1 AND at <= ?2 ORDER BY at DESC LIMIT ?3",
            )
            .map_db()?;
        let mut rows = stmt
            .query((format_ms_iso(start), format_ms_iso(now), MAX_ROWS + 1))
            .map_db()?;
        let mut read = 0;
        while let Some(row) = rows.next().map_db()? {
            if read == MAX_ROWS {
                truncated = true;
                break;
            }
            read += 1;
            let Some(raw) = row.get::<_, Option<String>>(1).map_db()? else {
                continue;
            };
            let at = row.get::<_, String>(0).map_db()?;
            let (Some(at), Ok(obs)) = (
                parse_iso_ms(&at).filter(|at| (start..=now).contains(at)),
                serde_json::from_str::<HostMetricsObservation>(&raw),
            ) else {
                truncated = true;
                continue;
            };
            let values = readings(obs);
            if values.iter().all(Option::is_none) {
                continue;
            }
            observed.get_or_insert(at);
            samples += 1;
            let bucket = buckets
                .entry(at.div_euclid(interval) * interval)
                .or_default();
            bucket.samples += 1;
            for (metric, value) in bucket.values.iter_mut().zip(values) {
                if let Some(value) = value {
                    metric.count += 1;
                    metric.sum += value;
                    metric.peak = metric.peak.max(value);
                    metric.latest = metric.latest.max(at);
                }
            }
        }
        Ok(())
    })?;
    let points = buckets
        .into_iter()
        .map(|(at, bucket)| {
            let values = METRICS
                .into_iter()
                .zip(bucket.values)
                .map(|(key, value)| (key.to_owned(), value.value()))
                .collect::<Map<_, _>>();
            json!({"at":format_ms_iso(at), "samples":bucket.samples, "values":values})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"state":"read", "window":window, "bucketSeconds":seconds,
        "from":format_ms_iso(start), "to":format_ms_iso(now), "observedAt":observed.map(format_ms_iso),
        "samples":samples, "truncated":truncated, "points":points}),
    )
}

/// Keep the overview's compact series in the same chronological order as the history.
pub(crate) fn overview(history: &Value) -> Value {
    let samples = history["points"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let v = &p["values"];
            json!({"at":p["at"],"cpuPercent":v["cpuPercent"]["avg"],
            "memoryMb":v["memoryMb"]["avg"],"load1":v["load1"]["avg"]})
        })
        .collect::<Vec<_>>();
    let series = |key: &str| samples.iter().map(|s| s[key].clone()).collect::<Vec<_>>();
    json!({"from":history["from"], "to":history["to"], "observedAt":history["observedAt"],
        "truncated":history["truncated"], "samples":samples,
        "cpuPercent":series("cpuPercent"),"memoryMb":series("memoryMb")})
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_db::repos::metrics::record_host_metrics_sample;

    const NOW: i64 = 1_800_000_000_000;

    #[test]
    fn windows_filter_before_bucketing_and_preserve_more_than_one_page() {
        let db = Db::open_test().unwrap();
        let add = |age: i64, cpu| {
            record_host_metrics_sample(
                &db,
                Some(&format_ms_iso(NOW - age)),
                &HostMetricsObservation {
                    cpu_percent: Some(cpu),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        for i in 0..=60 {
            add(i * 60_000, (60 - i) as f64);
        }
        add(3_600_001, 95.0);
        add(86_400_001, 97.0);
        add(-1, 100.0);
        for (window, samples, seconds) in [
            ("1h", 61, 60),
            ("6h", 62, 300),
            ("24h", 62, 300),
            ("7d", 63, 1800),
            ("30d", 63, 7200),
        ] {
            let view = history(&db, window, NOW).unwrap();
            assert_eq!(view["samples"], samples);
            assert_eq!(view["bucketSeconds"], seconds);
            assert_eq!(view["truncated"], false);
            assert_eq!(view["observedAt"], format_ms_iso(NOW));
        }
        assert!(history(&db, "2h", NOW).is_err());
        let hour = history(&db, "1h", NOW).unwrap();
        let samples = overview(&hour);
        assert_eq!(samples["cpuPercent"][0], 0.0);
        assert_eq!(samples["cpuPercent"][60], 60.0);
        assert_eq!(samples["samples"][60]["at"], format_ms_iso(NOW));
        assert_eq!(samples["memoryMb"][0], Value::Null);
    }

    #[test]
    fn nullable_host_readings_have_independent_counts_and_observation_times() {
        let db = Db::open_test().unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO metrics_history(at,scope,cpu_percent) VALUES (?1,'host',99)",
                [format_ms_iso(NOW)],
            )
            .map_db()?;
            Ok(())
        })
        .unwrap();
        let empty = history(&db, "24h", NOW).unwrap();
        assert_eq!(empty["points"], json!([]));
        assert_eq!(empty["observedAt"], Value::Null);
        for (age, cpu) in [(240_000, Some(12.0)), (120_000, Some(18.0)), (30_000, None)] {
            record_host_metrics_sample(
                &db,
                Some(&format_ms_iso(NOW - age)),
                &HostMetricsObservation {
                    cpu_percent: cpu,
                    memory_total_bytes: Some(4 * 1_048_576),
                    memory_available_bytes: Some(1_048_576),
                    disk_total_bytes: Some(8 * 1_048_576),
                    disk_used_bytes: Some(2 * 1_048_576),
                    processes: Some(42),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let view = history(&db, "24h", NOW).unwrap();
        assert_eq!(view["samples"], 3);
        assert_eq!(view["observedAt"], format_ms_iso(NOW - 30_000));
        let bucket = &view["points"][0];
        assert_eq!(bucket["at"], format_ms_iso(NOW - 300_000));
        assert_eq!(bucket["samples"], 3);
        let values = &bucket["values"];
        assert_eq!(
            values["cpuPercent"],
            json!({"avg":15.0,"max":18.0,"observedAt":format_ms_iso(NOW-120_000)})
        );
        assert_eq!(values["memoryMb"]["avg"], 3.0);
        assert_eq!(values["diskMb"]["avg"], 2.0);
        assert_eq!(values["processes"]["avg"], 42.0);
        assert_eq!(values["load1"], Value::Null);
        assert_eq!(overview(&view)["cpuPercent"], json!([15.0]));
    }
}
