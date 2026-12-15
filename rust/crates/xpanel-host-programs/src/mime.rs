use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use std::collections::BTreeMap;
use time::{OffsetDateTime, UtcOffset};

pub const MAX_HEAD: usize = 64 * 1024;
pub const MAX_VIEW: usize = 256 * 1024;
pub const SENT_HEAD: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleField {
    From,
    To,
    Subject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub field: RuleField,
    pub pattern: String,
}

pub fn compact_day(now: OffsetDateTime) -> String {
    let dt = now.to_offset(UtcOffset::UTC);
    format!("{:04}{:02}{:02}", dt.year(), u8::from(dt.month()), dt.day())
}

pub fn iso_day(day: &str) -> String {
    if day.len() >= 8 && day.is_ascii() {
        format!("{}-{}-{}", &day[0..4], &day[4..6], &day[6..8])
    } else {
        day.to_string()
    }
}

pub fn iso_utc_millis(now: OffsetDateTime) -> String {
    let dt = now.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.millisecond()
    )
}

pub fn iso_utc_secs(now: OffsetDateTime) -> String {
    let dt = now.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

pub fn rfc2822_utc(now: OffsetDateTime) -> String {
    let dt = now.to_offset(UtcOffset::UTC);
    let wd = match dt.weekday() {
        time::Weekday::Sunday => "Sun",
        time::Weekday::Monday => "Mon",
        time::Weekday::Tuesday => "Tue",
        time::Weekday::Wednesday => "Wed",
        time::Weekday::Thursday => "Thu",
        time::Weekday::Friday => "Fri",
        time::Weekday::Saturday => "Sat",
    };
    let mon = match dt.month() {
        time::Month::January => "Jan",
        time::Month::February => "Feb",
        time::Month::March => "Mar",
        time::Month::April => "Apr",
        time::Month::May => "May",
        time::Month::June => "Jun",
        time::Month::July => "Jul",
        time::Month::August => "Aug",
        time::Month::September => "Sep",
        time::Month::October => "Oct",
        time::Month::November => "Nov",
        time::Month::December => "Dec",
    };
    format!(
        "{wd}, {:02} {mon} {:04} {:02}:{:02}:{:02} +0000",
        dt.day(),
        dt.year(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

pub fn is_valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 41 || b[8] != b'-' {
        return false;
    }
    b[..8].iter().all(|c| c.is_ascii_digit())
        && b[9..]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn is_valid_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 8 && b.iter().all(|c| c.is_ascii_digit())
}

pub fn is_valid_address(s: &str) -> bool {
    let Some(at) = s.find('@') else {
        return false;
    };
    let local = &s[..at];
    let domain = &s[at + 1..];
    if local.is_empty() || local.len() > 64 {
        return false;
    }
    if local.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '@' | '<' | '>' | '(' | ')' | '"' | ',' | ';' | ':' | '\\'
            )
    }) {
        return false;
    }
    let db = domain.as_bytes();
    if db.is_empty() || db.len() > 253 {
        return false;
    }
    let is_alnum = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9');
    if !is_alnum(db[0]) {
        return false;
    }
    if db.len() > 1 {
        if !is_alnum(db[db.len() - 1]) {
            return false;
        }
        if !db[1..db.len() - 1]
            .iter()
            .all(|&c| is_alnum(c) || c == b'.' || c == b'-')
        {
            return false;
        }
    }
    true
}

pub fn clean(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max));
    let mut in_ctrl = false;
    for ch in text.chars() {
        let ctrl = matches!(
            ch,
            '\u{0000}'..='\u{001f}' | '\u{007f}' | '\u{2028}' | '\u{2029}'
        );
        if ctrl {
            if !in_ctrl {
                out.push(' ');
                in_ctrl = true;
            }
        } else {
            in_ctrl = false;
            out.push(ch);
        }
    }
    out.trim().chars().take(max).collect()
}

