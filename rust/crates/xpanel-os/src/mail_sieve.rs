//! One active Sieve script per mailbox: the user's filters, then the autoresponder, then the
//! discard of a hidden autoresponder user. Also the saved filter record conversion, the hidden
//! autoresponder address, and a dry run of filters against a sample message.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde_json::Value;
use xpanel_core::Result;

use crate::crypto::{base64_encode, sha256_hex};
use crate::mail::MAX_SIEVE_REDIRECTS;
use crate::time_util::{parse_ymd, utc_ymdhms_to_epoch_secs};
use crate::validate::{
    assert_line, assert_str_max, invalid, normalize_email, normalize_hosted_email, validation_err,
};

pub const MAX_FILTERS: usize = 200;

const AUTOREPLY_DOMAIN_SUFFIX: &str = "autoreply.xpanel.invalid";

// ---- model ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOp {
    Contains,
    Is,
    Matches,
    Begins,
    Ends,
    Regex,
}

impl MatchOp {
    fn parse(op: &str) -> Result<Self> {
        Ok(match op {
            "contains" => Self::Contains,
            "is" => Self::Is,
            "matches" => Self::Matches,
            "begins" => Self::Begins,
            "ends" => Self::Ends,
            "regex" => Self::Regex,
            _ => return Err(invalid("filter operator", op, "is not supported")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderField {
    From,
    To,
    Cc,
    Subject,
    ReplyTo,
    ListId,
}

impl HeaderField {
    fn name(self) -> &'static str {
        match self {
            Self::From => "from",
            Self::To => "to",
            Self::Cc => "cc",
            Self::Subject => "subject",
            Self::ReplyTo => "reply-to",
            Self::ListId => "list-id",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeOp {
    Over,
    Under,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterTest {
    Field {
        field: HeaderField,
        op: MatchOp,
        value: String,
        not: bool,
    },
    Header {
        header: String,
        op: MatchOp,
        value: String,
        not: bool,
    },
    /// `MatchOp::Regex` is refused on bodies when rendered.
    Body {
        op: MatchOp,
        value: String,
        not: bool,
    },
    Size {
        op: SizeOp,
        bytes: i64,
        not: bool,
    },
}

impl FilterTest {
    fn negated(&self) -> bool {
        match self {
            Self::Field { not, .. }
            | Self::Header { not, .. }
            | Self::Body { not, .. }
            | Self::Size { not, .. } => *not,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterAction {
    Fileinto { folder: String },
    Redirect { to: String, copy: bool },
    Discard,
    Reject { message: String },
    Keep,
    MarkRead,
    Stop,
}

impl FilterAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::Fileinto { .. } => "fileinto",
            Self::Redirect { .. } => "redirect",
            Self::Discard => "discard",
            Self::Reject { .. } => "reject",
            Self::Keep => "keep",
            Self::MarkRead => "mark-read",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMatch {
    All,
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailFilter {
    pub name: String,
    pub match_kind: FilterMatch,
    pub tests: Vec<FilterTest>,
    pub actions: Vec<FilterAction>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VacationInput {
    pub subject: String,
    pub body: String,
    /// HTML alternative; the reply is sent as multipart/alternative with `:mime`
    pub html_body: Option<String>,
    /// must be one of the mailbox's own addresses
    pub from: Option<String>,
    /// minimum days between replies to the same sender
    pub days: Option<i64>,
    /// minimum hours between replies; replaces days (RFC 6131 vacation-seconds when not whole days)
    pub hours: Option<i64>,
    /// other addresses (aliases) that count as "to me"
    pub addresses: Vec<String>,
    /// YYYY-MM-DD bounds in server time (end inclusive), or YYYY-MM-DDTHH:MM:SSZ UTC instants (end exclusive)
    pub start: Option<String>,
    pub end: Option<String>,
}

// ---- rendering ------------------------------------------------------------------------------

/// RFC 5228 quoted string; never emits variables or encoded-character expansions.
pub fn sieve_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn sieve_line(what: &str, v: &str, max: usize) -> Result<String> {
    Ok(sieve_quote(assert_line(what, v, max)?))
}

fn sieve_text(what: &str, v: &str, max: usize) -> Result<String> {
    let s = assert_str_max(what, v, max)?.replace("\r\n", "\n");
    if s.chars()
        .any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'))
    {
        return Err(invalid(what, "", "contains control characters"));
    }
    Ok(sieve_quote(&s))
}

fn assert_folder(v: &str) -> Result<&str> {
    static SEGMENT: OnceLock<Regex> = OnceLock::new();
    let s = assert_line("folder", v, 255)?;
    let re = SEGMENT.get_or_init(|| {
        Regex::new(r"^[\p{L}\p{N}_&-](?:[\p{L}\p{N} _&-]{0,62}[\p{L}\p{N}_&-])?$").unwrap()
    });
    if s.split('.').any(|seg| !re.is_match(seg)) {
        return Err(invalid(
            "folder",
            s,
            "segments may contain letters, digits, space, _ & - separated by \".\"",
        ));
    }
    Ok(s)
}

fn assert_range(what: &str, v: i64, min: i64, max: i64) -> Result<i64> {
    if v < min || v > max {
        return Err(invalid(
            what,
            &v.to_string(),
            &format!("must be within {min}..{max}"),
        ));
    }
    Ok(v)
}

struct SieveChunk {
    requires: BTreeSet<&'static str>,
    text: String,
    redirects: usize,
}

/// The match-type tag and key; RFC 5228 2.6.2 puts tagged arguments before positional ones.
fn match_of(
    op: MatchOp,
    value: &str,
    req: &mut BTreeSet<&'static str>,
) -> Result<(&'static str, String)> {
    let v = assert_line("filter value", value, 1024)?;
    if v.is_empty() {
        return Err(invalid("filter value", v, "is empty"));
    }
    let lit: String = v
        .chars()
        .flat_map(|c| {
            let escape = matches!(c, '\\' | '*' | '?');
            escape.then_some('\\').into_iter().chain([c])
        })
        .collect();
    Ok(match op {
        MatchOp::Contains => (":contains", sieve_quote(v)),
        MatchOp::Is => (":is", sieve_quote(v)),
        MatchOp::Matches => (":matches", sieve_quote(v)),
        MatchOp::Begins => (":matches", sieve_quote(&format!("{lit}*"))),
        MatchOp::Ends => (":matches", sieve_quote(&format!("*{lit}"))),
        MatchOp::Regex => {
            if v.chars().count() > 256 {
                return Err(invalid("filter regex", v, "is longer than 256 characters"));
            }
            if Regex::new(v).is_err() {
                return Err(invalid("filter regex", v, "does not compile"));
            }
            req.insert("regex");
            (":regex", sieve_quote(v))
        }
    })
}

fn header_test(name: &str, (tag, key): (&str, String)) -> String {
    format!("header {tag} {} {key}", sieve_quote(name))
}

fn test_of(t: &FilterTest, req: &mut BTreeSet<&'static str>) -> Result<String> {
    let s = match t {
        FilterTest::Size { op, bytes, .. } => {
            let op = match op {
                SizeOp::Over => "over",
                SizeOp::Under => "under",
            };
            format!(
                "size :{op} {}",
                assert_range("size", *bytes, 1, 2_147_483_647)?
            )
        }
        FilterTest::Body { op, value, .. } => {
            if *op == MatchOp::Regex {
                return Err(invalid(
                    "body operator",
                    "regex",
                    "regex is not allowed on bodies",
                ));
            }
            req.insert("body");
            let (tag, key) = match_of(*op, value, req)?;
            format!("body :text {tag} {key}")
        }
        FilterTest::Header {
            header, op, value, ..
        } => {
            let h = assert_str_max("header name", header, 64)?;
            let mut bytes = h.bytes();
            let well_formed = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if !well_formed {
                return Err(invalid("header name", h, "is not a header field name"));
            }
            header_test(&h.to_ascii_lowercase(), match_of(*op, value, req)?)
        }
        FilterTest::Field {
            field, op, value, ..
        } => header_test(field.name(), match_of(*op, value, req)?),
    };
    Ok(if t.negated() { format!("not {s}") } else { s })
}

fn actions_of(
    name: &str,
    actions: &[FilterAction],
    req: &mut BTreeSet<&'static str>,
) -> Result<(Vec<String>, usize)> {
    if actions.is_empty() || actions.len() > 10 {
        return Err(invalid(
            &format!("filter \"{name}\" actions"),
            &actions.len().to_string(),
            "need 1 to 10 actions",
        ));
    }
    let kinds: Vec<&str> = actions.iter().map(FilterAction::kind).collect();
    let joined = kinds.join(",");
    let what = format!("filter \"{name}\"");
    if kinds.contains(&"reject") && kinds.iter().any(|k| *k != "reject" && *k != "stop") {
        return Err(invalid(
            &what,
            &joined,
            "reject cannot be combined with other actions",
        ));
    }
    if kinds.contains(&"discard")
        && kinds
            .iter()
            .any(|k| matches!(*k, "fileinto" | "redirect" | "keep"))
    {
        return Err(invalid(
            &what,
            &joined,
            "discard cannot be combined with delivery actions",
        ));
    }
    let stop_at = kinds.iter().position(|k| *k == "stop");
    if stop_at.is_some_and(|i| i != kinds.len() - 1) {
        return Err(invalid(&what, &joined, "stop must be the last action"));
    }
    let mut redirects = 0;
    let mut lines = Vec::with_capacity(actions.len() + 1);
    for a in actions {
        lines.push(match a {
            FilterAction::Fileinto { folder } => {
                req.insert("fileinto");
                req.insert("mailbox");
                format!("fileinto :create {};", sieve_quote(assert_folder(folder)?))
            }
            FilterAction::Redirect { to, copy } => {
                redirects += 1;
                if *copy {
                    req.insert("copy");
                }
                let address = normalize_email(to, "redirect address")?.address;
                format!(
                    "redirect {}{};",
                    if *copy { ":copy " } else { "" },
                    sieve_quote(&address)
                )
            }
            FilterAction::Discard => "discard;".to_string(),
            FilterAction::Reject { message } => {
                req.insert("reject");
                format!("reject {};", sieve_line("reject message", message, 1024)?)
            }
            FilterAction::Keep => "keep;".to_string(),
            FilterAction::MarkRead => {
                req.insert("imap4flags");
                r#"addflag "\\Seen";"#.to_string()
            }
            FilterAction::Stop => "stop;".to_string(),
        });
    }
    // discard and reject end the script: otherwise the autoresponder would still answer the
    // discarded sender, and reject next to vacation is a runtime error (RFC 5429 2.2)
    if (kinds.contains(&"discard") || kinds.contains(&"reject")) && stop_at.is_none() {
        lines.push("stop;".to_string());
    }
    Ok((lines, redirects))
}

fn filters_chunk(filters: &[MailFilter]) -> Result<SieveChunk> {
    if filters.len() > MAX_FILTERS {
        return Err(invalid(
            "filters",
            &filters.len().to_string(),
            &format!("allow at most {MAX_FILTERS} rules"),
        ));
    }
    let mut requires = BTreeSet::new();
    let mut redirects = 0;
    let mut blocks = Vec::new();
    for f in filters.iter().filter(|f| f.enabled) {
        let name = assert_line("filter name", &f.name, 128)?;
        if f.tests.len() > 50 {
            return Err(invalid(
                &format!("filter \"{name}\" tests"),
                &f.tests.len().to_string(),
                "allow at most 50 tests",
            ));
        }
        let tests = f
            .tests
            .iter()
            .map(|t| test_of(t, &mut requires))
            .collect::<Result<Vec<_>>>()?;
        // a rule without tests matches every message
        let cond = match tests.as_slice() {
            [] => "true".to_string(),
            [one] => one.clone(),
            many => format!(
                "{}({})",
                match f.match_kind {
                    FilterMatch::All => "allof",
                    FilterMatch::Any => "anyof",
                },
                many.join(", ")
            ),
        };
        let (lines, n) = actions_of(name, &f.actions, &mut requires)?;
        redirects += n;
        let lines: Vec<String> = lines.iter().map(|l| format!("  {l}")).collect();
        blocks.push(format!(
            "# rule: {name}\nif {cond} {{\n{}\n}}",
            lines.join("\n")
        ));
    }
    Ok(SieveChunk {
        requires,
        text: blocks.join("\n\n"),
        redirects,
    })
}

fn is_real_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
        && parse_ymd(s).is_some()
}

struct VacationBound {
    instant: bool,
    key: String,
}

/// A date bound, or the whole-second prefix of a UTC instant.
fn vacation_bound(what: &str, v: &str) -> Result<VacationBound> {
    static INSTANT: OnceLock<Regex> = OnceLock::new();
    let s = assert_str_max(what, v, 24)?;
    let re = INSTANT.get_or_init(|| {
        Regex::new(r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2})(?:\.000)?Z$").unwrap()
    });
    let Some(m) = re.captures(s) else {
        assert_str_max(what, s, 10)?;
        if !is_real_date(s) {
            return Err(invalid(what, s, "must be a real YYYY-MM-DD date"));
        }
        return Ok(VacationBound {
            instant: false,
            key: s.to_string(),
        });
    };
    let key = &m[1];
    let n = |r: std::ops::Range<usize>| key[r].parse::<u8>().unwrap_or(u8::MAX);
    let real = parse_ymd(&key[..10]).is_some_and(|(y, mo, d)| {
        utc_ymdhms_to_epoch_secs(y, mo, d, n(11..13), n(14..16), n(17..19)).is_some()
    });
    if !real {
        return Err(invalid(what, s, "is not a real UTC time"));
    }
    Ok(VacationBound {
        instant: true,
        key: key.to_string(),
    })
}

fn base64_lines(s: &str) -> String {
    let encoded = base64_encode(s.replace("\r\n", "\n").replace('\r', "\n").as_bytes());
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(76)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect();
    lines.join("\n")
}

// RFC 2045 base64 never contains '-', so user text cannot forge the boundary
fn mime_message(text: &str, html: &str) -> String {
    const B: &str = "xpanel-vacation-alternative";
    let part = |kind: &str, value: &str| {
        format!(
            "Content-Type: text/{kind}; charset=UTF-8\nContent-Transfer-Encoding: base64\n\n{}\n",
            base64_lines(value)
        )
    };
    // A mail program that shows the plain part would show an empty message.
    if text.trim().is_empty() {
        return format!("MIME-Version: 1.0\n{}", part("html", html));
    }
    format!(
        "MIME-Version: 1.0\nContent-Type: multipart/alternative; boundary=\"{B}\"\n\n--{B}\n{}--{B}\n{}--{B}--\n",
        part("plain", text),
        part("html", html)
    )
}

fn vacation_chunk(v: &VacationInput) -> Result<SieveChunk> {
    let mut requires = BTreeSet::from(["vacation"]);
    let interval = match v.hours {
        Some(hours) => {
            let hours = assert_range("vacation hours", hours, 1, 8760)?;
            if hours % 24 == 0 {
                format!(":days {}", hours / 24)
            } else {
                requires.insert("vacation-seconds");
                format!(":seconds {}", hours * 3600)
            }
        }
        None => format!(
            ":days {}",
            assert_range("vacation days", v.days.unwrap_or(1), 1, 365)?
        ),
    };
    let mut parts = vec![
        format!("vacation {interval}"),
        format!(
            ":subject {}",
            sieve_line("vacation subject", &v.subject, 255)?
        ),
    ];
    if let Some(from) = &v.from {
        let address = normalize_hosted_email(from, "vacation from")?.address;
        parts.push(format!(":from {}", sieve_quote(&address)));
    }
    if !v.addresses.is_empty() {
        if v.addresses.len() > 50 {
            return Err(invalid(
                "vacation addresses",
                &v.addresses.len().to_string(),
                "allow at most 50",
            ));
        }
        let quoted = v
            .addresses
            .iter()
            .map(|a| {
                Ok(sieve_quote(
                    &normalize_email(a, "vacation address")?.address,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        parts.push(format!(":addresses [{}]", quoted.join(", ")));
    }
    match v.html_body.as_deref().filter(|h| !h.is_empty()) {
        Some(html) => {
            sieve_text("vacation body", &v.body, 65536)?;
            sieve_text("vacation HTML body", html, 65536)?;
            parts.push(":mime".to_string());
            parts.push(sieve_quote(&mime_message(&v.body, html)));
        }
        None => parts.push(sieve_text("vacation body", &v.body, 65536)?),
    }
    let action = format!("{};", parts.join(" "));
    let start = v
        .start
        .as_deref()
        .map(|s| vacation_bound("vacation start", s))
        .transpose()?;
    let end = v
        .end
        .as_deref()
        .map(|s| vacation_bound("vacation end", s))
        .transpose()?;
    if let (Some(s), Some(e)) = (&start, &end) {
        let range = format!("{}..{}", s.key, e.key);
        if s.instant != e.instant {
            return Err(invalid(
                "vacation dates",
                &range,
                "start and end must both be dates or both be UTC times",
            ));
        }
        if if s.instant {
            s.key >= e.key
        } else {
            s.key > e.key
        } {
            return Err(invalid("vacation dates", &range, "start is after end"));
        }
    }
    let cond = |b: &VacationBound, op: &str| {
        if b.instant {
            format!(
                "currentdate :zone \"+0000\" :comparator \"i;octet\" :value {} \"iso8601\" {}",
                sieve_quote(op),
                sieve_quote(&b.key)
            )
        } else {
            format!(
                "currentdate :value {} \"date\" {}",
                sieve_quote(op),
                sieve_quote(&b.key)
            )
        }
    };
    let mut conds = Vec::new();
    if let Some(s) = &start {
        conds.push(cond(s, "ge"));
    }
    if let Some(e) = &end {
        conds.push(cond(e, if e.instant { "lt" } else { "le" }));
    }
    if !conds.is_empty() {
        requires.insert("date");
        requires.insert("relational");
    }
    let text = match conds.as_slice() {
        [] => action,
        [one] => format!("if {one} {{\n  {action}\n}}"),
        many => format!("if allof({}) {{\n  {action}\n}}", many.join(", ")),
    };
    Ok(SieveChunk {
        requires,
        text: format!("# autoresponder\n{text}"),
        redirects: 0,
    })
}

/// One active script per mailbox: filters first (discard, reject and stop end it before the
/// autoresponder), then vacation. `discard_after` is for a hidden autoresponder user, which
/// keeps nothing: vacation still answers, the final discard cancels the implicit keep.
pub fn render_sieve_script(
    filters: &[MailFilter],
    vacation: Option<&VacationInput>,
    discard_after: bool,
) -> Result<String> {
    let mut chunks = Vec::new();
    if !filters.is_empty() {
        chunks.push(filters_chunk(filters)?);
    }
    if let Some(v) = vacation {
        chunks.push(vacation_chunk(v)?);
    }
    if discard_after {
        chunks.push(SieveChunk {
            requires: BTreeSet::new(),
            text: "discard;".to_string(),
            redirects: 0,
        });
    }
    let redirects: usize = chunks.iter().map(|c| c.redirects).sum();
    if redirects > MAX_SIEVE_REDIRECTS {
        return Err(invalid(
            "filters",
            &redirects.to_string(),
            &format!("use at most {MAX_SIEVE_REDIRECTS} redirects"),
        ));
    }
    let requires: BTreeSet<&str> = chunks
        .iter()
        .flat_map(|c| c.requires.iter().copied())
        .collect();
    let body: Vec<&str> = chunks
        .iter()
        .map(|c| c.text.as_str())
        .filter(|t| !t.is_empty())
        .collect();
    let body = body.join("\n\n");
    let head = "# managed by xPanel\n";
    if !requires.is_empty() {
        let list: Vec<String> = requires.iter().map(|r| sieve_quote(r)).collect();
        return Ok(format!("{head}require [{}];\n\n{body}\n", list.join(", ")));
    }
    Ok(if body.is_empty() {
        format!("{head}keep;\n")
    } else {
        format!("{head}{body}\n")
    })
}

// ---- saved records --------------------------------------------------------------------------

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Saved API filter rule (conditions with contains/is/matches/over/under, ordered actions) in the
/// renderer's form.
pub fn mail_filter_of(rule: &Value) -> Result<MailFilter> {
    let empty = Vec::new();
    let list = |key: &str| rule.get(key).and_then(Value::as_array).unwrap_or(&empty);
    let tests = list("conditions")
        .iter()
        .map(|c| {
            let op = text_of(c, "comparator");
            let field = text_of(c, "field");
            let value = text_of(c, "value").to_string();
            Ok(match field {
                "size" => {
                    let raw = c.get("value").map(Value::to_string).unwrap_or_default();
                    let bytes = match c.get("value") {
                        Some(Value::Number(n)) => n.as_f64(),
                        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
                        _ => None,
                    }
                    .filter(|b| b.fract() == 0.0)
                    .ok_or_else(|| invalid("size", &raw, "must be an integer"))?;
                    let op = match op {
                        "over" => SizeOp::Over,
                        "under" => SizeOp::Under,
                        _ => return Err(invalid("size operator", op, "must be over or under")),
                    };
                    FilterTest::Size {
                        op,
                        bytes: bytes as i64,
                        not: false,
                    }
                }
                "body" => FilterTest::Body {
                    op: MatchOp::parse(op)?,
                    value,
                    not: false,
                },
                "header" => FilterTest::Header {
                    header: text_of(c, "headerName").to_string(),
                    op: MatchOp::parse(op)?,
                    value,
                    not: false,
                },
                "from" | "to" | "subject" => FilterTest::Field {
                    field: match field {
                        "from" => HeaderField::From,
                        "to" => HeaderField::To,
                        _ => HeaderField::Subject,
                    },
                    op: MatchOp::parse(op)?,
                    value,
                    not: false,
                },
                _ => {
                    let shown: String = field.chars().take(32).collect();
                    return Err(validation_err(format!(
                        "unsupported condition field \"{shown}\""
                    )));
                }
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let actions = list("actions")
        .iter()
        .map(|a| {
            let target = text_of(a, "target").to_string();
            Ok(match a.get("type").and_then(Value::as_str) {
                Some("fileinto") => FilterAction::Fileinto { folder: target },
                Some("redirect") => FilterAction::Redirect {
                    to: target,
                    copy: false,
                },
                Some("reject") => FilterAction::Reject { message: target },
                Some("discard") => FilterAction::Discard,
                Some("keep") => FilterAction::Keep,
                Some("mark-read") => FilterAction::MarkRead,
                Some("stop") => FilterAction::Stop,
                _ => return Err(validation_err("unsupported filter action")),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let is_false = |key: &str| rule.get(key) == Some(&Value::Bool(false));
    Ok(MailFilter {
        name: text_of(rule, "name").to_string(),
        match_kind: if is_false("matchAll") {
            FilterMatch::Any
        } else {
            FilterMatch::All
        },
        tests,
        actions,
        enabled: !is_false("enabled"),
    })
}

/// The hidden user that answers for one address of an account: a nologin mailbox under a
/// per-account domain in `.invalid`, which no tenant domain or address can take.
pub fn autoreply_address(account_id: &str, address: &str) -> String {
    let user = sha256_hex(address.to_lowercase().as_bytes());
    let domain = sha256_hex(account_id.as_bytes());
    format!(
        "r{}@a{}.{AUTOREPLY_DOMAIN_SUFFIX}",
        &user[..20],
        &domain[..16]
    )
}

// ---- dry run --------------------------------------------------------------------------------
//
// Follows the script `render_sieve_script` emits: rules in order, tests with Sieve's default
// i;ascii-casemap comparator, actions until stop, and discard or reject ending the script. Header
// values are taken as given (no RFC 2047 decoding), so a trace explains the rules; it is not
// proof of delivery.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleMessage {
    pub headers: Vec<SampleHeader>,
    pub body: String,
    /// octets; computed from the headers and body when absent
    pub size: Option<u64>,
}

/// What a test read: the header values or body, or the message size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceActual {
    Values(Vec<String>),
    Size(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestTrace {
    pub test: FilterTest,
    pub actual: TraceActual,
    pub matched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleTrace {
    pub index: usize,
    pub name: String,
    pub matched: bool,
    pub tests: Vec<TestTrace>,
    /// actions the rule ran; empty when it did not match
    pub ran: Vec<FilterAction>,
    pub stopped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterTraceOutcome {
    /// folders that receive the message; INBOX for keep and for the implicit keep
    pub folders: Vec<String>,
    pub redirects: Vec<String>,
    pub discarded: bool,
    pub rejected: Option<String>,
    pub marked_read: bool,
    /// index of the rule that ended processing, or `None` when every rule ran
    pub stopped_at: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterTrace {
    pub rules: Vec<RuleTrace>,
    pub outcome: FilterTraceOutcome,
}

/// RFC 5228 2.7.1 `:matches`: `*` any sequence, `?` one character, backslash quotes the next one.
fn wildcard(pattern: &str) -> Result<Regex> {
    let mut source = String::from("(?s)^");
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next) => source.push_str(&regex::escape(next.encode_utf8(&mut [0; 4]))),
                None => source.push_str(r"\\"),
            },
            '*' => source.push_str(".*"),
            '?' => source.push('.'),
            _ => source.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    source.push('$');
    Regex::new(&source).map_err(|_| invalid("filter value", pattern, "does not compile"))
}

fn op_matches(op: MatchOp, key: &str, value: &str) -> Result<bool> {
    let (k, v) = (key.to_ascii_lowercase(), value.to_ascii_lowercase());
    Ok(match op {
        MatchOp::Contains => v.contains(&k),
        MatchOp::Is => v == k,
        MatchOp::Matches => wildcard(&k)?.is_match(&v),
        MatchOp::Begins => v.starts_with(&k),
        MatchOp::Ends => v.ends_with(&k),
        MatchOp::Regex => RegexBuilder::new(key)
            .case_insensitive(true)
            .build()
            .map_err(|_| invalid("filter regex", key, "does not compile"))?
            .is_match(value),
    })
}

fn message_size(m: &SampleMessage) -> u64 {
    m.size.unwrap_or_else(|| {
        let headers: usize = m
            .headers
            .iter()
            .map(|h| h.name.len() + h.value.len() + 4)
            .sum();
        (headers + 2 + m.body.len()) as u64
    })
}

fn evaluate(t: &FilterTest, m: &SampleMessage) -> Result<TestTrace> {
    let (actual, result) = match t {
        FilterTest::Size { op, bytes, .. } => {
            let size = message_size(m);
            let size_i = i64::try_from(size).unwrap_or(i64::MAX);
            let result = match op {
                SizeOp::Over => size_i > *bytes,
                SizeOp::Under => size_i < *bytes,
            };
            (TraceActual::Size(size), result)
        }
        FilterTest::Body { op, value, .. } => (
            TraceActual::Values(vec![m.body.clone()]),
            op_matches(*op, value, &m.body)?,
        ),
        FilterTest::Header {
            op, value, header, ..
        } => header_values(m, &header.to_ascii_lowercase(), *op, value)?,
        FilterTest::Field {
            field, op, value, ..
        } => header_values(m, field.name(), *op, value)?,
    };
    Ok(TestTrace {
        test: t.clone(),
        actual,
        matched: result != t.negated(),
    })
}

fn header_values(
    m: &SampleMessage,
    name: &str,
    op: MatchOp,
    key: &str,
) -> Result<(TraceActual, bool)> {
    let values: Vec<String> = m
        .headers
        .iter()
        .filter(|h| h.name.to_ascii_lowercase() == name)
        .map(|h| h.value.clone())
        .collect();
    // a missing header never matches (RFC 5228 5.7)
    let mut result = false;
    for v in &values {
        if op_matches(op, key, v)? {
            result = true;
            break;
        }
    }
    Ok((TraceActual::Values(values), result))
}

/// Dry run of filters against a sample message.
pub fn trace_mail_filters(filters: &[MailFilter], message: &SampleMessage) -> Result<FilterTrace> {
    let mut outcome = FilterTraceOutcome::default();
    let mut rules = Vec::new();
    let mut implicit_keep = true;
    for (index, filter) in filters.iter().enumerate() {
        if !filter.enabled {
            continue;
        }
        let tests = filter
            .tests
            .iter()
            .map(|t| evaluate(t, message))
            .collect::<Result<Vec<_>>>()?;
        let matched = tests.is_empty()
            || match filter.match_kind {
                FilterMatch::All => tests.iter().all(|t| t.matched),
                FilterMatch::Any => tests.iter().any(|t| t.matched),
            };
        let mut ran = Vec::new();
        let mut stopped = false;
        if matched {
            for action in &filter.actions {
                ran.push(action.clone());
                match action {
                    FilterAction::Fileinto { folder } => {
                        outcome.folders.push(folder.clone());
                        implicit_keep = false;
                    }
                    FilterAction::Redirect { to, copy } => {
                        outcome.redirects.push(to.clone());
                        implicit_keep &= *copy;
                    }
                    FilterAction::Keep => outcome.folders.push("INBOX".to_string()),
                    FilterAction::Discard => {
                        outcome.discarded = true;
                        implicit_keep = false;
                    }
                    FilterAction::Reject { message } => {
                        outcome.rejected = Some(message.clone());
                        implicit_keep = false;
                    }
                    FilterAction::MarkRead => outcome.marked_read = true,
                    FilterAction::Stop => {
                        stopped = true;
                        break;
                    }
                }
            }
            // the renderer ends the script after discard and reject
            stopped |= outcome.discarded || outcome.rejected.is_some();
        }
        rules.push(RuleTrace {
            index,
            name: filter.name.clone(),
            matched,
            tests,
            ran,
            stopped,
        });
        if stopped {
            outcome.stopped_at = Some(index);
            break;
        }
    }
    if implicit_keep {
        outcome.folders.push("INBOX".to_string());
    }
    dedup_in_order(&mut outcome.folders);
    dedup_in_order(&mut outcome.redirects);
    Ok(FilterTrace { rules, outcome })
}

fn dedup_in_order(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|i| seen.insert(i.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::is_valid_autoreply_address;
    use serde_json::json;

    fn vacation(subject: &str, body: &str) -> VacationInput {
        VacationInput {
            subject: subject.to_string(),
            body: body.to_string(),
            ..VacationInput::default()
        }
    }

    fn render_vacation(v: VacationInput) -> Result<String> {
        render_sieve_script(&[], Some(&v), false)
    }

    fn field(field: HeaderField, op: MatchOp, value: &str) -> FilterTest {
        FilterTest::Field {
            field,
            op,
            value: value.to_string(),
            not: false,
        }
    }

    fn header(name: &str, op: MatchOp, value: &str) -> FilterTest {
        FilterTest::Header {
            header: name.to_string(),
            op,
            value: value.to_string(),
            not: false,
        }
    }

    fn body(op: MatchOp, value: &str) -> FilterTest {
        FilterTest::Body {
            op,
            value: value.to_string(),
            not: false,
        }
    }

    fn filter(
        name: &str,
        match_kind: FilterMatch,
        tests: Vec<FilterTest>,
        actions: Vec<FilterAction>,
    ) -> MailFilter {
        MailFilter {
            name: name.to_string(),
            match_kind,
            tests,
            actions,
            enabled: true,
        }
    }

    fn fileinto(folder: &str) -> FilterAction {
        FilterAction::Fileinto {
            folder: folder.to_string(),
        }
    }

    fn redirect(to: &str, copy: bool) -> FilterAction {
        FilterAction::Redirect {
            to: to.to_string(),
            copy,
        }
    }

    fn rejects<T: std::fmt::Debug>(r: Result<T>, pattern: &str) {
        let err = r.expect_err("expected a validation error");
        assert!(
            err.message.contains(pattern),
            "error {:?} does not mention {pattern:?}",
            err.message
        );
    }

    fn filters() -> Vec<MailFilter> {
        vec![
            filter(
                "Spam",
                FilterMatch::Any,
                vec![
                    field(HeaderField::Subject, MatchOp::Begins, "[SPAM*]"),
                    header("X-Spam-Flag", MatchOp::Is, "YES"),
                ],
                vec![fileinto("INBOX.Junk"), FilterAction::Stop],
            ),
            filter(
                "Big",
                FilterMatch::All,
                vec![
                    FilterTest::Size {
                        op: SizeOp::Over,
                        bytes: 10_485_760,
                        not: false,
                    },
                    FilterTest::Field {
                        field: HeaderField::From,
                        op: MatchOp::Contains,
                        value: "boss".to_string(),
                        not: true,
                    },
                ],
                vec![FilterAction::Discard],
            ),
            filter(
                "Copy",
                FilterMatch::All,
                vec![body(MatchOp::Contains, "invoice")],
                vec![redirect("books@example.net", true), FilterAction::MarkRead],
            ),
            MailFilter {
                enabled: false,
                ..filter(
                    "off",
                    FilterMatch::All,
                    vec![field(HeaderField::To, MatchOp::Is, "x")],
                    vec![FilterAction::Keep],
                )
            },
        ]
    }

    // ---- mail.test.ts: Sieve ----

    #[test]
    fn renders_a_vacation_autoresponder_with_escaped_strings() {
        let s = render_vacation(VacationInput {
            days: Some(3),
            from: Some("info@example.com".to_string()),
            addresses: vec!["sales@example.com".to_string()],
            ..vacation("Out \"of\" office", "Back on Monday.\r\nC:\\ path")
        })
        .unwrap();
        assert_eq!(
            s,
            "# managed by xPanel\nrequire [\"vacation\"];\n\n# autoresponder\nvacation :days 3 :subject \"Out \\\"of\\\" office\" :from \"info@example.com\" :addresses [\"sales@example.com\"] \"Back on Monday.\nC:\\\\ path\";\n"
        );
    }

    #[test]
    fn limits_the_autoresponder_to_a_date_range() {
        let s = render_vacation(VacationInput {
            start: Some("2026-12-20".to_string()),
            end: Some("2027-01-03".to_string()),
            ..vacation("Away", "x")
        })
        .unwrap();
        assert!(s.contains("require [\"date\", \"relational\", \"vacation\"];"));
        assert!(s.contains("if allof(currentdate :value \"ge\" \"date\" \"2026-12-20\", currentdate :value \"le\" \"date\" \"2027-01-03\") {\n  vacation :days 1"));
    }

    #[test]
    fn rejects_header_injection_and_bad_dates_in_the_autoresponder() {
        rejects(
            render_vacation(vacation("hi\nBcc: victim@example.net", "x")),
            "control",
        );
        rejects(render_vacation(vacation("hi", "x\u{0}")), "control");
        rejects(
            render_vacation(VacationInput {
                from: Some("other@exa mple.com".to_string()),
                ..vacation("hi", "x")
            }),
            "vacation from",
        );
        rejects(
            render_vacation(VacationInput {
                start: Some("2026-02-30".to_string()),
                ..vacation("hi", "x")
            }),
            "real YYYY-MM-DD",
        );
        rejects(
            render_vacation(VacationInput {
                start: Some("2026-03-02".to_string()),
                end: Some("2026-03-01".to_string()),
                ..vacation("hi", "x")
            }),
            "after",
        );
        rejects(
            render_vacation(VacationInput {
                days: Some(0),
                ..vacation("hi", "x")
            }),
            "vacation days",
        );
    }

    #[test]
    fn renders_filters_with_escaped_match_literals_and_merged_requires() {
        let s = render_sieve_script(&filters(), None, false).unwrap();
        assert!(
            s.contains("require [\"body\", \"copy\", \"fileinto\", \"imap4flags\", \"mailbox\"];")
        );
        assert!(s.contains("if anyof(header :matches \"subject\" \"[SPAM\\\\*]*\", header :is \"x-spam-flag\" \"YES\") {\n  fileinto :create \"INBOX.Junk\";\n  stop;\n}"));
        assert!(s.contains("if allof(size :over 10485760, not header :contains \"from\" \"boss\") {\n  discard;\n  stop;\n}"));
        assert!(s.contains(
            "if body :text :contains \"invoice\" {\n  redirect :copy \"books@example.net\";"
        ));
        assert!(s.contains("addflag \"\\\\Seen\";"));
        assert!(!s.contains("# rule: off"));
    }

    #[test]
    fn puts_every_tagged_argument_before_the_positional_ones() {
        let ops = [
            MatchOp::Contains,
            MatchOp::Is,
            MatchOp::Matches,
            MatchOp::Begins,
            MatchOp::Ends,
            MatchOp::Regex,
        ];
        let all: Vec<MailFilter> = ops
            .iter()
            .enumerate()
            .map(|(i, op)| {
                let mut tests = vec![field(HeaderField::To, *op, "a"), header("X-Tag", *op, "b")];
                if *op != MatchOp::Regex {
                    tests.push(body(*op, "c"));
                }
                filter(
                    &format!("r{i}"),
                    FilterMatch::All,
                    tests,
                    vec![FilterAction::Keep],
                )
            })
            .collect();
        let s = render_sieve_script(&all, None, false).unwrap();
        // a positional string followed by a tag is the broken order
        assert!(
            !Regex::new(r#"(?:header|body)(?: :\w+)* "[^"]*" :"#)
                .unwrap()
                .is_match(&s)
        );
        let test_re = Regex::new(r"header [^,)]+").unwrap();
        let shape =
            Regex::new(r#"^header :(?:contains|is|matches|regex) "[^"]+" "[^"]*""#).unwrap();
        for line in s.lines().filter(|l| l.starts_with("if ")) {
            for t in test_re.find_iter(line) {
                assert!(shape.is_match(t.as_str()), "{}", t.as_str());
            }
        }
    }

    #[test]
    fn ends_the_script_after_discard_or_reject_so_the_autoresponder_stays_silent() {
        let spam = filter(
            "Drop",
            FilterMatch::All,
            vec![field(HeaderField::Subject, MatchOp::Contains, "casino")],
            vec![FilterAction::Discard],
        );
        let bounce = filter(
            "Bounce",
            FilterMatch::All,
            vec![field(HeaderField::From, MatchOp::Is, "ex@example.net")],
            vec![FilterAction::Reject {
                message: "Gone".to_string(),
            }],
        );
        let s = render_sieve_script(&[spam.clone(), bounce], Some(&vacation("Away", "x")), false)
            .unwrap();
        assert!(s.contains("if header :contains \"subject\" \"casino\" {\n  discard;\n  stop;\n}"));
        assert!(s.contains(
            "if header :is \"from\" \"ex@example.net\" {\n  reject \"Gone\";\n  stop;\n}"
        ));
        assert!(s.find("reject \"Gone\";").unwrap() < s.find("vacation :days").unwrap());
        // an explicit stop is not doubled
        let explicit = MailFilter {
            actions: vec![FilterAction::Discard, FilterAction::Stop],
            ..spam
        };
        let s = render_sieve_script(&[explicit], None, false).unwrap();
        assert_eq!(s.matches("stop;").count(), 1);
    }

    #[test]
    fn combines_filters_before_the_autoresponder() {
        let s = render_sieve_script(&filters()[..1], Some(&vacation("Away", "x")), false).unwrap();
        assert!(s.find("# rule: Spam").unwrap() < s.find("# autoresponder").unwrap());
        assert!(s.contains("require [\"fileinto\", \"mailbox\", \"vacation\"];"));
        assert_eq!(
            render_sieve_script(&[], None, false).unwrap(),
            "# managed by xPanel\nkeep;\n"
        );
    }

    #[test]
    fn rejects_unsafe_or_conflicting_filters() {
        let base = filters().remove(0);
        let with = |patch: &dyn Fn(&mut MailFilter)| {
            let mut f = base.clone();
            patch(&mut f);
            render_sieve_script(&[f], None, false)
        };
        let tests = |t: Vec<FilterTest>| with(&move |f: &mut MailFilter| f.tests = t.clone());
        let actions = |a: Vec<FilterAction>| with(&move |f: &mut MailFilter| f.actions = a.clone());
        rejects(
            with(&|f| f.name = "x\nif true { redirect \"a@b.com\"; }".to_string()),
            "filter name",
        );
        rejects(
            tests(vec![field(HeaderField::Subject, MatchOp::Contains, "a\nb")]),
            "filter value",
        );
        rejects(
            tests(vec![header("X:Bad", MatchOp::Is, "a")]),
            "header name",
        );
        rejects(
            tests(vec![field(HeaderField::Subject, MatchOp::Regex, "(")]),
            "compile",
        );
        rejects(tests(vec![body(MatchOp::Regex, "a")]), "regex");
        assert!(tests(vec![]).unwrap().contains("if true {"));
        rejects(
            tests(vec![
                field(HeaderField::Subject, MatchOp::Contains, "a");
                51
            ]),
            "at most 50 tests",
        );
        rejects(actions(vec![fileinto("../../etc")]), "folder");
        rejects(actions(vec![fileinto("a..b")]), "folder");
        rejects(
            actions(vec![
                FilterAction::Reject {
                    message: "no".to_string(),
                },
                FilterAction::Keep,
            ]),
            "reject",
        );
        rejects(
            actions(vec![FilterAction::Discard, redirect("a@b.com", false)]),
            "discard",
        );
        rejects(
            actions(vec![FilterAction::Stop, FilterAction::Keep]),
            "stop",
        );
        rejects(
            actions(vec![redirect("a@b.com\n", false)]),
            "redirect address",
        );
        let copy = filters().remove(2);
        let many: Vec<MailFilter> = (0..5)
            .map(|i| MailFilter {
                name: format!("r{i}"),
                ..copy.clone()
            })
            .collect();
        rejects(render_sieve_script(&many, None, false), "redirects");
    }

    // ---- mail-routing.test.ts: the parts that run mailFilterOf and renderSieveScript ----

    fn saved_filter(patch: Value) -> Value {
        let mut rule = json!({
            "id": "f1", "accountId": "acct-a", "scope": "mailbox", "mailbox": "info@alice-shop.com",
            "name": "Suppliers", "priority": 1, "enabled": true, "matchAll": true,
            "conditions": [{ "field": "from", "comparator": "contains", "value": "@atlas-pack.example" }],
            "actions": [{ "type": "fileinto", "target": "Suppliers" }, { "type": "stop" }],
        });
        for (k, v) in patch.as_object().unwrap() {
            rule[k] = v.clone();
        }
        rule
    }

    #[test]
    fn builds_one_script_from_saved_rules_then_the_autoresponder() {
        let saved = [
            saved_filter(json!({
                "id": "g", "scope": "global", "mailbox": null, "name": "Invoices", "priority": 5,
                "conditions": [{ "field": "subject", "comparator": "contains", "value": "Invoice" }],
                "actions": [{ "type": "fileinto", "target": "Invoices 2026" }, { "type": "mark-read" }],
            })),
            saved_filter(json!({ "id": "m" })),
            saved_filter(
                json!({ "id": "off", "enabled": false, "name": "Paused", "actions": [{ "type": "discard" }] }),
            ),
        ];
        let rules: Vec<MailFilter> = saved.iter().map(|r| mail_filter_of(r).unwrap()).collect();
        assert!(!rules[2].enabled);
        let v = VacationInput {
            from: Some("info@alice-shop.com".to_string()),
            addresses: vec!["info@alice-shop.com".to_string()],
            hours: Some(8),
            start: Some("2026-10-24T00:00:00.000Z".to_string()),
            end: Some("2026-10-25T06:00:00.000Z".to_string()),
            ..vacation("Away until 2 January", "Back soon.")
        };
        let info = render_sieve_script(&rules, Some(&v), false).unwrap();
        assert!(info.find("# rule: Invoices").unwrap() < info.find("# rule: Suppliers").unwrap());
        assert!(!info.contains("Paused"));
        // several actions in order; without stop the mailbox's own rules still run
        assert!(info.contains("fileinto :create \"Invoices 2026\";\n  addflag \"\\\\Seen\";\n}"));
        assert!(info.contains("vacation :seconds 28800 :subject \"Away until 2 January\" :from \"info@alice-shop.com\" :addresses [\"info@alice-shop.com\"] \"Back soon.\";"));
        assert!(info.contains("currentdate :zone \"+0000\" :comparator \"i;octet\" :value \"ge\" \"iso8601\" \"2026-10-24T00:00:00\""));
        assert!(info.contains("currentdate :zone \"+0000\" :comparator \"i;octet\" :value \"lt\" \"iso8601\" \"2026-10-25T06:00:00\""));
        assert!(info.starts_with("# managed by xPanel\nrequire [\"date\", \"fileinto\", \"imap4flags\", \"mailbox\", \"relational\", \"vacation\", \"vacation-seconds\"];"));
    }

    #[test]
    fn keeps_an_unconditional_rule_and_refuses_a_filter_the_renderer_cannot_express() {
        let all = mail_filter_of(&saved_filter(json!({
            "id": "all", "conditions": [],
            "actions": [{ "type": "redirect", "target": "archive@example.test" }, { "type": "stop" }],
        })))
        .unwrap();
        let s = render_sieve_script(&[all], None, false).unwrap();
        assert!(s.contains("if true {\n  redirect \"archive@example.test\";\n  stop;\n}"));
        let folder = mail_filter_of(&saved_filter(
            json!({ "id": "folder", "actions": [{ "type": "fileinto", "target": "../../etc" }] }),
        ))
        .unwrap();
        rejects(render_sieve_script(&[folder], None, false), "folder");
        rejects(
            mail_filter_of(&saved_filter(
                json!({ "id": "field", "conditions": [{ "field": "x-spam", "comparator": "is", "value": "yes" }] }),
            )),
            "unsupported condition field \"x-spam\"",
        );
    }

    #[test]
    fn converts_saved_conditions_and_actions() {
        let f = mail_filter_of(&json!({
            "name": "Mixed", "matchAll": false,
            "conditions": [
                { "field": "size", "comparator": "over", "value": "1048576" },
                { "field": "body", "comparator": "matches", "value": "*offer*" },
                { "field": "header", "headerName": "X-Mailer", "comparator": "is", "value": "bulk" },
                { "field": "to", "comparator": "contains", "value": "sales" },
            ],
            "actions": [{ "type": "reject", "target": "No thanks" }],
        }))
        .unwrap();
        assert_eq!(f.match_kind, FilterMatch::Any);
        assert!(f.enabled);
        assert_eq!(
            f.tests[0],
            FilterTest::Size {
                op: SizeOp::Over,
                bytes: 1_048_576,
                not: false
            }
        );
        assert_eq!(f.tests[1], body(MatchOp::Matches, "*offer*"));
        assert_eq!(f.tests[2], header("X-Mailer", MatchOp::Is, "bulk"));
        assert_eq!(
            f.tests[3],
            field(HeaderField::To, MatchOp::Contains, "sales")
        );
        assert_eq!(
            f.actions,
            vec![FilterAction::Reject {
                message: "No thanks".to_string()
            }]
        );
        rejects(
            mail_filter_of(
                &json!({ "conditions": [{ "field": "size", "comparator": "over", "value": "big" }], "actions": [] }),
            ),
            "size",
        );
        rejects(
            mail_filter_of(
                &json!({ "conditions": [{ "field": "size", "comparator": "is", "value": 5 }], "actions": [] }),
            ),
            "over or under",
        );
        rejects(
            mail_filter_of(&json!({ "actions": [{ "type": "vacation" }] })),
            "unsupported filter action",
        );
    }

    #[test]
    fn answers_once_then_discards_for_a_hidden_autoresponder_user() {
        let v = VacationInput {
            from: Some("orders@alice-shop.com".to_string()),
            addresses: vec!["orders@alice-shop.com".to_string()],
            hours: Some(48),
            ..vacation("Thanks", "Soon.")
        };
        let s = render_sieve_script(&[], Some(&v), true).unwrap();
        assert!(s.contains("vacation :days 2 :subject \"Thanks\" :from \"orders@alice-shop.com\" :addresses [\"orders@alice-shop.com\"] \"Soon.\";\n\ndiscard;"));
    }

    #[test]
    fn uses_whole_days_for_multiples_of_24_hours_and_sends_html_as_multipart() {
        let s = render_vacation(VacationInput {
            html_body: Some("<p>Plain</p>".to_string()),
            hours: Some(48),
            ..vacation("Away", "Plain")
        })
        .unwrap();
        assert!(s.contains("vacation :days 2 :subject \"Away\" :mime \"MIME-Version: 1.0\nContent-Type: multipart/alternative;"));
        assert!(s.contains("Content-Type: text/plain; charset=UTF-8\nContent-Transfer-Encoding: base64\n\nUGxhaW4=\n"));
        assert!(s.contains("PHA+UGxhaW48L3A+\n--xpanel-vacation-alternative--\n\";"));
        assert!(!s.contains("vacation-seconds"));
        let html_alone = render_vacation(VacationInput {
            html_body: Some("<p>Plain</p>".to_string()),
            ..vacation("Away", " \n")
        })
        .unwrap();
        assert!(html_alone.contains(
            ":mime \"MIME-Version: 1.0\nContent-Type: text/html; charset=UTF-8\nContent-Transfer-Encoding: base64\n\nPHA+UGxhaW48L3A+\n\";"
        ));
        rejects(
            render_vacation(VacationInput {
                start: Some("2026-10-25T00:00:00Z".to_string()),
                end: Some("2026-10-24T00:00:00Z".to_string()),
                ..vacation("Away", "x")
            }),
            "start is after end",
        );
        rejects(
            render_vacation(VacationInput {
                start: Some("2026-10-25".to_string()),
                end: Some("2026-10-26T00:00:00Z".to_string()),
                ..vacation("Away", "x")
            }),
            "both",
        );
        rejects(
            render_vacation(VacationInput {
                start: Some("2026-10-25T24:00:00Z".to_string()),
                ..vacation("Away", "x")
            }),
            "real UTC time",
        );
    }

    #[test]
    fn derives_the_hidden_autoreply_address_from_account_and_address() {
        let target = autoreply_address("acct-a", "Orders@alice-shop.com");
        assert_eq!(
            target,
            "rac39560b884da1114483@a92dd39f4d7d21cad.autoreply.xpanel.invalid"
        );
        assert!(is_valid_autoreply_address(&target));
        assert_eq!(target, autoreply_address("acct-a", "orders@alice-shop.com"));
        assert_ne!(target, autoreply_address("acct-b", "orders@alice-shop.com"));
    }

    // ---- mail-filter-trace.test.ts ----

    fn message(headers: &[(&str, &str)]) -> SampleMessage {
        SampleMessage {
            headers: headers
                .iter()
                .map(|(name, value)| SampleHeader {
                    name: name.to_string(),
                    value: value.to_string(),
                })
                .collect(),
            body: "Please find the invoice attached.".to_string(),
            size: None,
        }
    }

    fn default_message() -> SampleMessage {
        message(&[
            ("From", "Atlas Pack <orders@atlas-pack.example>"),
            ("To", "info@alice-shop.com"),
            ("Subject", "Invoice 42 for October"),
        ])
    }

    fn rule(name: &str, tests: Vec<FilterTest>, actions: Vec<FilterAction>) -> MailFilter {
        filter(name, FilterMatch::All, tests, actions)
    }

    #[test]
    fn reports_which_rule_matched_why_and_where_the_message_goes() {
        let trace = trace_mail_filters(
            &[
                rule(
                    "Newsletters",
                    vec![header("List-Id", MatchOp::Contains, "news")],
                    vec![fileinto("News"), FilterAction::Stop],
                ),
                rule(
                    "Invoices",
                    vec![
                        field(HeaderField::Subject, MatchOp::Contains, "INVOICE"),
                        field(HeaderField::From, MatchOp::Matches, "*@atlas-pack.example>"),
                    ],
                    vec![
                        fileinto("Invoices"),
                        FilterAction::MarkRead,
                        redirect("books@alice-shop.com", false),
                        FilterAction::Stop,
                    ],
                ),
                rule("Never reached", vec![], vec![FilterAction::Discard]),
            ],
            &default_message(),
        )
        .unwrap();
        let summary: Vec<(&str, bool, bool)> = trace
            .rules
            .iter()
            .map(|r| (r.name.as_str(), r.matched, r.stopped))
            .collect();
        assert_eq!(
            summary,
            [("Newsletters", false, false), ("Invoices", true, true)]
        );
        // a missing header never matches
        assert_eq!(trace.rules[0].tests[0].actual, TraceActual::Values(vec![]));
        assert!(!trace.rules[0].tests[0].matched);
        let actual: Vec<&TraceActual> = trace.rules[1].tests.iter().map(|t| &t.actual).collect();
        assert_eq!(
            actual,
            [
                &TraceActual::Values(vec!["Invoice 42 for October".to_string()]),
                &TraceActual::Values(vec!["Atlas Pack <orders@atlas-pack.example>".to_string()]),
            ]
        );
        assert_eq!(
            trace.outcome,
            FilterTraceOutcome {
                folders: vec!["Invoices".to_string()],
                redirects: vec!["books@alice-shop.com".to_string()],
                discarded: false,
                rejected: None,
                marked_read: true,
                stopped_at: Some(1),
            }
        );
    }

    #[test]
    fn keeps_the_message_in_inbox_when_no_rule_cancels_the_implicit_keep() {
        let trace = trace_mail_filters(
            &[filter(
                "Rule",
                FilterMatch::Any,
                vec![
                    FilterTest::Size {
                        op: SizeOp::Over,
                        bytes: 1_000_000,
                        not: false,
                    },
                    body(MatchOp::Is, "nothing"),
                ],
                vec![FilterAction::Keep],
            )],
            &default_message(),
        )
        .unwrap();
        assert!(!trace.rules[0].matched);
        assert!(matches!(
            trace.rules[0].tests[0].actual,
            TraceActual::Size(_)
        ));
        assert_eq!(trace.outcome.folders, ["INBOX"]);
        assert_eq!(trace.outcome.stopped_at, None);
    }

    #[test]
    fn ends_at_discard_or_reject_without_an_explicit_stop_and_skips_disabled_rules() {
        let trace = trace_mail_filters(
            &[
                MailFilter {
                    enabled: false,
                    ..rule(
                        "Paused",
                        vec![],
                        vec![FilterAction::Reject {
                            message: "no".to_string(),
                        }],
                    )
                },
                rule(
                    "Drop",
                    vec![field(
                        HeaderField::Subject,
                        MatchOp::Matches,
                        "invoice ?? for *",
                    )],
                    vec![FilterAction::Discard],
                ),
                rule("After", vec![], vec![FilterAction::Keep]),
            ],
            &default_message(),
        )
        .unwrap();
        let names: Vec<&str> = trace.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Drop"]);
        assert!(trace.outcome.folders.is_empty());
        assert!(trace.outcome.discarded);
        assert_eq!(trace.outcome.stopped_at, Some(1));
    }

    #[test]
    fn treats_wildcard_metacharacters_in_a_value_literally_when_quoted() {
        let trace = trace_mail_filters(
            &[rule(
                "Rule",
                vec![field(
                    HeaderField::Subject,
                    MatchOp::Matches,
                    "deal \\*today\\*",
                )],
                vec![FilterAction::Keep],
            )],
            &message(&[("Subject", "Deal *today*")]),
        )
        .unwrap();
        assert!(trace.rules[0].matched);
    }
}
