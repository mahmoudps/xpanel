//! The server's Postfix delivery log: one bounded journal window read as JSON, trusted by the
//! fields journald sets itself (SYSLOG_IDENTIFIER is text any local user can set), correlated by
//! queue id into messages, then projected as the delivery report, the monitor summary, or the
//! relayer and sent-domain reports.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::executor::{DEFAULT_MAX_OUTPUT_BYTES, LinuxHostExecutor};
use crate::journal::Journal;
use crate::mail_queue::is_queue_id;
use crate::ports::{StateSnapshot, now_iso_millis_utc};

/// journalctl(1) -t matches SYSLOG_IDENTIFIER; Postfix daemons log as postfix/<service>.
const IDENTIFIERS: [&str; 12] = [
    "postfix/smtp",
    "postfix/lmtp",
    "postfix/local",
    "postfix/qmgr",
    "postfix/smtpd",
    "postfix/cleanup",
    "postfix/bounce",
    "postfix/error",
    "postfix/virtual",
    "postfix/pipe",
    "rspamd",
    "spamd",
];
pub const MAX_LINES: usize = 20_000;
const MAX_WINDOW_SECONDS: i64 = 7 * 24 * 3600;
const MESSAGE_BUDGET: usize = 900 * 1024;
const MAX_OUT: usize = 200;
const REPORT_ROWS_MAX: usize = 500;
pub const STATUSES: [&str; 6] = [
    "sent", "deferred", "bounced", "expired", "rejected", "queued",
];
const DELIVERY_SOURCES: [&str; 6] = ["smtp", "lmtp", "local", "virtual", "pipe", "error"];
const ORDER: [&str; 5] = ["expired", "bounced", "deferred", "rejected", "sent"];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

macro_rules! pattern {
    ($name:ident, $p:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            re(&CELL, $p)
        }
    };
}

// Postfix log_adhoc(3): QUEUEID: to=<a>[, orig_to=<a>], relay=R[, conn_use=N], delay=D, delays=a/b/c/d, dsn=X.Y.Z, status=S (text)
pattern!(
    delivery_re,
    r"^to=<([^<>]{0,254})>(?:, orig_to=<([^<>]{0,254})>)?, relay=([^\s,]{1,300})(?:, conn_use=[0-9]{1,9})?, delay=[0-9]{1,9}(?:\.[0-9]{1,6})?, delays=(?:[0-9]{1,9}(?:\.[0-9]{1,6})?/){3}[0-9]{1,9}(?:\.[0-9]{1,6})?, dsn=([245]\.[0-9]{1,3}\.[0-9]{1,3}), status=(sent|deferred|bounced|expired)(?: \((.*)\))?$"
);
pattern!(
    queued_re,
    r"^from=<([^<>]{0,254})>, size=([0-9]{1,15}), nrcpt=([0-9]{1,9}) \(queue active\)$"
);
pattern!(
    expired_re,
    r"^from=<([^<>]{0,254})>, status=expired, returned to sender$"
);
pattern!(
    client_re,
    r"^client=([^\s,]{1,300})((?:, [a-z_]{1,32}=[^,]{0,300})*)$"
);
pattern!(sasl_re, r", sasl_username=([^\s,]{1,254})");
pattern!(
    notice_re,
    r"^sender (?:non-delivery|delivery status|delay) notification: ([0-9A-Za-z]{6,26})$"
);
pattern!(prefix_re, r"^([0-9A-Za-z]{6,26}): (.*)$");
pattern!(
    reject_dsn_re,
    r"(?:^|[\s:])[245][0-9]{2} ([245]\.[0-9]{1,3}\.[0-9]{1,3})(?:\s|$)"
);
pattern!(reject_dsn_tail_re, r": ([245]\.[0-9]{1,3}\.[0-9]{1,3}) ");
pattern!(reject_from_re, r"; ?from=<([^<>]{0,254})>");
pattern!(reject_to_re, r" to=<([^<>]{0,254})>");
pattern!(
    reject_reason_re,
    r"^(?:milter-)?reject: [A-Z-]+ from [^\s:]+: (.*?)(?:; from=<.*)?$"
);
// rspamd_task_write_log: "... qid: <QUEUEID>, ... (default: F (no action): [1.20/15.00] [...])"
pattern!(
    rspamd_re,
    r"\bqid: <([0-9A-Za-z]{6,26})>.*?: \[(-?[0-9]{1,6}(?:\.[0-9]{1,3})?)/-?[0-9]"
);
// spamd(8): "spamd: result: . 3 - SYMBOLS scantime=... mid=<id>,..."
pattern!(
    spamd_re,
    r"^spamd: result: \S (-?[0-9]{1,6}) - .*\bmid=(<[^<>]{1,998}>)"
);
pattern!(
    exe_re,
    r"^/usr/(?:lib|libexec)/postfix/(?:sbin/|bin/)?([a-z]{3,8})$"
);

/// Remote-controlled text: control and bidi characters become spaces, bounded to `max` bytes.
fn clip(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = if c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        {
            ' '
        } else {
            c
        };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

fn lower(s: Option<&str>) -> String {
    s.unwrap_or("").to_ascii_lowercase()
}

fn domain_of(address: Option<&str>) -> String {
    let a = lower(address);
    a.rsplit_once('@')
        .map_or(String::new(), |(_, d)| d.to_owned())
}

/// A search window: whole-second UTC instants, positive and at most 7 days long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub since: String,
    pub until: String,
}

