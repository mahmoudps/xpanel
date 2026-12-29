//! Web statistics (AWStats, Webalizer and the Analog switch; `docs/decisions/2026-11-07-web-statistics.md`):
//! the saved configuration both the API and the agent read, and the pure parts of a run: edge log
//! lines to the combined log format, the AWStats configuration, the AWStats month file reduced to
//! the bounded report the panel shows, and the argv of each engine.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The engines a run feeds; Analog is the edge-log traffic report, a switch with no run.
pub const ENGINES: [&str; 2] = ["awstats", "webalizer"];
pub const GENERATORS: [&str; 3] = ["analog", "awstats", "webalizer"];
pub const SCHEMES: [&str; 2] = ["http", "https"];
/// `server/web-stats.json` below the state root: root's policy, the owners' Metrics
/// Editor choices and the resellers' locks, revision-bound as one file.
pub const CONFIG_STATE: &str = "web-stats.json";
pub const INTERVAL_MAX_HOURS: f64 = 168.0;
/// The bandwidth meter's shortest spacing and the journal window.
pub const BANDWIDTH_STEP_MINUTES: u64 = 5;
pub const BANDWIDTH_MAX_MINUTES: u64 = 360;
/// Rows each report section keeps.
pub const TOP_ROWS: usize = 25;
pub const MONTHS_KEPT: usize = 12;
/// awstats.pl on Ubuntu, then on EL from EPEL or the installer's pinned build.
pub const AWSTATS_BINARIES: [&str; 2] = [
    "/usr/lib/cgi-bin/awstats.pl",
    "/usr/share/awstats/wwwroot/cgi-bin/awstats.pl",
];
pub const WEBALIZER_BINARY: &str = "/usr/bin/webalizer";
/// Plan feature (catalog tool id) of each generator.
pub fn feature_of(generator: &str) -> &'static str {
    match generator {
        "analog" => "web-stats-analog",
        "awstats" => "web-stats-awstats",
        _ => "web-stats-webalizer",
    }
}

