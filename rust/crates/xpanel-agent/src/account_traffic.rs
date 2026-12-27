//! The account's traffic monitor: the newest part of one site's access log, summed by day, by
//! client address and by user agent, with the pages the site takes longest to answer. The log is the site's own, written by nginx in the account's
//! log folder, so no request of another account is ever read.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;

use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::log_security::{LogTail, read_tail, site_log};
use crate::ports::{AccountRecord, now_iso_millis_utc};
use crate::routes::AgentAppState;

/// About 12000 requests.
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
const RECENT_REQUESTS: usize = 50;
const TOP_ROWS: usize = 20;
const MAX_DAYS: usize = 31;

/// The fields of one `xpanel_metrics` line this page reads.
#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow)]
    time: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    ip: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    method: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    uri: std::borrow::Cow<'a, str>,
    status: u16,
    body_bytes: u64,
    #[serde(borrow, default)]
    agent: std::borrow::Cow<'a, str>,
    #[serde(borrow, default)]
    upstream_time: std::borrow::Cow<'a, str>,
}

#[derive(Default, Clone, Copy)]
struct Sum {
    requests: u64,
    bytes: u64,
    errors: u64,
}

impl Sum {
    fn add(&mut self, line: &Line<'_>) {
        self.requests += 1;
        self.bytes = self.bytes.saturating_add(line.body_bytes);
        self.errors += u64::from(line.status >= 400);
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The busiest rows first, then the largest, then by name.
fn top<K: Ord + Hash>(sums: HashMap<K, Sum>) -> Vec<(K, Sum)> {
    let mut rows: Vec<(K, Sum)> = sums.into_iter().collect();
    rows.sort_by(|(ka, a), (kb, b)| {
        (b.requests, b.bytes)
            .cmp(&(a.requests, a.bytes))
            .then_with(|| ka.cmp(kb))
    });
    rows.truncate(TOP_ROWS);
    rows
}

/// How long the site itself worked on a request, in milliseconds; none for an answer from the
/// cache. nginx lists one time for each server it asked: `0.120, 0.004 : 0.300`.
fn answer_ms(upstream: &str) -> Option<u64> {
    let times = upstream
        .split([',', ':'])
        .filter_map(|t| t.trim().parse().ok());
    let sum = times.reduce(|a: f64, b: f64| a + b)?;
    sum.is_finite().then_some((sum * 1000.0).round() as u64)
}

/// The page of a request: its path without the query, one row for all numbers and long
/// identifiers in the same place.
fn page(uri: &str) -> String {
    let path = uri.split('?').next().unwrap_or_default();
    let segment = |s: &str| {
        let id = s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            && (s.bytes().all(|b| b.is_ascii_digit()) || s.len() >= 16);
        if id && !s.is_empty() { "*" } else { s }.to_owned()
    };
    clip(
        &path.split('/').map(segment).collect::<Vec<_>>().join("/"),
        512,
    )
}

/// The slowest pages first: half of the requests took up to `typicalMs`, 19 of 20 up to `slowMs`.
fn slowest(times: HashMap<(String, String), Vec<u64>>) -> Vec<Value> {
    let mut rows: Vec<_> = times
        .into_iter()
        .map(|((method, path), mut ms)| {
            ms.sort_unstable();
            let at = |part: usize| ms[(ms.len() * part).div_ceil(100).max(1) - 1];
            (at(95), at(50), ms.len(), method, path)
        })
        .collect();
    rows.sort_by(|a, b| (b.0, b.2, &a.3, &a.4).cmp(&(a.0, a.2, &b.3, &b.4)));
    rows.truncate(TOP_ROWS);
    rows.into_iter()
        .map(|(slow, typical, requests, method, path)| {
            json!({
                "method": method, "path": path, "requests": requests,
                "typicalMs": typical, "slowMs": slow,
            })
        })
        .collect()
}

fn utc(time: &str) -> Option<String> {
    let at = OffsetDateTime::parse(time, &Rfc3339).ok()?;
    Some(crate::server_health::iso_millis(
        at.to_offset(time::UtcOffset::UTC),
    ))
}

/// The sums and newest requests of a log tail.
fn summarize(tail: &LogTail) -> Value {
    let (mut total, mut error5xx, mut unparsed) = (Sum::default(), 0u64, 0u64);
    let mut by_ip: HashMap<String, Sum> = HashMap::new();
    let mut by_agent: HashMap<String, Sum> = HashMap::new();
    let mut by_page: HashMap<(String, String), Vec<u64>> = HashMap::new();
    let mut by_day: BTreeMap<String, (Sum, HashSet<String>)> = BTreeMap::new();
    let mut recent = std::collections::VecDeque::with_capacity(RECENT_REQUESTS);
    for raw in tail.text.lines().filter(|l| !l.trim().is_empty()) {
        let parsed = serde_json::from_str::<Line<'_>>(raw).ok();
        let Some((line, time)) = parsed.and_then(|l| utc(&l.time).map(|at| (l, at))) else {
            unparsed += 1;
            continue;
        };
        let ip = clip(&line.ip, 64);
        let agent = match clip(&line.agent, 256) {
            a if a.is_empty() => "-".to_owned(),
            a => a,
        };
        total.add(&line);
        error5xx += u64::from(line.status >= 500);
        let day = by_day.entry(time[..10].to_owned()).or_default();
        day.0.add(&line);
        // A site with request logging off keeps only sizes and statuses, with "-" as the address.
        if ip == "-" {
            continue;
        }
        day.1.insert(ip.clone());
        by_ip.entry(ip.clone()).or_default().add(&line);
        by_agent.entry(agent.clone()).or_default().add(&line);
        // A WebSocket's time is how long it stayed open.
        if let Some(ms) = answer_ms(&line.upstream_time).filter(|_| line.status != 101) {
            let key = (clip(&line.method, 16), page(&line.uri));
            by_page.entry(key).or_default().push(ms);
        }
        if recent.len() == RECENT_REQUESTS {
            recent.pop_back();
        }
        recent.push_front(json!({
            "time": time, "method": clip(&line.method, 16), "path": clip(&line.uri, 512),
            "status": line.status, "bytes": line.body_bytes, "ip": ip, "agent": agent,
        }));
    }
    // No address in the log means the visitors are unknown, not none.
    let visitors = |requests: u64, ips: usize| (requests == 0 || ips > 0).then_some(ips);
    let skip = by_day.len().saturating_sub(MAX_DAYS);
    json!({
        "summary": {
            "totalRequests": total.requests,
            "uniqueVisitors": visitors(total.requests, by_ip.len()),
            "totalBytes": total.bytes, "error5xx": error5xx,
            "truncated": !tail.complete, "unparsedLines": unparsed, "fileExists": tail.exists,
        },
        "dailyVisitors": by_day.iter().skip(skip).map(|(date, (sum, ips))| json!({
            "date": date, "uniqueVisitors": visitors(sum.requests, ips.len()),
            "requests": sum.requests, "bytes": sum.bytes,
        })).collect::<Vec<_>>(),
        "recentRequests": recent,
        "slowPages": slowest(by_page),
        "topUserAgents": top(by_agent).into_iter().map(|(agent, s)| json!({
            "agent": agent, "requests": s.requests, "bytes": s.bytes,
        })).collect::<Vec<_>>(),
        "topClientIps": top(by_ip).into_iter().map(|(ip, s)| json!({
            "ip": ip, "requests": s.requests, "bytes": s.bytes, "errors": s.errors,
        })).collect::<Vec<_>>(),
    })
}

/// `GET /accounts/{username}/traffic-monitor?domain=`: one site of the account, its primary
/// domain unless another one is named. The API adds the account's IP blocks.
pub fn view(state: &AgentAppState, acc: &AccountRecord, domain: Option<&str>) -> Result<Value> {
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let names: Vec<&str> = domains.iter().map(|d| d.name.as_str()).collect();
    let selected = match domain {
        Some(name) => Some(
            domains
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name.trim()))
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found"))?,
        ),
        None => domains
            .iter()
            .find(|d| d.name == acc.account.primary_domain)
            .or_else(|| domains.first()),
    };
    let mut view = match selected {
        Some(d) => {
            let log = site_log(&state.store.read_snapshot()?, &d.id, false)?;
            let path = std::path::Path::new(&log.path);
            summarize(&read_tail(path, &log.site, MAX_LOG_BYTES)?)
        }
        None => json!({
            "summary": null, "dailyVisitors": [], "recentRequests": [], "topUserAgents": [],
            "topClientIps": [], "slowPages": [],
        }),
    };
    view["context"] = json!({
        "username": acc.account.username, "domain": selected.map(|d| &d.name), "domains": names,
    });
    view["state"] = json!(if selected.is_some() {
        "read"
    } else {
        "no_domains"
    });
    view["observedAt"] = json!(now_iso_millis_utc());
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(time: &str, ip: &str, uri: &str, status: u16, bytes: u64) -> String {
        json!({
            "time": time, "host": "alice.test", "ip": ip, "method": "GET", "uri": uri,
            "status": status, "body_bytes": bytes, "bytes": bytes + 200, "request_bytes": 80,
            "referer": "-", "agent": "curl/8 \"quoted\""
        })
        .to_string()
    }