fn instant(v: &str) -> Option<OffsetDateTime> {
    let ok = v.len() == 20
        && v.ends_with('Z')
        && v.as_bytes()[10] == b'T'
        && v[..19]
            .bytes()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7 | 10 | 13 | 16) || b.is_ascii_digit());
    ok.then(|| OffsetDateTime::parse(v, &Rfc3339).ok())
        .flatten()
}

impl Window {
    pub fn new(since: &str, until: &str) -> Result<Self> {
        let span = match (instant(since), instant(until)) {
            (Some(s), Some(u)) => (u - s).whole_seconds(),
            _ => 0,
        };
        if span <= 0 || span > MAX_WINDOW_SECONDS {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "since and until must be whole-second UTC instants at most 7 days apart",
            ));
        }
        Ok(Self {
            since: since.to_owned(),
            until: until.to_owned(),
        })
    }

    /// journalctl(1) over the lines of Postfix and the scanners in the window, as JSON records.
    fn args(&self) -> Vec<String> {
        // systemd.time(7): "YYYY-MM-DD HH:MM:SS UTC" is an absolute timestamp.
        let at = |v: &str| format!("{} {} UTC", &v[..10], &v[11..19]);
        let mut args: Vec<String> = [
            "--no-pager",
            "-o",
            "json",
            "--output-fields=MESSAGE,SYSLOG_IDENTIFIER,_EXE",
        ]
        .map(str::to_owned)
        .into();
        args.extend([
            "--since".to_owned(),
            at(&self.since),
            "--until".to_owned(),
            at(&self.until),
        ]);
        for id in IDENTIFIERS {
            args.extend(["-t".to_owned(), id.to_owned()]);
        }
        args.extend(crate::mail_policy::ENGINE_UNITS.map(|u| format!("_SYSTEMD_UNIT={u}")));
        args.extend(crate::journal::postfix_matches());
        args
    }
}

/// Search filters of the delivery report; values are compared, never passed to a command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub sender: Option<String>,
    pub recipient: Option<String>,
    pub domain: Option<String>,
    pub status: Option<String>,
    pub dsn: Option<String>,
}

fn fragment(v: &str) -> bool {
    (1..=254).contains(&v.len())
        && !v
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"'))
}

fn domain_name(v: &str) -> bool {
    v.len() <= 253
        && v.contains('.')
        && v.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl Filters {
    pub fn parse(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let bad = || xpanel_err(ErrorCode::Validation, "unsupported mail log filter");
        let mut f = Self::default();
        for (key, slot) in [("sender", &mut f.sender), ("recipient", &mut f.recipient)] {
            if let Some(v) = get(key) {
                if !fragment(&v) {
                    return Err(bad());
                }
                *slot = Some(v.to_ascii_lowercase());
            }
        }
        if let Some(v) = get("domain").map(|d| d.to_ascii_lowercase()) {
            if !domain_name(&v) {
                return Err(bad());
            }
            f.domain = Some(v);
        }
        if let Some(v) = get("status") {
            if !STATUSES.contains(&v.as_str()) {
                return Err(bad());
            }
            f.status = Some(v);
        }
        if let Some(v) = get("dsn") {
            let mut parts = v.split('.');
            let class = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            if !["2", "4", "5"].contains(&class)
                || rest.len() > 2
                || rest
                    .iter()
                    .any(|p| !(1..=3).contains(&p.len()) || !p.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(bad());
            }
            f.dsn = Some(v);
        }
        Ok(f)
    }

    fn to_json(&self) -> Value {
        let mut o = serde_json::Map::new();
        for (k, v) in [
            ("sender", &self.sender),
            ("recipient", &self.recipient),
            ("domain", &self.domain),
            ("status", &self.status),
            ("dsn", &self.dsn),
        ] {
            if let Some(v) = v {
                o.insert(k.into(), json!(v));
            }
        }
        Value::Object(o)
    }
}

#[derive(Debug, Clone, Default)]
struct Line {
    at: String,
    source: String,
    queue_id: Option<String>,
    kind: &'static str,
    text: String,
    recipient: Option<String>,
    original: Option<String>,
    status: Option<String>,
    dsn: Option<String>,
    relay: Option<String>,
    response: Option<String>,
    sender: Option<String>,
    size: Option<u64>,
    nrcpt: Option<u64>,
    message_id: Option<String>,
    client: Option<String>,
    sasl: Option<String>,
}

#[derive(Debug, Clone)]
struct Recipient {
    key: String,
    address: String,
    original: Option<String>,
    status: String,
    dsn: Option<String>,
    relay: Option<String>,
    response: Option<String>,
    at: String,
    attempts: u64,
}

#[derive(Debug, Clone, Default)]
struct Built {
    queue_id: Option<String>,
    first_seen: String,
    last_seen: String,
    sender: Option<String>,
    size: Option<u64>,
    nrcpt: Option<u64>,
    message_id: Option<String>,
    client: Option<String>,
    sasl: Option<String>,
    expired: bool,
    recipients: Vec<Recipient>,
    lines: Vec<Line>,
    spam: Option<f64>,
}

/// One read of the journal window.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    state: &'static str,
    reason: Option<&'static str>,
    observed_at: String,
    window: Option<Window>,
    line_limit_reached: bool,
    counts: [u64; 5],
    messages: Vec<Built>,
}

