//! Summarize only observations provided by the native tools. A missing provider
//! must not look like a healthy server, empty queue or successful backup.
use super::{ApiError, Value, count, flood, json, parse_iso_ms, revision, rows, unavailable};
use crate::session::now_ms;
use std::collections::HashSet;

fn performance(view: &Value, now: i64) -> Result<Value, ApiError> {
    let points = rows(&view["points"])?;
    let samples = points
        .iter()
        .try_fold(0_u64, |total, point| {
            let n = point["samples"].as_u64().filter(|n| *n > 0)?;
            total.checked_add(n)
        })
        .ok_or_else(unavailable)?;
    if samples == 0 || count(&view["samples"])? != samples || view["truncated"] != false {
        return Err(unavailable());
    }
    // A recent load or memory reading cannot refresh an older CPU measurement.
    let peak = |metric: &str| {
        let mut maximum = 0_f64;
        let mut latest = 0_i64;
        for point in points {
            let value = &point["values"][metric];
            if value.is_null() {
                continue;
            }
            let measured = value["observedAt"]
                .as_str()
                .and_then(parse_iso_ms)
                .filter(|t| *t > 0 && *t <= now)
                .ok_or_else(unavailable)?;
            let n = value["max"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(unavailable)?;
            maximum = maximum.max(n);
            latest = latest.max(measured);
        }
        if latest == 0 || now - latest > 300_000 {
            return Err(unavailable());
        }
        Ok((maximum, latest))
    };
    let (cpu, cpu_at) = peak("cpuPercent")?;
    let (memory, memory_at) = peak("memoryMb")?;
    if cpu > 100.0 {
        return Err(unavailable());
    }
    Ok(
        json!({"samples":samples, "peakCpuPercent":cpu, "peakMemoryMb":memory,
        "performanceAt":cpu_at.min(memory_at).div_euclid(1000)}),
    )
}

pub(super) fn metrics(action: &str, view: &Value) -> Result<Value, ApiError> {
    match action {
        "mail-check" if view["state"] == "read" => {
            // Postfix counts all entries even if it truncates the message list.
            let counts = &view["counts"];
            let mut messages = 0u64;
            for key in ["maildrop", "incoming", "active", "deferred", "hold"] {
                messages = messages
                    .checked_add(count(&counts[key])?)
                    .ok_or_else(unavailable)?;
            }
            Ok(
                json!({"messages":messages,"deferred":count(&counts["deferred"])?,"held":count(&counts["hold"])?}),
            )
        }
        "tls-check" => {
            let domains = rows(&view["domains"])?;
            let certificates = rows(&view["certificates"])?;
            let threshold = now_ms() + 30 * 86_400_000;
            let mut expiring = 0;
            for cert in certificates {
                let expiry = cert["notAfter"]
                    .as_str()
                    .and_then(parse_iso_ms)
                    .ok_or_else(unavailable)?;
                expiring += usize::from(expiry <= threshold);
            }
            let unassigned = domains
                .iter()
                .filter(|d| d["certificateId"].is_null())
                .count();
            Ok(
                json!({"domains":domains.len(),"certificates":certificates.len(),"expiring":expiring,"unassigned":unassigned}),
            )
        }
        "dns-check" => {
            let zones = rows(&view["zones"])?;
            let mut empty = 0;
            for zone in zones {
                empty += usize::from(rows(&zone["records"])?.is_empty());
            }
            Ok(
                json!({"nameservers":rows(&view["nameservers"])?.len(),"zones":zones.len(),"emptyZones":empty}),
            )
        }
        "flood-check" => flood::metrics(view),
        "performance-check" if view["state"] == "read" => performance(view, now_ms()),
        "accounts-check" if view["host"] == "read" && view["truncated"] == false => {
            let accounts = rows(&view["accounts"])?;
            let total = |metric: &str| {
                accounts.iter().try_fold(0u64, |sum, row| {
                    sum.checked_add(count(&row[metric])?)
                        .ok_or_else(unavailable)
                })
            };
            Ok(
                json!({"accounts":accounts.len(),"problems":total("problems")?,"unavailable":total("unavailable")?,
                "pending":rows(&view["pending"])?.len()}),
            )
        }
        "log-rotation-check" => {
            let mut configured = 0;
            for key in [
                "xpanelLogrotateConfigured",
                "nginxLogrotateConfigured",
                "journaldConfigured",
            ] {
                configured += usize::from(view[key].as_bool().ok_or_else(unavailable)?);
            }
            Ok(json!({"configured":configured}))
        }
        "drift-check" if view["state"] == "read" && view["manifest"] == "linked" => {
            let targets = rows(&view["targets"])?;
            if view["drift"] != (if targets.is_empty() { "clean" } else { "drift" }) {
                return Err(unavailable());
            }
            let missing = targets.iter().filter(|t| t["reason"] == "missing").count();
            Ok(json!({"files":targets.len(),"missing":missing}))
        }
        _ => Err(unavailable()),
    }
}

// Inspect the listed archive sizes, differential links and the retained run
// ledger. A structurally complete chain still needs an independent restore test.
pub(super) fn backups(view: &Value, history: &Value) -> Result<Value, ApiError> {
    if view["application"]["schedulerVerified"] != true {
        return Err(unavailable());
    }
    revision(history)?;
    let archives = rows(&view["restorePoints"])?;
    let mut full = HashSet::new();
    for row in archives {
        if row["kind"] == "full" && count(&row["bytes"])? > 0 {
            full.insert((
                row["username"].as_str().ok_or_else(unavailable)?,
                row["file"].as_str().ok_or_else(unavailable)?,
            ));
        }
    }
    let mut broken = 0;
    for row in archives {
        let linked = match row["kind"].as_str() {
            Some("full" | "standalone") => row["base"].is_null(),
            Some("differential") => row["base"].as_str().is_some_and(|base| {
                row["username"]
                    .as_str()
                    .is_some_and(|name| full.contains(&(name, base)))
            }),
            _ => return Err(unavailable()),
        };
        broken += usize::from(!linked || count(&row["bytes"])? == 0);
    }
    let runs = rows(&history["runs"])?;
    let mut failed = 0;
    for run in runs {
        match run["state"].as_str() {
            Some("succeeded") => {}
            Some("failed" | "partial") => failed += 1,
            _ => return Err(unavailable()),
        }
    }
    Ok(
        json!({"archives":archives.len(),"brokenChains":broken,"runs":runs.len(),"failedRuns":failed}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn performance_requires_fresh_cpu_and_memory_even_if_the_bucket_is_recent() {
        use crate::session::format_ms_iso;
        use xpanel_db::{
            Db,
            repos::metrics::{HostMetricsObservation, record_host_metrics_sample},
        };
        let db = Db::open_test().unwrap();
        let now = 1_800_000_000_000;
        for (age, cpu) in [(300_000, Some(23.5)), (60_000, Some(12.0)), (0, None)] {
            record_host_metrics_sample(
                &db,
                Some(&format_ms_iso(now - age)),
                &HostMetricsObservation {
                    cpu_percent: cpu,
                    memory_total_bytes: Some(512 * 1_048_576),
                    memory_available_bytes: Some(112 * 1_048_576),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let mut view = crate::workspace_views::performance::history(&db, "24h", now).unwrap();
        assert_eq!(
            performance(&view, now).unwrap(),
            json!({
                "samples":3,"peakCpuPercent":23.5,"peakMemoryMb":400.0,"performanceAt":(now-60_000)/1000
            })
        );
        assert!(performance(&view, now + 240_001).is_err());
        assert!(performance(&view, now - 1).is_err());
        view["truncated"] = json!(true);
        assert!(performance(&view, now).is_err());
        view["truncated"] = json!(false);
        view["points"][0]["values"]["cpuPercent"]["observedAt"] = Value::Null;
        assert!(performance(&view, now).is_err());
    }

    #[test]
    fn probes_expose_only_numbers_and_refuse_missing_observations() {
        let cases = [
            (
                "mail-check",
                json!({"state":"read","counts":{"maildrop":0,"incoming":1,"active":1,"deferred":2,"hold":3},
                "messages":[{"sender":"private"}]}),
                json!({"messages":7,"deferred":2,"held":3}),
            ),
            (
                "tls-check",
                json!({"certificates":[{"notAfter":"2000-01-01T00:00:00Z"}],"domains":[{"certificateId":null}]}),
                json!({"certificates":1,"domains":1,"expiring":1,"unassigned":1}),
            ),
            (
                "dns-check",
                json!({"nameservers":["private"],"zones":[{"records":[]}]}),
                json!({"nameservers":1,"zones":1,"emptyZones":1}),
            ),
            (
                "accounts-check",
                json!({"host":"read","truncated":false,"accounts":[{"username":"private","problems":1,"unavailable":2}],"pending":["private"]}),
                json!({"accounts":1,"problems":1,"unavailable":2,"pending":1}),
            ),
            (
                "log-rotation-check",
                json!({"xpanelLogrotateConfigured":true,"nginxLogrotateConfigured":false,"journaldConfigured":true}),
                json!({"configured":2}),
            ),
            (
                "drift-check",
                json!({"state":"read","manifest":"linked","drift":"drift","targets":[{"reason":"missing","path":"private"}]}),
                json!({"files":1,"missing":1}),
            ),
        ];
        for (id, view, expected) in cases {
            assert_eq!(metrics(id, &view).unwrap(), expected);
            assert!(metrics(id, &Value::Null).is_err());
        }
        assert!(
            metrics(
                "performance-check",
                &json!({"state":"read","samples":0,"points":[]})
            )
            .is_err()
        );
    }

    #[test]
    fn differentials_require_a_nonempty_full_archive_for_the_same_account() {
        let history =
            json!({"revision":"0".repeat(64),"runs":[{"state":"partial"},{"state":"succeeded"}]});
        let mut view = json!({"application":{"schedulerVerified":true},"restorePoints":[
            {"username":"first","kind":"full","file":"base","bytes":123},
            {"username":"first","kind":"differential","base":"base","bytes":1},
            {"username":"second","kind":"differential","base":"base","bytes":1},
            {"username":"first","kind":"standalone","bytes":0}
        ]});
        assert_eq!(
            backups(&view, &history).unwrap(),
            json!({"archives":4,"brokenChains":2,"runs":2,"failedRuns":1})
        );
        view["application"]["schedulerVerified"] = json!(false);
        assert!(backups(&view, &history).is_err());
    }
}
