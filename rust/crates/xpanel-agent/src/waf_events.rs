//! What the attack rules of the websites matched, read from the engine's own log: only the lines
//! written since the last time, and of them neither the query, the cookies nor the body, which may
//! hold a customer's data.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::ports::DomainRecord;
use crate::protection_history::{Hour, NGINX_GATES, WafHit, gate_of};
use crate::state_store::{atomic_write_json, read_json_if_exists};

// shortcut: a flood that writes more than this in a minute is counted by its last part.
const READ_MAX: u64 = 4 << 20;
const PATH_MAX: usize = 200;

/// One request that rules matched.
pub struct Seen {
    pub hit: WafHit,
    /// Every rule but the ones that only add up.
    pub matched: Vec<Matched>,
}

pub struct Matched {
    pub rule: u32,
    /// The part of the request, as in `ARGS:text`; `None` where the rule names none that an
    /// exception can.
    pub field: Option<String>,
    pub message: String,
}

/// The part of the request a message of the engine names. A rule that uses libinjection names it
/// only in the data the rule set writes.
fn field_of(details: &Value) -> Option<String> {
    let matched = details["match"].as_str().unwrap_or_default();
    let field = if matched.starts_with("detected ") {
        let data = details["data"].as_str()?;
        data.split_once(" found within ")?.1.split_once(": ")?.0
    } else {
        matched
            .split_once("against variable `")?
            .1
            .split_once('\'')?
            .0
    };
    xpanel_state::validate::is_waf_field(field).then(|| field.to_owned())
}

/// How far the log was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    inode: u64,
    offset: u64,
}

/// The group of attacks a rule belongs to: the core rule set numbers its rules by it.
pub fn kind_of(rule: u32) -> &'static str {
    match rule / 1000 {
        913 => "scanner",
        911 | 920..=922 => "protocol",
        930 | 931 => "file",
        932 => "command",
        933 => "php",
        934 | 944 => "script",
        941 => "browser",
        942 => "database",
        943 => "session",
        950..=954 => "leak",
        _ => "other",
    }
}

/// The rules that add up what the others found and stop the request.
fn decides(rule: u32) -> bool {
    matches!(rule / 1000, 949 | 959 | 980)
}

/// The site each name belongs to: an alias answers as the site it stands for.
pub fn sites(domains: &[DomainRecord]) -> BTreeMap<String, String> {
    domains
        .iter()
        .map(|d| {
            let site = domains
                .iter()
                .find(|p| {
                    d.kind == xpanel_core::DomainKind::Alias && d.parent_id.as_ref() == Some(&p.id)
                })
                .unwrap_or(d);
            (d.name.to_ascii_lowercase(), site.name.clone())
        })
        .collect()
}

/// The site of a `Host` header; `None` for a name no site has.
fn site_of<'a>(sites: &'a BTreeMap<String, String>, host: &str) -> Option<&'a String> {
    let host = host.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or_default();
    // A name of the site itself, then the one its wildcard covers.
    sites
        .get(host)
        .or_else(|| sites.get(host.split_once('.')?.1))
}

fn hit(line: &str, sites: &BTreeMap<String, String>, now: &str) -> Option<Seen> {
    let doc: Value = serde_json::from_str(line).ok()?;
    let seen = &doc["transaction"];
    let request = &seen["request"];
    let host = request["headers"]
        .as_object()?
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))?
        .1
        .as_str()?;
    let site = site_of(sites, host)?.clone();
    let mut matched: Vec<Matched> = seen["messages"]
        .as_array()?
        .iter()
        .filter_map(|m| {
            let message = m["message"].as_str().unwrap_or_default();
            Some(Matched {
                rule: m["details"]["ruleId"].as_str()?.parse().ok()?,
                field: field_of(&m["details"]),
                message: message.chars().take(PATH_MAX).collect(),
            })
        })
        .collect();
    let first = matched
        .iter()
        .find(|m| !decides(m.rule))
        .or_else(|| matched.first())?;
    let engine_stops = seen["producer"]["secrules_engine"] == "Enabled";
    let refused = seen["response"]["http_code"]
        .as_u64()
        .is_some_and(|c| c >= 400);
    let stopped =
        engine_stops && refused && matched.iter().any(|m| decides(m.rule) || m.rule < 900_000);
    let uri = request["uri"].as_str().unwrap_or("/");
    let hit = WafHit {
        site,
        path: uri
            .split(['?', '#'])
            .next()
            .unwrap_or("/")
            .chars()
            .filter(|c| !c.is_control())
            .take(PATH_MAX)
            .collect(),
        method: request["method"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(12)
            .collect(),
        address: seen["client_ip"]
            .as_str()?
            .parse::<std::net::IpAddr>()
            .ok()?
            .to_string(),
        country: None,
        rule: first.rule,
        field: first.field.clone(),
        message: first.message.clone(),
        kind: kind_of(first.rule).to_owned(),
        stopped,
        hits: 1,
        last: now.to_owned(),
    };
    matched.retain(|m| !decides(m.rule));
    Some(Seen { hit, matched })
}