enum Record {
    Line(String, String, String),
    Untrusted,
    Unparsed,
}

/// One `journalctl -o json` record: the time, the trusted source and the message text.
fn journal_record(line: &str) -> Record {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Record::Unparsed;
    };
    let (Some(text), Some(id), Some(ts)) = (
        v["MESSAGE"].as_str(),
        v["SYSLOG_IDENTIFIER"].as_str(),
        v["__REALTIME_TIMESTAMP"].as_str(),
    ) else {
        return Record::Unparsed;
    };
    let exe = v["_EXE"].as_str();
    let source = match id {
        "rspamd" if exe == Some("/usr/bin/rspamd") => "rspamd".to_owned(),
        "spamd" if exe == Some("/usr/bin/perl") => "spamd".to_owned(),
        "rspamd" | "spamd" => return Record::Untrusted,
        _ => {
            let Some(service) = id
                .strip_prefix("postfix/")
                .filter(|s| IDENTIFIERS.contains(&id) && !s.is_empty())
            else {
                return Record::Unparsed;
            };
            let real = exe
                .and_then(|e| exe_re().captures(e))
                .map(|c| c[1].to_owned());
            // lmtp is installed as a link to smtp; /proc/<pid>/exe can resolve to either name.
            if real.as_deref() != Some(service)
                && !(service == "lmtp" && real.as_deref() == Some("smtp"))
            {
                return Record::Untrusted;
            }
            service.to_owned()
        }
    };
    let Some(at) = ts
        .parse::<i128>()
        .ok()
        .filter(|_| ts.len() <= 17)
        .and_then(|us| OffsetDateTime::from_unix_timestamp_nanos(us / 1000 * 1_000_000).ok())
    else {
        return Record::Unparsed;
    };
    let at = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    );
    Record::Line(at, source, text.to_owned())
}

fn reject_line(at: &str, source: &str, queue_id: Option<&str>, body: &str) -> Option<Line> {
    if source != "smtpd" && source != "cleanup" {
        return None;
    }
    // smtpd(8): "reject: RCPT from host[ip]: 554 5.7.1 text; from=<a> to=<b> ..."; cleanup(8)
    // puts ": X.Y.Z text" after the envelope.
    let dsn = reject_dsn_re()
        .captures(body)
        .or_else(|| reject_dsn_tail_re().captures(body))?[1]
        .to_owned();
    let recipient = reject_to_re().captures(body).map(|c| c[1].to_owned());
    let reason = reject_reason_re()
        .captures(body)
        .map_or(body.to_owned(), |c| c[1].to_owned());
    Some(Line {
        at: at.into(),
        source: source.into(),
        queue_id: queue_id.map(str::to_owned),
        kind: "rejected",
        text: clip(body, 1024),
        status: Some("rejected".into()),
        dsn: Some(dsn),
        sender: reject_from_re().captures(body).map(|c| c[1].to_owned()),
        response: recipient.as_ref().map(|_| clip(&reason, 1024)),
        recipient,
        ..Default::default()
    })
}

enum Parsed {
    Line(Box<Line>),
    Skip,
    Unparsed,
}

/// One Postfix message: a delivery event, a well-formed line that is not one, or unparsed.
fn postfix_line(at: &str, source: &str, text: &str) -> Parsed {
    if let Some(rest) = text.strip_prefix("NOQUEUE: ") {
        if rest.starts_with("reject: ") || rest.starts_with("milter-reject: ") {
            return reject_line(at, source, None, rest)
                .map_or(Parsed::Unparsed, |l| Parsed::Line(Box::new(l)));
        }
        return Parsed::Skip;
    }
    let Some(c) = prefix_re().captures(text) else {
        return Parsed::Skip;
    };
    if !is_queue_id(&c[1]) {
        return Parsed::Skip;
    }
    let (queue_id, body) = (c[1].to_owned(), c[2].to_owned());
    let line = |kind: &'static str| Line {
        at: at.into(),
        source: source.into(),
        queue_id: Some(queue_id.clone()),
        kind,
        text: clip(&body, 1024),
        ..Default::default()
    };
    let parsed = if body.starts_with("to=<") {
        delivery_re()
            .captures(&body)
            .filter(|_| DELIVERY_SOURCES.contains(&source))
            .map(|m| Line {
                recipient: Some(m[1].to_owned()),
                original: m.get(2).map(|o| o.as_str().to_owned()),
                relay: Some(m[3].to_owned()),
                dsn: Some(m[4].to_owned()),
                status: Some(m[5].to_owned()),
                response: m.get(6).map(|r| clip(r.as_str(), 1024)),
                ..line("delivery")
            })
    } else if body.starts_with("from=<") {
        if source != "qmgr" {
            None
        } else if let Some(m) = queued_re().captures(&body) {
            Some(Line {
                sender: Some(m[1].to_owned()),
                size: m[2].parse().ok(),
                nrcpt: m[3].parse().ok(),
                ..line("queued")
            })
        } else {
            expired_re().captures(&body).map(|m| Line {
                sender: Some(m[1].to_owned()),
                ..line("expired")
            })
        }
    } else if body == "removed" {
        (source == "qmgr").then(|| line("removed"))
    } else if body.starts_with("client=") {
        client_re()
            .captures(&body)
            .filter(|_| source == "smtpd")
            .map(|m| Line {
                client: Some(m[1].to_owned()),
                sasl: sasl_re().captures(&m[2]).map(|s| s[1].to_owned()),
                ..line("client")
            })
    } else if let Some(id) = body.strip_prefix("message-id=") {
        (source == "cleanup").then(|| Line {
            message_id: Some(clip(id, 998)),
            ..line("message-id")
        })
    } else if body.starts_with("reject: ") || body.starts_with("milter-reject: ") {
        reject_line(at, source, Some(&queue_id), &body)
    } else {
        let notice = notice_re()
            .captures(&body)
            .filter(|m| source == "bounce" && is_queue_id(&m[1]));
        return notice.map_or(Parsed::Skip, |_| {
            Parsed::Line(Box::new(line("notification")))
        });
    };
    parsed.map_or(Parsed::Unparsed, |l| Parsed::Line(Box::new(l)))
}

