//! Monthly per-account bandwidth: an incremental reader of the site access logs, the report the
//! panel shows, and the plan enforcement that serves the limit-exceeded page.
//!
//! Each collection reads a bounded slice of every site log from the cursor it left, sums the
//! `xpanel_metrics` lines into the current UTC month and saves cursors and totals together in one
//! ledger file. Enforcement then compares each account with its effective monthly limit: an
//! account of a plan that enforces bandwidth and is proven over its limit gets
//! `bandwidthLimitedMonth` set through the state store, and a reconcile renders the limit page.
//! The mark is lifted when the month rolls over, the limit is raised or made unlimited, the plan
//! stops enforcing, the account is no longer active or root relieved it for the day. Missing data
//! never sets or lifts a mark.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;
use xpanel_core::{AccountStatus, AuditOutcome, Limit, Result};
use xpanel_db::NewAuditEntry;
use xpanel_os::account_logs::{ACCOUNTS_ROOT, nginx_access_log};
use xpanel_os::web::group_sites;

use crate::ports::{AgentDbPort, StateSnapshot, now_iso_millis_utc};
use crate::reconciler::HostReconciler;
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};

pub const BANDWIDTH_LEDGER_PATH: &str = "/var/lib/xpanel/bandwidth.json";
/// Spacing of collections.
pub const BANDWIDTH_INTERVAL_SECS: u64 = 300;
pub const BANDWIDTH_SITE_READ_BYTES: usize = 1024 * 1024;
/// What one pass over the logs reads at most; a collection repeats the pass while a log is behind.
pub const BANDWIDTH_TICK_READ_BYTES: usize = 8 * 1024 * 1024;
/// How long a collection goes on. It rests after each pass for as long as the pass took, so it
/// takes at most half of one processor, and a thirtieth of it over the spacing.
const COLLECT_FOR: Duration = Duration::from_secs(20);
/// A log no site names any more is still followed until it has not been written for this long:
/// nginx writes it until the generation that names the new log is applied and reloaded.
const RETIRED_LOG_FOLLOW_SECS: i64 = 86_400;
/// Plan usage share that marks an account as near its monthly limit.
pub const BANDWIDTH_NEAR_PERCENT: f64 = 80.0;
const LINE_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthTotals {
    pub count: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthMonthEntry {
    pub web: BandwidthTotals,
    pub mail: BandwidthTotals,
    pub ftp: BandwidthTotals,
    /// The web totals of each site, by its main name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sites: BTreeMap<String, SiteTotals>,
}

/// One site's requests in a month and how many of them were answered 4xx or 5xx.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteTotals {
    pub count: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub errors: u64,
}

/// Where the reading of one site log stopped: the file (device and inode) and the byte offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteCursor {
    pub account_id: String,
    pub identity: String,
    pub offset: u64,
}

/// File state: per-log read cursors and per-account monthly totals, written atomically together.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthLedger {
    pub since: String,
    pub updated_at: Option<String>,
    #[serde(default)]
    pub pending_bytes: u64,
    #[serde(default)]
    pub unavailable_sites: u64,
    #[serde(default)]
    pub skipped_lines: u64,
    #[serde(default)]
    pub cursors: BTreeMap<String, SiteCursor>,
    /// The first site log the last collection's read budget did not reach; the next one starts there.
    #[serde(default)]
    pub resume_at: Option<String>,
    /// `YYYY-MM` (UTC) to account id to per-source totals.
    #[serde(default)]
    pub months: BTreeMap<String, BTreeMap<String, BandwidthMonthEntry>>,
}

impl BandwidthLedger {
    fn empty(now: &str) -> Self {
        Self {
            since: now.to_owned(),
            ..Self::default()
        }
    }
}

fn month_of(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!("{:04}-{:02}", at.year(), at.month() as u8)
}

/// The current and the previous UTC month, so lines read just after a month boundary still count.
pub fn months_kept(now: OffsetDateTime) -> BTreeSet<String> {
    let first = now
        .to_offset(time::UtcOffset::UTC)
        .replace_day(1)
        .unwrap_or(now);
    let previous = first - time::Duration::days(1);
    BTreeSet::from([month_of(first), month_of(previous)])
}

#[derive(Deserialize)]
struct MetricsLine {
    time: String,
    bytes: u64,
    request_bytes: u64,
    #[serde(default)]
    status: u16,
}

/// The site a log belongs to: the main name in `<name>.access.log`.
fn site_name(path: &Path) -> String {
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy())
        .unwrap_or_default();
    file.strip_suffix(".access.log").unwrap_or(&file).to_owned()
}

/// Sums complete `xpanel_metrics` lines into the account's monthly web totals. Returns the bytes
/// consumed: a trailing partial line stays for the next read. `full` means the read filled its
/// budget, so a buffer without any newline is one oversized line that is skipped, not waited on.
pub fn add_log_lines(
    ledger: &mut BandwidthLedger,
    account_id: &str,
    site: &str,
    bytes: &[u8],
    full: bool,
    keep: &BTreeSet<String>,
) -> usize {
    let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else {
        if full && bytes.len() >= LINE_MAX_BYTES {
            ledger.skipped_lines += 1;
            return bytes.len();
        }
        return 0;
    };
    for line in bytes[..end].split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let parsed = (line.len() <= LINE_MAX_BYTES)
            .then(|| serde_json::from_slice::<MetricsLine>(line).ok())
            .flatten()
            .and_then(|l| {
                OffsetDateTime::parse(&l.time, &Rfc3339)
                    .ok()
                    .map(|at| (month_of(at), l.request_bytes, l.bytes, l.status >= 400))
            });
        let Some((month, received, sent, failed)) = parsed else {
            ledger.skipped_lines += 1;
            continue;
        };
        if !keep.contains(&month) {
            continue;
        }
        let row = ledger
            .months
            .entry(month)
            .or_default()
            .entry(account_id.to_owned())
            .or_default();
        let web = &mut row.web;
        match (
            web.received_bytes.checked_add(received),
            web.sent_bytes.checked_add(sent),
        ) {
            (Some(r), Some(s)) => {
                web.count += 1;
                web.received_bytes = r;
                web.sent_bytes = s;
                // The site totals are bounded by the account's, which did not overflow.
                let totals = row.sites.entry(site.to_owned()).or_default();
                totals.count += 1;
                totals.received_bytes += received;
                totals.sent_bytes += sent;
                totals.errors += u64::from(failed);
            }
            _ => ledger.skipped_lines += 1,
        }
    }
    end + 1
}

struct LogSlice {
    identity: String,
    start: u64,
    size: u64,
    bytes: Vec<u8>,
}

/// Reads at most `max` bytes from `offset` (from 0 when the file is shorter). `None` when the
/// file does not exist. A symlink is never followed.
fn read_log_from(path: &Path, offset: u64, max: usize) -> std::io::Result<Option<LogSlice>> {
    let mut file: File = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::other("site log is not a regular file"));
    }
    let size = meta.len();
    let start = if offset > size { 0 } else { offset };
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(max.min((size - start) as usize));
    file.take(max as u64).read_to_end(&mut bytes)?;
    Ok(Some(LogSlice {
        identity: format!("{}:{}", meta.dev(), meta.ino()),
        start,
        size,
        bytes,
    }))
}

