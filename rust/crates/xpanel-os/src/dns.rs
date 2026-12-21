//! DNS & TLS renderers: TXT presentation quoting/decoding, ZoneRecord validation,
//! PowerDNS Authoritative 4.x API payloads, BIND master zone parser/exporter,
//! ACME HTTP-01/DNS-01 challenges, certificate path selection, and zone templates.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::RenderedFile;
use crate::crypto::{base64url_encode_nopad, sha256};
use crate::time_util::{
    format_compact_utc_stamp, now_epoch_millis, parse_iso_millis, utc_ymd_from_epoch_secs,
};
use crate::types::{
    AcmeChallengeType, Certificate, CertificateSource, HostAction, RecordInput, ZoneRecord,
    ZoneRecordType,
};
use crate::validate::{
    assert_abs_path, assert_id, assert_no_control, assert_str_max, canonical_ipv4, canonical_ipv6,
    has_ascii_control, invalid, is_dns_label, is_domain_name, normalize_dns_name,
    normalize_hostname, preview_str, validation_err,
};
use crate::web::{XP_ACME_DIR, cert_covers, cert_paths};

pub const DEFAULT_TTL: u32 = 3600;
pub const MAX_TTL: u32 = 604_800;
pub const MAX_MX_PRIORITY: u16 = 65_535;
pub const TXT_CHUNK_MAX: usize = 255;
pub const MAX_TXT_WIRE_BYTES: usize = 4096;
pub const ACME_DEFAULT_RENEW_BEFORE_DAYS: u32 = 30;

fn is_ascii_hex_str(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_url(s: &str) -> bool {
    if !(s.starts_with("http://") || s.starts_with("https://")) {
        return false;
    }
    let rest = s.split_once("://").map(|(_, r)| r).unwrap_or("");
    let host = rest.split('/').next().unwrap_or("");
    !host.is_empty() && !host.bytes().any(|b| b <= 0x20)
}

// =================================================================================================
// TXT character-string encoding & presentation parsing (packages/render/src/services/txt.ts)
// =================================================================================================

fn utf8_prefix_within_bytes(s: &str, max_bytes: usize) -> usize {
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    end
}

pub fn txt_chunks(value: &str) -> Result<Vec<String>> {
    if value.len() > MAX_TXT_WIRE_BYTES {
        return Err(invalid(
            "TXT value",
            value,
            &format!("exceeds {MAX_TXT_WIRE_BYTES} UTF-8 bytes"),
        ));
    }
    if value.is_empty() {
        return Ok(vec![String::new()]);
    }
    let mut chunks = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let take = utf8_prefix_within_bytes(rest, TXT_CHUNK_MAX);
        if take == 0 {
            return Err(invalid(
                "TXT value",
                value,
                "character exceeds 255 UTF-8 bytes",
            ));
        }
        chunks.push(rest[..take].to_string());
        rest = &rest[take..];
    }
    Ok(chunks)
}

pub fn escape_char_string(raw: &str) -> Result<String> {
    if raw.len() > TXT_CHUNK_MAX {
        return Err(invalid(
            "TXT chunk",
            raw,
            &format!("exceeds {TXT_CHUNK_MAX} UTF-8 bytes"),
        ));
    }
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        let code = ch as u32;
        if ch == '\\' {
            out.push_str("\\\\");
        } else if ch == '"' {
            out.push_str("\\\"");
        } else if code < 0x20 || code == 0x7f {
            for b in ch.to_string().as_bytes() {
                out.push_str(&format!("\\{:03}", b));
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

pub fn quote_txt(value: &str) -> Result<String> {
    let chunks = txt_chunks(value)?;
    let mut parts = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        parts.push(format!("\"{}\"", escape_char_string(&chunk)?));
    }
    Ok(parts.join(" "))
}

pub fn decode_char_string(quoted: &str, what: &str) -> Result<String> {
    let b = quoted.as_bytes();
    if b.len() < 2 || b[0] != b'"' || b[b.len() - 1] != b'"' {
        return Err(invalid(what, quoted, "must be a quoted character-string"));
    }
    let inner = &quoted[1..quoted.len() - 1];
    let bytes = inner.as_bytes();
    let mut out = Vec::<u8>::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            return Err(invalid(what, quoted, "unescaped quote inside TXT string"));
        }
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        if i + 1 >= bytes.len() {
            return Err(invalid(what, quoted, "dangling backslash escape"));
        }
        if i + 3 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            let oct = (bytes[i + 1] - b'0') as u16 * 100
                + (bytes[i + 2] - b'0') as u16 * 10
                + (bytes[i + 3] - b'0') as u16;
            if oct > 255 {
                return Err(invalid(
                    what,
                    quoted,
                    "decimal escape exceeds byte range 000..255",
                ));
            }
            out.push(oct as u8);
            i += 4;
            continue;
        }
        out.push(bytes[i + 1]);
        i += 2;
    }
    let decoded = String::from_utf8(out)
        .map_err(|_| invalid(what, quoted, "invalid UTF-8 sequence inside TXT string"))?;
    if decoded.len() > TXT_CHUNK_MAX {
        return Err(invalid(
            what,
            quoted,
            &format!("TXT chunk exceeds {TXT_CHUNK_MAX} bytes"),
        ));
    }
    Ok(decoded)
}

pub fn parse_txt_presentation(raw: &str, what: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    if !s.starts_with('"') {
        if has_ascii_control(s) {
            return Err(invalid(what, raw, "contains control characters"));
        }
        if s.len() > TXT_CHUNK_MAX {
            return Err(invalid(
                what,
                raw,
                "unquoted TXT string exceeds 255 bytes; wrap in quoted segments",
            ));
        }
        return Ok(s.to_string());
    }
    let bytes = s.as_bytes();
    let mut chunks = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return Err(invalid(
                what,
                raw,
                "unexpected token outside quoted TXT chunks",
            ));
        }
        let start = i;
        i += 1;
        let mut closed = false;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if i + 1 >= bytes.len() {
                    return Err(invalid(what, raw, "dangling escape inside TXT chunk"));
                }
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                i += 1;
                closed = true;
                break;
            }
            i += 1;
        }
        if !closed {
            return Err(invalid(what, raw, "unterminated quoted TXT chunk"));
        }
        chunks.push(decode_char_string(&s[start..i], what)?);
    }
    let joined = chunks.concat();
    if joined.len() > MAX_TXT_WIRE_BYTES {
        return Err(invalid(
            what,
            raw,
            &format!("decoded TXT exceeds {MAX_TXT_WIRE_BYTES} bytes"),
        ));
    }
    Ok(joined)
}

// =================================================================================================
// DNS records, validation, PowerDNS Authoritative 4.x API (packages/render/src/services/dns.ts)
// =================================================================================================

pub fn normalize_zone(zone: &str) -> Result<String> {
    normalize_hostname(zone, "zone")
}

pub fn to_fqdn(name: &str, zone: &str) -> Result<String> {
    let z = normalize_zone(zone)?;
    let n = name.trim();
    if n.is_empty() || n == "@" {
        return Ok(format!("{z}."));
    }
    if n.ends_with('.') {
        let stripped = n.trim_end_matches('.');
        let d = normalize_dns_name(stripped, "record name")?;
        if d != z && !d.ends_with(&format!(".{z}")) {
            return Err(invalid(
                "record name",
                name,
                &format!("does not fall under zone \"{z}\""),
            ));
        }
        return Ok(format!("{d}."));
    }
    let rel = n.to_ascii_lowercase();
    if rel == z || rel.ends_with(&format!(".{z}")) {
        let d = normalize_dns_name(&rel, "record name")?;
        return Ok(format!("{d}."));
    }
    let full = format!("{rel}.{z}");
    let d = normalize_dns_name(&full, "record name")?;
    Ok(format!("{d}."))
}

pub fn normalize_owner(name: &str, zone: &str) -> Result<String> {
    // A wildcard is one leading `*` label over a name of the zone (RFC 4592).
    let trimmed = name.trim();
    if trimmed == "*" {
        return Ok("*".to_string());
    }
    if let Some(below) = trimmed.strip_prefix("*.") {
        return match normalize_owner(below, zone)?.as_str() {
            "@" => Ok("*".to_string()),
            owner if owner.starts_with('*') => Err(invalid(
                "record name",
                name,
                "may hold only one wildcard label",
            )),
            owner => Ok(format!("*.{owner}")),
        };
    }
    let fqdn = to_fqdn(name, zone)?;
    let z = normalize_zone(zone)?;
    let apex = format!("{z}.");
    if fqdn == apex {
        return Ok("@".to_string());
    }
    let suffix = format!(".{apex}");
    Ok(fqdn.strip_suffix(&suffix).unwrap_or(&fqdn).to_string())
}

