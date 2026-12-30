//! How an intruder got into a website, as far as its visitor log tells, and what closes the way.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::Result;
use xpanel_os::types::SiteDenyRule;

use super::{Found, Record, iso_of, joined, site_of};
use crate::log_security::{read_tail, site_log};
use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};

/// The end of the log that is read, of the running file and of the one before it.
const LOG_MAX: u64 = 64 << 20;
/// A file appears when the request that brought it ends, so the request is a little earlier.
const BEFORE: i64 = 120;
const AFTER: i64 = 5;
const REQUESTS: usize = 3;
const OPENED: usize = 5;
/// The endings under which a web server starts PHP.
const PROGRAMS: [&str; 7] = ["php", "php3", "php4", "php5", "php7", "phtml", "phar"];

/// One line of a site's visitor log, its address without what follows the `?`.
struct Visit {
    at: i64,
    ip: String,
    method: String,
    path: String,
    status: u64,
}

fn visit(line: &str) -> Option<Visit> {
    let line: Value = serde_json::from_str(line).ok()?;
    let text = |key: &str| line[key].as_str().map(str::to_owned);
    let at = OffsetDateTime::parse(line["time"].as_str()?, &Rfc3339).ok()?;
    Some(Visit {
        at: at.unix_timestamp(),
        ip: text("ip")?,
        method: text("method")?,
        path: text("uri")?.split('?').next()?.chars().take(300).collect(),
        status: line["status"].as_u64()?,
    })
}

/// The requests that may have brought the first file: one that sends something in, or opens a
/// program that is not one of the site's usual pages, the closest first.
fn suspects(visits: &[Visit], first: i64) -> Vec<Value> {
    let near = |v: &&Visit| (first - BEFORE..=first + AFTER).contains(&v.at);
    let mut sent: BTreeMap<(&str, &str, &str), (&Visit, usize)> = BTreeMap::new();
    for v in visits.iter().filter(near) {
        if matches!(v.method.as_str(), "GET" | "HEAD" | "OPTIONS") || v.status >= 400 {
            continue;
        }
        let kept = sent.entry((&v.method, &v.path, &v.ip)).or_insert((v, 0));
        kept.1 += 1;
        kept.0 = v;
    }
    let mut all: Vec<(&Visit, usize)> = sent.into_values().collect();
    all.sort_by_key(|(v, _)| (first - v.at).abs());
    all.into_iter()
        .take(REQUESTS)
        .map(|(v, times)| {
            json!({ "kind": "request", "at": iso_of(v.at), "method": v.method, "path": v.path,
                "ip": v.ip, "times": times })
        })
        .collect()
}

/// The files of the intruder that were opened afterwards.
fn opened(visits: &[Visit], files: &BTreeSet<String>) -> Vec<Value> {
    let mut all: BTreeMap<&str, (i64, usize, BTreeSet<&str>)> = BTreeMap::new();
    for v in visits.iter().filter(|v| v.status < 400) {
        if files.contains(v.path.trim_start_matches('/')) {
            let entry = all.entry(&v.path).or_insert((v.at, 0, BTreeSet::new()));
            entry.1 += 1;
            entry.2.insert(&v.ip);
        }
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|(_, (_, times, _))| std::cmp::Reverse(*times));
    all.into_iter()
        .take(OPENED)
        .map(|(path, (at, times, visitors))| {
            json!({ "kind": "opened", "at": iso_of(at), "path": path, "times": times,
                "visitors": visitors.len() })
        })
        .collect()
}

fn visits(path: &str, site: &str, since: i64) -> Result<(Vec<Visit>, bool)> {
    let mut all = Vec::new();
    let mut oldest = None;
    for path in [format!("{path}.1"), path.to_owned()] {
        let tail = read_tail(std::path::Path::new(&path), site, LOG_MAX)?;
        let first = tail.text.lines().find_map(visit).map(|v| v.at);
        oldest = oldest.or(first);
        all.extend(
            tail.text
                .lines()
                .filter_map(visit)
                .filter(|v| v.at >= since),
        );
    }
    Ok((all, oldest.is_some_and(|at| at <= since)))
}

/// The address of the pictures of a WordPress: its folder as the website serves it.
fn uploads_of(acc: &AccountRecord, domain: &DomainRecord, root: &str, install: &str) -> String {
    let served = super::root_of(acc, domain).unwrap_or_default();
    let install = joined(root, install);
    let inside = install.strip_prefix(&served).unwrap_or_default();
    let inside = inside.trim_matches('/');
    format!("/{}", joined(inside, "wp-content/uploads"))
}

/// Whether the website already refuses programs from `folder`.
fn is_closed(domain: &DomainRecord, folder: &str) -> bool {
    let rules = domain.site.as_ref().and_then(|s| s.deny_rules.as_ref());
    let around = |r: &SiteDenyRule| {
        r.directory == "/"
            || folder == r.directory
            || folder.starts_with(&format!("{}/", r.directory))
    };
    rules
        .into_iter()
        .flatten()
        .any(|r| around(r) && PROGRAMS.iter().all(|e| r.extensions.iter().any(|x| x == e)))
}

