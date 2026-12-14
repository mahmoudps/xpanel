//! Pure-Rust UTC civil date and timestamp utilities (proleptic Gregorian).

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_epoch_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
pub fn days_from_civil(y: i32, m: u8, d: u8) -> Option<i64> {
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Howard Hinnant's days-to-civil algorithm (returns `(year, month, day)` in UTC).
pub fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m as u8, d as u8)
}

pub fn utc_ymd_from_epoch_secs(secs: i64) -> (i32, u8, u8) {
    let days = secs.div_euclid(86_400);
    civil_from_days(days)
}

pub fn utc_ymdhms_to_epoch_secs(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    min: u8,
    sec: u8,
) -> Option<i64> {
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64)
}

/// Parses `YYYY-MM-DD` strictly as a real calendar date.
pub fn parse_ymd(s: &str) -> Option<(i32, u8, u8)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u8 = s[5..7].parse().ok()?;
    let d: u8 = s[8..10].parse().ok()?;
    days_from_civil(y, m, d)?;
    Some((y, m, d))
}

/// Parses ISO-8601 / RFC 3339 timestamp into epoch milliseconds.
pub fn parse_iso_millis(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() == 10 {
        let (y, m, d) = parse_ymd(s)?;
        return Some(days_from_civil(y, m, d)? * 86_400_000);
    }
    let (date_part, rest) = s.split_once('T')?;
    let (y, m, d) = parse_ymd(date_part)?;
    let (hms_frac, offset_secs) = if let Some(stripped) = rest.strip_suffix('Z') {
        (stripped, 0i64)
    } else if let Some(idx) = rest.rfind(['+', '-']) {
        let (time_p, off_p) = rest.split_at(idx);
        let sign = if off_p.starts_with('-') { -1i64 } else { 1i64 };
        let off = &off_p[1..];
        let (oh_s, om_s) = if let Some((h, m)) = off.split_once(':') {
            (h, m)
        } else if off.len() == 4 {
            (&off[..2], &off[2..])
        } else {
            return None;
        };
        if oh_s.len() != 2 || om_s.len() != 2 {
            return None;
        }
        let oh: i64 = oh_s.parse().ok()?;
        let om: i64 = om_s.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        (time_p, sign * (oh * 3600 + om * 60))
    } else {
        return None;
    };

    let (hms, millis) = if let Some((t, f)) = hms_frac.split_once('.') {
        if f.is_empty() || f.len() > 9 || !f.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let mut padded = f.to_string();
        while padded.len() < 3 {
            padded.push('0');
        }
        let ms: i64 = padded[..3].parse().ok()?;
        (t, ms)
    } else {
        (hms_frac, 0i64)
    };

    let tb = hms.as_bytes();
    if tb.len() != 8 || tb[2] != b':' || tb[5] != b':' {
        return None;
    }
    let hh: u8 = hms[0..2].parse().ok()?;
    let mm: u8 = hms[3..5].parse().ok()?;
    let ss: u8 = hms[6..8].parse().ok()?;
    let secs = utc_ymdhms_to_epoch_secs(y, m, d, hh, mm, ss)? - offset_secs;
    Some(secs * 1000 + millis)
}

/// Validates strict `YYYY-MM-DDTHH:MM:SS(.sss)?Z` ISO UTC instant, returning epoch millis.
pub fn parse_strict_utc_instant_millis(s: &str) -> Option<i64> {
    if !s.ends_with('Z') || s.len() < 20 || s.len() > 24 {
        return None;
    }
    if let Some((_, frac)) = s[..s.len() - 1].split_once('.') {
        if frac.is_empty() || frac.len() > 3 || !frac.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    parse_iso_millis(s)
}

pub fn format_compact_utc_stamp(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
}