pub fn soa_rname(email: &str) -> Result<String> {
    let s = assert_no_control("SOA rname", email, 253)?.trim();
    let (local, host) = s
        .split_once('@')
        .ok_or_else(|| invalid("SOA email", email, "must be local@domain"))?;
    if local.is_empty() || host.is_empty() {
        return Err(invalid("SOA email", email, "must be local@domain"));
    }
    let host_canon = normalize_hostname(host, "SOA email domain")?;
    let mut escaped_local = String::with_capacity(local.len() + 2);
    for ch in local.chars() {
        if ch == '.' {
            escaped_local.push_str("\\.");
        } else if ch.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(ch) {
            escaped_local.push(ch);
        } else {
            return Err(invalid("SOA email local-part", local, "invalid character"));
        }
    }
    Ok(format!("{escaped_local}.{host_canon}."))
}

fn validate_ttl(ttl: u32) -> Result<u32> {
    if ttl == 0 || ttl > MAX_TTL {
        return Err(invalid(
            "TTL",
            &ttl.to_string(),
            &format!("must be an integer in 1..={MAX_TTL}"),
        ));
    }
    Ok(ttl)
}

fn validate_rname(tok: &str) -> Result<()> {
    let body = tok.trim_end_matches('.');
    if body.is_empty() || !tok.ends_with('.') {
        return Err(invalid("SOA rname", tok, "must be a trailing-dot DNS name"));
    }
    // Split on unescaped `.` without regex lookbehind.
    let mut parts = Vec::<String>::new();
    let mut cur = String::new();
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '.' {
            cur.push_str("\\.");
            i += 2;
            continue;
        }
        if chars[i] == '.' {
            parts.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        cur.push(chars[i]);
        i += 1;
    }
    parts.push(cur);
    if parts.len() < 3 {
        return Err(invalid(
            "SOA rname",
            tok,
            "must contain local-part and at least two domain labels",
        ));
    }
    for label in &parts[1..] {
        if !is_dns_label(label) {
            return Err(invalid(
                "SOA rname",
                tok,
                &format!("invalid domain label \"{label}\""),
            ));
        }
    }
    Ok(())
}

fn canonical_dns_target(raw: &str, what: &str) -> Result<String> {
    let s = assert_no_control(what, raw, 254)?.trim();
    if s == "." {
        return Ok(".".to_string());
    }
    let stripped = s.trim_end_matches('.');
    let h = normalize_hostname(stripped, what)?;
    Ok(format!("{h}."))
}

fn parse_u32_strict(tok: &str, what: &str, min: u32, max: u32) -> Result<u32> {
    if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(what, tok, "must be a non-negative integer"));
    }
    let n: u32 = tok
        .parse()
        .map_err(|_| invalid(what, tok, "integer out of range"))?;
    if n < min || n > max {
        return Err(invalid(what, tok, &format!("must be in {min}..={max}")));
    }
    Ok(n)
}

fn validate_soa(content: &str) -> Result<String> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() != 7 {
        return Err(invalid(
            "SOA",
            content,
            "must have 7 fields: mname rname serial refresh retry expire minimum",
        ));
    }
    let mname = canonical_dns_target(parts[0], "SOA mname")?;
    validate_rname(parts[1])?;
    let rname = parts[1].to_ascii_lowercase();
    let serial = parse_u32_strict(parts[2], "SOA serial", 1, u32::MAX)?;
    let refresh = parse_u32_strict(parts[3], "SOA refresh", 60, 2_419_200)?;
    let retry = parse_u32_strict(parts[4], "SOA retry", 60, 2_419_200)?;
    let expire = parse_u32_strict(parts[5], "SOA expire", 60, 31_536_000)?;
    let minimum = parse_u32_strict(parts[6], "SOA minimum", 1, 604_800)?;
    Ok(format!(
        "{mname} {rname} {serial} {refresh} {retry} {expire} {minimum}"
    ))
}

fn validate_srv(content: &str) -> Result<String> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(invalid(
            "SRV",
            content,
            "content must be \"weight port target\" (priority is a separate field)",
        ));
    }
    let weight = parse_u32_strict(parts[0], "SRV weight", 0, 65535)?;
    let port = parse_u32_strict(parts[1], "SRV port", 1, 65535)?;
    let target = canonical_dns_target(parts[2], "SRV target")?;
    Ok(format!("{weight} {port} {target}"))
}

fn validate_caa(content: &str) -> Result<String> {
    let trimmed = content.trim();
    let mut iter = trimmed.splitn(3, char::is_whitespace);
    let flags_s = iter
        .next()
        .ok_or_else(|| invalid("CAA", content, "missing flags"))?;
    let tag = iter
        .next()
        .ok_or_else(|| invalid("CAA", content, "missing tag"))?;
    let rest = iter
        .next()
        .map(str::trim)
        .ok_or_else(|| invalid("CAA", content, "missing quoted value"))?;
    let flags = parse_u32_strict(flags_s, "CAA flags", 0, 255)?;
    if flags != 0 && flags != 128 {
        return Err(invalid("CAA flags", flags_s, "must be 0 or 128"));
    }
    if !matches!(tag, "issue" | "issuewild" | "iodef") {
        return Err(invalid(
            "CAA tag",
            tag,
            "must be issue, issuewild, or iodef",
        ));
    }
    let val = if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
        &rest[1..rest.len() - 1]
    } else {
        rest
    };
    assert_no_control("CAA value", val, 255)?;
    let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("{flags} {tag} \"{escaped}\""))
}

/// Whole numbers in their ranges, then hex data that may be split into words: the form of DS,
/// TLSA and SSHFP data. The hex is written as one uppercase word.
fn validate_hex_record(kind: &str, content: &str, fields: &[(&str, u32, u32)]) -> Result<String> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() <= fields.len() {
        let names: Vec<&str> = fields.iter().map(|f| f.0).collect();
        return Err(invalid(
            kind,
            content,
            &format!("must be \"{} data\"", names.join(" ")),
        ));
    }
    let mut out = Vec::with_capacity(fields.len() + 1);
    for (tok, (what, min, max)) in parts.iter().zip(fields) {
        out.push(parse_u32_strict(tok, &format!("{kind} {what}"), *min, *max)?.to_string());
    }
    let hex = parts[fields.len()..].concat();
    if hex.len() % 2 != 0 || hex.len() > 4096 || !is_ascii_hex_str(&hex) {
        return Err(invalid(
            kind,
            content,
            "data must be an even number of hex digits, at most 4096",
        ));
    }
    out.push(hex.to_ascii_uppercase());
    Ok(out.join(" "))
}

/// One `"..."` string at the start of `rest`, unescaped, and what follows it.
fn take_quoted(rest: &str) -> Option<(String, &str)> {
    let body = rest.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &body[i + 1..])),
            '\\' => out.push(chars.next()?.1),
            c => out.push(c),
        }
    }
    None
}