fn apply(m: &mut Built, l: Line) {
    m.last_seen.clone_from(&l.at);
    match l.kind {
        "client" => {
            m.client.clone_from(&l.client);
            m.sasl.clone_from(&l.sasl);
        }
        "message-id" => m.message_id.clone_from(&l.message_id),
        "queued" => {
            m.sender.clone_from(&l.sender);
            m.size = l.size;
            m.nrcpt = l.nrcpt;
        }
        "expired" => m.expired = true,
        _ => {}
    }
    if m.sender.is_none() {
        m.sender.clone_from(&l.sender);
    }
    if let Some(to) = &l.recipient {
        let key = format!("{}\n{}", lower(Some(to)), lower(l.original.as_deref()));
        let attempts = m
            .recipients
            .iter()
            .find(|r| r.key == key)
            .map_or(0, |r| r.attempts);
        m.recipients.retain(|r| r.key != key);
        m.recipients.push(Recipient {
            key,
            address: clip(to, 254),
            original: l.original.as_deref().map(|o| clip(o, 254)),
            status: l.status.clone().unwrap_or_default(),
            dsn: l.dsn.clone(),
            relay: l.relay.clone(),
            response: l.response.clone(),
            at: l.at.clone(),
            attempts: attempts + 1,
        });
    }
    m.lines.push(l);
}

fn status_of(recipients: &[&Recipient], expired: bool) -> (&'static str, Option<String>) {
    for status in ORDER {
        let hit = recipients.iter().find(|r| {
            if status == "expired" {
                r.status == "expired" || (expired && r.status == "deferred")
            } else {
                r.status == status
            }
        });
        if hit.is_some() || (status == "expired" && expired) {
            return (status, hit.and_then(|r| r.dsn.clone()));
        }
    }
    ("queued", None)
}

impl Built {
    fn status(&self) -> (&'static str, Option<String>) {
        status_of(&self.recipients.iter().collect::<Vec<_>>(), self.expired)
    }
}

/// Correlates journal records by queue id; a message closes when qmgr logs "removed".
pub fn observe_text(stdout: &str, window: &Window) -> Observation {
    let mut obs = Observation {
        state: "read",
        observed_at: now_iso_millis_utc(),
        window: Some(window.clone()),
        ..Default::default()
    };
    // journalctl(1) prints "-- No entries --" for an empty match unless --quiet is given.
    let lines: Vec<&str> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty() && l.trim() != "-- No entries --")
        .collect();
    let [records, events, skipped, unparsed, untrusted] = &mut obs.counts;
    let mut open: HashMap<String, Built> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut done: Vec<Built> = Vec::new();
    let mut scores: HashMap<String, f64> = HashMap::new();
    for raw in lines {
        *records += 1;
        let (at, source, text) = match journal_record(raw) {
            Record::Untrusted => {
                *untrusted += 1;
                continue;
            }
            Record::Unparsed => {
                *unparsed += 1;
                continue;
            }
            Record::Line(a, s, t) => (a, s, t),
        };
        if source == "rspamd" || source == "spamd" {
            let verdict = if source == "rspamd" {
                rspamd_re()
                    .captures(&text)
                    .map(|c| (c[1].to_owned(), c[2].to_owned()))
            } else {
                spamd_re()
                    .captures(&text)
                    .map(|c| (c[2].to_owned(), c[1].to_owned()))
            };
            if let Some((key, score)) = verdict
                && let Ok(score) = score.parse::<f64>()
            {
                scores.insert(key, score);
            }
            *skipped += 1;
            continue;
        }
        let line = match postfix_line(&at, &source, &text) {
            Parsed::Unparsed => {
                *unparsed += 1;
                continue;
            }
            Parsed::Skip => {
                *skipped += 1;
                continue;
            }
            Parsed::Line(l) => *l,
        };
        *events += 1;
        let qid = line.queue_id.clone();
        let mut m = qid
            .as_ref()
            .and_then(|q| open.remove(q))
            .unwrap_or_else(|| Built {
                queue_id: qid.clone(),
                first_seen: line.at.clone(),
                last_seen: line.at.clone(),
                ..Default::default()
            });
        let removed = line.kind == "removed";
        apply(&mut m, line);
        match qid {
            Some(q) if !removed => {
                if !order.contains(&q) {
                    order.push(q.clone());
                }
                open.insert(q, m);
            }
            Some(q) => {
                order.retain(|o| *o != q);
                done.push(m);
            }
            None => done.push(m),
        }
    }
    done.extend(order.iter().filter_map(|q| open.remove(q)));
    for m in &mut done {
        m.spam = m
            .queue_id
            .as_ref()
            .and_then(|q| scores.get(q))
            .or_else(|| m.message_id.as_ref().and_then(|i| scores.get(i)))
            .copied();
    }
    obs.messages = done;
    obs
}

