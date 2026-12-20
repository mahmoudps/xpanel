//! The backup schedule's five-field UTC cron expression: `*`, numbers, ranges `a-b`, steps
//! `*/n` or `a-b/n`, and comma lists. Day of month and day of week match like cron(8): when
//! both are restricted, either one matching is enough.

use time::OffsetDateTime;

/// A parsed expression: one allowed-value bitmap per field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupCron {
    fields: [u64; 5],
    dom_any: bool,
    dow_any: bool,
}

const BOUNDS: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];

fn field(text: &str, (min, max): (u32, u32)) -> Option<u64> {
    let mut bits = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (
                r,
                s.parse::<u32>()
                    .ok()
                    .filter(|s| (1..=max - min + 1).contains(s))?,
            ),
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().ok()?, b.parse().ok()?)
        } else {
            let v: u32 = range.parse().ok()?;
            (v, if part.contains('/') { max } else { v })
        };
        if lo < min
            || hi > max
            || lo > hi
            || range
                .bytes()
                .any(|b| !(b.is_ascii_digit() || b == b'-' || b == b'*'))
        {
            return None;
        }
        for v in (lo..=hi).step_by(step as usize) {
            bits |= 1 << v;
        }
    }
    Some(bits)
}

impl BackupCron {
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split_whitespace().collect();
        if parts.len() != 5 || text.len() > 100 {
            return None;
        }
        let mut fields = [0u64; 5];
        for (i, p) in parts.iter().enumerate() {
            fields[i] = field(p, BOUNDS[i])?;
        }
        Some(Self {
            fields,
            dom_any: parts[2] == "*",
            dow_any: parts[4] == "*",
        })
    }

    /// Whether the minute matches; `weekday` counts from Sunday = 0.
    pub fn matches(&self, minute: u32, hour: u32, day: u32, month: u32, weekday: u32) -> bool {
        let has = |i: usize, v: u32| self.fields[i] & (1 << v) != 0;
        let dom = has(2, day);
        let dow = has(4, weekday);
        let day_ok = match (self.dom_any, self.dow_any) {
            (false, false) => dom || dow,
            _ => dom && dow,
        };
        has(0, minute) && has(1, hour) && has(3, month) && day_ok
    }

    /// Whether a matching minute lies after `from`, up to the minute of `now`.
    pub fn fired_between(&self, from: OffsetDateTime, now: OffsetDateTime) -> bool {
        let mut t = now
            .replace_second(0)
            .unwrap_or(now)
            .replace_nanosecond(0)
            .unwrap_or(now);
        while t > from {
            if self.matches(
                u32::from(t.minute()),
                u32::from(t.hour()),
                u32::from(t.day()),
                t.month() as u32,
                u32::from(t.weekday().number_days_from_sunday()),
            ) {
                return true;
            }
            t -= time::Duration::minutes(1);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::BackupCron;

    #[test]
    fn parses_and_matches_cron_fields() {
        let c = BackupCron::parse("0 2 * * *").unwrap();
        assert!(c.matches(0, 2, 16, 12, 3));
        assert!(!c.matches(1, 2, 16, 12, 3));
        let c = BackupCron::parse("*/15 1-3 1,15 * 0").unwrap();
        assert!(c.matches(45, 3, 15, 6, 2));
        assert!(c.matches(30, 1, 9, 6, 0));
        assert!(!c.matches(30, 1, 9, 6, 2));
        for bad in [
            "",
            "0 2 * *",
            "60 * * * *",
            "* * 0 * *",
            "a * * * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "0 2 * * * *",
        ] {
            assert!(BackupCron::parse(bad).is_none(), "{bad}");
        }
    }
}
