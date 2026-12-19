//! Summarize only observations provided by the native tools. A missing provider
//! must not look like a healthy server, empty queue or successful backup.
use super::{ApiError, Value, count, flood, json, parse_iso_ms, revision, rows, unavailable};
use crate::session::now_ms;
use std::collections::HashSet;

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
        "performance-check" if view["state"] == "read" => {
            let points = rows(&view["points"])?;
            if points.is_empty() || count(&view["samples"])? != points.len() as u64 {
                return Err(unavailable());
            }
            let peak = |metric: &str| {
                points.iter().try_fold(0_f64, |max, p| {
                    p["values"][metric]["max"]
                        .as_f64()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| max.max(v))
                        .ok_or_else(unavailable)
                })
            };
            Ok(
                json!({"samples":points.len(),"peakCpuPercent":peak("cpuPercent")?,"peakMemoryMb":peak("memoryMb")?}),
            )
        }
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
                "performance-check",
                json!({"state":"read","samples":1,"points":[{"values":{"cpuPercent":{"max":23.5},"memoryMb":{"max":400.0}}}]}),
                json!({"samples":1,"peakCpuPercent":23.5,"peakMemoryMb":400.0}),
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
