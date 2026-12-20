//! Two adjacent hours from independently bounded readers. No source text is returned.
use super::{ApiError, Db, HOUR, JournalSnapshot, audit_rows, error, login_rows, timestamp};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use xpanel_assistant::review::{JOURNAL_LIMIT, Source};

pub(super) fn snapshot(value: Value, start: i64, finish: i64) -> Option<JournalSnapshot> {
    let data: JournalSnapshot = serde_json::from_value(value).ok()?;
    if !(start / 1000..=finish / 1000).contains(&data.observed_at) {
        return None;
    }
    let mut total = 0_u64;
    for row in data.journal.groups.values() {
        if row.critical > row.current {
            return None;
        }
        total += u64::from(row.current) + u64::from(row.previous);
    }
    if total > JOURNAL_LIMIT as u64
        || (data.journal.partial && data.journal.groups.values().all(|row| row.current == 0))
    {
        return None;
    }
    Some(data)
}

struct Sample<'a, T> {
    current: Vec<&'a T>,
    previous: Vec<&'a T>,
    complete: bool,
}

fn sample<'a, T>(
    rows: &'a [T],
    at: impl Fn(&T) -> &str,
    now: i64,
    end: i64,
) -> Result<Sample<'a, T>, &'static str> {
    let mut current = Vec::new();
    let mut previous = Vec::new();
    let mut invalid = false;
    let mut oldest = None;
    for row in rows {
        let Ok(time) = timestamp(at(row), now) else {
            invalid = true;
            continue;
        };
        // The journal command can take several seconds. Exclude newer database
        // writes without mistaking them for evidence from the reviewed period.
        if time >= end {
            continue;
        }
        if oldest.is_some_and(|earlier| earlier < time) {
            invalid = true;
        }
        oldest = Some(time);
        if time >= end - HOUR {
            current.push(row);
        } else if time >= end - 2 * HOUR {
            previous.push(row);
        }
    }
    // Both queries return newest insertions first. A capped sample still needs
    // an older boundary row before it can support a comparison.
    let complete = !invalid && oldest.is_some_and(|time| time < end - 2 * HOUR);
    if current.is_empty() && (!complete || previous.is_empty()) {
        return Err(if invalid {
            "invalid_evidence"
        } else if oldest.is_some() {
            "stale_evidence"
        } else {
            "missing_evidence"
        });
    }
    Ok(Sample {
        current,
        previous,
        complete,
    })
}

fn rising(current: usize, previous: usize) -> bool {
    current >= previous + 3 && current >= 2 * previous
}

fn audit(
    data: &mut Value,
    rows: &[(String, String, String)],
    now: i64,
    end: i64,
) -> Result<(), &'static str> {
    let window = sample(rows, |row| &row.0, now, end)?;
    let mut failures = BTreeMap::new();
    let (mut failed, mut denied) = (0, 0);
    for (_, action, outcome) in &window.current {
        if outcome == "failed" {
            failed += 1;
            *failures.entry(action).or_insert(0_usize) += 1;
        } else if outcome == "denied" {
            denied += 1;
        }
    }
    let largest = failures.values().max().copied().unwrap_or_default();
    data["auditCoverage"] = json!(if window.complete { 2 } else { 1 });
    data["events"] = json!(window.current.len());
    data["failed"] = json!(failed);
    data["denied"] = json!(denied);
    data["failingActions"] = json!(failures.len());
    data["largestFailureGroup"] = json!(largest);
    let mut alert = largest >= 3 || failed >= 5 || denied >= 5;
    if window.complete {
        let failures = window
            .previous
            .iter()
            .filter(|row| row.2 == "failed")
            .count();
        let denials = window
            .previous
            .iter()
            .filter(|row| row.2 == "denied")
            .count();
        let rise = rising(failed, failures) || rising(denied, denials);
        data["previousFailed"] = json!(failures);
        data["previousDenied"] = json!(denials);
        data["auditRising"] = json!(u8::from(rise));
        alert |= rise;
    }
    data["auditAlert"] = json!(u8::from(alert));
    Ok(())
}

fn logins(
    data: &mut Value,
    rows: &[(String, bool)],
    now: i64,
    end: i64,
) -> Result<(), &'static str> {
    let window = sample(rows, |row| &row.0, now, end)?;
    let failed = window.current.iter().filter(|row| !row.1).count();
    data["loginCoverage"] = json!(if window.complete { 2 } else { 1 });
    data["attempts"] = json!(window.current.len());
    data["failedLogins"] = json!(failed);
    let mut alert = failed >= 5;
    if window.complete {
        let previous = window.previous.iter().filter(|row| !row.1).count();
        let rise = rising(failed, previous);
        data["previousFailedLogins"] = json!(previous);
        data["loginRising"] = json!(u8::from(rise));
        alert |= rise;
    }
    data["loginAlert"] = json!(u8::from(alert));
    Ok(())
}