fn quote_naptr(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `order preference "flags" "services" "regexp" replacement` (RFC 3403).
fn validate_naptr(content: &str) -> Result<String> {
    let bad = || {
        invalid(
            "NAPTR",
            content,
            "must be: order preference \"flags\" \"services\" \"regexp\" replacement",
        )
    };
    let mut words = content.trim().splitn(3, char::is_whitespace);
    let order = parse_u32_strict(words.next().ok_or_else(bad)?, "NAPTR order", 0, 65535)?;
    let preference = parse_u32_strict(words.next().ok_or_else(bad)?, "NAPTR preference", 0, 65535)?;
    let rest = words.next().ok_or_else(bad)?;
    let (flags, rest) = take_quoted(rest).ok_or_else(bad)?;
    let (services, rest) = take_quoted(rest).ok_or_else(bad)?;
    let (regexp, rest) = take_quoted(rest).ok_or_else(bad)?;
    if !flags.bytes().all(|b| b.is_ascii_alphanumeric()) || flags.len() > 16 {
        return Err(invalid("NAPTR flags", &flags, "must be letters and digits"));
    }
    assert_no_control("NAPTR services", &services, 255)?;
    assert_no_control("NAPTR regexp", &regexp, 255)?;
    // The replacement is often a service name (`_sip._udp`), so labels may hold `_`.
    let replacement = match rest.trim() {
        "." => ".".to_string(),
        target => format!(
            "{}.",
            normalize_dns_name(target.trim_end_matches('.'), "NAPTR replacement")?
        ),
    };
    Ok(format!(
        "{order} {preference} {} {} {} {replacement}",
        quote_naptr(&flags),
        quote_naptr(&services),
        quote_naptr(&regexp)
    ))
}

pub fn validate_record(input: &RecordInput) -> Result<ZoneRecord> {
    let zone = normalize_zone(&input.zone)?;
    let name = normalize_owner(&input.name, &zone)?;
    let record_type = ZoneRecordType::parse(&input.record_type).ok_or_else(|| {
        invalid(
            "DNS record type",
            &input.record_type,
            "unsupported record type",
        )
    })?;
    let ttl = validate_ttl(input.ttl)?;
    assert_no_control(
        "DNS record content",
        &input.content,
        MAX_TXT_WIRE_BYTES + 64,
    )?;

    let (content, priority) = match record_type {
        ZoneRecordType::Soa => {
            if name != "@" {
                return Err(invalid("SOA owner", &name, "SOA must live at apex (@)"));
            }
            (validate_soa(&input.content)?, None)
        }
        ZoneRecordType::A => (canonical_ipv4(&input.content, "A record")?, None),
        ZoneRecordType::Aaaa => (canonical_ipv6(&input.content, "AAAA record")?, None),
        ZoneRecordType::Cname => {
            if name == "@" {
                return Err(invalid(
                    "CNAME owner",
                    &name,
                    "CNAME is forbidden at the zone apex",
                ));
            }
            (canonical_dns_target(&input.content, "CNAME target")?, None)
        }
        ZoneRecordType::Ns | ZoneRecordType::Mx => {
            let target = canonical_dns_target(&input.content, record_type.as_str())?;
            if record_type == ZoneRecordType::Mx {
                let prio = input
                    .priority
                    .ok_or_else(|| invalid("MX priority", "", "MX record requires priority"))?;
                (target, Some(prio))
            } else {
                (target, None)
            }
        }
        ZoneRecordType::Txt => {
            let parsed = if input.content.trim().starts_with('"') {
                parse_txt_presentation(&input.content, "TXT")?
            } else {
                assert_str_max("TXT", &input.content, MAX_TXT_WIRE_BYTES)?.to_string()
            };
            // Verify it quotes cleanly within TXT wire bounds
            let _ = quote_txt(&parsed)?;
            (parsed, None)
        }
        ZoneRecordType::Srv => {
            let prio = input
                .priority
                .ok_or_else(|| invalid("SRV priority", "", "SRV record requires priority"))?;
            (validate_srv(&input.content)?, Some(prio))
        }
        ZoneRecordType::Caa => (validate_caa(&input.content)?, None),
        ZoneRecordType::Ptr => (canonical_dns_target(&input.content, "PTR target")?, None),
        ZoneRecordType::Ds => {
            // A DS record names a delegated child zone; the apex's own sits in the parent.
            if name == "@" {
                return Err(invalid(
                    "DS owner",
                    &name,
                    "DS belongs to a delegated name, not the zone apex",
                ));
            }
            let fields = [
                ("key tag", 0, 65535),
                ("algorithm", 1, 255),
                ("digest type", 1, 255),
            ];
            (validate_hex_record("DS", &input.content, &fields)?, None)
        }
        ZoneRecordType::Tlsa => {
            let fields = [("usage", 0, 3), ("selector", 0, 1), ("matching type", 0, 2)];
            (validate_hex_record("TLSA", &input.content, &fields)?, None)
        }
        ZoneRecordType::Sshfp => {
            let fields = [("algorithm", 1, 255), ("fingerprint type", 1, 255)];
            (validate_hex_record("SSHFP", &input.content, &fields)?, None)
        }
        ZoneRecordType::Naptr => (validate_naptr(&input.content)?, None),
    };

    Ok(ZoneRecord {
        zone,
        name,
        record_type,
        ttl,
        content,
        priority,
    })
}

pub fn validate_zone(records: &[RecordInput]) -> Result<Vec<ZoneRecord>> {
    if records.is_empty() {
        return Err(validation_err("zone must contain at least an SOA record"));
    }
    let mut validated = Vec::with_capacity(records.len());
    let mut zones = BTreeSet::new();
    for r in records {
        let vr = validate_record(r)?;
        zones.insert(vr.zone.clone());
        validated.push(vr);
    }
    if zones.len() != 1 {
        return Err(validation_err(
            "all records in a zone must belong to the same zone",
        ));
    }
    let soas: Vec<&ZoneRecord> = validated
        .iter()
        .filter(|r| r.record_type == ZoneRecordType::Soa)
        .collect();
    if soas.len() != 1 {
        return Err(validation_err(
            "zone must contain exactly one apex SOA record",
        ));
    }
    let has_ns = validated
        .iter()
        .any(|r| r.record_type == ZoneRecordType::Ns && r.name == "@");
    if !has_ns {
        return Err(validation_err(
            "zone must contain at least one apex NS record",
        ));
    }

    // CNAME exclusivity: an owner with CNAME cannot coexist with any other RRset at that owner.
    let mut owners_with_cname = BTreeSet::new();
    let mut owners_count = BTreeMap::<&str, usize>::new();
    for r in &validated {
        *owners_count.entry(r.name.as_str()).or_insert(0) += 1;
        if r.record_type == ZoneRecordType::Cname && !owners_with_cname.insert(r.name.as_str()) {
            return Err(invalid(
                "CNAME owner",
                &r.name,
                "multiple CNAME records at the same owner are invalid",
            ));
        }
    }
    for owner in owners_with_cname {
        if owners_count.get(owner).copied().unwrap_or(0) > 1 {
            return Err(invalid(
                "CNAME owner",
                owner,
                "CNAME cannot coexist with other record types at the same owner",
            ));
        }
    }

    // Consistent TTL per (name, type) RRset (PowerDNS requirement)
    let mut rrset_ttl = BTreeMap::<(&str, ZoneRecordType), u32>::new();
    for r in &validated {
        let key = (r.name.as_str(), r.record_type);
        if let Some(&prev) = rrset_ttl.get(&key) {
            if prev != r.ttl {
                return Err(invalid(
                    "RRset TTL",
                    &r.ttl.to_string(),
                    &format!(
                        "all {} records for \"{}\" must share the same TTL ({prev})",
                        r.record_type.as_str(),
                        r.name
                    ),
                ));
            }
        } else {
            rrset_ttl.insert(key, r.ttl);
        }
    }
    Ok(validated)
}

pub fn serial_for(epoch_secs: i64, seq: u8) -> u32 {
    let (y, m, d) = utc_ymd_from_epoch_secs(epoch_secs);
    let base = (y as u32) * 1_000_000 + (m as u32) * 10_000 + (d as u32) * 100;
    base + (seq.min(99) as u32)
}

pub fn bump_serial(current: u32, epoch_secs: i64) -> u32 {
    let today_00 = serial_for(epoch_secs, 0);
    if current < today_00 {
        today_00
    } else {
        current.saturating_add(1)
    }
}

pub fn with_serial(soa_content: &str, serial: u32) -> Result<String> {
    let parts: Vec<&str> = soa_content.split_whitespace().collect();
    if parts.len() != 7 {
        return Err(invalid("SOA", soa_content, "expected 7 fields"));
    }
    Ok(format!(
        "{} {} {} {} {} {} {}",
        parts[0], parts[1], serial, parts[3], parts[4], parts[5], parts[6]
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultZoneOptions {
    pub zone: String,
    pub ipv4: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    pub nameservers: Vec<String>,
    pub hostmaster: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mx_host: Option<String>,
    #[serde(default)]
    pub with_mail: bool,
    #[serde(default)]
    pub spf_extra: Option<String>,
}

pub fn default_zone_records(opts: &DefaultZoneOptions) -> Result<Vec<ZoneRecord>> {
    let zone = normalize_zone(&opts.zone)?;
    let ipv4 = canonical_ipv4(&opts.ipv4, "ipv4")?;
    let ipv6 = opts
        .ipv6
        .as_deref()
        .map(|s| canonical_ipv6(s, "ipv6"))
        .transpose()?;
    if opts.nameservers.is_empty() {
        return Err(validation_err("at least one nameserver is required"));
    }
    let ns1 = canonical_dns_target(&opts.nameservers[0], "primary nameserver")?;
    let rname = soa_rname(&opts.hostmaster)?;
    let serial = opts.serial.unwrap_or_else(|| serial_for(1_735_689_600, 1));

    let mut inputs = Vec::<RecordInput>::new();
    inputs.push(RecordInput {
        zone: zone.clone(),
        name: "@".to_string(),
        record_type: "SOA".to_string(),
        ttl: DEFAULT_TTL,
        content: format!("{ns1} {rname} {serial} 3600 900 1209600 300"),
        priority: None,
    });
    for ns in &opts.nameservers {
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "@".to_string(),
            record_type: "NS".to_string(),
            ttl: DEFAULT_TTL,
            content: ns.clone(),
            priority: None,
        });
    }
    inputs.push(RecordInput {
        zone: zone.clone(),
        name: "@".to_string(),
        record_type: "A".to_string(),
        ttl: DEFAULT_TTL,
        content: ipv4.clone(),
        priority: None,
    });
    inputs.push(RecordInput {
        zone: zone.clone(),
        name: "www".to_string(),
        record_type: "CNAME".to_string(),
        ttl: DEFAULT_TTL,
        content: format!("{zone}."),
        priority: None,
    });
    if let Some(v6) = &ipv6 {
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "@".to_string(),
            record_type: "AAAA".to_string(),
            ttl: DEFAULT_TTL,
            content: v6.clone(),
            priority: None,
        });
    }
    if opts.with_mail {
        let mail_fqdn = opts
            .mx_host
            .as_deref()
            .map(str::to_string)
            .unwrap_or_else(|| format!("mail.{zone}"));
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "mail".to_string(),
            record_type: "A".to_string(),
            ttl: DEFAULT_TTL,
            content: ipv4.clone(),
            priority: None,
        });
        if let Some(v6) = &ipv6 {
            inputs.push(RecordInput {
                zone: zone.clone(),
                name: "mail".to_string(),
                record_type: "AAAA".to_string(),
                ttl: DEFAULT_TTL,
                content: v6.clone(),
                priority: None,
            });
        }
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "@".to_string(),
            record_type: "MX".to_string(),
            ttl: DEFAULT_TTL,
            content: mail_fqdn,
            priority: Some(10),
        });
        let spf = match opts
            .spf_extra
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(extra) => format!("v=spf1 mx a {extra} ~all"),
            None => "v=spf1 mx a ~all".to_string(),
        };
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "@".to_string(),
            record_type: "TXT".to_string(),
            ttl: DEFAULT_TTL,
            content: spf,
            priority: None,
        });
        inputs.push(RecordInput {
            zone: zone.clone(),
            name: "_dmarc".to_string(),
            record_type: "TXT".to_string(),
            ttl: DEFAULT_TTL,
            content: "v=DMARC1; p=none".to_string(),
            priority: None,
        });
    }
    validate_zone(&inputs)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdnsRecord {
    pub content: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PdnsChangeType {
    Replace,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdnsRrset {
    pub name: String,
    #[serde(rename = "type")]
    pub record_type: ZoneRecordType,
    pub ttl: u32,
    pub changetype: PdnsChangeType,
    pub records: Vec<PdnsRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdnsZoneBody {
    pub name: String,
    pub kind: String,
    pub rrsets: Vec<PdnsRrset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdnsRequest {
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}

pub fn pdns_zone_path(zone: &str, server_id: &str) -> Result<String> {
    let z = normalize_zone(zone)?;
    let sid = if server_id.is_empty() {
        "localhost"
    } else {
        server_id
    };
    assert_no_control("server_id", sid, 64)?;
    Ok(format!("/api/v1/servers/{sid}/zones/{z}."))
}

pub fn pdns_content(r: &ZoneRecord) -> Result<String> {
    match r.record_type {
        ZoneRecordType::Txt => quote_txt(&r.content),
        ZoneRecordType::Mx => {
            let p = r.priority.unwrap_or(10);
            Ok(format!("{p} {}", r.content))
        }
        ZoneRecordType::Srv => {
            let p = r.priority.unwrap_or(0);
            Ok(format!("{p} {}", r.content))
        }
        _ => Ok(r.content.clone()),
    }
}

pub fn pdns_rrsets(zone: &str, records: &[ZoneRecord]) -> Result<Vec<PdnsRrset>> {
    let z = normalize_zone(zone)?;
    let mut grouped = BTreeMap::<(String, ZoneRecordType), Vec<&ZoneRecord>>::new();
    for r in records {
        if r.zone != z {
            return Err(invalid("zone", &r.zone, &format!("expected \"{z}\"")));
        }
        let fqdn = to_fqdn(&r.name, &z)?;
        grouped.entry((fqdn, r.record_type)).or_default().push(r);
    }
    let mut out = Vec::with_capacity(grouped.len());
    for ((fqdn, rtype), recs) in grouped {
        let ttl = recs[0].ttl;
        let mut pdns_recs = Vec::with_capacity(recs.len());
        for r in recs {
            pdns_recs.push(PdnsRecord {
                content: pdns_content(r)?,
                disabled: false,
            });
        }
        out.push(PdnsRrset {
            name: fqdn,
            record_type: rtype,
            ttl,
            changetype: PdnsChangeType::Replace,
            records: pdns_recs,
        });
    }
    Ok(out)
}

pub fn pdns_delete_rrset(zone: &str, name: &str, record_type: ZoneRecordType) -> Result<PdnsRrset> {
    let fqdn = to_fqdn(name, zone)?;
    Ok(PdnsRrset {
        name: fqdn,
        record_type,
        ttl: 0,
        changetype: PdnsChangeType::Delete,
        records: Vec::new(),
    })
}

pub fn pdns_diff(
    zone: &str,
    before: &[ZoneRecord],
    after: &[ZoneRecord],
) -> Result<Vec<PdnsRrset>> {
    let before_sets = pdns_rrsets(zone, before)?;
    let after_sets = pdns_rrsets(zone, after)?;
    let mut before_map = BTreeMap::<(String, ZoneRecordType), PdnsRrset>::new();
    for rr in before_sets {
        before_map.insert((rr.name.clone(), rr.record_type), rr);
    }
    let mut after_map = BTreeMap::<(String, ZoneRecordType), PdnsRrset>::new();
    for rr in after_sets {
        after_map.insert((rr.name.clone(), rr.record_type), rr);
    }
    let mut changes = Vec::new();
    for (k, rr) in &after_map {
        if before_map.get(k) != Some(rr) {
            changes.push(rr.clone());
        }
    }
    for k in before_map.keys() {
        if !after_map.contains_key(k) {
            changes.push(PdnsRrset {
                name: k.0.clone(),
                record_type: k.1,
                ttl: 0,
                changetype: PdnsChangeType::Delete,
                records: Vec::new(),
            });
        }
    }
    Ok(changes)
}

pub fn pdns_patch_zone(zone: &str, rrsets: Vec<PdnsRrset>, server_id: &str) -> Result<PdnsRequest> {
    Ok(PdnsRequest {
        method: "PATCH".to_string(),
        path: pdns_zone_path(zone, server_id)?,
        body: Some(serde_json::json!({ "rrsets": rrsets })),
    })
}

pub fn pdns_create_zone(
    zone: &str,
    records: &[ZoneRecord],
    kind: &str,
    server_id: &str,
) -> Result<PdnsRequest> {
    let z = normalize_zone(zone)?;
    let sid = if server_id.is_empty() {
        "localhost"
    } else {
        server_id
    };
    let rrsets = pdns_rrsets(&z, records)?;
    let body = PdnsZoneBody {
        name: format!("{z}."),
        kind: if kind.is_empty() {
            "Native".to_string()
        } else {
            kind.to_string()
        },
        rrsets,
    };
    Ok(PdnsRequest {
        method: "POST".to_string(),
        path: format!("/api/v1/servers/{sid}/zones"),
        body: Some(serde_json::to_value(body).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("serialize pdns zone: {e}"),
            )
        })?),
    })
}

pub fn pdns_delete_zone(zone: &str, server_id: &str) -> Result<PdnsRequest> {
    Ok(PdnsRequest {
        method: "DELETE".to_string(),
        path: pdns_zone_path(zone, server_id)?,
        body: None,
    })
}

pub fn pdns_notify(zone: &str, server_id: &str) -> Result<PdnsRequest> {
    Ok(PdnsRequest {
        method: "PUT".to_string(),
        path: format!("{}/notify", pdns_zone_path(zone, server_id)?),
        body: None,
    })
}

pub fn from_pdns_rrsets(zone: &str, rrsets: &[PdnsRrset]) -> Result<Vec<ZoneRecord>> {
    let z = normalize_zone(zone)?;
    let mut out = Vec::new();
    for rr in rrsets {
        let owner = normalize_owner(&rr.name, &z)?;
        for rec in &rr.records {
            if rec.disabled {
                continue;
            }
            let (content, priority) = match rr.record_type {
                ZoneRecordType::Txt => (parse_txt_presentation(&rec.content, "PDNS TXT")?, None),
                ZoneRecordType::Mx => {
                    let (p_s, host) = rec
                        .content
                        .trim()
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| {
                            invalid("PDNS MX", &rec.content, "expected \"prio host\"")
                        })?;
                    let prio: u16 = p_s
                        .parse()
                        .map_err(|_| invalid("PDNS MX priority", p_s, "invalid integer"))?;
                    (host.trim().to_string(), Some(prio))
                }
                ZoneRecordType::Srv => {
                    let (p_s, rest) = rec
                        .content
                        .trim()
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| {
                            invalid(
                                "PDNS SRV",
                                &rec.content,
                                "expected \"prio weight port target\"",
                            )
                        })?;
                    let prio: u16 = p_s
                        .parse()
                        .map_err(|_| invalid("PDNS SRV priority", p_s, "invalid integer"))?;
                    (rest.trim().to_string(), Some(prio))
                }
                _ => (rec.content.clone(), None),
            };
            out.push(validate_record(&RecordInput {
                zone: z.clone(),
                name: owner.clone(),
                record_type: rr.record_type.as_str().to_string(),
                ttl: rr.ttl,
                content,
                priority,
            })?);
        }
    }
    Ok(out)
}