struct Site {
    account_id: String,
    path: PathBuf,
}

/// Site logs per account, as the nginx renderer names them, under `log_dir`, the root of the
/// account log folders; accounts whose sites cannot be grouped are returned apart so the report
/// shows them unmeasured, not as zero.
fn sites_of(snapshot: &StateSnapshot, log_dir: &Path) -> (Vec<Site>, BTreeSet<String>) {
    let mut seen: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut failed = BTreeSet::new();
    for acc in &snapshot.accounts {
        let domains: Vec<xpanel_os::Domain> = snapshot
            .domains
            .iter()
            .filter(|d| d.account_id == acc.account.id)
            .map(crate::compiler::to_os_domain)
            .collect();
        let named = group_sites(&acc.account, &domains).and_then(|groups| {
            groups
                .iter()
                .map(|g| nginx_access_log(&acc.account.username, &g.main.name))
                .collect::<Result<Vec<_>>>()
        });
        match named {
            Ok(paths) => {
                for p in paths {
                    let name = p.strip_prefix(ACCOUNTS_ROOT).unwrap_or(&p);
                    seen.insert(
                        log_dir.join(name.trim_start_matches('/')),
                        acc.account.id.clone(),
                    );
                }
            }
            Err(_) => {
                failed.insert(acc.account.id.clone());
            }
        }
    }
    let sites = seen
        .into_iter()
        .map(|(path, account_id)| Site { account_id, path })
        .collect();
    (sites, failed)
}

/// Whether a pass left more than one read of one log. Less is what the sites wrote since.
fn is_behind(ledger: &BandwidthLedger) -> bool {
    ledger.pending_bytes >= BANDWIDTH_SITE_READ_BYTES as u64
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

/// Whether `path` is a regular file written at or after `since` (unix seconds).
fn written_since(path: &Path, since: i64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.mtime() >= since)
}

/// Reads every listed site log once, bounded by the tick budget, into `ledger`. A log whose
/// cursor no site names any more (its site was moved to another log, as when the log layout
/// changes) is read after them from the same cursor, so its last lines count once; it is
/// dropped once it has not been written for `RETIRED_LOG_FOLLOW_SECS` before `now`.
fn collect_sites(
    ledger: &mut BandwidthLedger,
    sites: &[Site],
    keep: &BTreeSet<String>,
    tee: &mut crate::web_stats::Tee,
    now: i64,
) {
    let named: BTreeSet<String> = sites
        .iter()
        .map(|s| s.path.to_string_lossy().into_owned())
        .collect();
    let accounts: BTreeSet<&str> = sites.iter().map(|s| s.account_id.as_str()).collect();
    let retired: Vec<Site> = ledger
        .cursors
        .iter()
        .filter(|(key, c)| !named.contains(*key) && accounts.contains(c.account_id.as_str()))
        .filter(|(key, _)| written_since(Path::new(key), now - RETIRED_LOG_FOLLOW_SECS))
        .map(|(key, c)| Site {
            account_id: c.account_id.clone(),
            path: PathBuf::from(key),
        })
        .collect();
    let mut budget = BANDWIDTH_TICK_READ_BYTES;
    let mut cursors = BTreeMap::new();
    ledger.pending_bytes = 0;
    ledger.skipped_lines = 0;
    ledger.unavailable_sites = 0;
    // Round robin: start where the last budget ran out, so busy early sites cannot starve later ones.
    let resume = ledger
        .resume_at
        .as_deref()
        .and_then(|r| {
            sites
                .iter()
                .position(|s| s.path.to_string_lossy().as_ref() >= r)
        })
        .unwrap_or(0);
    let mut starved: Option<String> = None;
    let order = sites[resume..].iter().chain(sites[..resume].iter());
    for (site, is_retired) in order
        .map(|s| (s, false))
        .chain(retired.iter().map(|s| (s, true)))
    {
        let key = site.path.to_string_lossy().into_owned();
        let mut known = ledger
            .cursors
            .get(&key)
            .filter(|c| c.account_id == site.account_id)
            .cloned();
        if budget == 0 {
            if !is_retired {
                starved.get_or_insert(key.clone());
            }
            if let Some(k) = known {
                if let Ok(meta) = std::fs::metadata(&site.path) {
                    ledger.pending_bytes += meta.len().saturating_sub(k.offset);
                }
                cursors.insert(key, k);
            }
            continue;
        }
        let max = BANDWIDTH_SITE_READ_BYTES.min(budget);
        if let Some(k) = known.clone() {
            // A rotated copy with the cursor's identity is the file this cursor was reading.
            match read_log_from(&rotated_path(&site.path), k.offset, max) {
                Ok(Some(rot)) if rot.identity == k.identity => {
                    let mut consumed = add_log_lines(
                        ledger,
                        &site.account_id,
                        &site_name(&site.path),
                        &rot.bytes,
                        rot.bytes.len() == max,
                        keep,
                    );
                    budget -= rot.bytes.len();
                    crate::waf_sensor::read_requests(
                        &site_name(&site.path),
                        &rot.bytes[..consumed],
                        now * 1000,
                    );
                    tee.ingest(
                        &site.path,
                        &site.account_id,
                        &rot.identity,
                        rot.start,
                        rot.size,
                        &rot.bytes[..consumed],
                    );
                    let end = rot.start + rot.bytes.len() as u64;
                    // nginx no longer writes this file: an unterminated tail is skipped.
                    if end >= rot.size && consumed < rot.bytes.len() {
                        ledger.skipped_lines += 1;
                        consumed = rot.bytes.len();
                    }
                    let offset = rot.start + consumed as u64;
                    if offset < rot.size {
                        ledger.pending_bytes += rot.size - offset;
                        cursors.insert(key, SiteCursor { offset, ..k });
                        continue;
                    }
                    known = None;
                }
                Ok(_) => {}
                Err(_) => {
                    ledger.unavailable_sites += 1;
                    cursors.insert(key, k);
                    continue;
                }
            }
        }
        let max = BANDWIDTH_SITE_READ_BYTES.min(budget.max(1));
        let read = read_log_from(&site.path, known.as_ref().map_or(0, |k| k.offset), max).and_then(
            |slice| match (slice, &known) {
                // A file this cursor did not read starts at zero.
                (Some(s), Some(k)) if s.identity != k.identity || s.size < k.offset => {
                    read_log_from(&site.path, 0, max)
                }
                (s, _) => Ok(s),
            },
        );
        let slice = match read {
            Ok(Some(s)) => s,
            Ok(None) => {
                ledger.unavailable_sites += u64::from(!is_retired);
                continue;
            }
            Err(_) => {
                ledger.unavailable_sites += 1;
                if let Some(k) = known {
                    cursors.insert(key, k);
                }
                continue;
            }
        };
        let consumed = add_log_lines(
            ledger,
            &site.account_id,
            &site_name(&site.path),
            &slice.bytes,
            slice.bytes.len() == max,
            keep,
        );
        budget = budget.saturating_sub(slice.bytes.len());
        crate::waf_sensor::read_requests(
            &site_name(&site.path),
            &slice.bytes[..consumed],
            now * 1000,
        );
        tee.ingest(
            &site.path,
            &site.account_id,
            &slice.identity,
            slice.start,
            slice.size,
            &slice.bytes[..consumed],
        );
        let offset = slice.start + consumed as u64;
        ledger.pending_bytes += slice.size - offset;
        cursors.insert(
            key,
            SiteCursor {
                account_id: site.account_id.clone(),
                identity: slice.identity,
                offset,
            },
        );
    }
    ledger.cursors = cursors;
    ledger.resume_at = starved;
}

