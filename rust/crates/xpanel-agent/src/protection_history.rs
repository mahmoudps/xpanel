//! What the protection refused, hour by hour: one small file per hour, kept [`KEEP_DAYS`] days. It
//! is a history and no setting: losing it changes nothing the server does.

use std::collections::BTreeMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const HISTORY_DIR: &str = "/var/lib/xpanel/protection";
pub const KEEP_DAYS: i64 = 30;
/// Rows one hour keeps of each kind, busiest first; the hour's totals count everything.
const ROWS: usize = 500;
/// Values one list of the answer names, and rows it holds.
const TOP: usize = 12;
const ANSWER_ROWS: usize = 300;

/// The gates of the firewall that refuse, in the order a connection meets them.
pub const GATES: [&str; 5] = ["blocked", "known", "flood", "country", "closed"];
/// Connections that reached the firewall at all.
pub const SEEN: &str = "seen";
/// Requests to all websites.
pub const REQUESTS: &str = "requests";
/// What nginx refuses on its own: a visitor of the lists, one past a limit, one without a browser.
pub const NGINX_GATES: [&str; 6] = ["listed", "held", "direct", "crawler", "speed", "check"];

/// An address the firewall refused at one gate and port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub gate: String,
    pub address: String,
    pub port: u16,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    pub hits: u64,
}

/// A request a website rule matched or nginx refused. The request's own words are not kept: they may hold a
/// customer's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafHit {
    pub site: String,
    /// The path without its query, cut to 200 characters.
    pub path: String,
    pub method: String,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The rule that decided, or the first one that matched; 0 where nginx refused.
    pub rule: u32,
    /// The part of the request the rule matched, as in `ARGS:text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
    /// The group of attacks the rule belongs to, as in [`crate::waf_events::kind_of`], or one of
    /// [`NGINX_GATES`].
    pub kind: String,
    /// Stopped, or only written down.
    pub stopped: bool,
    pub hits: u64,
    pub last: String,
}

impl WafHit {
    /// The gate that stopped it, or `watched` where a rule only wrote it down.
    pub fn gate(&self) -> &str {
        match self.kind.as_str() {
            _ if !self.stopped => "watched",
            kind if NGINX_GATES.contains(&kind) => gate_of(kind),
            _ => "rules",
        }
    }
}

/// The gate a refusal of the web server counts under. Who is held off one site, went round the
/// server in front of it, or is a crawler the site keeps out, is refused where the lists are.
pub fn gate_of(kind: &str) -> &str {
    match kind {
        "held" | "direct" | "crawler" => "listed",
        _ => kind,
    }
}

/// The counters and rows of one hour. `gates` holds each gate of the firewall and of the websites,
/// [`SEEN`] and [`REQUESTS`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hour {
    pub gates: BTreeMap<String, u64>,
    pub refusals: Vec<Refusal>,
    pub waf: Vec<WafHit>,
}

impl Hour {
    pub fn is_empty(&self) -> bool {
        self.gates.values().all(|n| *n == 0) && self.refusals.is_empty() && self.waf.is_empty()
    }

    fn add(&mut self, other: Hour) {
        for (gate, hits) in other.gates {
            *self.gates.entry(gate).or_default() += hits;
        }
        for row in other.refusals {
            match self.refusals.iter_mut().find(|r| {
                r.address == row.address
                    && r.port == row.port
                    && r.gate == row.gate
                    && r.protocol == row.protocol
            }) {
                Some(seen) => seen.hits += row.hits,
                None => self.refusals.push(row),
            }
        }
        for row in other.waf {
            match self.waf.iter_mut().find(|r| {
                r.address == row.address
                    && r.rule == row.rule
                    && r.site == row.site
                    && r.path == row.path
                    && r.method == row.method
                    && r.stopped == row.stopped
            }) {
                Some(seen) => {
                    seen.hits += row.hits;
                    seen.last = row.last;
                }
                None => self.waf.push(row),
            }
        }
        self.refusals.sort_by_key(|r| std::cmp::Reverse(r.hits));
        self.refusals.truncate(ROWS);
        self.waf.sort_by_key(|r| std::cmp::Reverse(r.hits));
        self.waf.truncate(ROWS);
    }
}