pub fn acme_challenge_fqdn(name: &str) -> Result<String> {
    let clean = name.trim().trim_start_matches("*.").trim_end_matches('.');
    let d = normalize_dns_name(clean, "ACME challenge name")?;
    Ok(format!("_acme-challenge.{d}."))
}

pub fn acme_txt_change(zone: &str, name: &str, tokens: &[String], ttl: u32) -> Result<PdnsRrset> {
    let z = normalize_zone(zone)?;
    let fqdn = acme_challenge_fqdn(name)?;
    let suffix = format!(".{z}.");
    if fqdn != format!("{z}.") && !fqdn.ends_with(&suffix) {
        return Err(invalid(
            "ACME challenge name",
            name,
            &format!("does not fall under zone \"{z}\""),
        ));
    }
    if tokens.is_empty() {
        return Ok(PdnsRrset {
            name: fqdn,
            record_type: ZoneRecordType::Txt,
            ttl: 0,
            changetype: PdnsChangeType::Delete,
            records: Vec::new(),
        });
    }
    let valid_ttl = validate_ttl(ttl)?;
    let mut records = Vec::with_capacity(tokens.len());
    for tok in tokens {
        assert_no_control("ACME TXT token", tok, 255)?;
        records.push(PdnsRecord {
            content: quote_txt(tok)?,
            disabled: false,
        });
    }
    Ok(PdnsRrset {
        name: fqdn,
        record_type: ZoneRecordType::Txt,
        ttl: valid_ttl,
        changetype: PdnsChangeType::Replace,
        records,
    })
}

