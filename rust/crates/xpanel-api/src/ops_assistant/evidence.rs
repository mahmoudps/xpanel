//! Only a recent completed observation at the reviewed policy revision can enter a model turn.
use super::{Ledger, Mode};
use serde_json::{Map, Value, json};

#[derive(Default)]
pub(super) struct Evidence {
    pub host: Value,
    pub signals: Map<String, Value>,
}

fn fields(action: &str) -> &'static [&'static str] {
    match action {
        "mail-check" => &["messages", "deferred", "held"],
        "log-rotation-check" => &["configured"],
        "panel-certificate" => &["expiresAt", "listeners"],
        "drift-check" => &["files", "missing"],
        "accounts-check" => &["accounts", "problems", "unavailable", "pending"],
        "review-accounts" => &["accounts", "memoryMb", "peakMemoryMb", "processes"],
        "review-security" => &[
            "attempts",
            "failedLogins",
            "successfulLogins",
            "failedPercent",
        ],
        "audit-changes" => &[
            "events",
            "changes",
            "failedChanges",
            "securityChanges",
            "approvals",
        ],
        "forecast-capacity" => &[
            "samples",
            "spanMinutes",
            "diskPercent",
            "projectedDiskPercent",
        ],
        "assess-performance" => &["samples", "avgCpuPercent", "peakCpuPercent"],
        "performance-check" => &["samples", "peakCpuPercent", "peakMemoryMb"],
        "backup-check" => &["archives", "brokenChains", "runs", "failedRuns"],
        "verify-archive" => &["archives", "files", "directories", "links", "bytesRead"],
        "dns-check" => &["nameservers", "zones", "emptyZones"],
        "tls-check" => &["domains", "certificates", "expiring", "unassigned"],
        "analyze-logs" => &[
            "windowMinutes",
            "sourcesAvailable",
            "sourcesComplete",
            "alerts",
            "risingSources",
            "auditCoverage",
            "loginCoverage",
            "journalCoverage",
        ],
        "flood-check" => &[
            "enabled",
            "networkLimits",
            "transportLimits",
            "webConnections",
        ],
        _ => &[],
    }
}

fn copy(out: &mut Map<String, Value>, values: &Value, keys: &[&str]) {
    for &key in keys {
        if values[key]
            .as_f64()
            .is_some_and(|n| n.is_finite() && n >= 0.0)
        {
            out.insert(key.into(), values[key].clone());
        }
    }
}

fn signal(action: &str, metrics: &Value, now: i64) -> Map<String, Value> {
    let mut out = Map::new();
    copy(&mut out, metrics, fields(action));
    if action == "analyze-logs" {
        for (coverage, keys) in [
            ("auditCoverage", &["failed", "denied"][..]),
            ("loginCoverage", &["failedLogins"][..]),
            ("journalCoverage", &["journalErrors", "criticalErrors"][..]),
        ] {
            if metrics[coverage] == 2 {
                copy(&mut out, metrics, keys);
            }
        }
    }
    if action == "flood-check"
        && metrics["trafficAt"]
            .as_i64()
            .is_some_and(|at| (0..=90).contains(&now.saturating_sub(at)))
    {
        copy(
            &mut out,
            metrics,
            &[
                "trafficAt",
                "echoRate",
                "tcpRate",
                "udpRate",
                "webRate",
                "echoBaseline",
                "tcpBaseline",
                "udpBaseline",
                "webBaseline",
                "echoSustained",
                "tcpSustained",
                "udpSustained",
                "webSustained",
            ],
        );
    }
    out
}

impl Evidence {
    pub fn collect(
        book: &Ledger,
        grants: &[(String, Mode, u64)],
        worker: Option<&str>,
        now: i64,
    ) -> Self {
        let mut snapshot = Self::default();
        for (action, mode, revision) in grants {
            if !mode.executable()
                || worker.is_some_and(|principal| {
                    book.policies
                        .get(action)
                        .is_none_or(|rule| rule.operator.is_empty() || rule.operator != principal)
                })
            {
                continue;
            }
            // Never reuse an earlier success after a failure, revocation or dispatch.
            let Some(entry) = book.history.iter().find(|e| e.action == *action) else {
                continue;
            };
            // Running the analysis does not reset the source's five-minute lifetime.
            let observed = if matches!(action.as_str(), "performance-check" | "assess-performance")
            {
                let Some(at) = entry.metrics["performanceAt"]
                    .as_i64()
                    .filter(|at| *at <= entry.at)
                else {
                    continue;
                };
                at
            } else {
                entry.at
            };
            let age = now.saturating_sub(observed);
            if entry.status != "completed"
                || entry.at > now
                || entry.revision != *revision
                || entry.mode != *mode
                || !(0..=300).contains(&age)
            {
                continue;
            }
            if action == "linux-health" {
                snapshot.host = entry.metrics.clone();
            } else {
                let mut values = signal(action, &entry.metrics, now);
                if !values.is_empty() {
                    values.insert("ageSeconds".into(), json!(age));
                    snapshot
                        .signals
                        .insert(action.clone(), Value::Object(values));
                }
            }
        }
        snapshot
    }

