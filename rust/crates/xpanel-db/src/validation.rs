use crate::errors::{fail_precondition, fail_validation};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};
use xpanel_core::{ErrorCode, Result, XpanelError};

pub const MIN_ARGON2_MEMORY_KIB: u64 = 65_536;
pub const REDACTED: &str = "[REDACTED]";
pub const MAX_AUDIT_STRING: usize = 2048;
pub const MAX_AUDIT_DETAIL_BYTES: usize = 32 * 1024;

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
});
static PRINCIPAL_USERNAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_-]{0,31}$").unwrap());
static SHA256_HEX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static ARGON2ID_PHC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\$argon2id\$v=19\$m=([1-9][0-9]{0,9}),t=([1-9][0-9]{0,9}),p=([1-9][0-9]{0,2})\$[A-Za-z0-9+/]{11,128}\$[A-Za-z0-9+/]{16,}$").unwrap()
});
static PATH_SEGMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_@+-][A-Za-z0-9._@+-]*$").unwrap());
static SEMVER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$").unwrap()
});

static REDACT_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)pass|pwd|secret|token|key|auth|cookie|credential|otp|jwt|salt|signature|private")
        .unwrap()
});
static URL_USERINFO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b([a-z][a-z0-9+.-]{0,31}://)[^\s/?#]*@").unwrap());
static PEM_PRIVATE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]{0,40}PRIVATE KEY-----|$)",
    )
    .unwrap()
});
static AUTH_SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer|Basic|Token)\s+[A-Za-z0-9._~+/=-]{16,}").unwrap()
});
static ASSIGNMENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)([A-Za-z0-9_.-]{0,40}(?:pass|pwd|secret|token|apikey|api_key|api-key|access_key|private_key)[A-Za-z0-9_.-]{0,40}["']?\s{0,8}[=:]\s{0,8})("[^"]{0,1024}"|'[^']{0,1024}'|[^\s"'&;,)}\]]{1,1024})"#,
    )
    .unwrap()
});

pub fn format_iso_ms(dt: OffsetDateTime) -> String {
    let utc = dt.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.millisecond()
    )
}

pub fn now_iso() -> String {
    format_iso_ms(OffsetDateTime::now_utc())
}

pub fn parse_iso_ms(s: &str, what: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339)
        .map_err(|_| fail_validation(format!("invalid {what}: must be an ISO-8601 date-time")))
}

pub fn assert_iso_date(s: &str, what: &str) -> Result<String> {
    let dt = parse_iso_ms(s, what)?;
    Ok(format_iso_ms(dt))
}

pub fn is_uuid(s: &str) -> bool {
    UUID_RE.is_match(s)
}

pub fn assert_id(s: &str, what: &str) -> Result<String> {
    if is_uuid(s) {
        Ok(s.to_ascii_lowercase())
    } else {
        Err(fail_validation(format!("invalid {what}")))
    }
}

pub fn assert_id_or_null(s: Option<&str>, what: &str) -> Result<Option<String>> {
    match s {
        None => Ok(None),
        Some(v) => assert_id(v, what).map(Some),
    }
}

pub fn assert_principal_username(s: &str) -> Result<String> {
    if PRINCIPAL_USERNAME_RE.is_match(s) {
        Ok(s.to_string())
    } else {
        Err(fail_validation(
            "invalid username: lowercase letters, digits, \"_\" or \"-\", starting with a letter, at most 32",
        ))
    }
}

pub fn assert_sha256_hex(s: &str, what: &str) -> Result<String> {
    if SHA256_HEX_RE.is_match(s) {
        Ok(s.to_string())
    } else {
        Err(fail_validation(format!(
            "invalid {what}: must be 64 lowercase hex characters"
        )))
    }
}