    fn tail(lines: &[String]) -> LogTail {
        LogTail {
            exists: true,
            size: 1,
            mtime: None,
            text: lines.join("\n"),
            complete: false,
        }
    }

    #[test]
    fn requests_are_summed_by_day_client_and_agent() {
        let v = summarize(&tail(&[
            // 01:30 at +02:00 is still the day before in UTC.
            line("2026-12-18T01:30:00+02:00", "203.0.113.7", "/a", 200, 10),
            line("2026-12-18T10:00:00+00:00", "203.0.113.7", "/b", 404, 20),
            "not json".into(),
            line("yesterday", "203.0.113.7", "/c", 200, 1),
            line("2026-12-18T11:00:00+00:00", "2001:db8::1", "/d", 502, 30),
        ]));
        assert_eq!(
            v["summary"],
            json!({
                "totalRequests": 3, "uniqueVisitors": 2, "totalBytes": 60, "error5xx": 1,
                "truncated": true, "unparsedLines": 2, "fileExists": true,
            })
        );
        assert_eq!(
            v["dailyVisitors"],
            json!([
                { "date": "2026-12-17", "uniqueVisitors": 1, "requests": 1, "bytes": 10 },
                { "date": "2026-12-18", "uniqueVisitors": 2, "requests": 2, "bytes": 50 },
            ])
        );
        assert_eq!(
            v["topClientIps"][0],
            json!({ "ip": "203.0.113.7", "requests": 2, "bytes": 30, "errors": 1 })
        );
        assert_eq!(v["topUserAgents"][0]["requests"], 3);
        assert_eq!(v["recentRequests"][0]["path"], "/d");
        assert_eq!(v["recentRequests"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn the_slowest_pages_come_first_and_one_page_is_one_row() {
        let timed = |uri: &str, upstream: &str| {
            let mut row: Value =
                serde_json::from_str(&line("2026-12-18T10:00:00Z", "203.0.113.7", uri, 200, 1))
                    .unwrap();
            row["upstream_time"] = json!(upstream);
            row.to_string()
        };
        let mut lines: Vec<String> = (0..19)
            .map(|i| timed(&format!("/order/{i}?token=secret{i}"), "0.100"))
            .collect();
        lines.push(timed("/order/77", "0.500, 0.250"));
        lines.push(timed("/report", "2.0005"));
        lines.push(timed("/file/3f2504e0-4f89-11d3-9a0c-0305e82c3301", "0.010"));
        lines.push(timed("/deadbeef", "0.020"));
        let mut socket: Value = serde_json::from_str(&timed("/chat", "900.0")).unwrap();
        socket["status"] = json!(101);
        lines.push(socket.to_string());
        // An answer from the cache, and one nobody was asked for.
        lines.push(timed("/cached", "-"));
        lines.push(timed("/static.css", ""));
        let v = summarize(&tail(&lines));
        assert_eq!(
            v["slowPages"],
            json!([
                { "method": "GET", "path": "/report", "requests": 1, "typicalMs": 2001, "slowMs": 2001 },
                { "method": "GET", "path": "/order/*", "requests": 20, "typicalMs": 100, "slowMs": 100 },
                { "method": "GET", "path": "/deadbeef", "requests": 1, "typicalMs": 20, "slowMs": 20 },
                { "method": "GET", "path": "/file/*", "requests": 1, "typicalMs": 10, "slowMs": 10 },
            ])
        );
        assert_eq!(answer_ms("0.120, 0.004 : 0.300"), Some(424));
    }

    #[test]
    fn a_log_without_addresses_has_unknown_visitors() {
        let v = summarize(&tail(&[line("2026-12-18T10:00:00Z", "-", "-", 200, 5)]));
        assert_eq!(v["summary"]["totalRequests"], 1);
        assert_eq!(v["summary"]["uniqueVisitors"], Value::Null);
        assert_eq!(v["dailyVisitors"][0]["uniqueVisitors"], Value::Null);
        assert_eq!(v["topClientIps"], json!([]));
    }

    #[test]
    fn lists_stay_bounded_on_a_busy_log() {
        let lines: Vec<String> = (0..200)
            .map(|i| {
                line(
                    "2026-12-18T10:00:00Z",
                    &format!("198.51.100.{i}"),
                    "/",
                    200,
                    1,
                )
            })
            .collect();
        let v = summarize(&tail(&lines));
        let len = |k: &str| v[k].as_array().unwrap().len();
        assert_eq!((len("recentRequests"), len("topClientIps")), (50, 20));
        assert_eq!(v["summary"]["uniqueVisitors"], 200);
        assert_eq!(v["recentRequests"][0]["ip"], "198.51.100.199");
    }
}