/// `2026-12-30T14`, in UTC.
fn hour_name(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}",
        at.year(),
        at.month() as u8,
        at.day(),
        at.hour()
    )
}

/// What to look for. Every value given must match.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Query {
    /// Hours back from now; a day when left out.
    pub hours: Option<u32>,
    /// Hours ago the time asked for ended; now when left out.
    pub ago: Option<u32>,
    /// `field:value` of rows to leave out, one on each line.
    pub without: Option<String>,
    pub gate: Option<String>,
    pub address: Option<String>,
    pub country: Option<String>,
    pub port: Option<u16>,
    pub site: Option<String>,
    pub rule: Option<u32>,
    pub kind: Option<String>,
    pub path: Option<String>,
}

impl Query {
    fn leaves_out(&self, field: &str, value: &str) -> bool {
        self.without
            .iter()
            .flat_map(|w| w.lines())
            .any(|line| line.split_once(':') == Some((field, value)))
    }

    fn takes_refusal(&self, row: &Refusal) -> bool {
        self.takes_gate(&row.gate)
            && self.site.is_none()
            && self.rule.is_none()
            && self.kind.is_none()
            && self.path.is_none()
            && !self.leaves_out("address", &row.address)
            && !self.leaves_out("port", &row.port.to_string())
            && !self.leaves_out("country", row.country.as_deref().unwrap_or_default())
            && same(&self.address, &row.address)
            && self.port.is_none_or(|p| p == row.port)
            && same(&self.country, row.country.as_deref().unwrap_or_default())
    }

    fn takes_waf(&self, row: &WafHit) -> bool {
        self.takes_gate(row.gate())
            && self.port.is_none()
            && !self.leaves_out("address", &row.address)
            && !self.leaves_out("country", row.country.as_deref().unwrap_or_default())
            && !self.leaves_out("site", &row.site)
            && !self.leaves_out("kind", &row.kind)
            && !self.leaves_out("path", &row.path)
            && same(&self.address, &row.address)
            && same(&self.site, &row.site)
            && same(&self.kind, &row.kind)
            && same(&self.path, &row.path)
            && self.rule.is_none_or(|r| r == row.rule)
            && same(&self.country, row.country.as_deref().unwrap_or_default())
    }

    /// Whether only the rows can answer; the counters of an hour know its gates and nothing else.
    fn asks_for_rows(&self) -> bool {
        self.address.is_some()
            || self.country.is_some()
            || self.port.is_some()
            || self.site.is_some()
            || self.rule.is_some()
            || self.kind.is_some()
            || self.path.is_some()
            || self
                .without
                .iter()
                .flat_map(|w| w.lines())
                .any(|line| !line.starts_with("gate:"))
    }

    fn takes_gate(&self, gate: &str) -> bool {
        same(&self.gate, gate) && !self.leaves_out("gate", gate)
    }
}

fn same(wanted: &Option<String>, value: &str) -> bool {
    wanted.as_ref().is_none_or(|w| w == value)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counted {
    pub value: String,
    pub hits: u64,
}

/// One column of the picture.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    /// Start of its first hour, UTC.
    pub at: String,
    pub hours: u32,
    pub values: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub hours: u32,
    pub columns: Vec<Column>,
    pub totals: BTreeMap<String, u64>,
    /// The busiest values of each field, by its name in [`Query`].
    pub top: BTreeMap<&'static str, Vec<Counted>>,
    pub refusals: Vec<Refusal>,
    pub waf: Vec<WafHit>,
    /// The sites that met an attack, the most hit first.
    pub sites: Vec<SiteHits>,
}

/// What was stopped or written down on one site.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteHits {
    pub site: String,
    pub hits: u64,
    /// The kind of attack it met most.
    pub kind: String,
    /// The hits of each column.
    pub columns: Vec<u64>,
}

pub struct History {
    dir: PathBuf,
    lock: std::sync::Mutex<()>,
}