pub fn assert_argon2_hash(s: &str) -> Result<String> {
    if s.len() > 512 {
        return Err(fail_validation(
            "invalid password hash: must be an argon2id PHC string",
        ));
    }
    let Some(caps) = ARGON2ID_PHC_RE.captures(s) else {
        return Err(fail_validation(
            "invalid password hash: must be an argon2id PHC string",
        ));
    };
    let m_cost: u64 = caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    if m_cost < MIN_ARGON2_MEMORY_KIB {
        return Err(fail_validation(format!(
            "invalid password hash: argon2id memory cost m must be at least {MIN_ARGON2_MEMORY_KIB} KiB (64 MiB)"
        )));
    }
    Ok(s.to_string())
}

pub fn has_unsafe_text_chars(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        code <= 0x1F
            || (0x7F..=0x9F).contains(&code)
            || (0x2028..=0x202E).contains(&code)
            || (0x2066..=0x2069).contains(&code)
            || code == 0xFEFF
    })
}

pub fn assert_line(s: &str, max: usize, what: &str, allow_empty: bool) -> Result<String> {
    if !allow_empty && s.is_empty() {
        return Err(fail_validation(format!("invalid {what}: must not be empty")));
    }
    if s.chars().count() > max {
        return Err(fail_validation(format!(
            "invalid {what}: at most {max} characters"
        )));
    }
    if has_unsafe_text_chars(s) {
        return Err(fail_validation(format!(
            "invalid {what}: control and bidi characters are not allowed"
        )));
    }
    Ok(s.to_string())
}

pub fn assert_abs_path(s: &str, what: &str) -> Result<String> {
    if s.len() > 1024 || !s.starts_with('/') || s == "/" {
        return Err(fail_validation(format!(
            "invalid {what}: must be an absolute path below /"
        )));
    }
    if !s[1..].split('/').all(|seg| PATH_SEGMENT_RE.is_match(seg)) {
        return Err(fail_validation(format!(
            "invalid {what}: only A-Z a-z 0-9 . _ @ + - in segments; no empty, hidden or \"..\" segments"
        )));
    }
    Ok(s.to_string())
}