/// Header fields of one message, unfolded, lower-cased by name.
pub fn parse_head(buffer: &[u8]) -> BTreeMap<String, Vec<String>> {
    let end_lf = find_subslice(buffer, b"\n\n");
    let end_crlf = find_subslice(buffer, b"\r\n\r\n");
    let end = match (end_lf, end_crlf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let head_bytes = match end {
        Some(idx) => &buffer[..idx],
        None => buffer,
    };
    let raw = String::from_utf8_lossy(head_bytes);
    let unfolded = unfold_headers(&raw);
    let mut head: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in unfolded.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(at) = line.find(':')
            && at >= 1
        {
            let name = line[..at].trim().to_lowercase();
            let val = line[at + 1..].trim().to_string();
            head.entry(name).or_default().push(val);
        }
    }
    head
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn unfold_headers(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            if i + 2 < bytes.len() && (bytes[i + 2] == b' ' || bytes[i + 2] == b'\t') {
                out.push(' ');
                i += 2;
                while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                    i += 1;
                }
                continue;
            }
            out.push('\n');
            i += 2;
            continue;
        }
        if bytes[i] == b'\n' {
            if i + 1 < bytes.len() && (bytes[i + 1] == b' ' || bytes[i + 1] == b'\t') {
                out.push(' ');
                i += 1;
                while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                    i += 1;
                }
                continue;
            }
            out.push('\n');
            i += 1;
            continue;
        }
        // Safe because we only branch on ASCII bytes above, which never appear inside multi-byte UTF-8 chars.
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Addresses of an address header: the angle-bracket form wins, display names and comments never match.
pub fn addresses(value: &str) -> Vec<String> {
    let no_quotes = strip_quoted_strings(value);
    let cleaned = strip_comments(&no_quotes);
    let mut found = Vec::new();
    for part in cleaned.split(',') {
        let candidate = extract_angle(part).unwrap_or(part).trim().to_lowercase();
        if is_valid_address(&candidate) {
            found.push(candidate);
        }
    }
    found
}

