//! The reports other mail servers send about the domains here: who sends in the name of a domain
//! (DMARC aggregate reports, RFC 7489) and whether mail to it came encrypted (TLS reports,
//! RFC 8460). They arrive in a hidden mailbox of the account; the night, or a button, reads and
//! removes them and keeps the numbers of each day.
//!
//! Anybody can send such a message, so nothing in it is trusted: its size, its unpacked size and
//! its rows are bounded, a document type is refused and with it every entity, names are cut and
//! cleaned, and only numbers about domains of the account that asked for reports are kept.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration as Wait;

use mail_parser::{MessageParser, MessagePart};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Date, Duration, OffsetDateTime};
use xpanel_core::validation::is_public;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::host_call::invalid;
use crate::mail_messages::Dovecot;
use crate::mail_quality::{Answer, Lookups};
use crate::ports::{AccountRecord, now_iso_millis_utc};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const FOLDER: &str = "/var/lib/xpanel/svc/mail-reports";
const MESSAGE_MAX: u64 = 10 * 1024 * 1024;
const UNPACKED_MAX: u64 = 8 * 1024 * 1024;
/// A TLS report counts sessions by reason and stays small.
const JSON_MAX: usize = 1024 * 1024;
const NODES_MAX: u32 = 500_000;
/// A report describes its rows in elements. The reader compares every attribute of an element with
/// the others and carries every namespace down, so a page of them would keep it busy for minutes.
const ATTRIBUTES_MAX: usize = 64;
const NAMESPACES_MAX: usize = 16;
const ROWS_MAX: usize = 100_000;
/// The messages of one run; the rest waits for the next one.
const MESSAGES: usize = 500;
/// The messages that are saved and removed together.
const AT_ONCE: usize = 25;
/// The addresses one day of a domain keeps by themselves; what is beyond counts as `other`.
const SOURCES: usize = 500;
const REPORTERS: usize = 50;
/// The reports about one domain and day that are counted. Real senders send one each.
const REPORTS: u32 = 100;
/// The addresses and reporters all days of an account keep together.
const ENTRIES: usize = 50_000;
/// More than the file of an account at all these bounds: a larger one was not written here.
const FILE_MAX: u64 = 64 * 1024 * 1024;
const SEEN: usize = 20_000;
const KEPT_DAYS: i64 = 90;
const SHOWN: usize = 200;
/// The addresses one run asks the names of.
const NAMES: usize = 100;
const OTHER: &str = "other";