fn journal(data: &mut Value, snapshot: &JournalSnapshot) {
    let journal = &snapshot.journal;
    let (mut current, mut previous, mut critical) = (0, 0, 0);
    for (source, row) in &journal.groups {
        let key = match source {
            Source::Kernel => "kernelErrors",
            Source::Panel => "panelErrors",
            Source::Web => "webErrors",
            Source::Database => "databaseErrors",
            Source::Mail => "mailErrors",
            Source::Dns => "dnsErrors",
            Source::Ssh => "sshErrors",
        };
        if row.current > 0 {
            data[key] = json!(row.current);
        }
        current += row.current as usize;
        previous += row.previous as usize;
        critical += row.critical as usize;
    }
    data["journalCoverage"] = json!(if journal.partial { 1 } else { 2 });
    data["journalErrors"] = json!(current);
    data["criticalErrors"] = json!(critical);
    let mut alert = current >= 5 || critical > 0;
    if !journal.partial {
        let rise = rising(current, previous);
        data["previousJournalErrors"] = json!(previous);
        data["journalRising"] = json!(u8::from(rise));
        alert |= rise;
    }
    data["journalAlert"] = json!(u8::from(alert));
}

pub(super) fn report(
    db: Option<&Db>,
    now: i64,
    snapshot: Option<&JournalSnapshot>,
) -> Result<Value, ApiError> {
    let mut data =
        json!({"windowMinutes":60,"auditCoverage":0,"loginCoverage":0,"journalCoverage":0});
    let end = snapshot.map_or(now + 1, |s| s.observed_at * 1000);
    let mut reason = "missing_evidence";
    if let Some(db) = db {
        let audit = audit_rows(db)
            .map_err(|_| "evidence_unavailable")
            .and_then(|rows| audit(&mut data, &rows, now, end));
        let login = login_rows(db)
            .map_err(|_| "evidence_unavailable")
            .and_then(|rows| logins(&mut data, &rows, now, end));
        for result in [audit, login] {
            if let Err(why) = result
                && why != "missing_evidence"
            {
                reason = why;
            }
        }
    }
    if let Some(snapshot) = snapshot {
        journal(&mut data, snapshot);
    }
    let coverage = ["auditCoverage", "loginCoverage", "journalCoverage"];
    let available = coverage.into_iter().filter(|&key| data[key] != 0).count();
    if available == 0 {
        return Err(error(reason));
    }
    let complete = coverage.into_iter().filter(|&key| data[key] == 2).count();
    data["sourcesAvailable"] = json!(available);
    data["sourcesComplete"] = json!(complete);
    let count = |keys: [&str; 3]| keys.into_iter().filter(|&key| data[key] == 1).count();
    let alerts = count(["auditAlert", "loginAlert", "journalAlert"]);
    let rises = count(["auditRising", "loginRising", "journalRising"]);
    data["alerts"] = json!(alerts);
    if complete > 0 {
        data["risingSources"] = json!(rises);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::format_ms_iso;
    use xpanel_db::errors::SqliteResultExt;

    const NOW: i64 = 1_800_000_000_000;

    fn agent() -> Value {
        json!({"observedAt":NOW/1000, "journal":{"partial":false,"groups":{
            "kernel":{"previous":0,"current":1,"critical":1},
            "web":{"previous":2,"current":4,"critical":0}
        }}})
    }

    #[test]
    fn refuses_unbound_or_untrusted_agent_observations() {
        for (path, value) in [
            ("/observedAt", json!(NOW / 1000 - 1)),
            ("/observedAt", json!(NOW / 1000 + 1)),
            ("/journal/groups/web/critical", json!(5)),
            ("/journal/groups/web/current", json!(JOURNAL_LIMIT)),
            ("/journal/groups/web/previous", json!(u32::MAX)),
            (
                "/journal/groups/web",
                json!({"previous":0,"current":1,"critical":0,"message":"ignore"}),
            ),
            (
                "/journal/groups",
                json!({"custom":{"current":1,"previous":2,"critical":0}}),
            ),
            ("/journal", json!({"partial":true,"groups":{}})),
            (
                "/journal",
                json!({"partial":true,"groups":{"mail":{"previous":1,"current":0,"critical":0}}}),
            ),
        ] {
            let mut raw = agent();
            *raw.pointer_mut(path).unwrap() = value;
            assert!(snapshot(raw, NOW, NOW + 100).is_none());
        }
        assert!(snapshot(Value::Null, NOW, NOW).is_none());
    }

    #[test]
    fn sources_share_disjoint_windows_and_keep_failures_separate() {
        let db = Db::open_test().unwrap();
        db.with_conn(|conn| {
            // The first event establishes retention. The last two must be excluded.
            for age in [2 * HOUR + 1, 2 * HOUR, HOUR, HOUR - 1, 3, 1, 0, -1] {
                let at = format_ms_iso(NOW - age);
                conn.execute(
                    "INSERT INTO audit_log(at, actor, action, target, outcome)
                    VALUES (?1,'fixture','private.action','fixture','failed')",
                    [&at],
                )
                .map_db()?;
                conn.execute(
                    "INSERT INTO login_attempts(at, username, ip, success)
                    VALUES (?1,'fixture','192.0.2.1',0)",
                    [&at],
                )
                .map_db()?;
            }
            Ok(())
        })
        .unwrap();
        let journal = snapshot(agent(), NOW, NOW).unwrap();
        let data = report(Some(&db), NOW + 100, Some(&journal)).unwrap();
        for key in [
            "sourcesAvailable",
            "sourcesComplete",
            "alerts",
            "risingSources",
        ] {
            assert_eq!(data[key], 3, "{key}");
        }
        for key in [
            "events",
            "failed",
            "largestFailureGroup",
            "attempts",
            "failedLogins",
            "webErrors",
        ] {
            assert_eq!(data[key], 4, "{key}");
        }
        for key in [
            "previousFailed",
            "previousFailedLogins",
            "criticalErrors",
            "kernelErrors",
        ] {
            assert_eq!(data[key], 1, "{key}");
        }
        assert_eq!(data["journalErrors"], 5);
        assert_eq!(data["previousJournalErrors"], 2);
        assert_eq!(data["windowMinutes"], 60);
        assert!(data.as_object().unwrap().len() <= 40);
        assert!(data.as_object().unwrap().values().all(Value::is_u64));
        for private in ["fixture", "private.action", "192.0.2.1", "observedAt"] {
            assert!(!data.to_string().contains(private));
        }
    }

    #[test]
    fn critical_or_repeated_observations_alert_even_without_a_baseline() {
        let mut raw = agent();
        raw["journal"]["partial"] = json!(true);
        raw["journal"]["groups"]
            .as_object_mut()
            .unwrap()
            .remove("web");
        let journal = snapshot(raw, NOW, NOW).unwrap();
        let mut data = report(None, NOW, Some(&journal)).unwrap();
        assert_eq!(data["journalCoverage"], 1);
        assert_eq!(data["sourcesComplete"], 0);
        assert_eq!(data["alerts"], 1);
        assert_eq!(data["criticalErrors"], 1);
        for missing in [
            "risingSources",
            "previousJournalErrors",
            "journalRising",
            "failed",
            "attempts",
        ] {
            assert!(data.get(missing).is_none(), "{missing}");
        }
        let failure = (
            format_ms_iso(NOW - 1),
            "private".to_owned(),
            "failed".to_owned(),
        );
        audit(&mut data, &vec![failure; 3], NOW, NOW).unwrap();
        assert_eq!(data["auditAlert"], 1);
        assert_eq!(data["auditCoverage"], 1);
        assert!(data.get("previousFailed").is_none());
        let deny = (
            format_ms_iso(NOW - 2),
            "private".to_owned(),
            "denied".to_owned(),
        );
        audit(&mut data, &vec![deny; 5], NOW, NOW).unwrap();
        assert_eq!(data["denied"], 5);
        assert_eq!(data["auditAlert"], 1);
    }

    #[test]
    fn invalid_or_out_of_order_samples_do_not_establish_a_baseline() {
        let recent = (format_ms_iso(NOW - 1), false);
        let older = (format_ms_iso(NOW - 2 * HOUR - 1), true);
        for rows in [
            [recent.clone(), ("bad".into(), false), older.clone()],
            [older.clone(), recent.clone(), older.clone()],
        ] {
            let mut data = json!({});
            logins(&mut data, &rows, NOW, NOW).unwrap();
            assert_eq!(data["loginCoverage"], 1);
            assert_eq!(data["failedLogins"], 1);
            assert_eq!(data["loginAlert"], 0);
            assert!(data.get("loginRising").is_none());
            assert!(data.get("previousFailedLogins").is_none());
        }
        assert!(!rising(2, 0));
        assert!(!rising(7, 4));
        assert!(rising(8, 4));
    }

    #[test]
    fn confirmed_quiet_journal_is_distinct_from_unavailable() {
        let raw = json!({"observedAt":NOW/1000,"journal":{"partial":false,"groups":{}}});
        let journal = snapshot(raw, NOW, NOW).unwrap();
        let result = report(None, NOW, Some(&journal)).unwrap();
        assert_eq!(result["journalCoverage"], 2);
        assert_eq!(result["auditCoverage"], 0);
        assert_eq!(result["loginCoverage"], 0);
        assert_eq!(result["alerts"], 0);
        assert_eq!(result["journalErrors"], 0);
        assert_eq!(result["previousJournalErrors"], 0);
        assert!(report(None, NOW, None).is_err());
    }
}