fn strip_quoted_strings(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut closed = false;
            let mut buf = String::new();
            buf.push('"');
            while let Some(inner) = chars.next() {
                buf.push(inner);
                if inner == '\\' {
                    if let Some(esc) = chars.next() {
                        buf.push(esc);
                    }
                } else if inner == '"' {
                    closed = true;
                    break;
                }
            }
            if !closed {
                out.push_str(&buf);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '(' {
            let mut buf = String::new();
            buf.push('(');
            let mut closed = false;
            for inner in chars.by_ref() {
                if inner == '(' {
                    out.push_str(&buf);
                    buf.clear();
                    buf.push('(');
                } else if inner == ')' {
                    closed = true;
                    break;
                } else {
                    buf.push(inner);
                }
            }
            if !closed {
                out.push_str(&buf);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn extract_angle(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut start = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'<' {
            start = Some(i + 1);
        } else if b == b'>'
            && let Some(st) = start
        {
            return Some(&s[st..i]);
        }
    }
    None
}

/// RFC 2047 `=?charset?[bBqQ]?...?=` decoder.
pub fn decode_words(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        if value[i..].starts_with("=?")
            && let Some((decoded, consumed)) = try_decode_encoded_word(&value[i..])
        {
            out.push_str(&decoded);
            i += consumed;
            continue;
        }
        let ch = value[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn try_decode_encoded_word(slice: &str) -> Option<(String, usize)> {
    // Format: =?<charset>?<b|B|q|Q>?<text>?= followed optionally by \s+(?==\?)
    let rest = slice.strip_prefix("=?")?;
    let q1 = rest.find('?')?;
    let charset = &rest[..q1];
    if charset.is_empty() || charset.chars().any(char::is_whitespace) {
        return None;
    }
    let after_q1 = &rest[q1 + 1..];
    let q2 = after_q1.find('?')?;
    let enc = &after_q1[..q2];
    if enc.len() != 1 || !matches!(enc.as_bytes()[0], b'b' | b'B' | b'q' | b'Q') {
        return None;
    }
    let after_q2 = &after_q1[q2 + 1..];
    let end_rel = after_q2.find("?=")?;
    let text = &after_q2[..end_rel];
    if text.chars().any(|c| c == '?' || c.is_whitespace()) {
        return None;
    }
    let word_len = 2 + q1 + 1 + q2 + 1 + end_rel + 2;
    let mut consumed = word_len;
    let tail = &slice[word_len..];
    let ws_len = tail
        .char_indices()
        .take_while(|(_, c)| c.is_whitespace())
        .last()
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    if ws_len > 0 && tail[ws_len..].starts_with("=?") {
        consumed += ws_len;
    }

    let bytes = if enc.eq_ignore_ascii_case("b") {
        decode_base64_lenient(text)?
    } else {
        decode_q_encoding(text)
    };
    let decoded = decode_charset(charset, &bytes)?;
    Some((decoded, consumed))
}

fn decode_base64_lenient(text: &str) -> Option<Vec<u8>> {
    let trimmed = text.trim_end_matches('=');
    STANDARD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .ok()
}

fn decode_q_encoding(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' {
            out.push(b' ');
            i += 1;
        } else if b[i] == b'=' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(b'=');
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_charset(charset: &str, bytes: &[u8]) -> Option<String> {
    let lower = charset.to_ascii_lowercase();
    match lower.as_str() {
        "utf-8" | "utf8" | "unicode-1-1-utf-8" => Some(String::from_utf8_lossy(bytes).into_owned()),
        "us-ascii" | "ascii" | "ansi_x3.4-1968" | "iso-ir-6" => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
        "iso-8859-1" | "iso8859-1" | "latin1" | "latin-1" | "l1" => {
            Some(bytes.iter().map(|&b| b as char).collect())
        }
        "windows-1252" | "cp1252" | "x-cp1252" => Some(decode_windows_1252(bytes)),
        "iso-8859-15" | "iso8859-15" | "latin9" => Some(decode_iso_8859_15(bytes)),
        _ => None,
    }
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const TABLE: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    bytes
        .iter()
        .map(|&b| {
            if (0x80..=0x9f).contains(&b) {
                TABLE[(b - 0x80) as usize]
            } else {
                b as char
            }
        })
        .collect()
}

fn decode_iso_8859_15(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0xA4 => '\u{20AC}',
            0xA6 => '\u{0160}',
            0xA8 => '\u{0161}',
            0xB4 => '\u{017D}',
            0xB8 => '\u{017E}',
            0xBC => '\u{0152}',
            0xBD => '\u{0153}',
            0xBE => '\u{0178}',
            _ => b as char,
        })
        .collect()
}

/// Case-sensitive `*` and `?` match over the whole text; no backtracking engine.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    let p_chars: Vec<char> = pattern.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while t < t_chars.len() {
        if p < p_chars.len() && (p_chars[p] == '?' || p_chars[p] == t_chars[t]) {
            p += 1;
            t += 1;
        } else if p < p_chars.len() && p_chars[p] == '*' {
            star = Some(p);
            p += 1;
            mark = t;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < p_chars.len() && p_chars[p] == '*' {
        p += 1;
    }
    p == p_chars.len()
}

/// `from <glob>`, `to <glob>`, `subject <glob>` or a bare sender glob.
pub fn parse_rule(line: &str) -> Option<Rule> {
    let text = line.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    for (prefix, field) in [
        ("from", RuleField::From),
        ("to", RuleField::To),
        ("subject", RuleField::Subject),
    ] {
        if let Some(after) = text.strip_prefix(prefix)
            && let Some(first_ws) = after.chars().next()
            && first_ws.is_whitespace()
        {
            let pat = after.trim_start();
            if !pat.is_empty()
                && pat.chars().count() <= 300
                && !pat.contains('\n')
                && !pat.contains('\r')
            {
                return Some(Rule {
                    field,
                    pattern: pat.to_string(),
                });
            }
            return None;
        }
    }
    if text.chars().count() <= 300 && !text.chars().any(char::is_whitespace) {
        Some(Rule {
            field: RuleField::From,
            pattern: text,
        })
    } else {
        None
    }
}

pub fn encode_header(text: &str) -> String {
    if text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        text.to_string()
    } else {
        format!("=?UTF-8?B?{}?=", STANDARD.encode(text.as_bytes()))
    }
}

pub fn extract_verify_token(subject: &str) -> Option<String> {
    let lower = subject.to_ascii_lowercase();
    let mut start = 0;
    while let Some(pos) = lower[start..].find("verify#") {
        let abs = start + pos + 7;
        if subject.len() >= abs + 41 {
            let candidate = &subject[abs..abs + 41];
            let cand_lower = candidate.to_ascii_lowercase();
            if is_valid_id(&cand_lower) {
                return Some(candidate.to_string());
            }
        }
        start += pos + 7;
    }
    None
}

pub fn extract_spam_score(header_val: &str) -> Option<f64> {
    let lower = header_val.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 6 < bytes.len() {
        if bytes[i..].starts_with(b"score=") {
            let is_boundary = i == 0 || !is_word_byte(bytes[i - 1]);
            if is_boundary {
                let num_start = i + 6;
                if let Some(num_len) = parse_signed_decimal_len(&lower[num_start..]) {
                    return lower[num_start..num_start + num_len].parse::<f64>().ok();
                }
            }
        }
        i += 1;
    }
    None
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn parse_signed_decimal_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut idx = 0;
    if idx < b.len() && b[idx] == b'-' {
        idx += 1;
    }
    let digits_start = idx;
    while idx < b.len() && b[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == digits_start {
        return None;
    }
    if idx < b.len() && b[idx] == b'.' {
        let frac_start = idx + 1;
        let mut frac_idx = frac_start;
        while frac_idx < b.len() && b[frac_idx].is_ascii_digit() {
            frac_idx += 1;
        }
        if frac_idx > frac_start {
            idx = frac_idx;
        }
    }
    Some(idx)
}

pub fn contains_word_ci(haystack: &str, words: &[&str]) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for word in words {
        let wb = word.as_bytes();
        let mut i = 0;
        while i + wb.len() <= bytes.len() {
            if &bytes[i..i + wb.len()] == wb {
                let left_ok = i == 0 || !is_word_byte(bytes[i - 1]);
                let right_ok = i + wb.len() == bytes.len() || !is_word_byte(bytes[i + wb.len()]);
                if left_ok && right_ok {
                    return true;
                }
            }
            i += 1;
        }
    }
    false
}

pub fn starts_with_yes_word_ci(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    if !lower.starts_with("yes") {
        return false;
    }
    let bytes = lower.as_bytes();
    bytes.len() == 3 || !is_word_byte(bytes[3])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rules_globs_addresses_and_encoded_subjects() {
        assert_eq!(
            parse_rule("from *@Example.com"),
            Some(Rule {
                field: RuleField::From,
                pattern: "*@example.com".to_string()
            })
        );
        assert_eq!(
            parse_rule("Subject invoice *"),
            Some(Rule {
                field: RuleField::Subject,
                pattern: "invoice *".to_string()
            })
        );
        assert_eq!(
            parse_rule("a@example.com"),
            Some(Rule {
                field: RuleField::From,
                pattern: "a@example.com".to_string()
            })
        );
        assert_eq!(parse_rule("two words"), None);

        assert!(wildcard("*@example.com", "a@example.com"));
        assert!(wildcard("a?c", "abc"));
        assert!(!wildcard("*@example.com", "a@example.org"));
        assert!(!wildcard("*a*a*a*a*a*a*a*a*b", &"a".repeat(300)));

        assert_eq!(
            addresses("\"Doe, J\" <J@Example.com>, b@example.org (B), not an address"),
            vec!["j@example.com", "b@example.org"]
        );
        assert_eq!(decode_words("=?UTF-8?B?2YXYsdit2KjYpw==?="), "مرحبا");
        assert_eq!(
            decode_words("=?ISO-8859-1?Q?Hello_World=21?="),
            "Hello World!"
        );
        let head = parse_head(b"Subject: a\r\n b\r\n\r\nIgnored: x\r\n");
        assert_eq!(head.get("subject").unwrap(), &vec!["a b".to_string()]);
    }
}
