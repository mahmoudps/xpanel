//! AutoSSL policy and run record: the one place that turns them into the status the panels show.
//! The agent writes both files (`xpanel-agent` `autossl` module); the API only reads them.

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::atomic::format_iso_utc;

/// Saved policy, relative to the server scope.
pub const AUTOSSL_POLICY_FILE: &str = "security-tools/autossl.json";
/// Summary of the last full AutoSSL run, relative to the server scope.
pub const AUTOSSL_RUN_FILE: &str = "security-tools/autossl-run.json";
/// Scheduled runs start this long after the previous full run finished.
pub const AUTOSSL_INTERVAL_MS: i64 = 12 * 3_600_000;

pub fn autossl_default_policy() -> Value {
    json!({
        "enabled": true,
        "renewDays": 30,
        "replaceInvalid": true,
        "adminNotify": "failures",
        "userNotify": "failures",
        "excludedAccounts": [],
        "excludedDomains": [],
    })
}

/// Parses an RFC 3339 time such as `2027-02-04T10:14:11.000Z` to epoch milliseconds.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// `scheduler` and `log` of the AutoSSL status, from the saved policy and the last run record.
pub fn autossl_status(policy: &Value, last_run: Option<&Value>) -> (Value, Value) {
    let enabled = policy
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let renew_days = policy
        .get("renewDays")
        .and_then(Value::as_u64)
        .unwrap_or(30);
    let last_run_at = last_run
        .and_then(|r| r.get("finishedAt"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    // With no run yet the agent's hourly check starts one, so there is no fixed time to show.
    let next_run_at = last_run_at
        .as_deref()
        .filter(|_| enabled)
        .and_then(parse_iso_ms)
        .and_then(|ms| OffsetDateTime::from_unix_timestamp((ms + AUTOSSL_INTERVAL_MS) / 1000).ok())
        .map(format_iso_utc);
    let scheduler = json!({
        "state": if enabled { "active" } else { "disabled" },
        "nextRunAt": next_run_at,
        "lastRunAt": last_run_at,
        "reason": if enabled { Value::Null } else { Value::String("AutoSSL is turned off in the policy".to_owned()) },
        "renewDays": renew_days,
    });
    let trigger = if last_run
        .and_then(|r| r.get("manual"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "manual"
    } else {
        "scheduled"
    };
    let at = last_run_at.unwrap_or_default();
    let log: Vec<Value> = last_run
        .and_then(|r| r.get("results"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        // Certificates that are still valid are not news.
        .filter(|r| r.get("reason").and_then(Value::as_str) != Some("valid"))
        .map(|r| {
            let outcome = r.get("outcome").and_then(Value::as_str).unwrap_or("");
            let message = r
                .get("error")
                .or_else(|| r.get("reason"))
                .or_else(|| r.get("notAfter"))
                .and_then(Value::as_str)
                .unwrap_or("");
            json!({
                "at": at,
                "trigger": trigger,
                "username": r.get("username").cloned().unwrap_or(Value::Null),
                "domain": r.get("domain").cloned().unwrap_or(Value::Null),
                "result": outcome,
                "code": if outcome == "failed" { Value::String("ISSUE_FAILED".into()) } else { Value::Null },
                "message": message,
            })
        })
        .collect();
    (scheduler, Value::Array(log))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_next_run_and_hides_valid_rows() {
        let run = json!({
            "finishedAt": "2027-01-01T00:00:00.000Z",
            "manual": false,
            "results": [
                { "domain": "a.test", "username": "u", "outcome": "skipped", "reason": "valid" },
                { "domain": "b.test", "username": "u", "outcome": "failed", "error": "boom" },
            ],
        });
        let (sched, log) = autossl_status(&autossl_default_policy(), Some(&run));
        assert_eq!(sched["state"], "active");
        assert_eq!(sched["nextRunAt"], "2027-01-01T12:00:00.000Z");
        let rows = log.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["code"], "ISSUE_FAILED");
        assert_eq!(rows[0]["message"], "boom");

        let (off, _) = autossl_status(&json!({ "enabled": false }), Some(&run));
        assert_eq!(off["state"], "disabled");
        assert_eq!(off["nextRunAt"], Value::Null);
    }
}
