//! Root mail reports over the agent's parsed Postfix journal window: the delivery report, the
//! monitor summary, the relayers and the sent summary flagged against the saved send limits.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn unverified() -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        "the mail log observation could not be verified",
    )
}

fn whole_second(t: time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Splits a report query into its window and the remaining selectors, each at most once and
/// from `allowed` only. Both bounds or neither: the latest 24 hours by default, or the last hour
/// for `view=current`; the agent checks the bounds again.
pub fn split_query(
    raw: &str,
    allowed: &[&str],
    now: time::OffsetDateTime,
) -> Result<(String, Vec<(String, String)>)> {
    let mut seen: Vec<(String, String)> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if !allowed.contains(&k.as_ref()) || seen.iter().any(|(s, _)| *s == k) {
            return Err(invalid("unsupported or repeated report selector"));
        }
        seen.push((k.into_owned(), v.into_owned()));
    }
    let take = |seen: &mut Vec<(String, String)>, key: &str| {
        seen.iter()
            .position(|(k, _)| k == key)
            .map(|i| seen.remove(i).1)
    };
    let current = match seen
        .iter()
        .find(|(k, _)| k == "view")
        .map(|(_, v)| v.as_str())
    {
        Some("current") => true,
        Some("history") | None => false,
        Some(_) => return Err(invalid("view must be history or current")),
    };
    let (since, until) = match (take(&mut seen, "since"), take(&mut seen, "until")) {
        (Some(_), _) | (_, Some(_)) if current => {
            return Err(invalid("the current view always reads the last hour"));
        }
        (None, None) if current => (
            whole_second(now - time::Duration::hours(1)),
            whole_second(now),
        ),
        (Some(s), Some(u)) => (s, u),
        (None, None) => (
            whole_second(now - time::Duration::days(1)),
            whole_second(now),
        ),
        _ => return Err(invalid("since and until are required together")),
    };
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("since", &since)
        .append_pair("until", &until);
    Ok((query.finish(), seen))
}

fn observed(view: Value, keys: &[&str]) -> Result<serde_json::Map<String, Value>> {
    let o = view.as_object().cloned().ok_or_else(unverified)?;
    let state_ok = matches!(
        o.get("state").and_then(Value::as_str),
        Some("read" | "unavailable")
    );
    if !state_ok || keys.iter().any(|k| !o.contains_key(*k)) {
        return Err(unverified());
    }
    Ok(o)
}

fn domain_of(v: &Value) -> String {
    v.as_str()
        .and_then(|a| a.rsplit_once('@'))
        .map_or(String::new(), |(_, d)| d.to_ascii_lowercase())
}

/// `GET /api/server/mail-log/delivery`: the matched messages without the window summary.
/// `show_deliveries=0` hides sent messages; `owned` limits a reseller to its own domains.
pub fn delivery(view: Value, show_deliveries: bool, owned: Option<&[String]>) -> Result<Value> {
    let mut o = observed(view, &["messages", "matched", "omittedMessages"])?;
    o.remove("summary");
    let messages = o["messages"].as_array().cloned().ok_or_else(unverified)?;
    if show_deliveries && owned.is_none() {
        return Ok(Value::Object(o));
    }
    let mine = |m: &Value| {
        owned.is_none_or(|own| {
            let has = |d: String| own.contains(&d);
            has(domain_of(&m["sender"]))
                || m["recipients"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|r| has(domain_of(&r["address"])))
        })
    };
    let kept: Vec<Value> = messages
        .into_iter()
        .filter(|m| (show_deliveries || m["status"] != "sent") && mine(m))
        .collect();
    o.insert("matched".into(), json!(kept.len()));
    if owned.is_some() {
        o.insert("omittedMessages".into(), json!(0));
    }
    o.insert("messages".into(), Value::Array(kept));
    Ok(Value::Object(o))
}

/// `GET /api/server/mail-log/monitor`: the window summary without messages.
pub fn monitor(view: Value) -> Result<Value> {
    let mut o = observed(view, &["summary", "counts", "window"])?;
    for key in ["messages", "matched", "omittedMessages", "filters", "scope"] {
        o.remove(key);
    }
    Ok(Value::Object(o))
}

fn report_header(o: &mut serde_json::Map<String, Value>) {
    for key in ["relayers", "relayersOmitted", "domains", "domainsOmitted"] {
        o.remove(key);
    }
}

/// `GET /api/server/mail-reports/relayers`.
pub fn relayers(report: Value) -> Result<Value> {
    let mut o = observed(report, &["relayers", "relayersOmitted"])?;
    let rows = o["relayers"].clone();
    let omitted = o["relayersOmitted"].clone();
    report_header(&mut o);
    o.insert("rows".into(), rows);
    o.insert("omitted".into(), omitted);
    Ok(Value::Object(o))
}