/// The whole lines from byte `from` on, how far they reach, and whether some were passed over.
fn lines(file: &mut std::fs::File, from: u64, size: u64) -> std::io::Result<(Vec<u8>, Mark, bool)> {
    let start = from.max(size.saturating_sub(READ_MAX));
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(size - start).read_to_end(&mut bytes)?;
    // A line still being written waits for the next time.
    bytes.truncate(
        bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1),
    );
    let mark = Mark {
        inode: file.metadata()?.ino(),
        offset: start + bytes.len() as u64,
    };
    Ok((bytes, mark, start > from))
}

/// What was written to `log` since the mark in `mark`. The first time only marks the end: older
/// lines belong to no hour that is known.
pub fn read_new(
    log: &Path,
    mark: &Path,
    sites: &BTreeMap<String, String>,
    now: &str,
) -> Result<Vec<Seen>> {
    let Ok(mut file) = std::fs::File::open(log) else {
        return Ok(Vec::new());
    };
    let unread =
        |e: std::io::Error| xpanel_err(ErrorCode::ServiceUnavailable, format!("rule log: {e}"));
    let meta = file.metadata().map_err(unread)?;
    let last: Option<Mark> = read_json_if_exists(mark).unwrap_or_default();
    let from = match last {
        None => meta.len(),
        Some(last) if last.inode == meta.ino() && last.offset <= meta.len() => last.offset,
        // A rotated log starts again from its first line.
        Some(_) => 0,
    };
    let (bytes, next, skipped) = lines(&mut file, from, meta.len()).map_err(unread)?;
    if last != Some(next) {
        if let Some(dir) = mark.parent() {
            std::fs::create_dir_all(dir).map_err(unread)?;
        }
        atomic_write_json(mark, &next, 0o600)?;
    }
    Ok(bytes
        .split(|b| *b == b'\n')
        .skip(usize::from(skipped))
        .filter_map(|line| hit(&String::from_utf8_lossy(line), sites, now))
        .collect())
}

/// Different refusals one minute keeps as rows; the counters count every one.
const REFUSED_ROWS: usize = 4096;
const REFUSED_LINE: u64 = 16 << 10;

/// Counts what nginx refused on its own into `hour` and empties its log, so a flood fills no disk.
/// A line: the reason, the address, the method, the host and the path.
// shortcut: lines nginx writes between the last read and the cut are not counted.
pub fn take_refused(
    log: &Path,
    sites: &BTreeMap<String, String>,
    now: &str,
    hour: &mut Hour,
) -> Result<()> {
    let unread = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("the list of refused requests could not be read: {e}"),
        )
    };
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(log) else {
        return Ok(());
    };
    let mut reader = BufReader::with_capacity(256 << 10, &file);
    let mut rows: BTreeMap<(String, String, String, String), WafHit> = BTreeMap::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(REFUSED_LINE)
            .read_until(b'\n', &mut line)
            .map_err(unread)?
            == 0
        {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let mut parts = text.trim_end().splitn(5, ' ');
        let mut part = || parts.next().unwrap_or_default();
        let (reason, address, method, host, path) = (part(), part(), part(), part(), part());
        if !NGINX_GATES.contains(&reason) {
            continue;
        }
        *hour.gates.entry(gate_of(reason).to_owned()).or_default() += 1;
        let (Some(site), Ok(address)) = (site_of(sites, host), address.parse::<std::net::IpAddr>())
        else {
            continue;
        };
        let path: String = path.chars().take(PATH_MAX).collect();
        let key = (reason.to_owned(), address.to_string(), site.clone(), path);
        if rows.len() >= REFUSED_ROWS && !rows.contains_key(&key) {
            continue;
        }
        let (kind, address, site, path) = key.clone();
        rows.entry(key)
            .or_insert_with(|| WafHit {
                site,
                path,
                method: method.chars().take(12).collect(),
                address,
                country: None,
                rule: 0,
                field: None,
                message: String::new(),
                kind,
                stopped: true,
                hits: 0,
                last: now.to_owned(),
            })
            .hits += 1;
    }
    file.set_len(0).map_err(unread)?;
    let mut rows: Vec<WafHit> = rows.into_values().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.hits));
    rows.truncate(ROWS_KEPT);
    hour.waf.extend(rows);
    Ok(())
}