/// Sites listed by the traffic monitor, busiest first.
pub const TRAFFIC_MAX_ROWS: usize = 500;

/// This month's web requests per site and per account, busiest first, for the traffic monitor.
/// `unavailable` until the meter has read the logs once; `partial` while bytes are unread.
pub fn traffic_report(
    snapshot: &StateSnapshot,
    ledger: Option<&BandwidthLedger>,
    now: OffsetDateTime,
) -> serde_json::Value {
    let month = month_of(now);
    let Some(ledger) = ledger.filter(|l| l.updated_at.is_some()) else {
        return serde_json::json!({
            "state": "unavailable", "month": month, "since": null, "rows": [], "accounts": [],
            "readSites": 0, "omittedRows": 0, "unavailableSites": 0, "skippedLines": 0,
        });
    };
    let entries = ledger.months.get(&month);
    let mut rows = Vec::new();
    let mut accounts = Vec::new();
    for acc in &snapshot.accounts {
        let Some(entry) = entries.and_then(|m| m.get(&acc.account.id)) else {
            continue;
        };
        if entry.web.count == 0 {
            continue;
        }
        let username = acc.account.username.as_str();
        accounts.push(serde_json::json!({
            "account": username,
            "requests": entry.web.count,
            "receivedBytes": entry.web.received_bytes,
            "sentBytes": entry.web.sent_bytes,
            "errors": entry.sites.values().map(|s| s.errors).sum::<u64>(),
        }));
        for (domain, site) in &entry.sites {
            rows.push((
                site.count,
                serde_json::json!({
                    "domain": domain,
                    "account": username,
                    "requests": site.count,
                    "receivedBytes": site.received_bytes,
                    "sentBytes": site.sent_bytes,
                    "errors": site.errors,
                }),
            ));
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    let omitted = rows.len().saturating_sub(TRAFFIC_MAX_ROWS);
    rows.truncate(TRAFFIC_MAX_ROWS);
    accounts.sort_by_key(|a| std::cmp::Reverse(a["requests"].as_u64()));
    let complete =
        ledger.pending_bytes == 0 && ledger.unavailable_sites == 0 && ledger.skipped_lines == 0;
    serde_json::json!({
        "state": if complete { "read" } else { "partial" },
        "month": month,
        "since": ledger.since,
        "rows": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
        "accounts": accounts,
        "readSites": ledger.cursors.len(),
        "omittedRows": omitted,
        "unavailableSites": ledger.unavailable_sites,
        "skippedLines": ledger.skipped_lines,
    })
}

/// One account's line in the bandwidth report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthAccountRow {
    #[serde(skip)]
    pub account_id: String,
    pub username: String,
    pub domain: String,
    pub status: AccountStatus,
    pub month: BTreeMap<&'static str, Option<BandwidthTotals>>,
    pub total_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub used_percent: Option<f64>,
    pub limit_state: &'static str,
    /// The plan's enforcement switch, and whether the sites serve the limit page this month.
    pub enforced: bool,
    pub limited: bool,
    pub custom_limit: bool,
    pub relief_through: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceState {
    pub state: &'static str,
    pub since: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BandwidthReport {
    pub state: &'static str,
    pub month: String,
    pub since: Option<String>,
    pub updated_at: Option<String>,
    pub sources: BTreeMap<&'static str, SourceState>,
    pub pending_bytes: u64,
    pub unavailable_sites: u64,
    pub skipped_lines: u64,
    pub accounts: Vec<BandwidthAccountRow>,
}

/// `within`, `near`, `over`, `unlimited` or `unmeasured` for a measured total against a limit.
pub fn limit_state(
    total_bytes: Option<u64>,
    limit_bytes: Option<u64>,
) -> (&'static str, Option<f64>) {
    let Some(total) = total_bytes else {
        return ("unmeasured", None);
    };
    let Some(limit) = limit_bytes.filter(|l| *l > 0) else {
        return ("unlimited", None);
    };
    let pct = ((total as f64 / limit as f64) * 1000.0).round() / 10.0;
    let state = if pct >= 100.0 {
        "over"
    } else if pct >= BANDWIDTH_NEAR_PERCENT {
        "near"
    } else {
        "within"
    };
    (state, Some(pct))
}

/// Builds the report from saved state and the ledger. Mail and FTP traffic is not read by this
/// meter, so those sources are reported unavailable and their columns stay empty.
pub fn build_report(
    snapshot: &StateSnapshot,
    ledger: Option<&BandwidthLedger>,
    log_dir: &Path,
    now: OffsetDateTime,
) -> BandwidthReport {
    let month = month_of(now);
    let stamp = now_iso(now);
    let today = &stamp[..10];
    let month_start = format!("{month}-01T00:00:00Z");
    let ledger = ledger.filter(|l| l.updated_at.is_some());
    let (sites, failed) = sites_of(snapshot, log_dir);
    let plans: BTreeMap<&str, &crate::ports::PlanRecord> =
        snapshot.plans.iter().map(|p| (p.id.as_str(), p)).collect();
    let unavailable = || SourceState {
        state: "unavailable",
        since: None,
    };
    let web_source = match ledger {
        Some(l) => SourceState {
            state: if l.pending_bytes > 0
                || l.unavailable_sites > 0
                || l.skipped_lines > 0
                || l.since.as_str() > month_start.as_str()
            {
                "partial"
            } else {
                "read"
            },
            since: Some(l.since.clone()),
        },
        None => unavailable(),
    };
    let mut accounts: Vec<BandwidthAccountRow> = snapshot
        .accounts
        .iter()
        .map(|acc| {
            let id = &acc.account.id;
            let web = ledger.and_then(|l| {
                let read = !failed.contains(id)
                    && sites.iter().filter(|s| &s.account_id == id).all(|s| {
                        l.cursors
                            .get(s.path.to_string_lossy().as_ref())
                            .is_some_and(|c| &c.account_id == id)
                    });
                read.then(|| {
                    l.months
                        .get(&month)
                        .and_then(|m| m.get(id))
                        .map(|e| e.web)
                        .unwrap_or_default()
                })
            });
            let total_bytes = web.map(|w| w.received_bytes + w.sent_bytes);
            let plan = plans.get(acc.account.plan_id.as_str()).copied();
            let limit_bytes = match plan.map(|p| acc.effective_resources(p).bandwidth_mb_month) {
                Some(Limit::Bounded(mb)) => Some(mb.saturating_mul(1024 * 1024)),
                _ => None,
            };
            let (state, used_percent) = limit_state(total_bytes, limit_bytes);
            BandwidthAccountRow {
                account_id: id.clone(),
                username: acc.account.username.clone(),
                domain: acc.account.primary_domain.clone(),
                status: acc.account.status,
                month: BTreeMap::from([("web", web), ("mail", None), ("ftp", None)]),
                total_bytes,
                limit_bytes,
                used_percent,
                limit_state: state,
                enforced: plan.is_some_and(|p| p.enforce_bandwidth),
                limited: acc.extra.bandwidth_limited_month.is_some(),
                custom_limit: acc
                    .extra
                    .limits
                    .as_ref()
                    .and_then(|l| l.resources.as_ref())
                    .and_then(|r| r.bandwidth_mb_month)
                    .is_some(),
                relief_through: acc
                    .extra
                    .bandwidth_relief_date
                    .clone()
                    .filter(|d| d.as_str() >= today),
            }
        })
        .collect();
    accounts.sort_by(|a, b| {
        b.total_bytes
            .cmp(&a.total_bytes)
            .then_with(|| a.username.cmp(&b.username))
    });
    let state = match ledger {
        None => "unavailable",
        // Mail and FTP are never read here, so a collected report is partial at best.
        Some(_) => "partial",
    };
    BandwidthReport {
        state,
        month,
        since: ledger.map(|l| l.since.clone()),
        updated_at: ledger.and_then(|l| l.updated_at.clone()),
        sources: BTreeMap::from([
            ("web", web_source),
            ("mail", unavailable()),
            ("ftp", unavailable()),
        ]),
        pending_bytes: ledger.map_or(0, |l| l.pending_bytes),
        unavailable_sites: ledger.map_or(0, |l| l.unavailable_sites),
        skipped_lines: ledger.map_or(0, |l| l.skipped_lines),
        accounts,
    }
}

fn now_iso(now: OffsetDateTime) -> String {
    now.to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// The facts one enforcement decision reads for an account.
#[derive(Debug, Clone, Copy)]
pub struct LimitFacts<'a> {
    pub current: Option<&'a str>,
    pub month: &'a str,
    pub enforced: bool,
    pub active: bool,
    /// The report was collected (not `unavailable`).
    pub measured: bool,
    pub limit_state: &'a str,
    pub relieved: bool,
}

/// The change to `bandwidthLimitedMonth`, if any: `Some((next, reason))`. A mark is set only on
/// proven use over the limit and is never lifted on missing data.
pub fn limit_decision(f: LimitFacts<'_>) -> Option<(Option<String>, Option<&'static str>)> {
    let over = f.enforced && f.active && f.measured && f.limit_state == "over" && !f.relieved;
    let (next, reason) = if over {
        (Some(f.month.to_owned()), None)
    } else if let Some(current) = f.current {
        let reason = if current != f.month {
            Some("month-rollover")
        } else if !f.enforced {
            Some("enforcement-off")
        } else if !f.active {
            Some("account-inactive")
        } else if f.relieved {
            Some("relieved")
        } else if matches!(f.limit_state, "within" | "near" | "unlimited") {
            Some("limit-raised")
        } else {
            None
        };
        match reason {
            Some(r) => (None, Some(r)),
            None => (Some(current.to_owned()), None),
        }
    } else {
        (None, None)
    };
    (next.as_deref() != f.current).then_some((next, reason))
}

/// One account whose mark changes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitChange {
    pub account_id: String,
    pub username: String,
    pub month: Option<String>,
    pub reason: Option<&'static str>,
    pub total_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    pub used_percent: Option<f64>,
}

pub fn limit_changes(snapshot: &StateSnapshot, report: &BandwidthReport) -> Vec<LimitChange> {
    let rows: BTreeMap<&str, &BandwidthAccountRow> = report
        .accounts
        .iter()
        .map(|r| (r.account_id.as_str(), r))
        .collect();
    let today = report
        .updated_at
        .as_deref()
        .map(|u| &u[..u.len().min(10)])
        .unwrap_or("");
    let mut out = Vec::new();
    for acc in &snapshot.accounts {
        let Some(row) = rows.get(acc.account.id.as_str()) else {
            continue;
        };
        let relieved = acc
            .extra
            .bandwidth_relief_date
            .as_deref()
            .is_some_and(|d| !today.is_empty() && d >= today);
        let facts = LimitFacts {
            current: acc.extra.bandwidth_limited_month.as_deref(),
            month: &report.month,
            enforced: row.enforced,
            active: acc.account.status == AccountStatus::Active,
            measured: report.state != "unavailable",
            limit_state: row.limit_state,
            relieved,
        };
        if let Some((month, reason)) = limit_decision(facts) {
            out.push(LimitChange {
                account_id: acc.account.id.clone(),
                username: acc.account.username.clone(),
                month,
                reason,
                total_bytes: row.total_bytes,
                limit_bytes: row.limit_bytes,
                used_percent: row.used_percent,
            });
        }
    }
    out
}

pub struct BandwidthMeterService {
    store: Arc<FileDesiredStateStore>,
    ledger_path: PathBuf,
    log_dir: PathBuf,
    /// Where newly read lines are spooled for the statistics engines; `None` spools nothing.
    stats: Option<crate::web_stats::StatsPaths>,
    lock: Mutex<()>,
}

impl BandwidthMeterService {
    pub fn new(store: Arc<FileDesiredStateStore>) -> Self {
        Self {
            stats: Some(crate::web_stats::StatsPaths::host()),
            ..Self::with_paths(
                store,
                PathBuf::from(BANDWIDTH_LEDGER_PATH),
                PathBuf::from(ACCOUNTS_ROOT),
            )
        }
    }

    pub fn with_paths(
        store: Arc<FileDesiredStateStore>,
        ledger_path: PathBuf,
        log_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            ledger_path,
            log_dir,
            stats: None,
            lock: Mutex::new(()),
        }
    }

    fn read_ledger(&self) -> Option<BandwidthLedger> {
        // A ledger that does not parse is not trusted: counting restarts.
        read_json_if_exists(&self.ledger_path).ok().flatten()
    }

    /// The ledger's last collection and the bytes still unread, for the statistics status.
    pub async fn ledger_summary(&self) -> Option<serde_json::Value> {
        let _guard = self.lock.lock().await;
        self.read_ledger().map(
            |l| serde_json::json!({ "updatedAt": l.updated_at, "pendingBytes": l.pending_bytes }),
        )
    }

    /// Root's statistics policy spaces collections (`bandwidthIntervalMinutes`); the scheduler
    /// ticks at the shortest spacing. A collection that ended behind goes on at the next tick.
    fn collection_due(&self, now: OffsetDateTime) -> bool {
        let minutes = crate::web_stats::read_config(self.store.root_dir())
            .ok()
            .flatten()
            .map_or(xpanel_os::web_stats::BANDWIDTH_STEP_MINUTES, |c| {
                c.policy.bandwidth_interval_minutes
            });
        let ledger = self.read_ledger();
        let behind = ledger.as_ref().is_some_and(is_behind);
        let updated = ledger.and_then(|l| l.updated_at);
        let last = xpanel_state::saved_time(updated.as_deref(), now);
        // a tick fires a little early or late: half a step of slack
        behind || last.is_none_or(|l| (now - l).whole_seconds() + 150 >= minutes as i64 * 60)
    }

    pub async fn report(&self) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.live().read_snapshot()?;
        let report = build_report(
            &snapshot,
            self.read_ledger().as_ref(),
            &self.log_dir,
            OffsetDateTime::now_utc(),
        );
        Ok(serde_json::to_value(report).unwrap_or_default())
    }

    pub async fn traffic(&self) -> Result<serde_json::Value> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.live().read_snapshot()?;
        Ok(traffic_report(
            &snapshot,
            self.read_ledger().as_ref(),
            OffsetDateTime::now_utc(),
        ))
    }

    /// Reads the site logs from their cursors and saves the ledger.
    pub async fn collect_once(&self) -> Result<()> {
        self.collect_at(OffsetDateTime::now_utc()).await
    }

    /// Passes over the logs until none is behind, for at most `limit`.
    async fn collect_for(&self, now: OffsetDateTime, limit: Duration) -> Result<()> {
        let started = Instant::now();
        loop {
            let pass = Instant::now();
            self.collect_at(now).await?;
            if started.elapsed() >= limit || !self.read_ledger().as_ref().is_some_and(is_behind) {
                return Ok(());
            }
            tokio::time::sleep(pass.elapsed()).await;
        }
    }

    pub async fn collect_at(&self, now: OffsetDateTime) -> Result<()> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.read_snapshot()?;
        let stamp = now_iso(now);
        let mut ledger = self
            .read_ledger()
            .unwrap_or_else(|| BandwidthLedger::empty(&stamp));
        let keep = months_kept(now);
        let (sites, failed) = sites_of(&snapshot, &self.log_dir);
        let mut tee = match &self.stats {
            Some(paths) => {
                crate::web_stats::Tee::load(paths, crate::web_stats::Engines::installed().any())
            }
            None => crate::web_stats::Tee::disabled(),
        };
        // Bounded reads (at most BANDWIDTH_TICK_READ_BYTES), so they run inline.
        collect_sites(&mut ledger, &sites, &keep, &mut tee, now.unix_timestamp());
        // The spool is saved before the ledger: a lost ledger write re-reads lines the marks
        // already hold, and a lost spool write shows as unread log bytes.
        if let Err(err) = tee.save().await {
            tracing::warn!(error = %err, "web statistics spool was not saved");
        }
        ledger.unavailable_sites += failed.len() as u64;
        ledger.months.retain(|m, _| keep.contains(m));
        ledger.updated_at = Some(stamp);
        atomic_write_json(&self.ledger_path, &ledger, 0o600)
    }

    /// Applies each plan's enforcement switch to the measured month in one state write bound to
    /// the revision the decisions were made on and audits every transition. The caller reconciles
    /// when this returns changes. A revision conflict changes nothing; the next collection decides
    /// again on fresh state.
    pub async fn record_limits(
        &self,
        db: &dyn AgentDbPort,
        now: OffsetDateTime,
    ) -> Result<Vec<LimitChange>> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.read_snapshot()?;
        let report = build_report(&snapshot, self.read_ledger().as_ref(), &self.log_dir, now);
        let changes = limit_changes(&snapshot, &report);
        if changes.is_empty() {
            return Ok(changes);
        }
        let pairs: Vec<(String, Option<String>)> = changes
            .iter()
            .map(|c| (c.account_id.clone(), c.month.clone()))
            .collect();
        let saved = self
            .store
            .set_bandwidth_limits(&pairs, Some(snapshot.revision));
        let (outcome, error) = match &saved {
            Ok(()) => (AuditOutcome::Ok, None),
            Err(err) => (AuditOutcome::Failed, Some(err.message.as_str())),
        };
        for c in &changes {
            audit_change(db, c, outcome, error).await;
        }
        saved.map(|()| changes)
    }

    /// Runs `rename`, which gives an account its other name in the saved state and moves its log
    /// folder, with no collection between it and the cursors that follow: a log under a path
    /// without a cursor is counted again from its start.
    pub(crate) async fn rename_account(
        &self,
        from: &str,
        to: &str,
        rename: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _guard = self.lock.lock().await;
        rename()?;
        let Some(mut ledger) = self.read_ledger() else {
            return Ok(());
        };
        let folder = |user: &str| format!("{}/", self.log_dir.join(user).display());
        let (from, to) = (folder(from), folder(to));
        let new = |path: String| match path.strip_prefix(&from) {
            Some(rest) => format!("{to}{rest}"),
            None => path,
        };
        ledger.cursors = std::mem::take(&mut ledger.cursors)
            .into_iter()
            .map(|(path, cursor)| (new(path), cursor))
            .collect();
        ledger.resume_at = ledger.resume_at.take().map(new);
        atomic_write_json(&self.ledger_path, &ledger, 0o600)
    }

    /// Rotates the site logs the meter follows, under the meter's lock so no collection reads
    /// between a rename and its cursor check.
    pub async fn rotate_logs<C: crate::log_rotation::RotationCommands>(
        &self,
        paths: &crate::log_rotation::RotationPaths,
        commands: &C,
        now: OffsetDateTime,
    ) -> Result<crate::log_rotation::RotationRun> {
        let _guard = self.lock.lock().await;
        let snapshot = self.store.read_snapshot()?;
        let cursors = self.read_ledger().map(|l| l.cursors).unwrap_or_default();
        let (sites, _) = sites_of(&snapshot, &self.log_dir);
        let sites: Vec<crate::log_rotation::RotationSite> = sites
            .into_iter()
            .map(|s| {
                let key = s.path.to_string_lossy().into_owned();
                crate::log_rotation::RotationSite {
                    cursor_identity: cursors
                        .get(&key)
                        .filter(|c| c.account_id == s.account_id)
                        .map(|c| c.identity.clone()),
                    path: s.path,
                    account_id: s.account_id,
                }
            })
            .collect();
        crate::log_rotation::rotate(
            paths,
            commands,
            &snapshot,
            &sites,
            now,
            std::time::Duration::from_secs(2),
        )
        .await
    }

    /// All web requests in the ledger.
    fn requests(&self) -> Option<u64> {
        let months = self.read_ledger()?.months;
        let entries = months.values().flat_map(BTreeMap::values);
        Some(entries.map(|e| e.web.count).sum())
    }

    /// One scheduled run: collect, record limit changes, and reconcile once when any changed so
    /// the sites serve or stop serving the limit page.
    pub async fn run(
        &self,
        db: &dyn AgentDbPort,
        reconciler: &HostReconciler,
        now: OffsetDateTime,
    ) -> Result<String> {
        if !self.collection_due(now) {
            return Ok("not due".to_owned());
        }
        let before = self.requests();
        self.collect_for(now, COLLECT_FOR).await?;
        // Without an earlier ledger the logs of a whole day are new.
        if let (Some(before), Some(after)) = (before, self.requests())
            && let Err(err) = crate::protection::count_requests(now, after.saturating_sub(before))
        {
            tracing::warn!(error = %err, "the requests of the websites were not counted");
        }
        let changes = self.record_limits(db, now).await?;
        if !changes.is_empty() {
            reconciler
                .reconcile_async(false, "system:bandwidth", Default::default())
                .await?;
        }
        let limited = changes.iter().filter(|c| c.month.is_some()).count();
        Ok(format!(
            "collected; {limited} limited, {} lifted",
            changes.len() - limited
        ))
    }
}