static READING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The numbers of an account.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Book {
    read_at: Option<String>,
    /// Messages of the last run that were no report.
    unreadable: u64,
    domains: BTreeMap<String, BTreeMap<Date, Day>>,
    /// The reports that were counted, by their own name, so that none counts twice.
    seen: BTreeMap<String, Date>,
    /// What the addresses are called.
    names: BTreeMap<IpAddr, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Day {
    /// The reports counted here.
    reports: u32,
    sources: BTreeMap<String, Source>,
    encrypted: u64,
    failed: u64,
    reasons: BTreeMap<String, u64>,
    reporters: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Source {
    passed: u64,
    failed: u64,
    held: u64,
    refused: u64,
}

impl Source {
    fn add(&mut self, other: &Self) {
        self.passed = self.passed.saturating_add(other.passed);
        self.failed = self.failed.saturating_add(other.failed);
        self.held = self.held.saturating_add(other.held);
        self.refused = self.refused.saturating_add(other.refused);
    }

    fn count(&self) -> u64 {
        self.passed.saturating_add(self.failed)
    }
}

impl Day {
    fn entries(&self) -> usize {
        self.sources.len() + self.reporters.len()
    }
}

/// One report as it was read.
#[derive(Debug, PartialEq)]
struct Report {
    /// The reporter and its name for the report.
    id: String,
    by: String,
    day: Date,
    domains: BTreeMap<String, Day>,
}

/// Words of a stranger, for a page: one line of ordinary letters.
fn plain(text: &str) -> String {
    let kept = text
        .chars()
        .filter(|c| c.is_alphanumeric() || " .-_&,()@/".contains(*c));
    kept.take(80).collect::<String>().trim().to_owned()
}

fn domain_of(text: &str) -> String {
    text.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// The day most of the time between two moments lies in.
fn middle(begin: OffsetDateTime, end: OffsetDateTime) -> Date {
    let half = (end - begin).max(Duration::ZERO).min(Duration::days(7)) / 2_i32;
    (begin + half).date()
}

/// Whether the elements of `xml` are as plain as those of a report.
fn is_simple(xml: &str) -> bool {
    let elements = xml.split('<').skip(1);
    let mut elements = elements.filter(|e| !e.starts_with(['!', '?', '/']));
    xml.matches("xmlns").count() <= NAMESPACES_MAX
        && elements.all(|e| e.bytes().filter(|b| *b == b'=').count() <= ATTRIBUTES_MAX)
}

/// A DMARC aggregate report.
fn dmarc(xml: &str) -> Option<Report> {
    if !is_simple(xml) {
        return None;
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: NODES_MAX,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(xml, options).ok()?;
    let root = document.root_element();
    if root.tag_name().name() != "feedback" {
        return None;
    }
    fn child<'a>(node: roxmltree::Node<'a, 'a>, name: &str) -> Option<roxmltree::Node<'a, 'a>> {
        node.children().find(|c| c.tag_name().name() == name)
    }
    fn text<'a>(node: roxmltree::Node<'a, 'a>, path: &[&str]) -> Option<&'a str> {
        let found = path.iter().try_fold(node, |n, name| child(n, name))?;
        found.text().map(str::trim)
    }
    let moment = |field: &str| {
        let seconds = text(root, &["report_metadata", "date_range", field])?;
        OffsetDateTime::from_unix_timestamp(seconds.parse().ok()?).ok()
    };
    let by = plain(text(root, &["report_metadata", "org_name"])?);
    let id = text(root, &["report_metadata", "report_id"])?;
    let domain = domain_of(text(root, &["policy_published", "domain"])?);
    let mut day = Day::default();
    let rows = root
        .children()
        .filter(|n| n.tag_name().name() == "record")
        .filter_map(|n| child(n, "row"));
    for row in rows.take(ROWS_MAX) {
        let address = text(row, &["source_ip"]).and_then(|a| a.parse::<IpAddr>().ok());
        let count = text(row, &["count"]).and_then(|n| n.parse::<u32>().ok());
        let (Some(address), Some(count)) = (address, count) else {
            continue;
        };
        let count = u64::from(count);
        let verdict = |name: &str| text(row, &["policy_evaluated", name]).unwrap_or_default();
        let passed = verdict("dkim") == "pass" || verdict("spf") == "pass";
        let done = |what: &str| {
            if verdict("disposition") == what {
                count
            } else {
                0
            }
        };
        let source = Source {
            passed: if passed { count } else { 0 },
            failed: if passed { 0 } else { count },
            held: done("quarantine"),
            refused: done("reject"),
        };
        let address = address.to_canonical().to_string();
        add_source(&mut day, &address, &source, SOURCES);
    }
    day.reporters.insert(by.clone());
    Some(Report {
        id: format!("{by} {}", plain(id)),
        by,
        day: middle(moment("begin")?, moment("end")?),
        domains: BTreeMap::from([(domain, day)]),
    })
}

/// Counts an address by itself while the day has fewer than `most`.
fn add_source(day: &mut Day, address: &str, source: &Source, most: usize) {
    let known = day.sources.contains_key(address) || day.sources.len() < most;
    let key = if known { address } else { OTHER };
    day.sources.entry(key.to_owned()).or_default().add(source);
}

/// The reasons RFC 8460 4.3 knows.
const REASONS: [&str; 11] = [
    "starttls-not-supported",
    "certificate-host-mismatch",
    "certificate-expired",
    "certificate-not-trusted",
    "validation-failure",
    "tlsa-invalid",
    "dnssec-invalid",
    "dane-required",
    "sts-policy-fetch-error",
    "sts-policy-invalid",
    "sts-webpki-invalid",
];

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TlsReport {
    organization_name: String,
    date_range: TlsRange,
    report_id: String,
    policies: Vec<TlsPolicy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TlsRange {
    start_datetime: String,
    end_datetime: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TlsPolicy {
    policy: TlsDomain,
    #[serde(default)]
    summary: TlsSummary,
    #[serde(default)]
    failure_details: Option<Vec<TlsFailure>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TlsDomain {
    policy_domain: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
struct TlsSummary {
    total_successful_session_count: u64,
    total_failure_session_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TlsFailure {
    #[serde(default)]
    result_type: String,
    #[serde(default)]
    failed_session_count: u64,
}

/// A TLS report.
fn tls(body: &[u8]) -> Option<Report> {
    if body.len() > JSON_MAX {
        return None;
    }
    let read: TlsReport = serde_json::from_slice(body).ok()?;
    let moment = |text: &str| OffsetDateTime::parse(text, &Rfc3339).ok();
    let by = plain(&read.organization_name);
    let number = |n: u64| n.min(u32::MAX.into());
    let mut domains: BTreeMap<String, Day> = BTreeMap::new();
    for policy in read.policies.iter().take(1000) {
        let domain = domain_of(&policy.policy.policy_domain);
        let day = domains.entry(domain).or_default();
        let sum = &policy.summary;
        day.encrypted = (day.encrypted).saturating_add(number(sum.total_successful_session_count));
        day.failed = (day.failed).saturating_add(number(sum.total_failure_session_count));
        let details = policy.failure_details.iter().flatten();
        for detail in details.take(1000) {
            let reason = REASONS.iter().find(|r| **r == detail.result_type);
            let reason = reason.unwrap_or(&OTHER);
            let count = day.reasons.entry((*reason).to_owned()).or_default();
            *count = count.saturating_add(number(detail.failed_session_count));
        }
        day.reporters.insert(by.clone());
    }
    Some(Report {
        id: format!("tls {by} {}", plain(&read.report_id)),
        by,
        day: middle(
            moment(&read.date_range.start_datetime)?,
            moment(&read.date_range.end_datetime)?,
        ),
        domains,
    })
}

/// What `packed` holds: itself, or the one file in it. Never more than `UNPACKED_MAX`.
fn unpacked(packed: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let limit = UNPACKED_MAX + 1;
    if packed.starts_with(&[0x1f, 0x8b]) {
        let reader = flate2::read::GzDecoder::new(packed);
        reader.take(limit).read_to_end(&mut out).ok()?;
    } else if packed.starts_with(b"PK\x03\x04") {
        let mut archive = zip::ZipArchive::new(Cursor::new(packed)).ok()?;
        if archive.len() != 1 {
            return None;
        }
        let file = archive.by_index(0).ok()?;
        file.take(limit).read_to_end(&mut out).ok()?;
    } else {
        out.extend_from_slice(packed);
    }
    (out.len() as u64 <= UNPACKED_MAX).then_some(out)
}

/// The report in a message: its body or its first attachment that is one.
fn report_in(raw: &[u8]) -> Option<Report> {
    let message = MessageParser::new().parse(raw)?;
    let is_report = |part: &MessagePart<'_>| {
        let kind = part.content_type().and_then(|t| t.subtype());
        let kind = kind.unwrap_or_default().to_ascii_lowercase();
        let named = part
            .attachment_name()
            .unwrap_or_default()
            .to_ascii_lowercase();
        ["zip", "gzip", "xml", "json"]
            .iter()
            .any(|k| kind.contains(k))
            || [".zip", ".gz", ".xml", ".json"]
                .iter()
                .any(|k| named.ends_with(k))
    };
    message.parts().filter(is_report).take(5).find_map(|part| {
        let content = unpacked(&part.decoded())?;
        let content = content.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&content);
        match content.trim_ascii_start().first()? {
            b'{' => tls(content),
            b'<' => dmarc(std::str::from_utf8(content).ok()?),
            _ => None,
        }
    })
}

impl Book {
    /// Counts a report once, for the domains in `asked`. False when it counts nothing.
    fn add(&mut self, report: Report, asked: &BTreeSet<String>, today: Date) -> bool {
        let fresh = (today - Duration::days(KEPT_DAYS)..=today).contains(&report.day);
        if !fresh || self.seen.contains_key(&report.id) {
            return false;
        }
        let days = self.domains.values().flat_map(BTreeMap::values);
        let mut kept: usize = days.map(Day::entries).sum();
        let mut counted = false;
        for (domain, new) in report.domains {
            if !asked.contains(&domain) {
                continue;
            }
            let days = self.domains.entry(domain).or_default();
            let day = days.entry(report.day).or_default();
            if day.reports >= REPORTS {
                continue;
            }
            counted = true;
            day.reports += 1;
            let before = day.entries();
            let room = ENTRIES.saturating_sub(kept);
            let most = SOURCES.min(day.sources.len() + room);
            for (address, source) in &new.sources {
                add_source(day, address, source, most);
            }
            day.encrypted = day.encrypted.saturating_add(new.encrypted);
            day.failed = day.failed.saturating_add(new.failed);
            for (reason, count) in new.reasons {
                let sum = day.reasons.entry(reason).or_default();
                *sum = sum.saturating_add(count);
            }
            if day.reporters.len() < REPORTERS && kept + day.entries() - before < ENTRIES {
                day.reporters.insert(report.by.clone());
            }
            kept += day.entries() - before;
        }
        if counted {
            // The oldest names make room, so that a full list keeps no new report out.
            if self.seen.len() >= SEEN {
                let oldest = self.seen.iter().min_by_key(|(_, day)| **day);
                if let Some(id) = oldest.map(|(id, _)| id.clone()) {
                    self.seen.remove(&id);
                }
            }
            self.seen.insert(report.id, report.day);
        }
        counted
    }

    /// Forgets what is older than the days that are kept, and domains the account gave up.
    fn forget(&mut self, own: &BTreeSet<String>, today: Date) {
        let first = today - Duration::days(KEPT_DAYS);
        self.domains.retain(|domain, _| own.contains(domain));
        for days in self.domains.values_mut() {
            days.retain(|day, _| *day >= first);
        }
        self.seen.retain(|_, day| *day >= first);
        let days = self.domains.values().flat_map(BTreeMap::values);
        let used: BTreeSet<&str> = days
            .flat_map(|d| d.sources.keys().map(String::as_str))
            .collect();
        self.names
            .retain(|ip, _| used.contains(ip.to_string().as_str()));
    }

    /// The public addresses without a name yet, those that sent most first: a question for the
    /// name of any other would only tell a stranger's report about the network inside.
    fn nameless(&self) -> Vec<IpAddr> {
        let mut sums: BTreeMap<IpAddr, u64> = BTreeMap::new();
        for day in self.domains.values().flat_map(BTreeMap::values) {
            for (address, source) in &day.sources {
                if let Ok(ip) = address.parse()
                    && is_public(ip)
                    && !self.names.contains_key(&ip)
                {
                    *sums.entry(ip).or_default() += source.count().min(u32::MAX.into());
                }
            }
        }
        let mut all: Vec<_> = sums.into_iter().collect();
        all.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        all.into_iter().take(NAMES).map(|(ip, _)| ip).collect()
    }

    fn view(&self, domain: &str, days: i64, today: Date, here: &BTreeSet<String>) -> Value {
        let first = today - Duration::days(days - 1);
        let kept = self.domains.get(domain);
        let shown = || kept.into_iter().flatten().filter(|(day, _)| **day >= first);
        let mut sum = Day::default();
        let mut all = Source::default();
        let mut per_day = Vec::new();
        for (day, numbers) in shown() {
            let mut whole = Source::default();
            for (address, source) in &numbers.sources {
                whole.add(source);
                sum.sources.entry(address.clone()).or_default().add(source);
            }
            all.add(&whole);
            sum.encrypted = sum.encrypted.saturating_add(numbers.encrypted);
            sum.failed = sum.failed.saturating_add(numbers.failed);
            for (reason, count) in &numbers.reasons {
                *sum.reasons.entry(reason.clone()).or_default() += count;
            }
            sum.reporters.extend(numbers.reporters.iter().cloned());
            per_day.push(json!({
                "day": day.to_string(), "passed": whole.passed, "failed": whole.failed,
            }));
        }
        let mut sources: Vec<_> = sum.sources.iter().collect();
        sources.sort_by_key(|(_, s)| std::cmp::Reverse((s.failed, s.passed)));
        let senders = sources.len();
        let sources: Vec<Value> = sources
            .into_iter()
            .take(SHOWN)
            .map(|(address, s)| {
                let ip = address.parse::<IpAddr>().ok();
                json!({
                    "address": ip, "name": ip.and_then(|ip| self.names.get(&ip)),
                    "here": here.contains(address), "messages": s.count(), "passed": s.passed,
                    "failed": s.failed, "held": s.held, "refused": s.refused,
                })
            })
            .collect();
        let reasons = sum.reasons.iter();
        let reasons: Vec<Value> = reasons
            .map(|(reason, count)| json!({ "reason": reason, "sessions": count }))
            .collect();
        json!({
            "domain": domain, "days": days, "readAt": self.read_at, "unreadable": self.unreadable,
            "messages": all.count(), "passed": all.passed, "failed": all.failed,
            "held": all.held, "refused": all.refused, "senders": senders, "sources": sources,
            "perDay": per_day, "reporters": sum.reporters,
            "tls": { "encrypted": sum.encrypted, "failed": sum.failed, "reasons": reasons },
        })
    }
}

fn file_of(account_id: &str) -> PathBuf {
    PathBuf::from(FOLDER).join(format!("{account_id}.json"))
}

fn book_of(account_id: &str) -> Result<Book> {
    book_in(&file_of(account_id))
}

/// The numbers in `file`; one that is damaged or too large is an error and stays as it is.
fn book_in(file: &Path) -> Result<Book> {
    if std::fs::metadata(file).is_ok_and(|m| m.len() > FILE_MAX) {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("unable to read {}: file too large", file.display()),
        ));
    }
    Ok(read_json_if_exists(file)?.unwrap_or_default())
}

/// Reads and removes the reports that wait for an account.
async fn read(
    state: &AgentAppState,
    account_id: &str,
    username: &str,
    asked: BTreeSet<String>,
) -> Result<Book> {
    let _held = READING.lock().await;
    let mut book = book_of(account_id)?;
    let today = OffsetDateTime::now_utc().date();
    book.forget(&asked, today);
    book.unreadable = 0;
    let user = xpanel_os::mail_domains::report_box(account_id);
    let dovecot = Dovecot::of_user(&state.executor, user);
    let mut waiting = dovecot.search("INBOX", &["all"]).await?;
    waiting.truncate(MESSAGES);
    let sizes = dovecot
        .fetch("INBOX", "uid size.physical", &waiting, 1024 * 1024)
        .await?;
    let small: BTreeSet<u32> = sizes
        .iter()
        .filter_map(|row| {
            let number = |field: &str| match row.get(field)? {
                Value::String(text) => text.parse::<u64>().ok(),
                other => other.as_u64(),
            };
            let uid = u32::try_from(number("uid")?).ok()?;
            (number("size.physical")? <= MESSAGE_MAX).then_some(uid)
        })
        .collect();
    std::fs::create_dir_all(FOLDER)
        .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))?;
    let mut unfetched = None;
    let mut fetched = 0;
    // A few at a time, so that a run that is cut meets only the last of them again.
    for some in waiting.chunks(AT_ONCE) {
        let mut done = Vec::with_capacity(some.len());
        for uid in some {
            let report = if small.contains(uid) {
                let raw = match dovecot.raw_message("INBOX", *uid).await {
                    Ok((_, raw)) => raw,
                    // It stays where it is, and the others are read.
                    Err(e) => {
                        unfetched = Some(e);
                        continue;
                    }
                };
                fetched += 1;
                let read = tokio::task::spawn_blocking(move || report_in(&raw)).await;
                // A panic over a crafted message is one message that is no report.
                read.unwrap_or_default()
            } else {
                None
            };
            done.push(*uid);
            match report {
                Some(report) => _ = book.add(report, &asked, today),
                None => book.unreadable += 1,
            }
        }
        // Saved before they are removed: a report that is read again is known by its name.
        atomic_write_json(&file_of(account_id), &book, 0o600)?;
        if !done.is_empty() && !dovecot.expunge("INBOX", &done).await? {
            tracing::warn!(account = %username, "the reports that were read could not be removed");
        }
    }
    if let Some(error) = unfetched {
        // One that cannot be read is no reason to stop; none that can is.
        if fetched == 0 {
            return Err(error);
        }
        tracing::warn!(account = %username, error = %error.message, "a report could not be read");
    }
    let mut dns = Lookups::new(&state.executor, Wait::from_secs(20));
    for ip in book.nameless() {
        if let Answer::Records(names) = dns.dig("PTR", &ip.to_string()).await {
            let name = names.first().map(|n| domain_of(n)).unwrap_or_default();
            book.names.insert(ip, plain(&name));
        }
    }
    book.read_at = Some(now_iso_millis_utc());
    atomic_write_json(&file_of(account_id), &book, 0o600)?;
    Ok(book)
}

/// The domains of an account whose reports are collected here.
fn asked(state: &AgentAppState, account_id: &str) -> Result<BTreeSet<String>> {
    let snapshot = state.store.read_snapshot()?;
    let all = crate::mail_domains::settled(Some(state.store.root_dir()), &snapshot);
    let on = all
        .into_iter()
        .filter(|(_, s)| s.account_id == account_id && s.set.reports);
    Ok(on.map(|(domain, _)| domain).collect())
}

/// `reports` and `read-reports` of one domain.
pub(crate) async fn handle(
    state: &AgentAppState,
    acc: &AccountRecord,
    op: &str,
    body: &Value,
) -> Result<Value> {
    let domain = body["domain"].as_str().unwrap_or_default();
    let days = match body["days"].as_i64().unwrap_or(30) {
        days @ (7 | 30 | 90) => days,
        _ => return Err(invalid("days", "the days must be 7, 30 or 90")),
    };
    let asked = asked(state, &acc.account.id)?;
    let book = match op {
        "read-reports" if !asked.is_empty() => {
            read(state, &acc.account.id, &acc.account.username, asked).await?
        }
        "reports" | "read-reports" => book_of(&acc.account.id)?,
        _ => return Err(invalid("op", "unknown operation")),
    };
    let snapshot = state.store.read_snapshot()?;
    let here = snapshot.ip_pool.iter().flat_map(|ip| {
        let public = ip.public_address.clone();
        [Some(ip.address.clone()), public]
    });
    let here = here.flatten().collect();
    let today = OffsetDateTime::now_utc().date();
    Ok(book.view(domain, days, today, &here))
}

/// Reads what waits for every account, and forgets the numbers of accounts that are gone.
pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    let snapshot = state.store.read_snapshot()?;
    let all = crate::mail_domains::settled(Some(state.store.root_dir()), &snapshot);
    let mut accounts: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for (domain, s) in all.into_iter().filter(|(_, s)| s.set.reports) {
        let account = accounts.entry((s.account_id, s.username)).or_default();
        account.insert(domain);
    }
    let mut failed = Vec::new();
    for ((id, username), asked) in accounts {
        if let Err(e) = read(state, &id, &username, asked).await {
            failed.push(format!("{username}: {}", e.message));
        }
    }
    let known: BTreeSet<String> = (snapshot.accounts.iter())
        .map(|a| format!("{}.json", a.account.id))
        .collect();
    for entry in std::fs::read_dir(FOLDER).into_iter().flatten().flatten() {
        if !known.contains(entry.file_name().to_string_lossy().as_ref()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(XpanelError::new(
        ErrorCode::ServiceUnavailable,
        failed.join("; "),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use time::macros::date;

    const DMARC: &str = r#"<?xml version="1.0"?><feedback xmlns="urn:x"><report_metadata>
<org_name>Example <![CDATA[<b>]]>Mail</org_name><report_id>42</report_id>
<date_range><begin>1798588800</begin><end>1798675199</end></date_range></report_metadata>
<policy_published><domain>A.test</domain><p>none</p></policy_published>
<record><row><source_ip>10.1.2.3</source_ip><count>7</count><policy_evaluated><disposition>none</disposition><dkim>pass</dkim><spf>fail</spf></policy_evaluated></row></record>
<record><row><source_ip>198.51.100.9</source_ip><count>3</count><policy_evaluated><disposition>reject</disposition><dkim>fail</dkim><spf>fail</spf></policy_evaluated></row></record>
<record><row><source_ip>not an address</source_ip><count>9</count></row></record></feedback>"#;
    const TLS: &str = r#"{"organization-name":"Example","date-range":{"start-datetime":"2026-12-30T00:00:00Z","end-datetime":"2026-12-30T23:59:59Z"},"report-id":"r1","policies":[{"policy":{"policy-type":"sts","policy-domain":"a.test"},"summary":{"total-successful-session-count":12,"total-failure-session-count":2},"failure-details":[{"result-type":"certificate-expired","failed-session-count":1},{"result-type":"<script>","failed-session-count":1}]}]}"#;
    const DAY: Date = date!(2026 - 12 - 30);

    fn message(kind: &str, name: &str, body: &[u8]) -> Vec<u8> {
        use base64::Engine as _;
        let body = base64::engine::general_purpose::STANDARD.encode(body);
        format!("From: r@example.test\r\nSubject: Report\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nA report.\r\n--b\r\nContent-Type: {kind}\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{body}\r\n--b--\r\n").into_bytes()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(data).unwrap();
        out.finish().unwrap()
    }

    fn zipped(files: &[&str]) -> Vec<u8> {
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in files {
            let options = zip::write::SimpleFileOptions::default();
            out.start_file(*name, options).unwrap();
            out.write_all(DMARC.as_bytes()).unwrap();
        }
        out.finish().unwrap().into_inner()
    }

    #[test]
    fn reports_are_read_in_every_form_they_come_in() {
        let zip = message("application/zip", "r.zip", &zipped(&["r.xml"]));
        let report = report_in(&zip).expect("a zipped report");
        assert_eq!((report.by.as_str(), report.day), ("Example bMail", DAY));
        let day = &report.domains["a.test"];
        assert_eq!(day.sources["10.1.2.3"].passed, 7);
        assert_eq!(day.sources["198.51.100.9"].refused, 3);
        assert_eq!(day.sources.len(), 2);
        let gz = message("application/gzip", "r.xml.gz", &gzip(DMARC.as_bytes()));
        assert_eq!(report_in(&gz).as_ref(), Some(&report));
        let tls = message(
            "application/tlsrpt+gzip",
            "r.json.gz",
            &gzip(TLS.as_bytes()),
        );
        let day = &report_in(&tls).expect("a TLS report").domains["a.test"];
        assert_eq!((day.encrypted, day.failed), (12, 2));
        assert_eq!(day.reasons["certificate-expired"], 1);
        assert_eq!(day.reasons[OTHER], 1);
    }

    #[test]
    fn a_crafted_message_is_no_report() {
        let bomb = gzip(&vec![b' '; UNPACKED_MAX as usize + 1]);
        let entity = DMARC.replace(
            "<feedback",
            "<!DOCTYPE feedback [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><feedback",
        );
        let many = |what: &str, times: usize| {
            let all: String = (0..times)
                .map(|n| what.replace('#', &n.to_string()))
                .collect();
            DMARC.replace("<row>", &format!("<row{all}>")).into_bytes()
        };
        let numbers = format!("{{\"policies\":[{}0]}}", "0,".repeat(JSON_MAX));
        for (kind, body) in [
            ("application/xml", many(" a#=\">\"", ATTRIBUTES_MAX + 1)),
            (
                "application/xml",
                many(" xmlns:a#=\"x\"", NAMESPACES_MAX + 1),
            ),
            ("application/json", numbers.into_bytes()),
            ("application/gzip", bomb),
            ("application/zip", zipped(&["a.xml", "b.xml"])),
            ("application/xml", entity.into_bytes()),
            ("application/json", b"{\"policies\":[]}".to_vec()),
            ("application/zip", b"PK\x03\x04broken".to_vec()),
        ] {
            assert_eq!(report_in(&message(kind, "r", &body)), None, "{kind}");
        }
        assert_eq!(report_in(b"Subject: hello\r\n\r\nno report"), None);
    }

    #[test]
    fn a_report_counts_once_and_only_for_a_domain_that_asked() {
        let asked = BTreeSet::from(["a.test".to_owned()]);
        let today = date!(2026 - 12 - 31);
        let mut book = Book::default();
        assert!(book.add(dmarc(DMARC).unwrap(), &asked, today));
        assert!(!book.add(dmarc(DMARC).unwrap(), &asked, today));
        assert!(book.add(tls(TLS.as_bytes()).unwrap(), &asked, today));
        let other = DMARC.replace("A.test", "b.test").replace(">42<", ">43<");
        assert!(!book.add(dmarc(&other).unwrap(), &asked, today));
        let old = DMARC
            .replace("17985888", "17885888")
            .replace(">42<", ">44<");
        assert!(!book.add(dmarc(&old).unwrap(), &asked, today));

        let here = BTreeSet::from(["10.1.2.3".to_owned()]);
        let view = book.view("a.test", 7, today, &here);
        assert_eq!((&view["passed"], &view["failed"]), (&json!(7), &json!(3)));
        assert_eq!(view["sources"][0]["address"], "198.51.100.9");
        assert_eq!(view["sources"][1]["here"], true);
        assert_eq!(view["tls"]["encrypted"], 12);
        assert_eq!(view["perDay"][0]["day"], "2026-12-30");
        // Nobody is asked for the name of an address that is not public.
        assert_eq!(book.nameless(), ["198.51.100.9".parse::<IpAddr>().unwrap()]);

        let saved = serde_json::to_vec(&book).unwrap();
        assert_eq!(serde_json::from_slice::<Book>(&saved).unwrap(), book);
        book.forget(&asked, today + Duration::days(KEPT_DAYS));
        assert!(book.seen.is_empty() && book.domains["a.test"].is_empty());
    }

    #[test]
    fn a_flood_of_addresses_stays_small() {
        let mut day = Day::default();
        let one = Source {
            passed: 1,
            ..Source::default()
        };
        for n in 0..SOURCES + 40 {
            add_source(&mut day, &format!("2001:db8::{n:x}"), &one, SOURCES);
        }
        assert_eq!(day.sources.len(), SOURCES + 1);
        assert_eq!(day.sources[OTHER].passed, 40);
    }

    #[test]
    fn invented_reports_neither_fill_the_book_nor_keep_real_ones_out() {
        let asked = BTreeSet::from(["a.test".to_owned()]);
        let today = date!(2026 - 12 - 31);
        let report = |id: &str| Report {
            id: id.to_owned(),
            ..dmarc(DMARC).unwrap()
        };
        let mut book = Book::default();
        for n in 0..REPORTS {
            assert!(book.add(report(&n.to_string()), &asked, today));
        }
        assert!(!book.add(report("one more"), &asked, today));
        assert_eq!(book.seen.len(), REPORTS as usize);

        // A list of names that is full forgets the oldest one.
        let old = today - Duration::days(9);
        let names = (0..SEEN).map(|n| (format!("x{n:05}"), today - Duration::days(1)));
        let mut book = Book {
            seen: names.collect(),
            ..Book::default()
        };
        book.seen.insert("x00007".to_owned(), old);
        assert!(book.add(report("real"), &asked, today));
        assert!(book.seen.len() == SEEN && !book.seen.contains_key("x00007"));

        // An account that keeps as many addresses as it may counts the next ones as `other`.
        let full = Day {
            sources: (0..ENTRIES)
                .map(|n| (n.to_string(), Source::default()))
                .collect(),
            ..Day::default()
        };
        let mut book = Book::default();
        let days = book.domains.entry("b.test".to_owned()).or_default();
        days.insert(old, full);
        assert!(book.add(report("real"), &asked, today));
        let day = &book.domains["a.test"][&DAY];
        assert_eq!(day.sources.keys().collect::<Vec<_>>(), [OTHER]);
        assert_eq!(day.sources[OTHER].count(), 10);
        assert!(day.reporters.is_empty());
    }

    #[test]
    fn a_file_that_is_too_large_is_refused_unread() {
        let file = std::env::temp_dir().join(format!("xpanel-book-{}", uuid::Uuid::new_v4()));
        assert_eq!(book_in(&file).unwrap(), Book::default());
        std::fs::File::create(&file)
            .and_then(|f| f.set_len(FILE_MAX + 1))
            .unwrap();
        let read = book_in(&file);
        std::fs::remove_file(&file).unwrap();
        assert!(read.unwrap_err().message.contains("too large"));
    }
}