pub fn dns01_changes(
    zone: &str,
    entries: &[(&str, Vec<String>)],
    ttl: u32,
) -> Result<Vec<PdnsRrset>> {
    let mut grouped = BTreeMap::<String, Vec<String>>::new();
    for (name, tokens) in entries {
        let fqdn = acme_challenge_fqdn(name)?;
        grouped
            .entry(fqdn)
            .or_default()
            .extend(tokens.iter().cloned());
    }
    let mut out = Vec::with_capacity(grouped.len());
    for (fqdn, tokens) in grouped {
        let bare = fqdn
            .strip_prefix("_acme-challenge.")
            .unwrap_or(&fqdn)
            .trim_end_matches('.');
        out.push(acme_txt_change(zone, bare, &tokens, ttl)?);
    }
    Ok(out)
}

// =================================================================================================
// BIND master file parser & exporter (packages/render/src/services/bind.ts)
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindZoneFile {
    pub zone: String,
    pub ttl: u32,
    pub records: Vec<ZoneRecord>,
    pub skipped: Vec<String>,
}

pub fn parse_bind_ttl(raw: &str) -> Option<u32> {
    parse_bind_duration(raw).filter(|&n| n <= MAX_TTL)
}

/// A BIND duration (`1209600`, `2w`, `1h30m`) up to 2^31 - 1 seconds (RFC 2181), as the SOA
/// refresh, retry and expire timers take; record TTLs are bounded further by `parse_bind_ttl`.
fn parse_bind_duration(raw: &str) -> Option<u32> {
    const MAX_DURATION: u64 = i32::MAX as u64;
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s
            .parse::<u32>()
            .ok()
            .filter(|&n| n > 0 && u64::from(n) <= MAX_DURATION);
    }
    let mut total: u64 = 0;
    let mut num = 0u64;
    let mut has_digit = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            num = num.checked_mul(10)?.checked_add((b - b'0') as u64)?;
            has_digit = true;
        } else {
            if !has_digit {
                return None;
            }
            let mult = match b.to_ascii_lowercase() {
                b's' => 1,
                b'm' => 60,
                b'h' => 3600,
                b'd' => 86_400,
                b'w' => 604_800,
                _ => return None,
            };
            total = total.checked_add(num.checked_mul(mult)?)?;
            num = 0;
            has_digit = false;
        }
    }
    if has_digit {
        total = total.checked_add(num)?;
    }
    if total == 0 || total > MAX_DURATION {
        None
    } else {
        Some(total as u32)
    }
}

fn strip_bind_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            out.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            out.push(ch);
            continue;
        }
        if ch == ';' && !in_quotes {
            break;
        }
        out.push(ch);
    }
    out
}

fn tokenize_bind_line(s: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut in_tok = false;
    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            in_tok = true;
            cur.push(ch);
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if in_tok {
                tokens.push(std::mem::take(&mut cur));
                in_tok = false;
            }
            continue;
        }
        in_tok = true;
        cur.push(ch);
    }
    if in_quotes {
        return Err(validation_err("unterminated quote in BIND zone file"));
    }
    if in_tok {
        tokens.push(cur);
    }
    Ok(tokens)
}