const LINE_MAX: usize = 16 * 1024;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineSwitch {
    pub available: bool,
    pub by_default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebStatsPolicy {
    pub engines: BTreeMap<String, EngineSwitch>,
    /// AWStats reads the account's own `~/tmp/awstats/awstats.conf.include`.
    pub allow_include: bool,
    pub reverse_dns: bool,
    /// `listed` limits every user to the engines named for it in `allowed`.
    pub users: String,
    pub allowed: BTreeMap<String, Vec<String>>,
    pub interval_hours: f64,
    /// The bandwidth meter's spacing of collections; no other timer reads it.
    pub bandwidth_interval_minutes: u64,
    /// UTC hours in which no scheduled run starts.
    pub blackout_hours: Vec<u8>,
    pub avoid_backups: bool,
}

impl Default for WebStatsPolicy {
    // A backup and a statistics run on one vCPU would compete for the same disk, so they stay
    // apart unless root decides otherwise.
    fn default() -> Self {
        let on = EngineSwitch {
            available: true,
            by_default: true,
        };
        Self {
            engines: GENERATORS.iter().map(|g| ((*g).to_owned(), on)).collect(),
            allow_include: false,
            reverse_dns: false,
            users: "all".to_owned(),
            allowed: BTreeMap::new(),
            interval_hours: 24.0,
            bandwidth_interval_minutes: BANDWIDTH_STEP_MINUTES,
            blackout_hours: vec![],
            avoid_backups: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebStatsConfig {
    pub policy: WebStatsPolicy,
    /// Metrics Editor: account id to site to the generators the owner keeps on.
    pub choices: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// Reseller id to the generators it holds on (true) or off (false) for its own accounts.
    pub reseller_locks: BTreeMap<String, BTreeMap<String, bool>>,
}

/// A refused field and its message; nothing is coerced.
pub type Refusal = (&'static str, String);

fn is_username(u: &str) -> bool {
    let b = u.as_bytes();
    (1..=16).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn generator_list(v: &Value) -> Option<Vec<String>> {
    let list: Vec<String> = v
        .as_array()?
        .iter()
        .map(|e| {
            e.as_str()
                .filter(|e| GENERATORS.contains(e))
                .map(str::to_owned)
        })
        .collect::<Option<_>>()?;
    let mut distinct = list.clone();
    distinct.sort();
    distinct.dedup();
    (distinct.len() == list.len()).then_some(list)
}

/// The whole policy, or the first refused field.
pub fn validate_policy(raw: &Value) -> Result<WebStatsPolicy, Refusal> {
    let refuse = |f: &'static str, m: &str| Err((f, m.to_owned()));
    let Some(o) = raw.as_object() else {
        return refuse("policy", "a statistics policy object is required");
    };
    const KNOWN: [&str; 9] = [
        "engines",
        "allowInclude",
        "reverseDns",
        "users",
        "allowed",
        "intervalHours",
        "bandwidthIntervalMinutes",
        "blackoutHours",
        "avoidBackups",
    ];
    if o.keys().any(|k| !KNOWN.contains(&k.as_str())) || o.len() != KNOWN.len() {
        return refuse(
            "policy",
            "the policy needs exactly the known statistics fields",
        );
    }
    let engines_ok = o["engines"].as_object().is_some_and(|e| {
        e.len() == GENERATORS.len()
            && GENERATORS.iter().all(|g| {
                e.get(*g).and_then(Value::as_object).is_some_and(|row| {
                    row.len() == 2
                        && ["available", "byDefault"]
                            .iter()
                            .all(|k| row.get(*k).is_some_and(Value::is_boolean))
                })
            })
    });
    if !engines_ok {
        return refuse(
            "engines",
            "each engine needs available and byDefault switches",
        );
    }
    for f in ["allowInclude", "reverseDns", "avoidBackups"] {
        if !o[f].is_boolean() {
            return Err((
                match f {
                    "allowInclude" => "allowInclude",
                    "reverseDns" => "reverseDns",
                    _ => "avoidBackups",
                },
                "a true or false value is required".to_owned(),
            ));
        }
    }
    if !matches!(o["users"].as_str(), Some("all" | "listed")) {
        return refuse("users", "users must be all or listed");
    }
    let allowed_ok = o["allowed"].as_object().is_some_and(|a| {
        a.len() <= 2000
            && a.iter()
                .all(|(name, list)| is_username(name) && generator_list(list).is_some())
    });
    if !allowed_ok {
        return refuse("allowed", "allowed must map account usernames to engines");
    }
    let hours = o["intervalHours"].as_f64().unwrap_or(-1.0);
    if (hours * 4.0).fract() != 0.0 || !(0.25..=INTERVAL_MAX_HOURS).contains(&hours) {
        return refuse(
            "intervalHours",
            "the log processing interval must be a multiple of 0.25 hours, from 0.25 to 168",
        );
    }
    let minutes = o["bandwidthIntervalMinutes"].as_u64().unwrap_or(0);
    if minutes % BANDWIDTH_STEP_MINUTES != 0
        || !(BANDWIDTH_STEP_MINUTES..=BANDWIDTH_MAX_MINUTES).contains(&minutes)
    {
        return refuse(
            "bandwidthIntervalMinutes",
            "the bandwidth interval is a multiple of 5 minutes, up to 360",
        );
    }
    let blackout: Option<Vec<u8>> = o["blackoutHours"].as_array().and_then(|a| {
        a.iter()
            .map(|h| h.as_u64().filter(|h| *h <= 23).map(|h| h as u8))
            .collect()
    });
    let blackout_ok = blackout.as_ref().is_some_and(|b| {
        let mut d = b.clone();
        d.sort_unstable();
        d.dedup();
        d.len() == b.len() && b.len() <= 23
    });
    if !blackout_ok {
        return refuse(
            "blackoutHours",
            "blackout hours must be distinct hours from 0 to 23 and leave one hour free",
        );
    }
    serde_json::from_value(raw.clone())
        .map_err(|_| ("policy", "invalid statistics policy".to_owned()))
}

/// A reseller's locks: each generator held on or off.
pub fn validate_locks(raw: &Value) -> Result<BTreeMap<String, bool>, Refusal> {
    raw.as_object()
        .filter(|o| {
            o.iter()
                .all(|(g, on)| GENERATORS.contains(&g.as_str()) && on.is_boolean())
        })
        .map(|o| {
            o.iter()
                .map(|(g, on)| (g.clone(), on.as_bool().unwrap_or(false)))
                .collect()
        })
        .ok_or((
            "locks",
            "locks map statistics engines to true or false".to_owned(),
        ))
}

/// The saved file, the defaults when nothing is saved, or `None` when it needs review: a run
/// never guesses.
pub fn parse_config(raw: Option<&Value>) -> Option<WebStatsConfig> {
    let Some(raw) = raw else {
        return Some(WebStatsConfig::default());
    };
    validate_policy(&raw["policy"]).ok()?;
    if raw["resellerLocks"]
        .as_object()?
        .values()
        .any(|l| validate_locks(l).is_err())
        || raw["choices"].as_object()?.values().any(|sites| {
            sites
                .as_object()
                .is_none_or(|s| s.values().any(|l| generator_list(l).is_none()))
        })
    {
        return None;
    }
    serde_json::from_value(raw.clone()).ok()
}

/// The revision a change must name; the whole file is one revision.
pub fn revision(config: &WebStatsConfig) -> String {
    let text = serde_json::to_string(config).unwrap_or_default();
    hex(&Sha256::digest(
        format!("xpanel-web-stats\0{text}").as_bytes(),
    ))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What engine choice depends on for one account.
pub struct StatsAccount<'a> {
    pub id: &'a str,
    pub username: &'a str,
    pub owner_id: Option<&'a str>,
}

fn locks_of<'c>(
    config: &'c WebStatsConfig,
    acc: &StatsAccount,
) -> Option<&'c BTreeMap<String, bool>> {
    acc.owner_id.and_then(|o| config.reseller_locks.get(o))
}

/// Generators this user may switch for its sites: root offers them and the owning reseller has
/// not locked them.
pub fn choosable(config: &WebStatsConfig, acc: &StatsAccount) -> Vec<&'static str> {
    let p = &config.policy;
    let locks = locks_of(config, acc);
    GENERATORS
        .into_iter()
        .filter(|g| {
            p.engines.get(*g).is_some_and(|e| e.available)
                && locks.is_none_or(|l| !l.contains_key(*g))
                && (p.users == "all"
                    || p.allowed
                        .get(acc.username)
                        .is_some_and(|a| a.iter().any(|e| e == g)))
        })
        .collect()
}

/// A lock outranks the owner's choice and the default, and root's availability outranks a lock;
/// a saved choice counts only for generators the user may still choose.
pub fn selected(config: &WebStatsConfig, acc: &StatsAccount, site: &str) -> Vec<&'static str> {
    let choice = config.choices.get(acc.id).and_then(|s| s.get(site));
    let open = choosable(config, acc);
    let locks = locks_of(config, acc);
    GENERATORS
        .into_iter()
        .filter(|g| {
            let Some(e) = config.policy.engines.get(*g).filter(|e| e.available) else {
                return false;
            };
            match (locks.and_then(|l| l.get(*g)), choice) {
                (Some(lock), _) => *lock,
                (None, Some(c)) if open.contains(g) => c.iter().any(|x| x == g),
                _ => e.by_default,
            }
        })
        .collect()
}

/// A scheduled run waits out a blackout hour or a backup; the 15-minute tick then starts it at
/// the first allowed moment. Times are Unix seconds.
pub fn run_due(
    policy: &WebStatsPolicy,
    last_run: Option<i64>,
    now: i64,
    utc_hour: u8,
    backup_busy: bool,
) -> bool {
    !policy.blackout_hours.contains(&utc_hour)
        && !(policy.avoid_backups && backup_busy)
        && last_run.is_none_or(|l| (now - l) as f64 >= policy.interval_hours * 3600.0)
}

// ------------------------------------------------------------------------------ the run

const SITE_LABEL_MAX: usize = 63;

/// A site name both engines and the AWStats configuration accept.
pub fn is_site_name(name: &str) -> bool {
    let labels: Vec<&str> = name.split('.').collect();
    name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= SITE_LABEL_MAX
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The account's own report directories, as cPanel lays them out under `~/tmp`.
pub fn report_dirs(home: &str, site: &str, scheme: &str) -> (String, String) {
    let ssl = scheme == "https";
    (
        format!("{home}/tmp/awstats{}", if ssl { "/ssl" } else { "" }),
        format!(
            "{home}/tmp/{}/{site}",
            if ssl { "webalizerssl" } else { "webalizer" }
        ),
    )
}

/// The files Webalizer writes into a report directory and its pages link to.
pub fn is_webalizer_file(file: &str) -> bool {
    let six = |s: &str| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit());
    if matches!(file, "index.html" | "usage.png") {
        return true;
    }
    if let Some(d) = file
        .strip_prefix("usage_")
        .and_then(|r| r.strip_suffix(".html"))
    {
        return six(d);
    }
    ["daily_usage_", "hourly_usage_", "ctry_usage_"]
        .iter()
        .any(|p| {
            file.strip_prefix(p)
                .and_then(|r| r.strip_suffix(".png"))
                .is_some_and(six)
        })
}

/// One combined log line from an edge `xpanel_metrics` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinedLine {
    pub scheme: &'static str,
    pub month: String,
    pub text: String,
}

// Both engines split fields on spaces and quotes: a quote or control character in a value would
// end its field early.
fn quoted(v: &str) -> String {
    if v.is_empty() {
        return "-".to_owned();
    }
    v.chars()
        .map(|c| match c {
            '"' => '\'',
            '\\' => '/',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

fn unspaced(v: &str) -> String {
    v.chars()
        .map(|c| {
            if c.is_whitespace() || c == '"' || c == '\\' || c.is_control() {
                format!("%{:02X}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// One `xpanel_metrics` JSON line as a combined log line; `None` when it cannot be attributed.
pub fn to_combined(line: &[u8]) -> Option<CombinedLine> {
    if line.len() > LINE_MAX {
        return None;
    }
    let r: Value = serde_json::from_slice(line).ok()?;
    let s = |k: &str, max: usize| r[k].as_str().filter(|v| v.len() <= max);
    let time = s("time", 40)?;
    let scheme = match r["scheme"].as_str()? {
        "http" => "http",
        "https" => "https",
        _ => return None,
    };
    let ip = s("ip", 64).filter(|ip| {
        !ip.is_empty()
            && ip
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
    })?;
    let method =
        s("method", 32).filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_uppercase()))?;
    let uri = s("uri", LINE_MAX)?;
    let status = r["status"].as_u64().filter(|c| (100..=599).contains(c))?;
    let body = r["body_bytes"].as_u64()?;
    let referer = s("referer", LINE_MAX)?;
    let agent = s("agent", LINE_MAX)?;
    // 2026-12-16T10:20:30+00:00, with optional fraction and Z
    let b = time.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| {
        time.get(r.clone())
            .filter(|d| d.bytes().all(|c| c.is_ascii_digit()))
    };
    let (year, month, day, hour, minute, second) = (
        digits(0..4)?,
        digits(5..7)?,
        digits(8..10)?,
        digits(11..13)?,
        digits(14..16)?,
        digits(17..19)?,
    );
    let mut rest = &time[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        rest = &frac[n..];
    }
    let offset = if rest == "Z" {
        "+0000".to_owned()
    } else {
        let zb = rest.as_bytes();
        let ok = matches!(zb.first(), Some(b'+' | b'-'))
            && ((zb.len() == 6 && zb[3] == b':') || zb.len() == 5)
            && rest[1..]
                .bytes()
                .filter(|c| *c != b':')
                .all(|c| c.is_ascii_digit());
        if !ok {
            return None;
        }
        rest.replace(':', "")
    };
    let index: usize = month.parse().ok()?;
    let name = MONTHS.get(index.checked_sub(1)?)?;
    let protocol = s("protocol", 16)
        .filter(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'.' || c == b'/')
        })
        .unwrap_or("-");
    let uri = if uri.is_empty() { "/" } else { uri };
    Some(CombinedLine {
        scheme,
        month: format!("{year}-{month}"),
        text: format!(
            "{ip} - - [{day}/{name}/{year}:{hour}:{minute}:{second} {offset}] \"{method} {} {protocol}\" {status} {body} \"{}\" \"{}\"\n",
            unspaced(uri),
            quoted(referer),
            quoted(agent)
        ),
    })
}

fn is_config_path(p: &str) -> bool {
    p.starts_with('/')
        && !p.contains("//")
        && p.split('/')
            .skip(1)
            .all(|s| !s.is_empty() && s != "." && s != "..")
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

pub struct AwstatsConfigInput<'a> {
    pub site: &'a str,
    pub names: &'a [String],
    pub data_dir: &'a str,
    pub geoip_database: Option<&'a str>,
    pub reverse_dns: bool,
    pub include: Option<&'a str>,
}

/// `awstats.<site>.conf`: the log comes on standard input; no browser-triggered updates and
/// private data files. `None` for a name or path the file cannot carry safely.
pub fn render_awstats_config(input: &AwstatsConfigInput) -> Option<String> {
    if !is_site_name(input.site)
        || !input
            .names
            .iter()
            .all(|n| is_site_name(n.strip_prefix("*.").unwrap_or(n)))
        || !is_config_path(input.data_dir)
        || input.geoip_database.is_some_and(|p| !is_config_path(p))
        || input.include.is_some_and(|p| !is_config_path(p))
    {
        return None;
    }
    let mut aliases = vec![input.site.to_owned()];
    for n in input.names.iter().filter(|n| *n != input.site) {
        let alias = match n.strip_prefix("*.") {
            Some(base) => format!("REGEX[\\.{}$]", base.replace('.', "\\.")),
            None => n.clone(),
        };
        if !aliases.contains(&alias) {
            aliases.push(alias);
        }
    }
    let mut lines = vec![
        "# Managed by xPanel: web statistics for one site; regenerated before each run.".to_owned(),
        "LogFile=\"-\"".into(),
        "LogType=W".into(),
        "LogFormat=1".into(),
        "LogSeparator=\" \"".into(),
        format!("SiteDomain=\"{}\"", input.site),
        format!("HostAliases=\"{}\"", aliases.join(" ")),
        format!("DNSLookup={}", u8::from(input.reverse_dns)),
        format!("DirData=\"{}\"", input.data_dir),
        "DirIcons=\"/awstatsicons\"".into(),
        "AllowToUpdateStatsFromBrowser=0".into(),
        "AllowFullYearView=2".into(),
        "SaveDatabaseFilesWithPermissionsForEveryone=0".into(),
        "PurgeLogFile=0".into(),
        "ArchiveLogRecords=0".into(),
        "KeepBackupOfHistoricFiles=0".into(),
        "DefaultFile=\"index.html index.php\"".into(),
        "LevelForBrowsersDetection=2".into(),
        "LevelForOSDetection=2".into(),
        "LevelForRefererAnalyze=2".into(),
        "LevelForRobotsDetection=2".into(),
        "LevelForWormsDetection=0".into(),
    ];
    if let Some(db) = input.geoip_database {
        lines.push(format!("LoadPlugin=\"geoip2_country {db}\""));
    }
    // Last, as cPanel: the account's own settings run as the account and override the ones above.
    if let Some(inc) = input.include {
        lines.push(format!("Include \"{inc}\""));
    }
    lines.push(String::new());
    Some(lines.join("\n"))
}

/// `awstatsMMYYYY.<site>.txt` for a `YYYY-MM` month.
pub fn awstats_data_file(month: &str, site: &str) -> String {
    format!("awstats{}{}.{site}.txt", &month[5..7], &month[..4])
}

/// One month of an AWStats data file, reduced to the bounded report the panel shows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwstatsMonth {
    pub month: String,
    pub last_update: Option<String>,
    pub visits: u64,
    pub unique: u64,
    pub pages: u64,
    pub hits: u64,
    pub bytes: u64,
    /// [YYYY-MM-DD, pages, hits, bytes, visits]
    pub days: Vec<(String, u64, u64, u64, u64)>,
    /// [hour, pages, hits, bytes]
    pub hours: Vec<(u64, u64, u64, u64)>,
    /// [code, pages, hits, bytes]
    pub countries: Vec<(String, u64, u64, u64)>,
    pub os: Vec<(String, u64)>,
    pub browsers: Vec<(String, u64)>,
    /// [HTTP status, hits, bytes] for responses other than 200 and 304
    pub status: Vec<(String, u64, u64)>,
    /// [URL, pages, bytes, entries, exits]
    pub urls: Vec<(String, u64, u64, u64, u64)>,
    /// [URL, pages, hits]
    pub referrers: Vec<(String, u64, u64)>,
    /// [robot id, hits, bytes]
    pub robots: Vec<(String, u64, u64)>,
}

impl AwstatsMonth {
    /// The month's totals without the report rows (`WebStatsMonthTotals`).
    pub fn totals(&self) -> Value {
        json!({ "month": self.month, "visits": self.visits, "unique": self.unique, "pages": self.pages,
            "hits": self.hits, "bytes": self.bytes, "lastUpdate": self.last_update })
    }
}

fn int(v: Option<&str>) -> u64 {
    v.and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn key(v: Option<&str>, max: usize) -> Option<String> {
    v.filter(|k| !k.is_empty() && k.len() <= max && !k.chars().any(char::is_control))
        .map(str::to_owned)
}

/// Keeps the largest rows by `by` (ties by key), at most `max`.
fn top<T: Clone>(rows: &mut Vec<T>, max: usize, by: impl Fn(&T) -> (u64, String)) {
    rows.sort_by(|a, b| {
        let (va, ka) = by(a);
        let (vb, kb) = by(b);
        vb.cmp(&va).then(ka.cmp(&kb))
    });
    rows.truncate(max);
}

/// Reads the sections the report shows from an AWStats data file, one line at a time; others,
/// such as the visitor list, are skipped. Each key appears once per section, so trimming to the
/// largest rows seen so far keeps the exact top rows in bounded memory.
pub struct AwstatsParser {
    out: AwstatsMonth,
    section: Option<String>,
}

impl AwstatsParser {
    pub fn new(month: &str) -> Self {
        Self {
            out: AwstatsMonth {
                month: month.to_owned(),
                ..Default::default()
            },
            section: None,
        }
    }

    pub fn line(&mut self, raw: &str) {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        if let Some(rest) = line.strip_prefix("BEGIN_") {
            self.section = Some(rest.split(' ').next().unwrap_or("").to_owned());
            return;
        }
        if line.starts_with("END_") {
            self.section = None;
            return;
        }
        let f: Vec<&str> = line.split(' ').collect();
        let (k, a, b, c, d) = (
            f.first().copied(),
            f.get(1).copied(),
            f.get(2).copied(),
            f.get(3).copied(),
            f.get(4).copied(),
        );
        let o = &mut self.out;
        match self.section.as_deref() {
            Some("GENERAL") => match k {
                Some("TotalVisits") => o.visits = int(a),
                Some("TotalUnique") => o.unique = int(a),
                Some("LastUpdate") => {
                    o.last_update = a
                        .filter(|t| t.len() == 14 && t.bytes().all(|x| x.is_ascii_digit()))
                        .map(|t| {
                            format!(
                                "{}-{}-{}T{}:{}:{}Z",
                                &t[..4],
                                &t[4..6],
                                &t[6..8],
                                &t[8..10],
                                &t[10..12],
                                &t[12..14]
                            )
                        });
                }
                _ => {}
            },
            Some("DAY") => {
                if let Some(day) =
                    k.filter(|d| d.len() == 8 && d.bytes().all(|x| x.is_ascii_digit()))
                {
                    let ym = format!("{}-{}", &day[..4], &day[4..6]);
                    if ym == o.month && o.days.len() < 31 {
                        o.days.push((
                            format!("{ym}-{}", &day[6..]),
                            int(a),
                            int(b),
                            int(c),
                            int(d),
                        ));
                    }
                }
            }
            Some("TIME") => {
                if let Some(h) = k
                    .filter(|h| (1..=2).contains(&h.len()) && h.bytes().all(|x| x.is_ascii_digit()))
                {
                    let hour = int(Some(h));
                    if hour < 24 && o.hours.len() < 24 {
                        o.hours.push((hour, int(a), int(b), int(c)));
                    }
                }
            }
            Some("DOMAIN") => o
                .countries
                .extend(key(k, 64).map(|k| (k, int(a), int(b), int(c)))),
            Some("OS") => o.os.extend(key(k, 64).map(|k| (k, int(a)))),
            Some("BROWSER") => o.browsers.extend(key(k, 64).map(|k| (k, int(a)))),
            Some("ERRORS") => o.status.extend(
                k.filter(|c| c.len() == 3 && c.bytes().all(|x| x.is_ascii_digit()))
                    .map(|k| (k.to_owned(), int(a), int(b))),
            ),
            Some("SIDER") => o
                .urls
                .extend(key(k, 512).map(|k| (k, int(a), int(b), int(c), int(d)))),
            Some("PAGEREFS") => o.referrers.extend(key(k, 512).map(|k| (k, int(a), int(b)))),
            Some("ROBOT") => o.robots.extend(key(k, 64).map(|k| (k, int(a), int(b)))),
            _ => {}
        }
        self.trim(4 * TOP_ROWS);
    }

    /// Sorts and cuts every section longer than `at`; `at = 0` sorts them all.
    fn trim(&mut self, at: usize) {
        let o = &mut self.out;
        macro_rules! cut {
            ($rows:expr, $by:expr) => {
                if $rows.len() > at {
                    top(&mut $rows, TOP_ROWS, $by);
                }
            };
        }
        cut!(o.countries, |r| (r.2, r.0.clone()));
        cut!(o.os, |r| (r.1, r.0.clone()));
        cut!(o.browsers, |r| (r.1, r.0.clone()));
        cut!(o.status, |r| (r.1, r.0.clone()));
        cut!(o.urls, |r| (r.1, r.0.clone()));
        cut!(o.referrers, |r| (r.2, r.0.clone()));
        cut!(o.robots, |r| (r.1, r.0.clone()));
    }

    pub fn finish(mut self) -> AwstatsMonth {
        self.trim(0);
        let o = &mut self.out;
        o.days.sort_by(|a, b| a.0.cmp(&b.0));
        o.hours.sort_by_key(|h| h.0);
        for (_, pages, hits, bytes, _) in &o.days {
            o.pages += pages;
            o.hits += hits;
            o.bytes += bytes;
        }
        self.out
    }
}

/// Runs below the backups' priority on one vCPU: `nice 19`, best-effort I/O class 7.
pub const LOW_PRIORITY: [&str; 7] = [
    "/usr/bin/nice",
    "-n",
    "19",
    "/usr/bin/ionice",
    "-c",
    "2",
    "-n",
];

fn low_priority(tail: Vec<String>) -> Vec<String> {
    let mut argv: Vec<String> = LOW_PRIORITY.iter().map(|s| (*s).to_owned()).collect();
    argv.push("7".to_owned());
    argv.extend(tail);
    argv
}

/// AWStats over the log on standard input, with its configuration in `config_dir`.
pub fn awstats_argv(program: &str, site: &str, config_dir: &str) -> Vec<String> {
    low_priority(vec![
        program.to_owned(),
        format!("-config={site}"),
        format!("-configdir={config_dir}"),
        "-update".to_owned(),
    ])
}

/// Webalizer over the log on standard input: incremental (`-p`), quiet, no DNS, into `out_dir`.
/// `config` is the managed empty configuration, so no system default applies.
pub fn webalizer_argv(config: &str, site: &str, out_dir: &str) -> Vec<String> {
    low_priority(
        [
            WEBALIZER_BINARY,
            "-c",
            config,
            "-p",
            "-Q",
            "-F",
            "clf",
            "-n",
            site,
            "-t",
            site,
            "-o",
            out_dir,
            "-",
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> StatsAccount<'static> {
        StatsAccount {
            id: "a1",
            username: "alice",
            owner_id: Some("r1"),
        }
    }

    #[test]
    fn policy_validation_refuses_each_bad_field_and_accepts_the_default() {
        let good = serde_json::to_value(WebStatsPolicy::default()).unwrap();
        assert_eq!(validate_policy(&good).unwrap(), WebStatsPolicy::default());
        for (field, value) in [
            ("intervalHours", json!(0.3)),
            ("intervalHours", json!(169)),
            ("bandwidthIntervalMinutes", json!(7)),
            ("blackoutHours", json!([1, 1])),
            ("blackoutHours", json!((0..24).collect::<Vec<_>>())),
            ("users", json!("some")),
            ("allowed", json!({ "Bad": [] })),
            (
                "engines",
                json!({ "awstats": { "available": true, "byDefault": true } }),
            ),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert_eq!(validate_policy(&bad).unwrap_err().0, field, "{field}");
        }
        let mut extra = good.clone();
        extra["shell"] = json!(true);
        assert!(validate_policy(&extra).is_err());
        let mut renamed = good.clone();
        renamed["engines"]["awstats"] = json!({ "available": true, "by_default": true });
        assert_eq!(validate_policy(&renamed).unwrap_err().0, "engines");
    }

    #[test]
    fn locks_outrank_choices_and_availability_outranks_locks() {
        let mut c = WebStatsConfig::default();
        assert_eq!(selected(&c, &account(), "a.test"), GENERATORS);
        c.choices.insert(
            "a1".into(),
            [("a.test".into(), vec!["awstats".into()])].into(),
        );
        assert_eq!(selected(&c, &account(), "a.test"), ["awstats"]);
        c.reseller_locks.insert(
            "r1".into(),
            [("webalizer".into(), true), ("awstats".into(), false)].into(),
        );
        assert_eq!(selected(&c, &account(), "a.test"), ["webalizer"]);
        assert_eq!(choosable(&c, &account()), ["analog"]);
        c.policy.engines.get_mut("webalizer").unwrap().available = false;
        assert!(selected(&c, &account(), "a.test").is_empty());
        c.policy.users = "listed".into();
        assert!(choosable(&c, &account()).is_empty());
        assert_eq!(
            parse_config(Some(&serde_json::to_value(&c).unwrap())),
            Some(c.clone())
        );
        assert_eq!(parse_config(Some(&json!({ "policy": {} }))), None);
    }

    #[test]
    fn runs_wait_for_the_interval_blackout_hours_and_backups() {
        let mut p = WebStatsPolicy::default();
        assert!(run_due(&p, None, 0, 3, false));
        assert!(!run_due(&p, Some(0), 3600, 3, false));
        assert!(run_due(&p, Some(0), 86_400, 3, false));
        assert!(!run_due(&p, None, 0, 3, true));
        p.blackout_hours = vec![3];
        assert!(!run_due(&p, None, 0, 3, false));
    }

    #[test]
    fn edge_lines_become_combined_lines_with_unsafe_bytes_neutralised() {
        let line = br#"{"time":"2026-12-16T10:20:30+03:00","host":"a.test","ip":"203.0.113.9","method":"GET","uri":"/a b\"c","status":200,"body_bytes":512,"bytes":700,"request_bytes":90,"request_time":0.01,"scheme":"https","protocol":"HTTP/2.0","upstream_time":"","cache":"","referer":"https://r.test/\"x","agent":"Mozilla \\ 5"}"#;
        let c = to_combined(line).unwrap();
        assert_eq!(c.scheme, "https");
        assert_eq!(c.month, "2026-12");
        assert_eq!(
            c.text,
            "203.0.113.9 - - [16/Dec/2026:10:20:30 +0300] \"GET /a%20b%22c HTTP/2.0\" 200 512 \"https://r.test/'x\" \"Mozilla / 5\"\n"
        );
        assert!(to_combined(br#"{"time":"x","scheme":"http"}"#).is_none());
        assert!(to_combined(b"not json").is_none());
    }

    #[test]
    fn the_awstats_configuration_reads_standard_input_and_refuses_unsafe_paths() {
        let names = vec![
            "a.test".to_owned(),
            "www.a.test".to_owned(),
            "*.a.test".to_owned(),
        ];
        let input = AwstatsConfigInput {
            site: "a.test",
            names: &names,
            data_dir: "/home/alice/tmp/awstats/ssl",
            geoip_database: Some("/var/lib/xpanel-stats/geoip/dbip-country-lite.mmdb"),
            reverse_dns: false,
            include: Some("/home/alice/tmp/awstats/awstats.conf.include"),
        };
        let conf = render_awstats_config(&input).unwrap();
        assert!(conf.contains("LogFile=\"-\"\n"));
        assert!(conf.contains("HostAliases=\"a.test www.a.test REGEX[\\.a\\.test$]\"\n"));
        assert!(conf.contains("AllowToUpdateStatsFromBrowser=0\n"));
        assert!(conf.contains(
            "LoadPlugin=\"geoip2_country /var/lib/xpanel-stats/geoip/dbip-country-lite.mmdb\"\n"
        ));
        assert!(conf.ends_with("Include \"/home/alice/tmp/awstats/awstats.conf.include\"\n"));
        let bad = AwstatsConfigInput {
            data_dir: "/home/alice/tmp/../x",
            ..input
        };
        assert!(render_awstats_config(&bad).is_none());
    }

    #[test]
    fn awstats_month_files_reduce_to_the_bounded_report() {
        let mut p = AwstatsParser::new("2026-12");
        for l in [
            "BEGIN_GENERAL 8",
            "LastUpdate 20261216102030 1 2 3",
            "TotalVisits 7",
            "TotalUnique 5",
            "END_GENERAL",
            "BEGIN_DAY 2",
            "20261202 3 4 500 2",
            "20261201 1 2 100 1",
            "20261101 9 9 9 9",
            "END_DAY",
            "BEGIN_DOMAIN 2",
            "de 1 2 3",
            "sa 4 5 6",
            "END_DOMAIN",
            "BEGIN_VISITOR 1",
            "203.0.113.9 1 1 1",
            "END_VISITOR",
        ] {
            p.line(l);
        }
        for i in 0..200 {
            p.line("BEGIN_SIDER 1");
            p.line(&format!("/page{i} {i} 1 0 0"));
            p.line("END_SIDER");
        }
        let m = p.finish();
        assert_eq!(m.last_update.as_deref(), Some("2026-12-16T10:20:30Z"));
        assert_eq!(
            (m.visits, m.unique, m.pages, m.hits, m.bytes),
            (7, 5, 4, 6, 600)
        );
        assert_eq!(m.days[0].0, "2026-12-01");
        assert_eq!(m.countries[0].0, "sa");
        assert_eq!(m.urls.len(), TOP_ROWS);
        assert_eq!(m.urls[0].0, "/page199");
        assert_eq!(
            awstats_data_file("2026-12", "a.test"),
            "awstats122026.a.test.txt"
        );
    }

    #[test]
    fn engine_argv_run_at_low_priority_and_read_standard_input() {
        assert_eq!(
            awstats_argv(
                AWSTATS_BINARIES[0],
                "a.test",
                "/var/lib/xpanel-stats/conf/alice/http"
            ),
            [
                "/usr/bin/nice",
                "-n",
                "19",
                "/usr/bin/ionice",
                "-c",
                "2",
                "-n",
                "7",
                "/usr/lib/cgi-bin/awstats.pl",
                "-config=a.test",
                "-configdir=/var/lib/xpanel-stats/conf/alice/http",
                "-update"
            ]
        );
        let w = webalizer_argv(
            "/var/lib/xpanel-stats/conf/webalizer.conf",
            "a.test",
            "/home/alice/tmp/webalizer/a.test",
        );
        assert_eq!(
            &w[8..],
            [
                "/usr/bin/webalizer",
                "-c",
                "/var/lib/xpanel-stats/conf/webalizer.conf",
                "-p",
                "-Q",
                "-F",
                "clf",
                "-n",
                "a.test",
                "-t",
                "a.test",
                "-o",
                "/home/alice/tmp/webalizer/a.test",
                "-"
            ]
        );
        assert!(
            is_webalizer_file("usage_202612.html") && is_webalizer_file("ctry_usage_202612.png")
        );
        assert!(!is_webalizer_file("../index.html") && !is_webalizer_file("usage_2026.html"));
        assert_eq!(
            report_dirs("/home/alice", "a.test", "https"),
            (
                "/home/alice/tmp/awstats/ssl".to_owned(),
                "/home/alice/tmp/webalizerssl/a.test".to_owned()
            )
        );
    }
}
