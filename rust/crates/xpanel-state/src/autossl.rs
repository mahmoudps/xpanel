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

/// Why a domain of a run got no new certificate. The panels have the words and the next step for
/// each, in every language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoSslReason {
    /// Its certificate is good beyond the renewal window.
    Valid,
    Suspended,
    Excluded,
    /// Its owner uploaded the certificate, and root lets AutoSSL replace none of those.
    UploadKept,
    DnsNotPointingHere,
    DnsNoAddress,
    /// The name servers of the domain do not answer.
    DnsNoAnswer,
    /// The authority refused this name.
    RequestRefused,
    RequestTimeout,
    /// The authority takes no more requests from this server; the run stopped there.
    RateLimited,
    /// The resolver of this server does not answer; the run stopped there.
    ResolverSilent,
    /// Its wildcard certificate cannot be renewed as one now, and stays while it is good.
    WildcardKept,
    /// The host could not install or record the certificate.
    Failed,
}

pub fn autossl_default_policy() -> Value {
    json!({
        "enabled": true,
        "renewDays": 30,
        "replaceInvalid": true,
        "adminNotify": "failures",
        // Mail to the customers of the server starts when root asks for it.
        "userNotify": "none",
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

/// When the scheduled run after `last_run` starts: the interval after its end, or sooner where it
/// stopped at an answer that holds for some hours only.
pub fn next_run_ms(last_run: &Value) -> Option<i64> {
    let at = |key: &str| {
        last_run
            .get(key)
            .and_then(Value::as_str)
            .and_then(parse_iso_ms)
    };
    let next = at("finishedAt")? + AUTOSSL_INTERVAL_MS;
    Some(at("resumeAt").map_or(next, |resume| resume.min(next)))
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
    let next_run_at = last_run
        .filter(|_| enabled)
        .and_then(next_run_ms)
        .and_then(|ms| OffsetDateTime::from_unix_timestamp(ms / 1000).ok())
        .map(format_iso_utc);
    let scheduler = json!({
        "state": if enabled { "active" } else { "disabled" },
        "nextRunAt": next_run_at,
        "lastRunAt": last_run_at,
        "reason": if enabled { Value::Null } else { Value::String("AutoSSL is turned off in the policy".to_owned()) },
        "renewDays": renew_days,
        // The code of what stopped the last run before its last domain.
        "stopped": last_run.and_then(|r| r.get("stopped")),
        // How many domains got a certificate, wanted one in vain, and were not reached.
        "counts": last_run.and_then(|r| r.get("counts")),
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
                "code": r.get("reason"),
                "message": message,
                "found": r.get("found"),
                "expected": r.get("expected"),
                "leftOut": r.get("leftOut"),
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
                { "domain": "b.test", "username": "u", "outcome": "failed", "reason": "failed", "error": "boom" },
            ],
        });
        let (sched, log) = autossl_status(&autossl_default_policy(), Some(&run));
        assert_eq!(sched["state"], "active");
        assert_eq!(sched["nextRunAt"], "2027-01-01T12:00:00.000Z");
        let rows = log.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["code"], "failed");
        assert_eq!(rows[0]["message"], "boom");
        assert_eq!(sched["stopped"], Value::Null);

        // A run the authority stopped goes on when it takes requests again.
        let mut stopped = run.clone();
        stopped["stopped"] = json!("rate-limited");
        stopped["resumeAt"] = json!("2027-01-01T03:00:00.000Z");
        stopped["results"][1]["reason"] = json!("rate-limited");
        let (sched, log) = autossl_status(&autossl_default_policy(), Some(&stopped));
        assert_eq!(sched["nextRunAt"], "2027-01-01T03:00:00.000Z");
        assert_eq!(sched["stopped"], "rate-limited");
        assert_eq!(log[0]["code"], "rate-limited");

        let (off, _) = autossl_status(&json!({ "enabled": false }), Some(&run));
        assert_eq!(off["state"], "disabled");
        assert_eq!(off["nextRunAt"], Value::Null);
    }
}