fn unfold_bind_lines(raw: &str) -> Result<Vec<String>> {
    let mut logical = Vec::new();
    let mut buf = String::new();
    let mut paren_depth: i32 = 0;

    for raw_line in raw.lines() {
        let cleaned = strip_bind_comment(raw_line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Track parentheses outside quotes
        let mut in_quotes = false;
        let mut escaped = false;
        let mut filtered = String::with_capacity(cleaned.len());
        for ch in cleaned.chars() {
            if escaped {
                filtered.push(ch);
                escaped = false;
                continue;
            }
            if ch == '\\' && in_quotes {
                filtered.push(ch);
                escaped = true;
                continue;
            }
            if ch == '"' {
                in_quotes = !in_quotes;
                filtered.push(ch);
                continue;
            }
            if !in_quotes && (ch == '(' || ch == ')') {
                paren_depth += if ch == '(' { 1 } else { -1 };
                if paren_depth < 0 {
                    return Err(validation_err("unmatched ')' in BIND zone file"));
                }
                filtered.push(' ');
                continue;
            }
            filtered.push(ch);
        }
        if !buf.is_empty() {
            buf.push(' ');
        }
        buf.push_str(filtered.trim());
        if paren_depth == 0 {
            if !buf.trim().is_empty() {
                logical.push(std::mem::take(&mut buf));
            } else {
                buf.clear();
            }
        }
    }
    if paren_depth != 0 {
        return Err(validation_err("unclosed '(' in BIND zone file"));
    }
    if !buf.trim().is_empty() {
        logical.push(buf);
    }
    Ok(logical)
}

fn qualify_bind_name(tok: &str, origin: &str, zone: &str) -> String {
    if tok == "@" {
        return if origin == format!("{zone}.") {
            "@".to_string()
        } else {
            origin.to_string()
        };
    }
    if tok.ends_with('.') {
        return tok.to_string();
    }
    let origin_bare = origin.trim_end_matches('.');
    format!("{tok}.{origin_bare}.")
}

pub fn parse_bind_zone(raw: &str, zone_input: &str) -> Result<BindZoneFile> {
    let zone = normalize_zone(zone_input)?;
    let mut origin = format!("{zone}.");
    let mut default_ttl = DEFAULT_TTL;
    let mut last_owner = "@".to_string();
    let mut skipped = Vec::new();
    let mut inputs = Vec::new();

    for line in unfold_bind_lines(raw)? {
        let starts_ws = line.starts_with(char::is_whitespace);
        let tokens = tokenize_bind_line(&line)?;
        if tokens.is_empty() {
            continue;
        }
        if tokens[0].eq_ignore_ascii_case("$ORIGIN") {
            if tokens.len() < 2 {
                return Err(validation_err("$ORIGIN requires a domain argument"));
            }
            let norm = normalize_hostname(tokens[1].trim_end_matches('.'), "$ORIGIN")?;
            origin = format!("{norm}.");
            continue;
        }
        if tokens[0].eq_ignore_ascii_case("$TTL") {
            if tokens.len() < 2 {
                return Err(validation_err("$TTL requires a TTL argument"));
            }
            default_ttl = parse_bind_ttl(&tokens[1])
                .ok_or_else(|| invalid("$TTL", &tokens[1], "invalid BIND TTL"))?;
            continue;
        }
        if tokens[0].starts_with('$') {
            skipped.push(line);
            continue;
        }

        let mut idx = 0usize;
        let owner_raw = if starts_ws {
            last_owner.clone()
        } else {
            let o = qualify_bind_name(&tokens[0], &origin, &zone);
            idx += 1;
            last_owner = o.clone();
            o
        };

        let mut ttl = default_ttl;
        while idx < tokens.len() {
            if let Some(t) = parse_bind_ttl(&tokens[idx]) {
                ttl = t;
                idx += 1;
                continue;
            }
            if tokens[idx].eq_ignore_ascii_case("IN") {
                idx += 1;
                continue;
            }
            break;
        }
        if idx >= tokens.len() {
            continue;
        }
        let rtype_str = tokens[idx].to_ascii_uppercase();
        idx += 1;
        let rest = &tokens[idx..];
        let Some(rtype) = ZoneRecordType::parse(&rtype_str) else {
            skipped.push(line);
            continue;
        };

        let (content, priority) = match rtype {
            ZoneRecordType::Txt => {
                let raw_txt = rest.join(" ");
                (parse_txt_presentation(&raw_txt, "BIND TXT")?, None)
            }
            ZoneRecordType::Mx => {
                if rest.len() < 2 {
                    return Err(invalid("BIND MX", &line, "expected priority and host"));
                }
                let prio: u16 = rest[0]
                    .parse()
                    .map_err(|_| invalid("BIND MX priority", &rest[0], "invalid integer"))?;
                let target = qualify_bind_name(&rest[1], &origin, &zone);
                (target, Some(prio))
            }
            ZoneRecordType::Srv => {
                if rest.len() < 4 {
                    return Err(invalid(
                        "BIND SRV",
                        &line,
                        "expected priority weight port target",
                    ));
                }
                let prio: u16 = rest[0]
                    .parse()
                    .map_err(|_| invalid("BIND SRV priority", &rest[0], "invalid integer"))?;
                let target = qualify_bind_name(&rest[3], &origin, &zone);
                (format!("{} {} {}", rest[1], rest[2], target), Some(prio))
            }
            ZoneRecordType::Cname | ZoneRecordType::Ns | ZoneRecordType::Ptr => {
                if rest.is_empty() {
                    return Err(invalid("BIND record", &line, "missing target"));
                }
                (qualify_bind_name(&rest[0], &origin, &zone), None)
            }
            ZoneRecordType::Soa => {
                if rest.len() < 7 {
                    return Err(invalid("BIND SOA", &line, "expected 7 SOA tokens"));
                }
                let mname = qualify_bind_name(&rest[0], &origin, &zone);
                let rname = qualify_bind_name(&rest[1], &origin, &zone);
                let serial = parse_bind_ttl(&rest[2])
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| rest[2].clone());
                let refresh = parse_bind_duration(&rest[3])
                    .ok_or_else(|| invalid("BIND SOA refresh", &rest[3], "invalid TTL"))?;
                let retry = parse_bind_duration(&rest[4])
                    .ok_or_else(|| invalid("BIND SOA retry", &rest[4], "invalid TTL"))?;
                let expire = parse_bind_duration(&rest[5])
                    .ok_or_else(|| invalid("BIND SOA expire", &rest[5], "invalid TTL"))?;
                let minimum = parse_bind_ttl(&rest[6])
                    .ok_or_else(|| invalid("BIND SOA minimum", &rest[6], "invalid TTL"))?;
                (
                    format!("{mname} {rname} {serial} {refresh} {retry} {expire} {minimum}"),
                    None,
                )
            }
            _ => (rest.join(" "), None),
        };

        inputs.push(RecordInput {
            zone: zone.clone(),
            name: owner_raw,
            record_type: rtype.as_str().to_string(),
            ttl,
            content,
            priority,
        });
    }

    let records = validate_zone(&inputs)?;
    Ok(BindZoneFile {
        zone,
        ttl: default_ttl,
        records,
        skipped,
    })
}

/// The published records of a saved zone: the SOA the server serves (from the first configured
/// nameserver and the saved serial) unless the zone saves its own, then the saved records.
/// The generation compiler and the zone file export both start from it.
pub fn published_zone_records(
    zone: &str,
    serial: u64,
    primary_ns: Option<&str>,
    saved: Vec<ZoneRecord>,
) -> Vec<ZoneRecord> {
    if saved.iter().any(|r| r.record_type == ZoneRecordType::Soa) {
        return saved;
    }
    let primary = primary_ns
        .map(|n| n.trim_end_matches('.').to_string())
        .unwrap_or_else(|| format!("ns1.{zone}"));
    let serial = if serial == 0 { 2026010101 } else { serial };
    let mut out = vec![ZoneRecord {
        zone: zone.to_string(),
        name: "@".to_string(),
        record_type: ZoneRecordType::Soa,
        ttl: 3600,
        content: format!("{primary}. hostmaster.{zone}. {serial} 3600 1800 1209600 3600"),
        priority: None,
    }];
    out.extend(saved);
    out
}