pub fn assert_semver(s: &str, what: &str) -> Result<String> {
    if s.len() <= 64 && SEMVER_RE.is_match(s) {
        Ok(s.to_string())
    } else {
        Err(fail_validation(format!(
            "invalid {what}: must be a semver string"
        )))
    }
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// Validates and canonicalizes an IPv4 or IPv6 address (mapping `::ffff:a.b.c.d` to IPv4).
pub fn assert_ip(s: &str, what: &str) -> Result<String> {
    if s.is_empty() || s.len() > 45 {
        return Err(fail_validation(format!("invalid {what}: not an IP address")));
    }
    let ip: IpAddr = s
        .parse()
        .map_err(|_| fail_validation(format!("invalid {what}: not an IP address")))?;
    Ok(canonical_ip(ip).to_string())
}

/// Validates a CIDR with zero host bits and returns canonical text (`10.0.0.0/8` or plain address for `/32`/`/128`).
pub fn assert_cidr(s: &str, what: &str) -> Result<String> {
    let Some((addr_part, prefix_part)) = s.split_once('/') else {
        return assert_ip(s, what);
    };
    if addr_part.is_empty() || addr_part.len() > 45 {
        return Err(fail_validation(format!(
            "invalid {what}: must be an IP address or a CIDR with zero host bits"
        )));
    }
    let raw_ip: IpAddr = addr_part.parse().map_err(|_| {
        fail_validation(format!(
            "invalid {what}: must be an IP address or a CIDR with zero host bits"
        ))
    })?;
    let ip = canonical_ip(raw_ip);
    if matches!(ip, IpAddr::V4(_)) && addr_part.contains(':') {
        return Err(fail_validation(format!(
            "invalid {what}: mapped IPv4 with IPv6 prefix is ambiguous"
        )));
    }
    let prefix: u8 = prefix_part.parse().map_err(|_| {
        fail_validation(format!(
            "invalid {what}: must be an IP address or a CIDR with zero host bits"
        ))
    })?;
    match ip {
        IpAddr::V4(v4) => {
            if prefix > 32 {
                return Err(fail_validation(format!("invalid {what}: prefix > 32")));
            }
            let val = u32::from(v4);
            let host_mask = if prefix == 32 {
                0
            } else {
                u32::MAX >> prefix
            };
            if (val & host_mask) != 0 {
                return Err(fail_validation(format!(
                    "invalid {what}: CIDR has non-zero host bits"
                )));
            }
            if prefix == 32 {
                Ok(Ipv4Addr::from(val).to_string())
            } else {
                Ok(format!("{}/{}", Ipv4Addr::from(val), prefix))
            }
        }
        IpAddr::V6(v6) => {
            if prefix > 128 {
                return Err(fail_validation(format!("invalid {what}: prefix > 128")));
            }
            let val = u128::from(v6);
            let host_mask = if prefix == 128 {
                0
            } else {
                u128::MAX >> prefix
            };
            if (val & host_mask) != 0 {
                return Err(fail_validation(format!(
                    "invalid {what}: CIDR has non-zero host bits"
                )));
            }
            if prefix == 128 {
                Ok(Ipv6Addr::from(val).to_string())
            } else {
                Ok(format!("{}/{}", Ipv6Addr::from(val), prefix))
            }
        }
    }
}

pub fn normalize_cidr_or_host(s: &str, what: &str) -> Result<String> {
    if s.contains('/') {
        assert_cidr(s, what)
    } else {
        let ip = assert_ip(s, what)?;
        if ip.contains(':') {
            Ok(format!("{ip}/128"))
        } else {
            Ok(format!("{ip}/32"))
        }
    }
}

pub fn assert_int_range(v: i64, min: i64, max: i64, what: &str) -> Result<i64> {
    if v < min || v > max {
        Err(fail_validation(format!(
            "invalid {what}: integer in {min}..{max}"
        )))
    } else {
        Ok(v)
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn clean_string(s: &str, max: usize) -> String {
    let bounded: String = s.chars().take(max + 1).collect();
    let mut escaped = String::with_capacity(bounded.len());
    for c in bounded.chars() {
        let code = c as u32;
        if code <= 0x1F
            || (0x7F..=0x9F).contains(&code)
            || (0x2028..=0x202E).contains(&code)
            || (0x2066..=0x2069).contains(&code)
            || code == 0xFEFF
        {
            escaped.push_str(&format!("\\u{code:04x}"));
        } else {
            escaped.push(c);
        }
    }
    if escaped.chars().count() > max {
        let head: String = escaped.chars().take(max).collect();
        format!("{head}...[truncated]")
    } else {
        escaped
    }
}

pub fn redact_inline_secrets(s: &str) -> String {
    let step1 = PEM_PRIVATE_KEY_RE.replace_all(s, REDACTED);
    let step2 = URL_USERINFO_RE.replace_all(&step1, format!("$1{REDACTED}@"));
    let step3 = AUTH_SCHEME_RE.replace_all(&step2, format!("$1 {REDACTED}"));
    ASSIGNMENT_RE
        .replace_all(&step3, format!("$1{REDACTED}"))
        .into_owned()
}

fn clean_value(s: &str, max: usize) -> String {
    let head: String = s.chars().take(max * 4).collect();
    clean_string(&redact_inline_secrets(&head), max)
}

#[derive(Clone, Copy)]
struct Budget {
    string: usize,
    items: usize,
    depth: usize,
}

const BUDGETS: &[Budget] = &[
    Budget {
        string: MAX_AUDIT_STRING,
        items: 200,
        depth: 8,
    },
    Budget {
        string: 256,
        items: 32,
        depth: 4,
    },
    Budget {
        string: 64,
        items: 8,
        depth: 2,
    },
];

fn spend(bytes: &mut usize, s: String) -> std::result::Result<String, ()> {
    *bytes += s.len() + 6;
    if *bytes > MAX_AUDIT_DETAIL_BYTES {
        Err(())
    } else {
        Ok(s)
    }
}

fn redact_value(
    val: &serde_json::Value,
    depth: usize,
    budget: Budget,
    bytes: &mut usize,
) -> std::result::Result<serde_json::Value, ()> {
    match val {
        serde_json::Value::Null | serde_json::Value::Bool(_) => Ok(val.clone()),
        serde_json::Value::Number(n) => Ok(serde_json::Value::Number(n.clone())),
        serde_json::Value::String(s) => {
            let cleaned = spend(bytes, clean_value(s, budget.string))?;
            Ok(serde_json::Value::String(cleaned))
        }
        serde_json::Value::Array(arr) => {
            if depth >= budget.depth {
                return Ok(serde_json::Value::String("[Truncated]".to_string()));
            }
            let mut out = Vec::with_capacity(arr.len().min(budget.items) + 1);
            for item in arr.iter().take(budget.items) {
                out.push(redact_value(item, depth + 1, budget, bytes)?);
            }
            if arr.len() > budget.items {
                out.push(serde_json::Value::String(format!(
                    "[{} more]",
                    arr.len() - budget.items
                )));
            }
            Ok(serde_json::Value::Array(out))
        }
        serde_json::Value::Object(map) => {
            if depth >= budget.depth {
                return Ok(serde_json::Value::String("[Truncated]".to_string()));
            }
            let entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            let redacted = redact_entries(&entries, depth + 1, budget, bytes)?;
            Ok(serde_json::Value::Object(
                redacted.into_iter().collect(),
            ))
        }
    }
}

fn redact_entries(
    entries: &[(&String, &serde_json::Value)],
    depth: usize,
    budget: Budget,
    bytes: &mut usize,
) -> std::result::Result<BTreeMap<String, serde_json::Value>, ()> {
    let mut out = BTreeMap::new();
    for &(key, v) in entries.iter().take(budget.items) {
        let k = spend(bytes, clean_string(key, 128.min(budget.string)))?;
        let principal_identity =
            key == "rootPrincipalId" && v.as_str().is_some_and(is_uuid);
        if REDACT_KEY_RE.is_match(key)
            && !v.is_null()
            && !v.is_boolean()
            && !principal_identity
        {
            out.insert(k, serde_json::Value::String(REDACTED.to_string()));
            continue;
        }
        let rv = redact_value(v, depth, budget, bytes)?;
        out.insert(k, rv);
    }
    if entries.len() > budget.items {
        out.insert(
            "[more]".to_string(),
            serde_json::json!(entries.len() - budget.items),
        );
    }
    Ok(out)
}

pub fn redact_secrets(
    detail: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    let entries: Vec<(&String, &serde_json::Value)> = detail.iter().collect();
    for &budget in BUDGETS {
        let mut bytes = 0usize;
        if let Ok(out) = redact_entries(&entries, 0, budget, &mut bytes)
            && let Ok(serialized) = serde_json::to_string(&out)
            && serialized.len() <= MAX_AUDIT_DETAIL_BYTES
        {
            return out;
        }
    }
    let mut fallback = BTreeMap::new();
    fallback.insert(
        "[truncated]".to_string(),
        serde_json::Value::String(format!("detail exceeded {MAX_AUDIT_DETAIL_BYTES} bytes")),
    );
    fallback.insert("keys".to_string(), serde_json::json!(detail.len()));
    fallback
}

pub fn canonicalize_json(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(canonicalize_json).collect())
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        _ => val.clone(),
    }
}

pub fn validate_non_empty_path(path: &str, label: &str) -> Result<()> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(fail_validation(format!(
            "{label} must be a non-empty file path"
        )));
    }
    Ok(())
}

pub fn require_strict_precondition(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(fail_precondition(msg))
    }
}

pub fn xerr(code: ErrorCode, msg: impl Into<String>) -> XpanelError {
    XpanelError::new(code, msg)
}
