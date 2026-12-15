//! Pure deterministic display formatters shared across backend views and responses.
//!
//! All numeric outputs enforce Western ASCII digits (`0-9`) regardless of locale.

use regex::Regex;
use std::sync::OnceLock;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, UtcOffset};

const EASTERN_ARABIC_ZERO: u32 = 0x0660;
const EXTENDED_ARABIC_ZERO: u32 = 0x06f0;

/// Converts Eastern Arabic (`U+0660..=U+0669`) and Extended Arabic-Indic (`U+06F0..=U+06F9`)
/// numerals to ASCII (`0-9`), plus Arabic decimal/thousands separators.
pub fn normalize_ascii_digits(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let code = ch as u32;
        if (EASTERN_ARABIC_ZERO..=EASTERN_ARABIC_ZERO + 9).contains(&code) {
            out.push(char::from(b'0' + (code - EASTERN_ARABIC_ZERO) as u8));
        } else if (EXTENDED_ARABIC_ZERO..=EXTENDED_ARABIC_ZERO + 9).contains(&code) {
            out.push(char::from(b'0' + (code - EXTENDED_ARABIC_ZERO) as u8));
        } else if code == 0x066b {
            out.push('.');
        } else if code == 0x066c {
            out.push(',');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Formats a number deterministically using Western ASCII digits (`0-9`).
pub fn format_ascii_number(value: f64, decimals: Option<usize>, use_grouping: bool) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let normalized = if value == 0.0 { 0.0 } else { value };
    let fixed = match decimals {
        Some(d) => format!("{normalized:.d$}"),
        None => format!("{normalized}"),
    };
    let (int_part_raw, frac_part) = match fixed.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (fixed.as_str(), None),
    };
    let (sign, digits) = if let Some(rest) = int_part_raw.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", int_part_raw)
    };
    let grouped = if use_grouping {
        group_thousands(digits)
    } else {
        digits.to_string()
    };
    match frac_part {
        Some(frac) if !frac.is_empty() => format!("{sign}{grouped}.{frac}"),
        _ => format!("{sign}{grouped}"),
    }
}

fn group_thousands(digits: &str) -> String {
    let bytes = digits.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return digits.to_string();
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Formats a percentage using Western ASCII digits (`0-9`).
pub fn format_ascii_percent(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return "0%".to_string();
    }
    let factor = 10f64.powi(i32::try_from(decimals).unwrap_or(1));
    let rounded = (value * factor).round() / factor;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}%")
    } else {
        format!("{rounded:.decimals$}%")
    }
}

fn iso_instant_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$")
            .expect("valid instant regex")
    })
}

fn date_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("valid date regex"))
}

/// Formats an ISO 8601 instant as `YYYY-MM-DD`, or `YYYY-MM-DD HH:mm UTC` when `include_time` is true.
/// When `readable_only` is true, rejects non-ISO-8601 instants and returns `"—"`.
pub fn format_ascii_date(iso: &str, include_time: bool, readable_only: bool) -> String {
    let normalized = if readable_only {
        normalize_ascii_digits(iso)
    } else {
        iso.to_string()
    };

    if readable_only && !iso_instant_re().is_match(&normalized) {
        return "—".to_string();
    }

    if let Ok(dt) = OffsetDateTime::parse(&normalized, &Rfc3339) {
        let utc = dt.to_offset(UtcOffset::UTC);
        if utc.year() < 0 || utc.year() > 9999 {
            return if readable_only {
                "—".to_string()
            } else {
                normalize_ascii_digits(iso)
            };
        }
        return if include_time {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                utc.year(),
                utc.month() as u8,
                utc.day(),
                utc.hour(),
                utc.minute()
            )
        } else {
            format!(
                "{:04}-{:02}-{:02}",
                utc.year(),
                utc.month() as u8,
                utc.day()
            )
        };
    }

    if !readable_only && date_only_re().is_match(&normalized) {
        let fmt = time::macros::format_description!("[year]-[month]-[day]");
        if let Ok(d) = Date::parse(&normalized, fmt) {
            return if include_time {
                format!(
                    "{:04}-{:02}-{:02} 00:00 UTC",
                    d.year(),
                    d.month() as u8,
                    d.day()
                )
            } else {
                format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day())
            };
        }
    }

    if readable_only {
        "—".to_string()
    } else {
        normalize_ascii_digits(iso)
    }
}