pub fn render_bind_zone(zone_input: &str, records: &[ZoneRecord]) -> Result<String> {
    let z = normalize_zone(zone_input)?;
    let mut lines = vec![format!("$ORIGIN {z}."), format!("$TTL {DEFAULT_TTL}")];
    let mut sorted: Vec<&ZoneRecord> = records.iter().collect();
    sorted.sort_by(|a, b| {
        let rank = |t: ZoneRecordType| match t {
            ZoneRecordType::Soa => 0,
            ZoneRecordType::Ns => 1,
            ZoneRecordType::Mx => 2,
            ZoneRecordType::A => 3,
            ZoneRecordType::Aaaa => 4,
            ZoneRecordType::Cname => 5,
            ZoneRecordType::Txt => 6,
            ZoneRecordType::Srv => 7,
            ZoneRecordType::Caa => 8,
            ZoneRecordType::Ptr => 9,
            ZoneRecordType::Ds => 10,
            ZoneRecordType::Tlsa => 11,
            ZoneRecordType::Sshfp => 12,
            ZoneRecordType::Naptr => 13,
        };
        rank(a.record_type)
            .cmp(&rank(b.record_type))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.content.cmp(&b.content))
    });
    for r in sorted {
        if r.zone != z {
            return Err(invalid("zone", &r.zone, &format!("expected \"{z}\"")));
        }
        let body = match r.record_type {
            ZoneRecordType::Txt => quote_txt(&r.content)?,
            ZoneRecordType::Mx => format!("{} {}", r.priority.unwrap_or(10), r.content),
            ZoneRecordType::Srv => format!("{} {}", r.priority.unwrap_or(0), r.content),
            _ => r.content.clone(),
        };
        lines.push(format!(
            "{}\t{}\tIN\t{}\t{}",
            r.name,
            r.ttl,
            r.record_type.as_str(),
            body
        ));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

// =================================================================================================
// TLS certificate files, ACME orders, selection (packages/render/src/services/tls.ts)
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertPair {
    pub fullchain: String,
    pub key: String,
}

pub fn cert_files(id: &str, fullchain: &str, key: &str) -> Result<Vec<RenderedFile>> {
    assert_id(id, "certificate id")?;
    if !fullchain.contains("-----BEGIN CERTIFICATE-----") {
        return Err(invalid(
            "certificate fullchain",
            preview_str(fullchain).as_str(),
            "missing PEM certificate header",
        ));
    }
    if !key.contains("-----BEGIN ") || !key.contains(" PRIVATE KEY-----") {
        return Err(invalid(
            "certificate private key",
            "[redacted]",
            "missing PEM private key header",
        ));
    }
    let paths = cert_paths(id)?;
    let fc = if fullchain.ends_with('\n') {
        fullchain.to_string()
    } else {
        format!("{fullchain}\n")
    };
    let ky = if key.ends_with('\n') {
        key.to_string()
    } else {
        format!("{key}\n")
    };
    Ok(vec![
        RenderedFile {
            path: paths.0,
            content: fc,
            mode: 0o644,
        },
        RenderedFile {
            path: paths.1,
            content: ky,
            mode: 0o600,
        },
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertInstallPlan {
    pub files: Vec<RenderedFile>,
    pub actions: Vec<HostAction>,
}

pub fn cert_install(
    id: &str,
    fullchain: &str,
    key: &str,
    web_service: Option<&str>,
) -> Result<CertInstallPlan> {
    let files = cert_files(id, fullchain, key)?;
    let paths = cert_paths(id)?;
    let dir = std::path::Path::new(&paths.0)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "/etc/xpanel/tls".to_string());
    let mut actions = vec![HostAction::EnsureDir {
        path: dir,
        mode: 0o755,
        owner: "root".to_string(),
        group: "root".to_string(),
    }];
    if let Some(svc) = web_service {
        actions.push(HostAction::Systemd {
            verb: crate::types::SystemdVerb::Reload,
            unit: svc.to_string(),
        });
    }
    Ok(CertInstallPlan { files, actions })
}

pub fn certs_for_auto_renew(
    certs: &[Certificate],
    now_ms: Option<i64>,
    renew_before_days: u32,
) -> Vec<Certificate> {
    let now = now_ms.unwrap_or_else(now_epoch_millis);
    let threshold = now + (renew_before_days as i64) * 86_400_000;
    certs
        .iter()
        .filter(|c| {
            c.auto_renew
                && c.source == CertificateSource::Acme
                && parse_iso_millis(&c.not_after)
                    .map(|exp| exp <= threshold)
                    .unwrap_or(false)
        })
        .cloned()
        .collect()
}

pub fn select_certificate(certs: &[Certificate], host: &str) -> Option<Certificate> {
    let h = host.trim().to_ascii_lowercase();
    let mut matching: Vec<&Certificate> = certs.iter().filter(|c| cert_covers(c, &h)).collect();
    // Exact match first, then wildcard, then latest expiry.
    matching.sort_by(|a, b| {
        let a_exact = a.names.iter().any(|n| n.eq_ignore_ascii_case(&h));
        let b_exact = b.names.iter().any(|n| n.eq_ignore_ascii_case(&h));
        b_exact.cmp(&a_exact).then_with(|| {
            let ta = parse_iso_millis(&a.not_after).unwrap_or(0);
            let tb = parse_iso_millis(&b.not_after).unwrap_or(0);
            tb.cmp(&ta)
        })
    });
    matching.into_iter().next().cloned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcmeAccountInput {
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcmeOrderPlan {
    pub names: Vec<String>,
    pub challenge: AcmeChallengeType,
    pub directory_url: String,
    pub email: String,
    pub key_type: String,
}

pub fn plan_acme_order(
    names: &[String],
    challenge: AcmeChallengeType,
    account: &AcmeAccountInput,
) -> Result<AcmeOrderPlan> {
    if names.is_empty() {
        return Err(validation_err("ACME order requires at least one name"));
    }
    let mut clean = Vec::with_capacity(names.len());
    let mut has_wildcard = false;
    for raw in names {
        let n = raw.trim().to_ascii_lowercase();
        if let Some(rest) = n.strip_prefix("*.") {
            has_wildcard = true;
            if !is_domain_name(rest) {
                return Err(invalid("ACME wildcard name", raw, "invalid domain name"));
            }
            clean.push(format!("*.{rest}"));
        } else {
            let d = normalize_dns_name(&n, "ACME domain")?;
            clean.push(d);
        }
    }
    if has_wildcard && challenge != AcmeChallengeType::Dns01 {
        return Err(validation_err(
            "wildcard certificates require dns-01 ACME challenge",
        ));
    }
    let dir = account
        .directory_url
        .as_deref()
        .unwrap_or("https://acme-v02.api.letsencrypt.org/directory");
    if !is_valid_url(dir) {
        return Err(invalid("ACME directory URL", dir, "must be http(s) URL"));
    }
    assert_no_control("ACME account email", &account.email, 254)?;
    if !account.email.contains('@') {
        return Err(invalid("ACME email", &account.email, "must contain '@'"));
    }
    Ok(AcmeOrderPlan {
        names: clean,
        challenge,
        directory_url: dir.to_string(),
        email: account.email.trim().to_string(),
        key_type: "ecdsa-p256".to_string(),
    })
}

pub fn http01_file(
    token: &str,
    key_authorization: &str,
    acme_dir: Option<&str>,
) -> Result<RenderedFile> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(invalid(
            "ACME token",
            token,
            "must be base64url token characters [A-Za-z0-9_-]",
        ));
    }
    assert_no_control("ACME keyAuthorization", key_authorization, 512)?;
    let base = assert_abs_path("acme_dir", acme_dir.unwrap_or(XP_ACME_DIR))?;
    Ok(RenderedFile {
        path: format!("{base}/.well-known/acme-challenge/{token}"),
        content: key_authorization.to_string(),
        mode: 0o644,
    })
}

pub fn dns01_value(key_authorization: &str) -> Result<String> {
    assert_no_control("ACME keyAuthorization", key_authorization, 512)?;
    let digest = sha256(key_authorization.as_bytes());
    Ok(base64url_encode_nopad(&digest))
}

// =================================================================================================
// Zone templates, batch DKIM/SPF/DMARC, orphan DNS zones (packages/render/src/extended/index.ts)
// =================================================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZoneTemplateKind {
    StandardWebMail,
    GoogleWorkspace,
    Microsoft365,
    ParkRedirect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneTemplateOptions {
    pub zone: String,
    pub template: ZoneTemplateKind,
    pub ipv4: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    pub nameservers: Vec<String>,
    pub hostmaster: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_mx_prefix: Option<String>,
}

pub fn render_zone_from_template(opts: &ZoneTemplateOptions) -> Result<Vec<ZoneRecord>> {
    let zone = normalize_zone(&opts.zone)?;
    let ipv4 = canonical_ipv4(&opts.ipv4, "ipv4")?;
    let mut base = default_zone_records(&DefaultZoneOptions {
        zone: zone.clone(),
        ipv4: ipv4.clone(),
        ipv6: opts.ipv6.clone(),
        nameservers: opts.nameservers.clone(),
        hostmaster: opts.hostmaster.clone(),
        serial: None,
        mx_host: None,
        with_mail: matches!(opts.template, ZoneTemplateKind::StandardWebMail),
        spf_extra: None,
    })?;

    match opts.template {
        ZoneTemplateKind::StandardWebMail | ZoneTemplateKind::ParkRedirect => {}
        ZoneTemplateKind::GoogleWorkspace => {
            let mut inputs: Vec<RecordInput> = base
                .into_iter()
                .map(|r| RecordInput {
                    zone: r.zone,
                    name: r.name,
                    record_type: r.record_type.as_str().to_string(),
                    ttl: r.ttl,
                    content: r.content,
                    priority: r.priority,
                })
                .collect();
            for (prio, host) in [
                (1u16, "aspmx.l.google.com."),
                (5, "alt1.aspmx.l.google.com."),
                (5, "alt2.aspmx.l.google.com."),
                (10, "alt3.aspmx.l.google.com."),
                (10, "alt4.aspmx.l.google.com."),
            ] {
                inputs.push(RecordInput {
                    zone: zone.clone(),
                    name: "@".to_string(),
                    record_type: "MX".to_string(),
                    ttl: DEFAULT_TTL,
                    content: host.to_string(),
                    priority: Some(prio),
                });
            }
            inputs.push(RecordInput {
                zone: zone.clone(),
                name: "@".to_string(),
                record_type: "TXT".to_string(),
                ttl: DEFAULT_TTL,
                content: "v=spf1 include:_spf.google.com ~all".to_string(),
                priority: None,
            });
            if let Some(tok) = &opts.verification_token {
                assert_no_control("verification_token", tok, 255)?;
                inputs.push(RecordInput {
                    zone: zone.clone(),
                    name: "@".to_string(),
                    record_type: "TXT".to_string(),
                    ttl: DEFAULT_TTL,
                    content: format!("google-site-verification={tok}"),
                    priority: None,
                });
            }
            base = validate_zone(&inputs)?;
        }
        ZoneTemplateKind::Microsoft365 => {
            let mut inputs: Vec<RecordInput> = base
                .into_iter()
                .map(|r| RecordInput {
                    zone: r.zone,
                    name: r.name,
                    record_type: r.record_type.as_str().to_string(),
                    ttl: r.ttl,
                    content: r.content,
                    priority: r.priority,
                })
                .collect();
            let prefix = opts
                .tenant_mx_prefix
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(zone.as_str());
            let clean_prefix = prefix.replace('.', "-");
            if !is_dns_label(&clean_prefix) {
                return Err(invalid("tenantMxPrefix", prefix, "invalid DNS label"));
            }
            inputs.push(RecordInput {
                zone: zone.clone(),
                name: "@".to_string(),
                record_type: "MX".to_string(),
                ttl: DEFAULT_TTL,
                content: format!("{clean_prefix}.mail.protection.outlook.com."),
                priority: Some(0),
            });
            inputs.push(RecordInput {
                zone: zone.clone(),
                name: "autodiscover".to_string(),
                record_type: "CNAME".to_string(),
                ttl: DEFAULT_TTL,
                content: "autodiscover.outlook.com.".to_string(),
                priority: None,
            });
            inputs.push(RecordInput {
                zone: zone.clone(),
                name: "@".to_string(),
                record_type: "TXT".to_string(),
                ttl: DEFAULT_TTL,
                content: "v=spf1 include:spf.protection.outlook.com -all".to_string(),
                priority: None,
            });
            if let Some(tok) = &opts.verification_token {
                assert_no_control("verification_token", tok, 255)?;
                inputs.push(RecordInput {
                    zone: zone.clone(),
                    name: "@".to_string(),
                    record_type: "TXT".to_string(),
                    ttl: DEFAULT_TTL,
                    content: format!("MS={tok}"),
                    priority: None,
                });
            }
            base = validate_zone(&inputs)?;
        }
    }

    Ok(base)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDkimSpfDmarcZoneInput {
    pub zone: String,
    pub dkim_selector: String,
    pub dkim_public_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spf_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dmarc_policy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDkimSpfDmarcResult {
    pub zone: String,
    pub rrsets: Vec<PdnsRrset>,
    pub request: PdnsRequest,
}

pub fn provision_batch_dkim_spf_dmarc(
    zones: &[BatchDkimSpfDmarcZoneInput],
    server_id: &str,
) -> Result<Vec<BatchDkimSpfDmarcResult>> {
    let mut out = Vec::with_capacity(zones.len());
    for entry in zones {
        let z = normalize_zone(&entry.zone)?;
        if !is_dns_label(&entry.dkim_selector) {
            return Err(invalid(
                "DKIM selector",
                &entry.dkim_selector,
                "invalid DNS label",
            ));
        }
        assert_no_control("DKIM public key", &entry.dkim_public_key_b64, 2048)?;
        let spf = entry.spf_policy.as_deref().unwrap_or("v=spf1 mx a ~all");
        let dmarc = entry.dmarc_policy.as_deref().unwrap_or("v=DMARC1; p=none");

        let recs = vec![
            validate_record(&RecordInput {
                zone: z.clone(),
                name: format!("{}._domainkey", entry.dkim_selector),
                record_type: "TXT".to_string(),
                ttl: DEFAULT_TTL,
                content: format!("v=DKIM1; k=rsa; p={}", entry.dkim_public_key_b64.trim()),
                priority: None,
            })?,
            validate_record(&RecordInput {
                zone: z.clone(),
                name: "@".to_string(),
                record_type: "TXT".to_string(),
                ttl: DEFAULT_TTL,
                content: spf.to_string(),
                priority: None,
            })?,
            validate_record(&RecordInput {
                zone: z.clone(),
                name: "_dmarc".to_string(),
                record_type: "TXT".to_string(),
                ttl: DEFAULT_TTL,
                content: dmarc.to_string(),
                priority: None,
            })?,
        ];
        let rrsets = pdns_rrsets(&z, &recs)?;
        let request = pdns_patch_zone(&z, rrsets.clone(), server_id)?;
        out.push(BatchDkimSpfDmarcResult {
            zone: z,
            rrsets,
            request,
        });
    }
    Ok(out)
}

pub fn find_orphan_dns_zones(
    server_zones: &[String],
    panel_domains: &[String],
) -> Result<Vec<String>> {
    let mut known = BTreeSet::new();
    for d in panel_domains {
        known.insert(normalize_zone(d)?);
    }
    let mut orphans = Vec::new();
    for z in server_zones {
        let norm = normalize_zone(z)?;
        if !known.contains(&norm) {
            orphans.push(norm);
        }
    }
    orphans.sort();
    orphans.dedup();
    Ok(orphans)
}

pub fn hex_fingerprint_is_valid(s: &str) -> bool {
    is_ascii_hex_str(s)
}

pub fn stamp_serial_utc(epoch_secs: i64) -> String {
    format_compact_utc_stamp(epoch_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, kind: &str, content: &str) -> Result<ZoneRecord> {
        validate_record(&RecordInput {
            zone: "example.com".into(),
            name: name.into(),
            record_type: kind.into(),
            ttl: 3600,
            content: content.into(),
            priority: None,
        })
    }

    #[test]
    fn a_wildcard_owner_is_one_leading_label_over_a_name_of_the_zone() {
        assert_eq!(record("*", "A", "192.0.2.1").unwrap().name, "*");
        assert_eq!(
            record("*.example.com.", "A", "192.0.2.1").unwrap().name,
            "*"
        );
        assert_eq!(record("*.shop", "A", "192.0.2.1").unwrap().name, "*.shop");
        assert!(record("*.*.shop", "A", "192.0.2.1").is_err());
        assert!(record("a*b", "A", "192.0.2.1").is_err());
    }

    #[test]
    fn the_added_types_are_checked_and_written_in_one_form() {
        assert_eq!(
            record("1.2", "PTR", "host.example.net").unwrap().content,
            "host.example.net."
        );
        assert_eq!(
            record("child", "DS", "60485 13 2 d4b7 d520")
                .unwrap()
                .content,
            "60485 13 2 D4B7D520"
        );
        assert!(record("@", "DS", "60485 13 2 D4B7").is_err());
        assert!(record("child", "DS", "60485 13 2 D4B").is_err());
        assert_eq!(
            record("_443._tcp.www", "TLSA", "3 1 1 ab12")
                .unwrap()
                .content,
            "3 1 1 AB12"
        );
        assert!(record("_443._tcp", "TLSA", "4 1 1 ab12").is_err());
        assert_eq!(
            record("@", "SSHFP", "4 2 aa bb").unwrap().content,
            "4 2 AABB"
        );
        assert_eq!(
            record(
                "@",
                "NAPTR",
                r#"100 10 "u" "E2U+sip" "!^.*$!sip:info@example.com!" ."#
            )
            .unwrap()
            .content,
            r#"100 10 "u" "E2U+sip" "!^.*$!sip:info@example.com!" ."#
        );
        assert!(record("@", "NAPTR", r#"100 10 "u;" "E2U+sip" "" ."#).is_err());
        assert!(record("@", "NAPTR", r#"100 10 "u" "E2U+sip" ."#).is_err());
    }

    #[test]
    fn the_zone_file_writes_the_added_types_after_the_others() {
        let recs = [
            record(
                "@",
                "NAPTR",
                r#"1 1 "s" "SIP+D2U" "" _sip._udp.example.com."#,
            )
            .unwrap(),
            record("*", "A", "192.0.2.1").unwrap(),
        ];
        let text = render_bind_zone("example.com", &recs).unwrap();
        let a = text.find("*\t3600\tIN\tA\t192.0.2.1").unwrap();
        let naptr = text
            .find("@\t3600\tIN\tNAPTR\t1 1 \"s\" \"SIP+D2U\" \"\" _sip._udp.example.com.")
            .unwrap();
        assert!(a < naptr);
    }
}
