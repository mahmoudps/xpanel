//! Root's outbound integrations: signed webhook endpoints, the Sentry-compatible error reporting
//! DSN and the metrics export switch. The API validates and saves them; the agent reads the same
//! files to deliver the events through its pinned HTTPS egress.

use serde_json::{Map, Value, json};

/// Extended-state files, relative to `<state root>/server`.
pub const WEBHOOKS_FILE: &str = "integrations.json";
/// Endpoint id to signing secret; never returned to a client.
pub const WEBHOOK_SECRETS_FILE: &str = "integrations-secrets.json";
pub const WEBHOOK_DELIVERIES_FILE: &str = "integrations-deliveries.json";
pub const ERROR_REPORTING_FILE: &str = "error-reporting.json";
pub const METRICS_EXPORT_FILE: &str = "metrics-export.json";

/// The page of a new address preselects the first three.
pub const WEBHOOK_EVENTS: [&str; 7] = [
    "account.created",
    "account.suspended",
    "account.deleted",
    "account.unsuspended",
    "backup.completed",
    "ssl.renewed",
    "job.failed",
];
pub const MAX_WEBHOOK_ENDPOINTS: usize = 50;
pub const MAX_WEBHOOK_DELIVERIES: usize = 100;
pub const MIN_WEBHOOK_SECRET: usize = 32;
pub const MAX_METRICS_SOURCES: usize = 32;

/// The host of an `https://host[:port]/…` URL without credentials, fragment, whitespace or a
/// control character; `None` when the URL is anything else.
pub fn https_host(url: &str) -> Option<(String, u16)> {
    if url.len() > 2048
        || url.contains('#')
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (h, tail) = v6.split_once(']')?;
            let port = match tail.strip_prefix(':') {
                Some(p) => p.parse().ok()?,
                None if tail.is_empty() => 443,
                None => return None,
            };
            (h.to_owned(), port)
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), p.parse().ok()?),
            None => (authority.to_owned(), 443),
        },
    };
    let host = host.to_ascii_lowercase();
    let host_ok = host.parse::<std::net::IpAddr>().is_ok()
        || (host.len() <= 253
            && host.contains('.')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'));
    (host_ok && port > 0).then_some((host, port))
}