/// More than an hour keeps would only be thrown away again.
const ROWS_KEPT: usize = 500;

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn line(host: &str, engine: &str, code: u16, rules: &[&str]) -> String {
        let messages: Vec<Value> = rules
            .iter()
            .map(|r| json!({ "message": format!("rule {r}"), "details": {
                "ruleId": r, "data": "Matched Data: private found within ARGS:card: private",
                "match": "Matched \"Operator `Rx' with parameter `x' against variable `ARGS:card' (Value: `private' )",
            } }))
            .collect();
        let doc = json!({ "transaction": {
            "client_ip": "192.0.2.9", "request": { "method": "GET", "uri": "/shop/item?card=private",
                "headers": { "host": host } },
            "response": { "http_code": code }, "producer": { "secrules_engine": engine }, "messages": messages
        }});
        format!("{doc}\n")
    }

    #[test]
    fn a_line_becomes_a_hit_without_the_words_of_the_request() {
        let sites = BTreeMap::from([("shop.test".to_owned(), "shop.test".to_owned())]);
        let read = |line: &str| Some(hit(line.trim(), &sites, "2026-12-30T10:00:00Z")?.hit);
        let stopped = read(&line(
            "www.shop.test:443",
            "Enabled",
            403,
            &["942100", "949110"],
        ))
        .unwrap();
        assert_eq!(
            (stopped.rule, stopped.kind.as_str(), stopped.stopped),
            (942_100, "database", true)
        );
        assert_eq!(
            (stopped.site.as_str(), stopped.path.as_str()),
            ("shop.test", "/shop/item")
        );
        assert_eq!(stopped.field.as_deref(), Some("ARGS:card"));
        assert!(!serde_json::to_string(&stopped).unwrap().contains("private"));
        // The site's own 403 after a warning stopped nothing by rule.
        assert!(
            !read(&line("shop.test", "Enabled", 403, &["942100"]))
                .unwrap()
                .stopped
        );
        assert!(
            !read(&line(
                "shop.test",
                "DetectionOnly",
                200,
                &["942100", "949110"]
            ))
            .unwrap()
            .stopped
        );
        assert!(read(&line("made-up.test", "Enabled", 403, &["942100"])).is_none());
        assert!(read("{broken").is_none());
    }

    #[test]
    fn a_rule_names_the_part_of_the_request_it_matched() {
        let of = |matched: &str, data: &str| field_of(&json!({ "match": matched, "data": data }));
        assert_eq!(
            of(
                "detected SQLi using libinjection.",
                "Matched Data: s&1c found within ARGS:note: text",
            )
            .as_deref(),
            Some("ARGS:note")
        );
        // A part an exception cannot name, or one a visitor made up.
        assert_eq!(of("… against variable `REQUEST_URI' (", ""), None);
        assert_eq!(of("… against variable `ARGS:a b;c' (", ""), None);
        assert_eq!(of("", ""), None);
    }

    #[test]
    fn what_nginx_refused_is_counted_once_and_its_log_emptied() {
        let log = std::env::temp_dir().join(format!("xpanel-refused-{}", uuid::Uuid::new_v4()));
        let sites = BTreeMap::from([("shop.test".to_owned(), "shop.test".to_owned())]);
        std::fs::write(
            &log,
            "speed 192.0.2.9 GET www.shop.test /a\nspeed 192.0.2.9 GET www.shop.test /a\n\
             listed 2001:db8::1 POST shop.test /login\nspeed 192.0.2.7 GET made-up.test /\n- x\n",
        )
        .unwrap();
        let mut hour = Hour::default();
        take_refused(&log, &sites, "now", &mut hour).unwrap();
        assert_eq!(
            hour.gates,
            [("speed".to_owned(), 3), ("listed".to_owned(), 1)].into()
        );
        let rows: Vec<_> = hour
            .waf
            .iter()
            .map(|r| (r.gate(), r.path.as_str(), r.hits))
            .collect();
        assert_eq!(rows, [("speed", "/a", 2), ("listed", "/login", 1)]);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        std::fs::remove_file(&log).unwrap();
        take_refused(&log, &sites, "now", &mut hour).unwrap();
    }

    #[test]
    fn only_new_whole_lines_are_read_once() {
        let dir = std::env::temp_dir().join(format!("xpanel-waf-events-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let (log, mark) = (dir.join("audit.log"), dir.join("mark.json"));
        let sites = BTreeMap::from([("shop.test".to_owned(), "shop.test".to_owned())]);
        let one = line("shop.test", "Enabled", 403, &["942100", "949110"]);
        std::fs::write(&log, &one).unwrap();
        let read = || read_new(&log, &mark, &sites, "now").unwrap().len();
        assert_eq!(read(), 0);
        let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(format!("{one}{}", &one[..40]).as_bytes())
            .unwrap();
        assert_eq!((read(), read()), (1, 0));
        file.write_all(&one.as_bytes()[40..]).unwrap();
        assert_eq!(read(), 1);
        // Rotated in place, then read from its start.
        file.set_len(0).unwrap();
        std::fs::write(&log, &one).unwrap();
        assert_eq!(read(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