fn unavailable(window: &Window, reason: &'static str) -> Observation {
    Observation {
        state: "unavailable",
        reason: Some(reason),
        observed_at: now_iso_millis_utc(),
        window: Some(window.clone()),
        ..Default::default()
    }
}

/// Reads the journal window once.
pub async fn observe(window: &Window) -> Observation {
    let executor = LinuxHostExecutor::with_limits(60_000, DEFAULT_MAX_OUTPUT_BYTES);
    observe_journal(&Journal::new(&executor), window).await
}

async fn observe_journal(journal: &Journal<'_>, window: &Window) -> Observation {
    match journal.newest(window.args(), MAX_LINES).await {
        Some((log, cut)) => Observation {
            line_limit_reached: cut,
            ..observe_text(&log, window)
        },
        None => unavailable(window, "journal_unavailable"),
    }
}

fn top(counts: HashMap<String, u64>) -> Vec<(String, u64)> {
    let mut rows: Vec<(String, u64)> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(10);
    rows
}

fn summary(messages: &[Built]) -> Value {
    let mut statuses: BTreeMap<&str, u64> = STATUSES.iter().map(|s| (*s, 0)).collect();
    let mut deliveries: BTreeMap<&str, u64> = ["sent", "deferred", "bounced", "expired"]
        .iter()
        .map(|s| (*s, 0))
        .collect();
    let (mut senders, mut domains, mut reasons) = (HashMap::new(), HashMap::new(), HashMap::new());
    for m in messages {
        *statuses.entry(m.status().0).or_default() += 1;
        if let Some(s) = &m.sender {
            *senders.entry(lower(Some(s))).or_default() += 1;
        }
        let mut seen: Vec<String> = m
            .recipients
            .iter()
            .map(|r| domain_of(Some(&r.address)))
            .filter(|d| !d.is_empty())
            .collect();
        seen.sort();
        seen.dedup();
        for d in seen {
            *domains.entry(d).or_default() += 1;
        }
        for l in m.lines.iter().filter(|l| l.kind == "delivery") {
            let Some(status) = l.status.as_deref() else {
                continue;
            };
            if let Some(n) = deliveries.get_mut(status) {
                *n += 1;
            }
            if status == "deferred" {
                // Group by the final ": " clause; bracketed hosts and addresses are elided.
                let tail = l
                    .response
                    .as_deref()
                    .unwrap_or("")
                    .rsplit(": ")
                    .next()
                    .unwrap_or("");
                let mut reason = String::new();
                let mut depth = (0, 0);
                for c in tail.chars() {
                    match c {
                        '<' => {
                            depth.0 += 1;
                            if depth.0 == 1 {
                                reason.push('<');
                            }
                        }
                        '>' if depth.0 > 0 => {
                            depth.0 -= 1;
                            if depth.0 == 0 {
                                reason.push('>');
                            }
                        }
                        '[' => {
                            depth.1 += 1;
                            if depth.1 == 1 {
                                reason.push('[');
                            }
                        }
                        ']' if depth.1 > 0 => {
                            depth.1 -= 1;
                            if depth.1 == 0 {
                                reason.push(']');
                            }
                        }
                        _ if depth == (0, 0) => reason.push(c),
                        _ => {}
                    }
                }
                let key = format!(
                    "{}\n{}",
                    l.dsn.as_deref().unwrap_or(""),
                    clip(reason.trim(), 256)
                );
                *reasons.entry(key).or_default() += 1;
            }
        }
    }
    json!({
        "messages": messages.len(),
        "statuses": statuses,
        "deliveries": deliveries,
        "topSenders": top(senders).into_iter().map(|(a, n)| json!({ "address": clip(&a, 254), "messages": n })).collect::<Vec<_>>(),
        "topRecipientDomains": top(domains).into_iter().map(|(d, n)| json!({ "domain": clip(&d, 254), "recipients": n })).collect::<Vec<_>>(),
        "deferralReasons": top(reasons).into_iter().map(|(k, n)| {
            let (dsn, reason) = k.split_once('\n').unwrap_or(("", ""));
            json!({ "dsn": (!dsn.is_empty()).then_some(dsn), "reason": reason, "count": n })
        }).collect::<Vec<_>>(),
    })
}