/// Readable presentation only (`YYYY-MM-DD HH:mm UTC` or `—`).
pub fn format_display_date_time(value: Option<&str>) -> String {
    match value {
        None => "—".to_string(),
        Some(v) => format_ascii_date(v, true, true),
    }
}

/// UTC clock `HH:mm UTC`.
pub fn format_utc_clock(iso: &str) -> String {
    let full = format_ascii_date(iso, true, false);
    if full.len() >= 11 && full.as_bytes().get(10) == Some(&b' ') && full.ends_with(" UTC") {
        let tail = &full[11..];
        if tail.len() == 9 && tail.as_bytes().get(2) == Some(&b':') {
            return tail.to_string();
        }
    }
    full
}

/// UTC calendar day `YYYY-MM-DD UTC`.
pub fn format_utc_day(iso: &str) -> String {
    let day = format_ascii_date(iso, false, false);
    if date_only_re().is_match(&day) {
        format!("{day} UTC")
    } else {
        day
    }
}

/// Binary IEC byte formatting (`B`, `KiB`, `MiB`, `GiB`, `TiB`) with ASCII digits and NBSP.
pub fn format_ascii_bytes(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes.is_finite() && bytes > 0.0 && bytes < 1.0 {
        return "<1\u{00a0}B".to_string();
    }
    let mut value = if bytes.is_finite() && bytes > 0.0 {
        bytes
    } else {
        0.0
    };
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let mut decimals = if unit == 0 || value >= 100.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    let factor = 10f64.powi(i32::try_from(decimals).unwrap_or(0));
    if (value * factor).round() / factor >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
        decimals = 2;
    }
    format!("{value:.decimals$}\u{00a0}{}", UNITS[unit])
}

pub fn format_ascii_rate(bytes_per_second: f64) -> String {
    format!("{}/s", format_ascii_bytes(bytes_per_second))
}

pub fn isolate_ltr(text: &str) -> String {
    format!("\u{2066}{text}\u{2069}")
}

pub fn format_isolated_bytes(bytes: f64, per_second: bool) -> String {
    if per_second {
        format!("\u{2066}{}/s\u{2069}", format_ascii_bytes(bytes))
    } else {
        format!("\u{2066}{}\u{2069}", format_ascii_bytes(bytes))
    }
}

pub fn format_bytes(bytes: f64) -> String {
    format_ascii_bytes(bytes)
}

pub fn format_duration(total_seconds: f64) -> String {
    if !total_seconds.is_finite() || total_seconds < 0.0 {
        return "—".to_string();
    }
    let secs = total_seconds.floor() as u64;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else if mins > 0 {
        if rem > 0 {
            format!("{mins}m {rem}s")
        } else {
            format!("{mins}m")
        }
    } else {
        format!("{rem}s")
    }
}

pub fn format_quota_mib(mib: f64) -> String {
    if !mib.is_finite() || mib < 0.0 {
        return "—".to_string();
    }
    format_ascii_bytes(mib * 1024.0 * 1024.0)
}

/// Inserts spaces into an unspaced camel-case label. Names with spaces or hyphens stay as stored.
pub fn format_display_name(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c == '-') {
        return trimmed.to_string();
    }
    static RE1: OnceLock<Regex> = OnceLock::new();
    static RE2: OnceLock<Regex> = OnceLock::new();
    let re1 = RE1.get_or_init(|| Regex::new(r"([a-z\d])([A-Z])").expect("valid re1"));
    let re2 = RE2.get_or_init(|| Regex::new(r"([A-Z]+)([A-Z][a-z])").expect("valid re2"));
    let step1 = re1.replace_all(trimmed, "$1 $2");
    re2.replace_all(&step1, "$1 $2").into_owned()
}

/// Accepts a configured contact email address. Anything else is omitted.
pub fn public_contact_email(value: Option<&str>) -> Option<String> {
    let raw = value?;
    let trimmed = raw.trim();
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$").expect("valid contact re")
    });
    if trimmed.is_empty() || trimmed.len() > 254 || !re.is_match(trimmed) {
        None
    } else {
        Some(trimmed.to_string())
    }
}