    pub fn count(&self) -> usize {
        self.signals.len() + usize::from(!self.host.is_null())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_assistant::{Entry, Rule};

    #[test]
    fn reanalyzing_old_performance_never_refreshes_the_model_evidence() {
        for action in ["performance-check", "assess-performance"] {
            let mut book = Ledger::default();
            let rule = Rule {
                revision: 1,
                mode: Mode::Automatic,
                operator: "grantor".into(),
                locale: xpanel_core::Locale::En,
            };
            let mut event = Entry::new(action, &rule, "completed");
            event.at = 390;
            event.metrics = json!({"samples":4,"performanceAt":100,"peakCpuPercent":12.5});
            book.record(event).unwrap();
            let scopes = [(action.into(), Mode::Automatic, 1)];
            assert_eq!(
                Evidence::collect(&book, &scopes, None, 400).signals[action]["ageSeconds"],
                300
            );
            assert_eq!(Evidence::collect(&book, &scopes, None, 401).count(), 0);
            for time in [Value::Null, json!(391)] {
                book.history[0].metrics["performanceAt"] = time;
                assert_eq!(Evidence::collect(&book, &scopes, None, 400).count(), 0);
            }
        }
    }

    #[test]
    fn only_complete_log_counts_and_current_traffic_cross_the_boundary() {
        let logs = json!({"alerts":3,"auditCoverage":1,"failed":18,"loginCoverage":2,
            "failedLogins":4,"journalCoverage":0,"journalErrors":21,"path":"ignored","id":123});
        let row = signal("analyze-logs", &logs, 500);
        assert_eq!(
            json!(row),
            json!({"alerts":3,"auditCoverage":1,"loginCoverage":2,
            "failedLogins":4,"journalCoverage":0})
        );
        let observed = json!({"enabled":1,"trafficAt":410,"tcpRate":6.2,"webRate":"ignored",
            "udpRate":-1,"source":"ignored","event":10});
        assert_eq!(
            json!(signal("flood-check", &observed, 500)),
            json!({"enabled":1,"trafficAt":410,"tcpRate":6.2})
        );
        for t in [409, 501] {
            assert_eq!(
                json!(signal("flood-check", &observed, t)),
                json!({"enabled":1})
            );
        }
        assert!(signal("restart:unit.service", &logs, 500).is_empty());
    }

    #[test]
    fn a_suggestion_never_contributes_model_evidence_even_at_the_matching_revision() {
        let mut book = Ledger::default();
        let mut grants = Vec::new();
        for action in ["linux-health", "mail-check"] {
            let rule = Rule {
                revision: 4,
                mode: Mode::Suggestion,
                operator: "prior".into(),
                locale: xpanel_core::Locale::En,
            };
            let mut entry = Entry::new(action, &rule, "completed");
            entry.at = 100;
            entry.metrics = json!({"messages":1, "failedServices":1});
            grants.push((action.into(), rule.mode, rule.revision));
            book.policies.insert(action.into(), rule);
            book.record(entry).unwrap();
        }
        for worker in [None, Some("prior")] {
            assert_eq!(Evidence::collect(&book, &grants, worker, 101).count(), 0);
        }
    }

    #[test]
    fn stale_failed_or_differently_delegated_evidence_is_withheld() {
        let action = "mail-check";
        let rule = Rule {
            revision: 1,
            mode: Mode::Automatic,
            operator: "grantor".into(),
            locale: xpanel_core::Locale::En,
        };
        let mut event = Entry::new(action, &rule, "completed");
        event.metrics = json!({"messages":3,"held":1,"deferred":2,"id":900});
        event.at = 100;
        let mut book = Ledger::default();
        book.policies.insert(action.into(), rule);
        book.record(event.clone()).unwrap();
        let scopes = [(action.into(), Mode::Automatic, 1)];
        let observe = |book: &Ledger, t| Evidence::collect(book, &scopes, Some("grantor"), t);
        let sample = observe(&book, 400);
        assert_eq!(
            sample.signals[action],
            json!({"messages":3,"held":1,"deferred":2,"ageSeconds":300})
        );
        assert_eq!(observe(&book, 99).count(), 0);
        assert_eq!(observe(&book, 401).count(), 0);
        assert_eq!(
            Evidence::collect(&book, &scopes, Some("other"), 250).count(),
            0
        );
        assert_eq!(
            Evidence::collect(&book, &[(action.into(), Mode::Automatic, 2)], None, 250).count(),
            0
        );
        assert_eq!(Evidence::collect(&book, &[], None, 250).count(), 0);
        event.status = "unavailable".into();
        book.record(event).unwrap();
        assert_eq!(observe(&book, 250).count(), 0);
    }
}