fn public_message(m: &Built) -> Value {
    let (status, dsn) = m.status();
    let recipients: Vec<Value> = m
        .recipients
        .iter()
        .take(MAX_OUT)
        .map(|r| {
            json!({
                "address": r.address, "originalAddress": r.original, "status": r.status, "dsn": r.dsn,
                "relay": r.relay, "response": r.response, "at": r.at, "attempts": r.attempts,
            })
        })
        .collect();
    let skip = m.lines.len().saturating_sub(MAX_OUT);
    let events: Vec<Value> = m.lines[skip..]
        .iter()
        .map(|l| json!({ "at": l.at, "source": l.source, "kind": l.kind, "text": l.text }))
        .collect();
    json!({
        "queueId": m.queue_id,
        "firstSeen": m.first_seen,
        "lastSeen": m.last_seen,
        "sender": m.sender.as_deref().map(|s| clip(s, 254)),
        "size": m.size,
        "recipientCount": m.nrcpt,
        "spamScore": m.spam,
        "messageId": m.message_id,
        "client": m.client.as_deref().map(|c| clip(c, 300)),
        "saslUsername": m.sasl.as_deref().map(|s| clip(s, 254)),
        "status": status,
        "dsn": dsn,
        "recipients": recipients,
        "recipientsOmitted": m.recipients.len().saturating_sub(MAX_OUT),
        "events": events,
        "eventsOmitted": skip,
    })
}

fn matches(m: &Built, status: &str, f: &Filters) -> bool {
    let has = |hay: Option<&str>, needle: &str| lower(hay).contains(needle);
    f.sender
        .as_deref()
        .is_none_or(|s| has(m.sender.as_deref(), s))
        && f.recipient.as_deref().is_none_or(|r| {
            m.recipients
                .iter()
                .any(|x| has(Some(&x.address), r) || has(x.original.as_deref(), r))
        })
        && f.domain.as_deref().is_none_or(|d| {
            domain_of(m.sender.as_deref()) == d
                || m.recipients
                    .iter()
                    .any(|x| domain_of(Some(&x.address)) == d)
        })
        && f.status.as_deref().is_none_or(|s| s == status)
        && f.dsn.as_deref().is_none_or(|d| {
            m.recipients.iter().any(|x| {
                x.dsn
                    .as_deref()
                    .is_some_and(|v| v == d || v.starts_with(&format!("{d}.")))
            })
        })
}

fn header(o: &Observation) -> serde_json::Map<String, Value> {
    let w = o.window.clone().unwrap_or(Window {
        since: String::new(),
        until: String::new(),
    });
    let mut v = json!({
        "state": o.state,
        "observedAt": o.observed_at,
        "window": { "since": w.since, "until": w.until },
        "limit": MAX_LINES,
        "lineLimitReached": o.line_limit_reached,
        "counts": {
            "records": o.counts[0], "events": o.counts[1], "skipped": o.counts[2],
            "unparsed": o.counts[3], "untrusted": o.counts[4],
        },
        "complete": o.state == "read" && o.counts[3] == 0 && o.counts[4] == 0 && !o.line_limit_reached,
    });
    if let Some(r) = o.reason {
        v["reason"] = json!(r);
    }
    v.as_object().cloned().unwrap_or_default()
}

/// The server view: the newest matching messages that fit the response budget, plus the summary
/// of the whole window.
pub fn server_view(o: &Observation, f: &Filters) -> Value {
    let mut sorted: Vec<&Built> = o.messages.iter().collect();
    sorted.sort_by(|a, b| {
        b.last_seen
            .cmp(&a.last_seen)
            .then_with(|| lower(a.queue_id.as_deref()).cmp(&lower(b.queue_id.as_deref())))
    });
    let matched: Vec<Value> = sorted
        .into_iter()
        .filter(|m| matches(m, m.status().0, f))
        .map(public_message)
        .collect();
    let (mut kept, mut bytes) = (Vec::new(), 0usize);
    for m in &matched {
        let size = m.to_string().len() + 1;
        if bytes + size > MESSAGE_BUDGET {
            break;
        }
        bytes += size;
        kept.push(m.clone());
    }
    let mut v = header(o);
    v.insert("scope".into(), json!("server"));
    v.insert("summary".into(), summary(&o.messages));
    v.insert("filters".into(), f.to_json());
    v.insert("matched".into(), json!(matched.len()));
    v.insert("omittedMessages".into(), json!(matched.len() - kept.len()));
    v.insert("messages".into(), Value::Array(kept));
    Value::Object(v)
}

#[derive(Default)]
struct Tally {
    messages: u64,
    recipients: u64,
    sent: u64,
    deferred: u64,
    failed: u64,
    bytes: u64,
}

impl Tally {
    fn count(&mut self, status: &str) {
        match status {
            "sent" => self.sent += 1,
            "deferred" => self.deferred += 1,
            "bounced" | "expired" | "rejected" => self.failed += 1,
            _ => {}
        }
    }
}

fn ranked(rows: BTreeMap<String, (Value, Tally)>, with_recipients: bool) -> (Vec<Value>, usize) {
    let mut rows: Vec<(String, Value, Tally)> =
        rows.into_iter().map(|(k, (v, t))| (k, v, t)).collect();
    rows.sort_by(|a, b| b.2.messages.cmp(&a.2.messages).then_with(|| a.0.cmp(&b.0)));
    let omitted = rows.len().saturating_sub(REPORT_ROWS_MAX);
    let out = rows
        .into_iter()
        .take(REPORT_ROWS_MAX)
        .map(|(_, mut v, t)| {
            v["messages"] = json!(t.messages);
            if with_recipients {
                v["recipients"] = json!(t.recipients);
            }
            v["sent"] = json!(t.sent);
            v["deferred"] = json!(t.deferred);
            v["failed"] = json!(t.failed);
            v["bytes"] = json!(t.bytes);
            v
        })
        .collect();
    (out, omitted)
}