/// What happened, oldest first, and the steps that close the way.
pub(super) fn read(
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
) -> Result<Value> {
    let record = Record::read(&acc.account.id)?;
    let here =
        |f: &Found| site_of(snapshot, acc, &f.root, &f.path).is_some_and(|d| d.id == domain.id);
    let known = record
        .found
        .iter()
        .chain(record.originals.iter().map(|o| &o.found));
    let known: Vec<&Found> = known.filter(|f| here(f) && f.changed_at > 0).collect();
    // What nobody has judged yet must not move the beginning to an honest change.
    let certain: Vec<&&Found> = known.iter().filter(|f| f.certain).collect();
    let beginning = if certain.is_empty() {
        known.iter().map(|f| f.changed_at).min()
    } else {
        certain.iter().map(|f| f.changed_at).min()
    };
    let (mut events, mut log_reaches) = (Vec::new(), false);
    if let Some(first) = beginning {
        let mut days: BTreeMap<i64, BTreeSet<&str>> = BTreeMap::new();
        for f in &known {
            days.entry(f.changed_at).or_default().insert(&f.path);
        }
        for (at, paths) in &days {
            events.push(json!({ "kind": "appeared", "at": iso_of(*at),
                "path": paths.first(), "times": paths.len() }));
        }
        let log = site_log(snapshot, &domain.id, false)?;
        let (visits, reaches) = visits(&log.path, &log.site, first - BEFORE)?;
        log_reaches = reaches;
        events.extend(suspects(&visits, first));
        let files: BTreeSet<String> = known.iter().map(|f| f.path.clone()).collect();
        events.extend(opened(&visits, &files));
    }
    let cleaned: BTreeMap<&str, usize> = record
        .originals
        .iter()
        .filter(|o| here(&o.found) && o.way != "updated")
        .fold(BTreeMap::new(), |mut all, o| {
            *all.entry(o.at.as_str()).or_default() += 1;
            all
        });
    if let (Some(at), times @ 1..) = (cleaned.keys().next_back(), cleaned.values().sum::<usize>()) {
        events.push(json!({ "kind": "cleaned", "at": at, "times": times }));
    }
    events.sort_by_key(|e| e["at"].as_str().unwrap_or_default().to_owned());

    let mine = |root: &str, path: &str| {
        let inside = format!("{path}/index.php");
        site_of(snapshot, acc, root, inside.trim_start_matches('/'))
            .is_some_and(|d| d.id == domain.id)
    };
    let programs = record.programs.iter().filter(|p| mine(&p.root, &p.install));
    let (mut old, mut installs) = (Vec::new(), BTreeSet::new());
    for p in programs {
        installs.insert((p.root.as_str(), p.install.as_str()));
        if p.is_old() {
            old.push(
                json!({ "step": "update", "install": p.install, "slug": p.slug,
                "name": p.name, "version": p.version, "newest": p.newest }),
            );
        }
    }
    let mut steps = old;
    for (root, install) in installs {
        let folder = uploads_of(acc, domain, root, install);
        steps.push(
            json!({ "step": "media", "domainId": domain.id, "accountId": domain.account_id,
            "directory": folder, "extensions": PROGRAMS, "done": is_closed(domain, &folder) }),
        );
        let renewed = record.renewed.get(&joined(root, install));
        let later = |at: &&String| beginning.and_then(iso_of).is_some_and(|b| **at > b);
        steps.push(json!({ "step": "keys", "install": install,
            "done": renewed.filter(later).is_some() }));
    }
    Ok(
        json!({ "domain": domain.name, "events": events, "steps": steps,
        "logReaches": log_reaches }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(time: &str, method: &str, uri: &str, status: u16, ip: &str) -> Visit {
        let line = json!({ "time": time, "ip": ip, "method": method, "uri": uri,
            "status": status });
        visit(&line.to_string()).unwrap()
    }

    #[test]
    fn the_request_that_sent_something_in_just_before_is_the_suspect() {
        let first = OffsetDateTime::parse("2026-12-27T02:14:30Z", &Rfc3339)
            .unwrap()
            .unix_timestamp();
        let visits = [
            line(
                "2026-12-27T02:00:00+00:00",
                "POST",
                "/early",
                200,
                "192.0.2.1",
            ),
            line(
                "2026-12-27T03:14:20+01:00",
                "POST",
                "/form.php?a=1",
                200,
                "192.0.2.2",
            ),
            line("2026-12-27T02:14:25+00:00", "GET", "/", 200, "192.0.2.3"),
            line(
                "2026-12-27T02:14:26+00:00",
                "POST",
                "/no.php",
                403,
                "192.0.2.3",
            ),
            line(
                "2026-12-27T02:20:00+00:00",
                "GET",
                "/up/image.php?x",
                200,
                "192.0.2.2",
            ),
            line(
                "2026-12-27T02:21:00+00:00",
                "POST",
                "/up/image.php",
                200,
                "192.0.2.4",
            ),
            line(
                "2026-12-27T02:22:00+00:00",
                "GET",
                "/up/other.php",
                404,
                "192.0.2.4",
            ),
        ];
        let got = suspects(&visits, first);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["path"], "/form.php");
        let files = BTreeSet::from(["up/image.php".to_owned(), "up/other.php".to_owned()]);
        let got = opened(&visits, &files);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (&got[0]["times"], &got[0]["visitors"]),
            (&json!(2), &json!(2))
        );
        assert_eq!(got[0]["at"], "2026-12-27T02:20:00Z");
    }
}