impl History {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            lock: std::sync::Mutex::new(()),
        }
    }

    fn path(&self, hour: &str) -> PathBuf {
        self.dir.join(format!("{hour}.json"))
    }

    /// An hour that does not parse is not trusted: its history starts again.
    fn hour(&self, name: &str) -> Hour {
        read_json_if_exists(&self.path(name))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Adds what was counted since the last time, and drops the hours past the time kept.
    pub fn add(&self, now: OffsetDateTime, counted: Hour) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !counted.is_empty() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|e| {
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        format!("the protection history could not be saved: {e}"),
                    )
                })?;
            let name = hour_name(now);
            let mut hour = self.hour(&name);
            hour.add(counted);
            atomic_write_json(&self.path(&name), &hour, 0o600)?;
        }
        let oldest = hour_name(now - Duration::days(KEEP_DAYS));
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let file = entry.file_name();
            let name = file.to_str().and_then(|n| n.strip_suffix(".json"));
            if name.is_some_and(|n| n.len() == oldest.len() && n < oldest.as_str()) {
                std::fs::remove_file(entry.path()).ok();
            }
        }
        Ok(())
    }

    /// The attacks stopped at each website in the `hours` before `now`.
    pub fn stopped(&self, now: OffsetDateTime, hours: i64) -> BTreeMap<String, u64> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut sites = BTreeMap::new();
        for ago in 0..hours {
            let hour = self.hour(&hour_name(now - Duration::hours(ago)));
            for row in hour.waf.into_iter().filter(|row| row.stopped) {
                *sites.entry(row.site).or_default() += row.hits;
            }
        }
        sites
    }

    pub fn read(&self, now: OffsetDateTime, query: &Query) -> Result<Answer> {
        let hours = query.hours.unwrap_or(24);
        let ago = query.ago.unwrap_or(0);
        let kept = KEEP_DAYS as u32 * 24;
        if !(1..=kept).contains(&hours) || ago > kept {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                format!("hours must be 1 to {}", KEEP_DAYS * 24),
            ));
        }
        // A day by the hour, a week by six hours and a month by the day: 24 to 30 columns.
        let step = match hours {
            0..=48 => 1,
            49..=168 => 6,
            _ => 24,
        };
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let start = now - Duration::hours(i64::from(hours) + i64::from(ago) - 1);
        let mut columns = Vec::new();
        let mut totals = BTreeMap::new();
        let mut refusals: BTreeMap<(String, String, u16, String), Refusal> = BTreeMap::new();
        let mut waf: BTreeMap<(String, String, String, u32, bool, String), WafHit> =
            BTreeMap::new();
        let mut sites: BTreeMap<String, SiteHits> = BTreeMap::new();
        for at in (0..hours).step_by(step as usize) {
            let first = start + Duration::hours(i64::from(at));
            let mut column = Column {
                at: format!("{}:00:00Z", hour_name(first)),
                hours: step.min(hours - at),
                ..Default::default()
            };
            for offset in 0..column.hours {
                let hour = self.hour(&hour_name(first + Duration::hours(i64::from(offset))));
                let mut add = |key: &str, hits: u64| {
                    if hits > 0 {
                        *column.values.entry(key.to_owned()).or_default() += hits;
                        *totals.entry(key.to_owned()).or_default() += hits;
                    }
                };
                if !query.asks_for_rows() {
                    let taken = hour.gates.iter().filter(|(gate, _)| query.takes_gate(gate));
                    taken.for_each(|(gate, hits)| add(gate, *hits));
                }
                for row in hour.refusals.into_iter().filter(|r| query.takes_refusal(r)) {
                    if query.asks_for_rows() {
                        add(&row.gate, row.hits);
                    }
                    let key = (
                        row.gate.clone(),
                        row.address.clone(),
                        row.port,
                        row.protocol.clone(),
                    );
                    match refusals.entry(key) {
                        std::collections::btree_map::Entry::Occupied(mut e) => {
                            e.get_mut().hits += row.hits
                        }
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(row);
                        }
                    }
                }
                for row in hour.waf.into_iter().filter(|r| query.takes_waf(r)) {
                    if query.asks_for_rows() {
                        add(row.gate(), row.hits);
                    }
                    let site = sites.entry(row.site.clone()).or_default();
                    site.hits += row.hits;
                    site.columns.resize(columns.len() + 1, 0);
                    site.columns[columns.len()] += row.hits;
                    let key = (
                        row.site.clone(),
                        row.address.clone(),
                        row.path.clone(),
                        row.rule,
                        row.stopped,
                        row.method.clone(),
                    );
                    match waf.entry(key) {
                        std::collections::btree_map::Entry::Occupied(mut e) => {
                            let seen = e.get_mut();
                            seen.hits += row.hits;
                            seen.last = row.last;
                        }
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(row);
                        }
                    }
                }
            }
            columns.push(column);
        }
        let mut refusals: Vec<Refusal> = refusals.into_values().collect();
        let mut waf: Vec<WafHit> = waf.into_values().collect();
        let mut top = BTreeMap::new();
        let names = |rows: &mut dyn Iterator<Item = (String, u64)>| {
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for (value, hits) in rows {
                *counts.entry(value).or_default() += hits;
            }
            let mut list: Vec<Counted> = counts
                .into_iter()
                .map(|(value, hits)| Counted { value, hits })
                .collect();
            list.sort_by_key(|c| std::cmp::Reverse(c.hits));
            list.truncate(TOP);
            list
        };
        let country = |c: &Option<String>| c.clone().unwrap_or_default();
        top.insert(
            "address",
            names(&mut refusals.iter().map(|r| (r.address.clone(), r.hits))),
        );
        top.insert(
            "country",
            names(&mut refusals.iter().map(|r| (country(&r.country), r.hits))),
        );
        top.insert(
            "port",
            names(&mut refusals.iter().map(|r| (r.port.to_string(), r.hits))),
        );
        top.insert(
            "wafAddress",
            names(&mut waf.iter().map(|r| (r.address.clone(), r.hits))),
        );
        top.insert(
            "wafCountry",
            names(&mut waf.iter().map(|r| (country(&r.country), r.hits))),
        );
        top.insert(
            "site",
            names(&mut waf.iter().map(|r| (r.site.clone(), r.hits))),
        );
        top.insert(
            "kind",
            names(&mut waf.iter().map(|r| (r.kind.clone(), r.hits))),
        );
        top.insert(
            "path",
            names(&mut waf.iter().map(|r| (r.path.clone(), r.hits))),
        );
        let mut kinds: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for row in &waf {
            *kinds.entry((&row.site, &row.kind)).or_default() += row.hits;
        }
        for (name, site) in &mut sites {
            site.site.clone_from(name);
            site.columns.resize(columns.len(), 0);
            let of = kinds.iter().filter(|((s, _), _)| s == name);
            if let Some(((_, kind), _)) = of.max_by_key(|(_, hits)| **hits) {
                (*kind).clone_into(&mut site.kind);
            }
        }
        let mut sites: Vec<SiteHits> = sites.into_values().collect();
        sites.sort_by_key(|s| std::cmp::Reverse(s.hits));
        sites.truncate(ANSWER_ROWS);
        refusals.sort_by_key(|r| std::cmp::Reverse(r.hits));
        refusals.truncate(ANSWER_ROWS);
        waf.sort_by(|a, b| b.last.cmp(&a.last));
        waf.truncate(ANSWER_ROWS);
        Ok(Answer {
            hours,
            columns,
            totals,
            top,
            refusals,
            waf,
            sites,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(gate: &str, address: &str, port: u16, hits: u64) -> Refusal {
        Refusal {
            gate: gate.into(),
            address: address.into(),
            port,
            protocol: "tcp".into(),
            country: Some("PS".into()),
            hits,
        }
    }

    fn hour(gate: &str, total: u64, refusals: Vec<Refusal>) -> Hour {
        Hour {
            gates: [(gate.to_owned(), total)].into(),
            refusals,
            ..Default::default()
        }
    }

    #[test]
    fn hours_add_up_and_a_filter_counts_only_its_rows() {
        let dir = std::env::temp_dir().join(format!("xpanel-history-{}", uuid::Uuid::new_v4()));
        let history = History::new(&dir);
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let add = |at, h| history.add(at, h).unwrap();
        add(
            now,
            hour("closed", 10, vec![refusal("closed", "192.0.2.1", 23, 7)]),
        );
        add(
            now,
            hour("closed", 5, vec![refusal("closed", "192.0.2.1", 23, 5)]),
        );
        add(
            now - Duration::hours(3),
            hour("blocked", 4, vec![refusal("blocked", "192.0.2.2", 443, 4)]),
        );

        let all = history.read(now, &Query::default()).unwrap();
        assert_eq!(all.columns.len(), 24);
        assert_eq!(
            all.totals["closed"], 15,
            "the totals hold what no row names"
        );
        assert_eq!(all.columns[23].values["closed"], 15);
        assert_eq!(all.columns[20].values["blocked"], 4);
        assert_eq!(all.refusals[0].hits, 12);
        assert_eq!(
            all.top["country"],
            [Counted {
                value: "PS".into(),
                hits: 16
            }]
        );

        let one = Query {
            address: Some("192.0.2.1".into()),
            ..Default::default()
        };
        let one = history.read(now, &one).unwrap();
        assert_eq!((one.totals["closed"], one.refusals.len()), (12, 1));

        // The three hours before the last one hold only what was refused then.
        let past = Query {
            hours: Some(3),
            ago: Some(1),
            ..Default::default()
        };
        let past = history.read(now, &past).unwrap();
        assert_eq!(past.columns.len(), 3);
        assert_eq!(past.totals, [("blocked".to_owned(), 4)].into());
        let left_out = Query {
            without: Some("port:443\naddress:192.0.2.9".into()),
            ..Default::default()
        };
        let left_out = history.read(now, &left_out).unwrap();
        assert_eq!(left_out.totals, [("closed".to_owned(), 12)].into());

        let month = Query {
            hours: Some(720),
            ..Default::default()
        };
        assert_eq!(history.read(now, &month).unwrap().columns.len(), 30);
        let more = Query {
            hours: Some(721),
            ..Default::default()
        };
        assert!(history.read(now, &more).is_err());

        // A month later the old hours are gone, and a quiet minute writes nothing.
        history
            .add(now + Duration::days(31), Hour::default())
            .unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn every_site_has_its_attacks_over_time() {
        let dir = std::env::temp_dir().join(format!("xpanel-history-{}", uuid::Uuid::new_v4()));
        let history = History::new(&dir);
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let hit = |site: &str, kind: &str, hits| WafHit {
            site: site.into(),
            path: "/".into(),
            method: "GET".into(),
            address: format!("192.0.2.{hits}"),
            country: None,
            rule: 942100,
            field: None,
            message: String::new(),
            kind: kind.into(),
            stopped: true,
            hits,
            last: String::new(),
        };
        for (at, waf) in [
            (now, vec![hit("a.example", "database", 3)]),
            (
                now - Duration::hours(2),
                vec![hit("a.example", "file", 2), hit("b.example", "file", 9)],
            ),
        ] {
            let seen = Hour {
                waf,
                ..Default::default()
            };
            history.add(at, seen).unwrap();
        }
        let day = Query {
            hours: Some(3),
            ..Default::default()
        };
        let sites = history.read(now, &day).unwrap().sites;
        let seen: Vec<_> = sites
            .iter()
            .map(|s| {
                (
                    s.site.as_str(),
                    s.hits,
                    s.kind.as_str(),
                    s.columns.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("b.example", 9, "file", [9, 0, 0].as_slice()),
                ("a.example", 5, "database", [2, 0, 3].as_slice()),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_flood_of_addresses_keeps_the_busiest() {
        let mut kept = Hour::default();
        for part in 0..3u32 {
            let rows = (0..400u32)
                .map(|n| {
                    refusal(
                        "flood",
                        &format!("10.{part}.{}.{}", n / 250, n % 250),
                        443,
                        u64::from(n),
                    )
                })
                .collect();
            kept.add(hour("flood", 79_800, rows));
        }
        assert_eq!(kept.refusals.len(), ROWS);
        assert_eq!(kept.gates["flood"], 239_400);
        assert!(kept.refusals.iter().all(|r| r.hits > 200));
    }
}