async fn audit_change(
    db: &dyn AgentDbPort,
    c: &LimitChange,
    outcome: AuditOutcome,
    error: Option<&str>,
) {
    let mut detail = BTreeMap::from([
        ("month".to_owned(), serde_json::json!(c.month)),
        ("usedPercent".to_owned(), serde_json::json!(c.used_percent)),
        ("limitBytes".to_owned(), serde_json::json!(c.limit_bytes)),
        ("totalBytes".to_owned(), serde_json::json!(c.total_bytes)),
        ("at".to_owned(), serde_json::json!(now_iso_millis_utc())),
    ]);
    if let Some(r) = c.reason {
        detail.insert("reason".to_owned(), serde_json::json!(r));
    }
    if let Some(e) = error {
        detail.insert(
            "error".to_owned(),
            serde_json::json!(e.chars().take(200).collect::<String>()),
        );
    }
    let action = if c.month.is_some() {
        "account.bandwidth_limited"
    } else {
        "account.bandwidth_limit_lifted"
    };
    let _ = db
        .append_audit(NewAuditEntry {
            actor: "system:bandwidth".to_owned(),
            action: action.to_owned(),
            target: format!("account:{}", c.username),
            detail,
            outcome,
            principal_id: None,
            ip: None,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn keep() -> BTreeSet<String> {
        months_kept(datetime!(2026-12-16 04:00 UTC))
    }

    fn line(time: &str, bytes: u64, request: u64) -> String {
        line_with(time, bytes, request, 200)
    }

    fn line_with(time: &str, bytes: u64, request: u64, status: u16) -> String {
        format!(
            "{{\"time\":\"{time}\",\"host\":\"a.test\",\"status\":{status},\"body_bytes\":1,\"bytes\":{bytes},\"request_bytes\":{request}}}\n"
        )
    }

    #[test]
    fn months_kept_are_current_and_previous() {
        assert_eq!(
            months_kept(datetime!(2026-01-01 00:00 UTC)),
            BTreeSet::from(["2025-12".to_owned(), "2026-01".to_owned()])
        );
    }

    #[test]
    fn log_lines_sum_into_the_utc_month_and_keep_a_partial_tail() {
        let mut ledger = BandwidthLedger::empty("2026-12-01T00:00:00Z");
        let mut buf = line("2026-12-16T05:00:00+01:00", 1000, 200);
        buf.push_str(&line("2026-12-01T00:30:00+01:00", 50, 5)); // 2026-11 in UTC
        buf.push_str("not json\n");
        buf.push_str(&line("2026-10-01T00:00:00+00:00", 7, 7)); // outside the kept months
        buf.push_str("{\"time\":\"2026-12-16T");
        let consumed = add_log_lines(&mut ledger, "acc", "a.test", buf.as_bytes(), false, &keep());
        assert_eq!(consumed, buf.rfind('\n').unwrap() + 1);
        assert_eq!(ledger.skipped_lines, 1);
        let dec = ledger.months["2026-12"]["acc"].web;
        assert_eq!(
            dec,
            BandwidthTotals {
                count: 1,
                received_bytes: 200,
                sent_bytes: 1000
            }
        );
        assert_eq!(ledger.months["2026-11"]["acc"].web.sent_bytes, 50);
        assert!(!ledger.months.contains_key("2026-10"));
    }

    #[test]
    fn each_site_keeps_its_requests_and_error_answers() {
        let mut ledger = BandwidthLedger::empty("2026-12-01T00:00:00Z");
        let mut buf = line("2026-12-16T05:00:00Z", 1000, 200);
        buf.push_str(&line_with("2026-12-16T05:01:00Z", 300, 100, 404));
        buf.push_str(&line_with("2026-12-16T05:02:00Z", 100, 50, 502));
        add_log_lines(&mut ledger, "acc", "a.test", buf.as_bytes(), false, &keep());
        add_log_lines(
            &mut ledger,
            "acc",
            "b.test",
            line("2026-12-16T06:00:00Z", 5, 5).as_bytes(),
            false,
            &keep(),
        );
        let entry = &ledger.months["2026-12"]["acc"];
        assert_eq!(
            entry.sites["a.test"],
            SiteTotals {
                count: 3,
                received_bytes: 350,
                sent_bytes: 1400,
                errors: 2
            }
        );
        assert_eq!(entry.sites["b.test"].count, 1);
        assert_eq!(entry.web.count, 4);
        assert_eq!(
            site_name(Path::new("/home/u/logs/nginx/a.test.access.log")),
            "a.test"
        );
    }

    #[test]
    fn the_traffic_report_lists_sites_busiest_first() {
        let acc = crate::account_runtime::tests::account();
        let snapshot = StateSnapshot {
            accounts: vec![acc.clone()],
            ..StateSnapshot::default()
        };
        let now = OffsetDateTime::parse("2026-12-16T07:00:00Z", &Rfc3339).unwrap();
        assert_eq!(traffic_report(&snapshot, None, now)["state"], "unavailable");
        let mut ledger = BandwidthLedger::empty("2026-12-01T00:00:00Z");
        ledger.updated_at = Some("2026-12-16T06:30:00Z".to_owned());
        let id = acc.account.id.as_str();
        add_log_lines(
            &mut ledger,
            id,
            "quiet.test",
            line("2026-12-16T05:00:00Z", 1, 1).as_bytes(),
            false,
            &keep(),
        );
        let busy = line_with("2026-12-16T05:00:00Z", 10, 2, 500).repeat(3);
        add_log_lines(
            &mut ledger,
            id,
            "busy.test",
            busy.as_bytes(),
            false,
            &keep(),
        );
        let report = traffic_report(&snapshot, Some(&ledger), now);
        assert_eq!(report["state"], "read");
        assert_eq!(report["rows"][0]["domain"], "busy.test");
        assert_eq!(report["rows"][0]["errors"], 3);
        assert_eq!(report["rows"][1]["requests"], 1);
        assert_eq!(report["accounts"][0]["account"], "alice");
        assert_eq!(report["accounts"][0]["requests"], 4);
        assert_eq!(report["accounts"][0]["errors"], 3);
    }

    #[test]
    fn an_oversized_line_is_skipped_only_on_a_full_read() {
        let mut ledger = BandwidthLedger::empty("x");
        let blob = vec![b'a'; LINE_MAX_BYTES];
        assert_eq!(
            add_log_lines(&mut ledger, "a", "a.test", &blob, false, &keep()),
            0
        );
        assert_eq!(
            add_log_lines(&mut ledger, "a", "a.test", &blob, true, &keep()),
            blob.len()
        );
        assert_eq!(ledger.skipped_lines, 1);
    }

    #[test]
    fn limit_state_classifies_over_near_within() {
        let mb = 1024 * 1024;
        assert_eq!(
            limit_state(Some(100 * mb), Some(100 * mb)),
            ("over", Some(100.0))
        );
        assert_eq!(
            limit_state(Some(85 * mb), Some(100 * mb)),
            ("near", Some(85.0))
        );
        assert_eq!(
            limit_state(Some(10 * mb), Some(100 * mb)),
            ("within", Some(10.0))
        );
        assert_eq!(limit_state(Some(10), None).0, "unlimited");
        assert_eq!(limit_state(None, Some(100)).0, "unmeasured");
    }

    fn facts<'a>(current: Option<&'a str>, state: &'a str) -> LimitFacts<'a> {
        LimitFacts {
            current,
            month: "2026-12",
            enforced: true,
            active: true,
            measured: true,
            limit_state: state,
            relieved: false,
        }
    }

    #[test]
    fn over_an_enforced_limit_sets_the_month() {
        assert_eq!(
            limit_decision(facts(None, "over")),
            Some((Some("2026-12".to_owned()), None))
        );
        assert_eq!(limit_decision(facts(Some("2026-12"), "over")), None);
        assert_eq!(limit_decision(facts(None, "near")), None);
        assert_eq!(limit_decision(facts(None, "within")), None);
    }

    #[test]
    fn unlimited_or_unenforced_plans_are_never_limited() {
        assert_eq!(limit_decision(facts(None, "unlimited")), None);
        let off = LimitFacts {
            enforced: false,
            ..facts(None, "over")
        };
        assert_eq!(limit_decision(off), None);
        let unmeasured = LimitFacts {
            measured: false,
            ..facts(None, "over")
        };
        assert_eq!(limit_decision(unmeasured), None);
    }

    #[test]
    fn marks_lift_on_rollover_raise_and_relief_but_not_on_missing_data() {
        assert_eq!(
            limit_decision(facts(Some("2026-11"), "unmeasured")),
            Some((None, Some("month-rollover")))
        );
        assert_eq!(
            limit_decision(facts(Some("2026-11"), "over")),
            Some((Some("2026-12".to_owned()), None))
        );
        assert_eq!(
            limit_decision(facts(Some("2026-12"), "within")),
            Some((None, Some("limit-raised")))
        );
        assert_eq!(
            limit_decision(facts(Some("2026-12"), "unlimited")),
            Some((None, Some("limit-raised")))
        );
        assert_eq!(limit_decision(facts(Some("2026-12"), "unmeasured")), None);
        let relieved = LimitFacts {
            relieved: true,
            ..facts(Some("2026-12"), "over")
        };
        assert_eq!(limit_decision(relieved), Some((None, Some("relieved"))));
        let off = LimitFacts {
            enforced: false,
            ..facts(Some("2026-12"), "over")
        };
        assert_eq!(limit_decision(off), Some((None, Some("enforcement-off"))));
        let suspended = LimitFacts {
            active: false,
            ..facts(Some("2026-12"), "over")
        };
        assert_eq!(
            limit_decision(suspended),
            Some((None, Some("account-inactive")))
        );
    }

    #[test]
    fn collection_follows_cursors_and_a_rotated_file() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        let path = dir.join("a.test.access.log");
        let sites = vec![Site {
            account_id: "acc".to_owned(),
            path: path.clone(),
        }];
        std::fs::write(&path, line("2026-12-16T01:00:00+00:00", 100, 10)).unwrap();
        let mut ledger = BandwidthLedger::empty("2026-12-01T00:00:00Z");
        collect_sites(
            &mut ledger,
            &sites,
            &keep(),
            &mut crate::web_stats::Tee::disabled(),
            OffsetDateTime::now_utc().unix_timestamp(),
        );
        assert_eq!(ledger.months["2026-12"]["acc"].web.count, 1);
        assert_eq!(ledger.pending_bytes, 0);

        // More lines, then the file is rotated and a new one started before the next collection.
        let mut more = std::fs::read_to_string(&path).unwrap();
        more.push_str(&line("2026-12-16T02:00:00+00:00", 200, 20));
        std::fs::write(&path, &more).unwrap();
        std::fs::rename(&path, rotated_path(&path)).unwrap();
        std::fs::write(&path, line("2026-12-16T03:00:00+00:00", 300, 30)).unwrap();
        collect_sites(
            &mut ledger,
            &sites,
            &keep(),
            &mut crate::web_stats::Tee::disabled(),
            OffsetDateTime::now_utc().unix_timestamp(),
        );
        let web = ledger.months["2026-12"]["acc"].web;
        assert_eq!(web.count, 3);
        assert_eq!(web.sent_bytes, 600);
        assert_eq!(web.received_bytes, 60);

        // A missing log is reported, never counted as zero traffic.
        std::fs::remove_file(&path).unwrap();
        collect_sites(
            &mut ledger,
            &sites,
            &keep(),
            &mut crate::web_stats::Tee::disabled(),
            OffsetDateTime::now_utc().unix_timestamp(),
        );
        assert_eq!(ledger.unavailable_sites, 1);
    }

    /// A meter over `names`, sites of the account alice, and the folder of their logs.
    fn meter_of(
        dir: &Path,
        names: &[String],
    ) -> (
        BandwidthMeterService,
        Arc<crate::routes::AgentAppState>,
        PathBuf,
    ) {
        let (state, _db) = crate::routes::tests::test_state(dir);
        crate::routes::tests::test_domains(dir, names);
        let logs = dir.join("logs");
        std::fs::create_dir_all(logs.join("alice/nginx")).unwrap();
        let meter = BandwidthMeterService::with_paths(
            state.store.clone(),
            dir.join("bandwidth.json"),
            logs.clone(),
        );
        (meter, state, logs.join("alice/nginx"))
    }

    /// nginx after its reopen signal: a new empty log for each site.
    struct Reopens(Vec<PathBuf>);

    impl crate::log_rotation::RotationCommands for Reopens {
        async fn run(&self, _argv: Vec<String>) -> Result<crate::executor::CommandResult> {
            for log in &self.0 {
                std::fs::write(log, b"").unwrap();
            }
            Ok(crate::executor::CommandResult {
                ok: true,
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[tokio::test]
    async fn every_site_of_a_server_of_600_is_counted_and_its_log_rotated() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        let names: Vec<String> = (0..600).map(|n| format!("s{n:03}.test")).collect();
        let (meter, _state, folder) = meter_of(&dir, &names);
        let now = OffsetDateTime::now_utc();
        let logs: Vec<PathBuf> = names
            .iter()
            .map(|n| folder.join(format!("{n}.access.log")))
            .collect();
        for log in &logs {
            std::fs::write(log, line(&now_iso(now), 100, 10)).unwrap();
        }
        meter.collect_at(now).await.unwrap();
        let ledger = meter.read_ledger().unwrap();
        assert_eq!((ledger.cursors.len(), ledger.unavailable_sites), (600, 0));

        let paths = crate::log_rotation::RotationPaths {
            state: dir.join("rotation.json"),
            logs: dir.join("logs"),
            staging: dir.join("staging"),
            state_root: dir.to_path_buf(),
        };
        let host = Reopens(logs);
        meter.rotate_logs(&paths, &host, now).await.unwrap();
        let tomorrow = now + time::Duration::days(1);
        let run = meter.rotate_logs(&paths, &host, tomorrow).await.unwrap();
        assert_eq!((run.rotated, run.failures), (600, 0));
    }

    #[tokio::test]
    async fn an_account_with_another_name_goes_on_where_its_logs_were_read() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        let (meter, _state, folder) = meter_of(&dir, &["a.test".to_owned()]);
        let now = OffsetDateTime::now_utc();
        std::fs::write(folder.join("a.test.access.log"), line(&now_iso(now), 9, 1)).unwrap();
        meter.collect_at(now).await.unwrap();
        let before = meter.read_ledger().unwrap();

        // A state that could not be written moves no cursor.
        let refused = || {
            Err(crate::error::xpanel_err(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "full",
            ))
        };
        assert!(
            meter
                .rename_account("alice", "alicia", refused)
                .await
                .is_err()
        );
        assert_eq!(meter.read_ledger().unwrap(), before);

        (meter.rename_account("alice", "alicia", || Ok(())).await).unwrap();
        let after = meter.read_ledger().unwrap();
        let moved = dir.join("logs/alicia/nginx/a.test.access.log");
        assert_eq!(
            after.cursors.keys().collect::<Vec<_>>(),
            [&moved.display().to_string()]
        );
        assert_eq!(after.months, before.months);
        // The way back, and again where it is done.
        for _ in 0..2 {
            (meter.rename_account("alicia", "alice", || Ok(())).await).unwrap();
            assert_eq!(meter.read_ledger().unwrap(), before);
        }
    }

    #[tokio::test]
    async fn one_run_catches_up_with_a_busy_site() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        let (meter, state, folder) = meter_of(&dir, &["busy.test".to_owned()]);
        let now = OffsetDateTime::now_utc();
        let one = line(&now_iso(now), 100, 10);
        let lines = 4 * BANDWIDTH_SITE_READ_BYTES / one.len();
        std::fs::write(folder.join("busy.test.access.log"), one.repeat(lines)).unwrap();
        meter
            .run(state.db.as_ref(), &state.reconciler, now)
            .await
            .unwrap();
        let left = meter.read_ledger().unwrap().pending_bytes;
        assert!(left < BANDWIDTH_SITE_READ_BYTES as u64, "{left}");
    }

    #[tokio::test]
    async fn a_run_that_is_behind_stops_at_its_time_and_the_next_tick_goes_on() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        let (meter, _state, folder) = meter_of(&dir, &["busy.test".to_owned()]);
        let now = OffsetDateTime::now_utc();
        let one = line(&now_iso(now), 100, 10);
        let text = one.repeat(3 * BANDWIDTH_SITE_READ_BYTES / one.len());
        std::fs::write(folder.join("busy.test.access.log"), text).unwrap();
        meter.collect_for(now, Duration::ZERO).await.unwrap();
        let left = meter.read_ledger().unwrap().pending_bytes;
        assert!(left > BANDWIDTH_SITE_READ_BYTES as u64, "{left}");
        // Root may space collections by hours; what is behind does not wait for that.
        let soon = now + time::Duration::seconds(10);
        assert!(meter.collection_due(soon));
        meter.collect_for(soon, COLLECT_FOR).await.unwrap();
        assert!(!meter.collection_due(soon));
    }

    #[test]
    fn a_moved_site_log_counts_its_last_lines_once_then_is_dropped() {
        let dir = crate::test_dir::TestDir::new("xpanel-bw");
        std::fs::create_dir_all(dir.join("nginx")).unwrap();
        std::fs::create_dir_all(dir.join("accounts/alice/nginx")).unwrap();
        let old = dir.join("nginx/a.test.access.log");
        let new = dir.join("accounts/alice/nginx/a.test.access.log");
        let site = |path: &Path| {
            vec![Site {
                account_id: "acc".to_owned(),
                path: path.to_path_buf(),
            }]
        };
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let collect = |ledger: &mut BandwidthLedger, sites: &[Site], at: i64| {
            collect_sites(
                ledger,
                sites,
                &keep(),
                &mut crate::web_stats::Tee::disabled(),
                at,
            );
        };
        let append = |path: &Path, text: String| {
            let mut all = std::fs::read_to_string(path).unwrap_or_default();
            all.push_str(&text);
            std::fs::write(path, all).unwrap();
        };
        let mut ledger = BandwidthLedger::empty("2026-12-01T00:00:00Z");
        append(&old, line("2026-12-16T01:00:00+00:00", 100, 10));
        collect(&mut ledger, &site(&old), now);
        assert_eq!(ledger.months["2026-12"]["acc"].web.count, 1);

        // The upgraded agent names the new log before the generation that writes it is applied:
        // nginx still writes the old one, which is read on from its cursor.
        append(&old, line("2026-12-16T02:00:00+00:00", 200, 20));
        collect(&mut ledger, &site(&new), now);
        assert_eq!(ledger.months["2026-12"]["acc"].web.count, 2);
        assert_eq!(ledger.unavailable_sites, 1);
        let old_key = old.to_string_lossy().into_owned();
        assert!(ledger.cursors.contains_key(&old_key));

        // After the reload the old workers' last lines land in the old log, new lines in the new.
        append(&old, line("2026-12-16T03:00:00+00:00", 300, 30));
        append(&new, line("2026-12-16T04:00:00+00:00", 400, 40));
        collect(&mut ledger, &site(&new), now);
        let web = ledger.months["2026-12"]["acc"].web;
        assert_eq!((web.count, web.sent_bytes), (4, 1000));
        assert_eq!((ledger.unavailable_sites, ledger.pending_bytes), (0, 0));

        // A day after its last write the old log is dropped; nothing is counted twice.
        collect(&mut ledger, &site(&new), now + RETIRED_LOG_FOLLOW_SECS + 60);
        collect(&mut ledger, &site(&new), now + RETIRED_LOG_FOLLOW_SECS + 60);
        let web = ledger.months["2026-12"]["acc"].web;
        assert_eq!((web.count, web.sent_bytes), (4, 1000));
        assert_eq!(
            ledger.cursors.keys().cloned().collect::<Vec<_>>(),
            [new.to_string_lossy().into_owned()]
        );
    }
}