/// Remote deliveries per authenticated user (or envelope sender), and every message sent from a
/// hosted domain with the account that owns it.
pub fn report(o: &Observation, snapshot: &StateSnapshot) -> Value {
    let owners: HashMap<&str, &str> = snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    let hosted: HashMap<String, &str> = snapshot
        .domains
        .iter()
        .filter_map(|d| {
            owners
                .get(d.account_id.as_str())
                .map(|o| (d.name.to_ascii_lowercase(), *o))
        })
        .collect();
    let mut relayers: BTreeMap<String, (Value, Tally)> = BTreeMap::new();
    let mut domains: BTreeMap<String, (Value, Tally)> = BTreeMap::new();
    for m in &o.messages {
        let sender_domain = domain_of(m.sender.as_deref());
        let remote: Vec<String> = m
            .lines
            .iter()
            .filter(|l| l.kind == "delivery" && l.source == "smtp")
            .map(|l| lower(l.recipient.as_deref()))
            .collect();
        if !remote.is_empty() {
            let user = lower(
                m.sasl
                    .as_deref()
                    .or(m.sender.as_deref())
                    .filter(|s| !s.is_empty()),
            );
            let user = if user.is_empty() {
                "unknown".to_owned()
            } else {
                user
            };
            let domain = if user.contains('@') {
                domain_of(Some(&user))
            } else {
                sender_domain.clone()
            };
            let account = hosted.get(&domain).copied();
            let (_, t) = relayers.entry(user.clone()).or_insert_with(|| {
                (
                    json!({ "user": clip(&user, 254), "domain": clip(&domain, 254), "account": account }),
                    Tally::default(),
                )
            });
            t.messages += 1;
            t.bytes += m.size.unwrap_or(0);
            for r in m
                .recipients
                .iter()
                .filter(|r| remote.contains(&lower(Some(&r.address))))
            {
                t.recipients += 1;
                t.count(&r.status);
            }
        }
        if let Some(owner) = hosted.get(&sender_domain) {
            let (_, t) = domains.entry(sender_domain.clone()).or_insert_with(|| {
                (
                    json!({ "domain": sender_domain, "account": owner }),
                    Tally::default(),
                )
            });
            t.messages += 1;
            t.bytes += m.size.unwrap_or(0);
            for r in &m.recipients {
                t.count(&r.status);
            }
        }
    }
    let (relayers, relayers_omitted) = ranked(relayers, true);
    let (domains, domains_omitted) = ranked(domains, false);
    let mut v = header(o);
    v.insert("relayers".into(), json!(relayers));
    v.insert("relayersOmitted".into(), json!(relayers_omitted));
    v.insert("domains".into(), json!(domains));
    v.insert("domainsOmitted".into(), json!(domains_omitted));
    Value::Object(v)
}