/// An HTTPS URL to a public host: no loopback, private or link-local literal, no `localhost`, and
/// none of the panel's own ports. The agent checks the resolved addresses again before sending.
pub fn is_webhook_url(url: &str) -> bool {
    let Some((host, port)) = https_host(url) else {
        return false;
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() && !xpanel_core::validation::is_public_ip(&host) {
        return false;
    }
    ![2083, 2087, 2096, 12083, 12087, 12096].contains(&port)
}

fn exact_keys(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

fn is_endpoint_id(id: &str) -> bool {
    id.len() == 20
        && id.starts_with("whk_")
        && id[4..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The saved registry `{ endpoints: [{ id, url, events, active }] }`; `None` when it is not exactly that.
pub fn parse_webhooks(raw: &Value) -> Option<Vec<Value>> {
    let obj = raw.as_object().filter(|o| exact_keys(o, &["endpoints"]))?;
    let list = obj["endpoints"]
        .as_array()
        .filter(|l| l.len() <= MAX_WEBHOOK_ENDPOINTS)?;
    let mut ids = std::collections::BTreeSet::new();
    for item in list {
        let e = item
            .as_object()
            .filter(|e| exact_keys(e, &["active", "events", "id", "url"]))?;
        let id = e["id"].as_str().filter(|id| is_endpoint_id(id))?;
        e["url"].as_str().filter(|u| is_webhook_url(u))?;
        e["active"].as_bool()?;
        webhook_events(&e["events"])?;
        if !ids.insert(id) {
            return None;
        }
    }
    Some(list.clone())
}

/// The active endpoints that asked for `event`: id and address.
pub fn subscribers(saved: Option<&Value>, event: &str) -> Vec<(String, String)> {
    let endpoints = saved.and_then(parse_webhooks).unwrap_or_default();
    let asked = |e: &&Value| {
        e["active"] == true
            && e["events"]
                .as_array()
                .is_some_and(|l| l.iter().any(|v| v == event))
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    endpoints
        .iter()
        .filter(asked)
        .map(|e| (text(&e["id"]), text(&e["url"])))
        .collect()
}

/// One to six distinct known events.
pub fn webhook_events(raw: &Value) -> Option<Vec<String>> {
    let list = raw.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let s = v.as_str().filter(|s| WEBHOOK_EVENTS.contains(s))?;
        if out.iter().any(|o| o == s) {
            return None;
        }
        out.push(s.to_owned());
    }
    (!out.is_empty()).then_some(out)
}

/// Where a DSN sends events: `https://<key>@<host>/<project>` becomes its envelope URL and key.
pub fn parse_dsn(dsn: &str) -> Option<(String, String)> {
    if dsn.len() > 512 {
        return None;
    }
    let rest = dsn.strip_prefix("https://")?;
    let (key, tail) = rest.split_once('@')?;
    let (host, project) = tail.split_once('/')?;
    let key_ok = (16..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_hexdigit());
    let project_ok =
        (1..=20).contains(&project.len()) && project.bytes().all(|b| b.is_ascii_digit());
    if !key_ok || !project_ok {
        return None;
    }
    let envelope = format!("https://{host}/api/{project}/envelope/");
    is_webhook_url(&envelope).then(|| (key.to_owned(), envelope))
}

/// The saved error reporting settings when they are exactly `{ dsn, environment, sampleRate }`.
pub fn parse_error_reporting(raw: &Value) -> Option<Value> {
    let obj = raw
        .as_object()
        .filter(|o| exact_keys(o, &["dsn", "environment", "sampleRate"]))?;
    let dsn_ok =
        obj["dsn"].is_null() || obj["dsn"].as_str().is_some_and(|d| parse_dsn(d).is_some());
    let env_ok = obj["environment"].as_str().is_some_and(|e| {
        (1..=32).contains(&e.len())
            && e.as_bytes()[0].is_ascii_alphanumeric()
            && e.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    });
    let rate_ok = obj["sampleRate"]
        .as_f64()
        .is_some_and(|r| (0.0..=1.0).contains(&r));
    (dsn_ok && env_ok && rate_ok).then(|| raw.clone())
}

pub fn default_error_reporting() -> Value {
    json!({ "dsn": null, "environment": "production", "sampleRate": 1 })
}

/// The saved metrics export switch when it is exactly `{ enabled, allow }`, every source an
/// address in its canonical form.
pub fn parse_metrics_export(raw: &Value) -> Option<(bool, Vec<String>)> {
    let obj = raw
        .as_object()
        .filter(|o| exact_keys(o, &["allow", "enabled"]))?;
    let enabled = obj["enabled"].as_bool()?;
    let list = obj["allow"]
        .as_array()
        .filter(|l| l.len() <= MAX_METRICS_SOURCES)?;
    let mut allow = Vec::with_capacity(list.len());
    for v in list {
        let s = v.as_str()?;
        let ip: std::net::IpAddr = s.parse().ok()?;
        if ip.to_string() != s || allow.iter().any(|a| a == s) {
            return None;
        }
        allow.push(s.to_owned());
    }
    Some((enabled, allow))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_urls_must_reach_a_public_https_host() {
        assert!(is_webhook_url("https://hooks.example.com/x?y=1"));
        assert!(is_webhook_url("https://203.0.113.9:8443/in"));
        for bad in [
            "http://hooks.example.com/",
            "https://user@hooks.example.com/",
            "https://localhost/",
            "https://127.0.0.1/",
            "https://10.0.0.4/",
            "https://[::1]/",
            "https://hooks.example.com:2087/",
            "https://hooks.example.com/#x",
            "https://hooks example.com/",
        ] {
            assert!(!is_webhook_url(bad), "{bad}");
        }
    }

    #[test]
    fn dsn_gives_the_envelope_url_and_key() {
        assert_eq!(
            parse_dsn("https://0123456789abcdef@o1.ingest.example.com/42"),
            Some((
                "0123456789abcdef".to_owned(),
                "https://o1.ingest.example.com/api/42/envelope/".to_owned()
            ))
        );
        assert!(parse_dsn("https://0123456789abcdef:pw@o1.example.com/42").is_none());
        assert!(parse_dsn("https://0123456789abcdef@127.0.0.1/42").is_none());
        assert!(parse_dsn("https://short@o1.example.com/42").is_none());
        assert!(parse_dsn("https://0123456789abcdef@o1.example.com/42?x").is_none());
    }

    #[test]
    fn saved_files_parse_only_in_their_exact_form() {
        let ep = json!({ "endpoints": [{ "id": "whk_0123456789abcdef", "url": "https://h.example.com/", "events": ["job.failed"], "active": true }] });
        assert_eq!(parse_webhooks(&ep).map(|l| l.len()), Some(1));
        assert_eq!(subscribers(Some(&ep), "job.failed").len(), 1);
        assert!(subscribers(Some(&ep), "account.created").is_empty());
        let mut off = ep.clone();
        off["endpoints"][0]["active"] = json!(false);
        assert!(subscribers(Some(&off), "job.failed").is_empty());
        let mut dup = ep.clone();
        dup["endpoints"][0]["events"] = json!(["job.failed", "job.failed"]);
        assert!(parse_webhooks(&dup).is_none());
        assert_eq!(
            parse_metrics_export(
                &json!({ "enabled": true, "allow": ["192.0.2.1", "2001:db8::1"] })
            ),
            Some((true, vec!["192.0.2.1".into(), "2001:db8::1".into()]))
        );
        assert!(
            parse_metrics_export(&json!({ "enabled": true, "allow": ["2001:DB8::1"] })).is_none()
        );
        assert!(parse_error_reporting(&default_error_reporting()).is_some());
        assert!(
            parse_error_reporting(&json!({ "dsn": null, "environment": "Prod", "sampleRate": 1 }))
                .is_none()
        );
    }
}