/// Over the hourly limit, or over the deferred and failed share once a domain sent the
/// minimum. A zero limit turns its flag off.
pub fn flag(row: &Value, limits: &Value) -> Value {
    let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
    let problems = n(row, "deferred") + n(row, "failed");
    let total = n(row, "sent") + problems;
    let hourly = n(limits, "domainHourlyLimit");
    let percent = n(limits, "deferFailPercent");
    let mut out = row.clone();
    out["overHourly"] = json!(hourly > 0 && n(row, "messages") > hourly);
    out["overDeferFail"] = json!(
        percent > 0
            && problems >= n(limits, "deferFailMinimum")
            && total > 0
            && problems * 100 >= percent * total
    );
    out
}

/// `GET /api/server/mail-reports/sent-summary`: sent mail per hosted domain. The current view
/// (the last hour) is flagged against the saved hourly send limits.
pub fn sent_summary(report: Value, limits: Value, current: bool) -> Result<Value> {
    let mut o = observed(report, &["domains", "domainsOmitted"])?;
    let rows: Vec<Value> = o["domains"]
        .as_array()
        .ok_or_else(unverified)?
        .iter()
        .map(|r| if current { flag(r, &limits) } else { r.clone() })
        .collect();
    let omitted = o["domainsOmitted"].clone();
    report_header(&mut o);
    o.insert(
        "view".into(),
        json!(if current { "current" } else { "history" }),
    );
    o.insert("limits".into(), limits);
    o.insert("rows".into(), Value::Array(rows));
    o.insert("omitted".into(), omitted);
    Ok(Value::Object(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_defaults_and_selectors_are_checked() {
        let now = time::macros::datetime!(2026-12-16 12:00:00.5 UTC);
        let (q, rest) = split_query("", &["since", "until"], now).unwrap();
        assert_eq!(
            q,
            "since=2026-12-15T12%3A00%3A00Z&until=2026-12-16T12%3A00%3A00Z"
        );
        assert!(rest.is_empty());
        let (_, rest) = split_query(
            "status=sent&since=a&until=b",
            &["since", "until", "status"],
            now,
        )
        .unwrap();
        assert_eq!(rest, [("status".to_owned(), "sent".to_owned())]);
        for bad in ["since=a", "limit=5", "status=a&status=b"] {
            assert!(
                split_query(bad, &["since", "until", "status"], now).is_err(),
                "{bad}"
            );
        }
        let all = ["since", "until", "view"];
        let (q, _) = split_query("view=current", &all, now).unwrap();
        assert_eq!(
            q,
            "since=2026-12-16T11%3A00%3A00Z&until=2026-12-16T12%3A00%3A00Z"
        );
        assert!(split_query("view=current&since=a&until=b", &all, now).is_err());
        assert!(split_query("view=week", &all, now).is_err());
    }

    #[test]
    fn sent_domains_are_flagged_against_the_limits() {
        let limits =
            json!({ "domainHourlyLimit": 10, "deferFailPercent": 25, "deferFailMinimum": 2 });
        let row =
            json!({ "domain": "a.example", "messages": 11, "sent": 3, "deferred": 1, "failed": 1 });
        let f = flag(&row, &limits);
        assert_eq!(
            (f["overHourly"].clone(), f["overDeferFail"].clone()),
            (json!(true), json!(true))
        );
        let off = json!({ "domainHourlyLimit": 0, "deferFailPercent": 0, "deferFailMinimum": 5 });
        let f = flag(&row, &off);
        assert_eq!(
            (f["overHourly"].clone(), f["overDeferFail"].clone()),
            (json!(false), json!(false))
        );
    }

    #[test]
    fn delivery_hides_sent_and_scopes_resellers() {
        let view = json!({
            "state": "read", "summary": {}, "matched": 2, "omittedMessages": 0,
            "messages": [
                { "status": "sent", "sender": "a@mine.example", "recipients": [] },
                { "status": "deferred", "sender": "b@other.example", "recipients": [{ "address": "x@mine.example" }] },
            ],
        });
        let v = delivery(view.clone(), false, None).unwrap();
        assert_eq!(v["matched"], 1);
        assert!(v.get("summary").is_none());
        let own = ["other.example".to_owned()];
        let v = delivery(view.clone(), true, Some(&own)).unwrap();
        assert_eq!(v["matched"], 1);
        assert!(delivery(json!({ "state": "read" }), true, None).is_err());
    }
}