/// The selectors of a mail log read: each at most once, from `allowed` only.
pub fn selectors(query: &str, allowed: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut seen = BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if !allowed.contains(&k.as_ref()) || seen.insert(k.into_owned(), v.into_owned()).is_some() {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "mail log reads accept only one value for each supported selector",
            ));
        }
    }
    Ok(seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ts_ms: u64, id: &str, exe: &str, msg: &str) -> String {
        json!({
            "__REALTIME_TIMESTAMP": (ts_ms * 1000).to_string(),
            "SYSLOG_IDENTIFIER": id,
            "_EXE": exe,
            "MESSAGE": msg,
        })
        .to_string()
    }

    fn sample() -> String {
        let t = 1_765_880_000_000u64;
        [
            rec(t, "postfix/smtpd", "/usr/lib/postfix/sbin/smtpd", "3F2A1B4C5D: client=c.example[192.0.2.9], sasl_method=PLAIN, sasl_username=news@alice.example"),
            rec(t + 1, "postfix/cleanup", "/usr/lib/postfix/sbin/cleanup", "3F2A1B4C5D: message-id=<m1@alice.example>"),
            rec(t + 2, "postfix/qmgr", "/usr/lib/postfix/sbin/qmgr", "3F2A1B4C5D: from=<info@alice.example>, size=2048, nrcpt=2 (queue active)"),
            rec(t + 3, "postfix/smtp", "/usr/lib/postfix/sbin/smtp", "3F2A1B4C5D: to=<x@remote.example>, relay=mx.remote.example[192.0.2.1]:25, delay=1, delays=0.1/0/0.5/0.4, dsn=2.0.0, status=sent (250 2.0.0 Ok)"),
            rec(t + 4, "postfix/smtp", "/usr/lib/postfix/sbin/smtp", "3F2A1B4C5D: to=<y@other.example>, relay=none, delay=1, delays=0.1/0/1/0, dsn=4.4.1, status=deferred (connect to mx.other.example[192.0.2.2]:25: Connection refused)"),
            rec(t + 5, "postfix/smtp", "/usr/bin/logger", "3F2A1B4C5D: to=<z@remote.example>, relay=none, delay=1, delays=0/0/0/0, dsn=2.0.0, status=sent (fake)"),
            rec(t + 6, "rspamd", "/usr/bin/rspamd", "<abc>; task; rspamd_task_write_log: id: <m1@alice.example>, qid: <3F2A1B4C5D>, ip: 192.0.2.9, (default: F (no action): [1.20/15.00] [X])"),
            rec(t + 7, "postfix/smtpd", "/usr/lib/postfix/sbin/smtpd", "NOQUEUE: reject: RCPT from unknown[198.51.100.7]: 554 5.7.1 <spam@bad.example>: Relay access denied; from=<spam@bad.example> to=<a@alice.example> proto=ESMTP helo=<x>"),
            "not json".to_owned(),
        ]
        .join("\n")
    }

    fn window() -> Window {
        Window::new("2025-12-16T00:00:00Z", "2025-12-17T00:00:00Z").unwrap()
    }

    #[test]
    fn a_window_is_bounded_and_names_its_services() {
        let w = window();
        let args = w.args();
        assert_eq!(args[5], "2025-12-16 00:00:00 UTC");
        assert_eq!(args[7], "2025-12-17 00:00:00 UTC");
        let matches = &args[8 + IDENTIFIERS.len() * 2..];
        for unit in ["postfix.service", "postfix@-.service", "rspamd.service"] {
            assert!(matches.contains(&format!("_SYSTEMD_UNIT={unit}")));
        }
        for (s, u) in [
            ("2025-12-16T00:00:00Z", "2025-12-24T00:00:01Z"),
            ("2025-12-16T00:00:00Z", "2025-12-16T00:00:00Z"),
            ("2025-12-16 00:00:00", "2025-12-17T00:00:00Z"),
            ("2025-12-16T00:00:00.000Z", "2025-12-17T00:00:00Z"),
        ] {
            assert!(Window::new(s, u).is_err(), "{s} {u}");
        }
        let get = |k: &str| (k == "status").then(|| "everything".to_owned());
        assert!(Filters::parse(get).is_err());
        let get = |k: &str| (k == "dsn").then(|| "5.7".to_owned());
        assert_eq!(Filters::parse(get).unwrap().dsn.as_deref(), Some("5.7"));
    }

    #[tokio::test]
    async fn a_long_log_shows_its_newest_messages_and_says_that_older_ones_are_left_out() {
        let dir = crate::test_dir::TestDir::new("xpanel-mail-log");
        let executor = LinuxHostExecutor::default();
        let file = dir.join("journal");
        // Newest first, as the journal is asked for it.
        let log: Vec<String> = (0..MAX_LINES as u64)
            .rev()
            .map(|n| {
                rec(
                    1_765_872_000_000 + n,
                    "postfix/smtp",
                    "/usr/lib/postfix/sbin/smtp",
                    &format!("{n:06X}: to=<x@remote.example>, relay=none, delay=1, delays=0/0/0/0, dsn=2.0.0, status=sent (250 Ok)"),
                )
            })
            .collect();
        let log = log.join("\n");
        assert!(log.len() > DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, log).unwrap();
        let journal = Journal::of_file(&executor, &file);
        let o = observe_journal(&journal, &window()).await;
        assert_eq!((o.state, o.line_limit_reached), ("read", true));
        assert_eq!(o.messages.len(), MAX_LINES);
    }

    #[test]
    fn records_correlate_into_messages_with_trusted_sources_only() {
        let o = observe_text(&sample(), &window());
        assert_eq!(o.counts, [9, 6, 1, 1, 1]);
        let v = server_view(&o, &Filters::default());
        assert_eq!(v["state"], "read");
        assert_eq!(v["matched"], 2);
        assert_eq!(v["omittedMessages"], 0);
        let m = v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["queueId"] == "3F2A1B4C5D")
            .unwrap();
        assert_eq!(m["sender"], "info@alice.example");
        assert_eq!(m["saslUsername"], "news@alice.example");
        assert_eq!(m["status"], "deferred");
        assert_eq!(m["dsn"], "4.4.1");
        assert_eq!(m["spamScore"], 1.2);
        assert_eq!(m["recipients"].as_array().unwrap().len(), 2);
        assert_eq!(m["size"], 2048);
        let rejected = v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["queueId"].is_null())
            .unwrap();
        assert_eq!(rejected["status"], "rejected");
        assert_eq!(rejected["dsn"], "5.7.1");
        assert_eq!(v["summary"]["statuses"]["deferred"], 1);
        assert_eq!(v["summary"]["statuses"]["rejected"], 1);
        assert_eq!(v["summary"]["deferralReasons"][0]["dsn"], "4.4.1");
        assert_eq!(
            v["summary"]["deferralReasons"][0]["reason"],
            "Connection refused"
        );
        let only = Filters {
            status: Some("rejected".into()),
            ..Default::default()
        };
        assert_eq!(server_view(&o, &only)["matched"], 1);
        let by = Filters {
            recipient: Some("x@remote".into()),
            ..Default::default()
        };
        assert_eq!(server_view(&o, &by)["matched"], 1);
    }

    #[test]
    fn report_groups_relayers_and_hosted_sender_domains() {
        let o = observe_text(&sample(), &window());
        let snapshot = StateSnapshot::default();
        let r = report(&o, &snapshot);
        assert_eq!(r["relayers"][0]["user"], "news@alice.example");
        assert_eq!(r["relayers"][0]["recipients"], 2);
        assert_eq!(r["relayers"][0]["sent"], 1);
        assert_eq!(r["relayers"][0]["deferred"], 1);
        assert_eq!(r["relayers"][0]["account"], Value::Null);
        assert_eq!(r["domains"].as_array().unwrap().len(), 0);
        assert_eq!(r["complete"], false);
    }
}
