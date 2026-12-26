//! The cron schedules an account writes: what they mean, and the systemd calendar that runs them.
//! A schedule is checked here when it is saved, previewed and rendered, so the three agree.

use serde::{Deserialize, Serialize};

use crate::{ErrorCode, Result, XpanelError};

fn invalid(what: &str, value: &str, why: &str) -> XpanelError {
    let shown: String = value.chars().take(256).collect();
    let mut err = XpanelError::new(ErrorCode::Validation, format!("invalid {what}: {why}"));
    err.detail.insert("what".to_owned(), what.into());
    err.detail.insert("value".to_owned(), shown.into());
    err
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronSchedule {
    pub minute: String,
    pub hour: String,
    pub dom: String,
    pub month: String,
    pub dow: String,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// A month or weekday field with its names as the numbers they stand for.
fn numbered(field: &str, names: &[&str], first: usize) -> String {
    let mut field = field.to_ascii_lowercase();
    for (i, name) in names.iter().enumerate() {
        field = field.replace(name, &(first + i).to_string());
    }
    field
}

pub fn parse_cron_schedule(expr: &str) -> Result<CronSchedule> {
    let trimmed = expr.trim();
    match trimmed {
        "@hourly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "*".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "*".into(),
            });
        }
        "@daily" | "@midnight" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "*".into(),
            });
        }
        "@weekly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "0".into(),
            });
        }
        "@monthly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "*".into(),
                dow: "*".into(),
            });
        }
        "@yearly" | "@annually" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "1".into(),
                dow: "*".into(),
            });
        }
        _ => {}
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(invalid(
            "cron schedule",
            expr,
            "expected 5-field cron expression or @macro",
        ));
    }
    Ok(CronSchedule {
        minute: parts[0].to_string(),
        hour: parts[1].to_string(),
        dom: parts[2].to_string(),
        month: numbered(parts[3], &MONTHS, 1),
        dow: numbered(parts[4], &WEEKDAYS, 0),
    })
}

fn cron_field_to_calendar(field: &str, min: u32, max: u32) -> Result<String> {
    let mut items = Vec::new();
    for item in field.split(',') {
        items.push(match cron_item(field, item, min, max)? {
            // systemd takes no `*` beside other values.
            (lo, hi, 1) if (lo, hi) == (min, max) => return Ok("*".to_owned()),
            // Nor a step that leads past the end.
            (lo, hi, step) if lo.saturating_add(step) > hi => lo.to_string(),
            (lo, hi, 1) => format!("{lo}..{hi}"),
            (lo, hi, step) if hi == max => format!("{lo}/{step}"),
            (lo, hi, step) => format!("{lo}..{hi}/{step}"),
        });
    }
    Ok(items.join(","))
}

fn cron_dow_to_calendar(field: &str) -> Result<Option<String>> {
    const DAYS: [&str; 8] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let on = expand_cron_field(field, 0, 7)?;
    if (0..7).all(|day| on[day] || (day == 0 && on[7])) {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for item in field.split(',') {
        match cron_item(field, item, 0, 7)? {
            // A week starts on Monday for systemd and has no steps.
            (lo, hi, 1) if lo >= 1 && hi > lo => {
                parts.push(format!("{}..{}", DAYS[lo as usize], DAYS[hi as usize]));
            }
            (lo, hi, step) => parts.extend(
                (lo..=hi)
                    .step_by(step as usize)
                    .map(|day| DAYS[day as usize].to_owned()),
            ),
        }
    }
    Ok(Some(parts.join(",")))
}

/// The systemd calendar that starts at the times of a cron schedule. Every field is checked, so
/// a schedule this accepts makes a timer systemd accepts.
pub fn cron_to_on_calendar(expr: &str) -> Result<String> {
    let s = parse_cron_schedule(expr)?;
    let month = cron_field_to_calendar(&s.month, 1, 12)?;
    let dom = cron_field_to_calendar(&s.dom, 1, 31)?;
    let hour = cron_field_to_calendar(&s.hour, 0, 23)?;
    let minute = cron_field_to_calendar(&s.minute, 0, 59)?;
    let prefix = match cron_dow_to_calendar(&s.dow)? {
        Some(dow) => format!("{dow} "),
        None => String::new(),
    };
    Ok(format!("{prefix}*-{month}-{dom} {hour}:{minute}:00"))
}

/// One item of a cron field, `*`, `a` or `a-b` with an optional `/step`, as its first value, its
/// last value and its step.
fn cron_item(field: &str, item: &str, min: u32, max: u32) -> Result<(u32, u32, u32)> {
    let (range, step) = match item.split_once('/') {
        Some((r, s)) => (r, Some(s)),
        None => (item, None),
    };
    let num = |v: &str| {
        v.parse::<u32>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| invalid("cron field", field, "value out of range"))
    };
    let step = match step {
        Some(s) => s
            .parse::<u32>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| invalid("cron field", field, "step must be 1 or more"))?,
        None => 1,
    };
    let (lo, hi) = match range.split_once('-') {
        _ if range == "*" => (min, max),
        Some((a, b)) => (num(a)?, num(b)?),
        None if step > 1 => (num(range)?, max),
        None => (num(range)?, num(range)?),
    };
    if lo > hi {
        return Err(invalid("cron field", field, "range runs backwards"));
    }
    Ok((lo, hi, step))
}

/// One cron field as the values it allows.
fn expand_cron_field(field: &str, min: u32, max: u32) -> Result<Vec<bool>> {
    let mut on = vec![false; max as usize + 1];
    for item in field.split(',') {
        let (lo, hi, step) = cron_item(field, item, min, max)?;
        for v in (lo..=hi).step_by(step as usize) {
            on[v as usize] = true;
        }
    }
    Ok(on)
}

/// Local calendar fields of one instant: year, month 1-12, day 1-31, weekday 0-6 from Sunday,
/// hour and minute.
pub type CalendarFields = (i32, u32, u32, u32, u32, u32);

/// The next `count` starts (Unix seconds) of a cron schedule after `from`, as its timer runs them:
/// `local` gives the timer's calendar fields of an instant, and every field must match, as in the
/// single `OnCalendar=` expression `cron_to_on_calendar` renders.
pub fn cron_next_runs(
    expr: &str,
    from: i64,
    count: usize,
    local: impl Fn(i64) -> CalendarFields,
) -> Result<Vec<i64>> {
    let s = parse_cron_schedule(expr)?;
    let minutes = expand_cron_field(&s.minute, 0, 59)?;
    let hours = expand_cron_field(&s.hour, 0, 23)?;
    let days = expand_cron_field(&s.dom, 1, 31)?;
    let months = expand_cron_field(&s.month, 1, 12)?;
    let mut weekdays = expand_cron_field(&s.dow, 0, 7)?;
    weekdays[0] |= weekdays[7];
    let mut out = Vec::new();
    let mut t = (from.div_euclid(60) + 1) * 60;
    let limit = t + 4 * 366 * 86_400;
    while t <= limit && out.len() < count {
        let (_, month, day, weekday, hour, minute) = local(t);
        let (hour, minute) = (i64::from(hour), i64::from(minute));
        if !months[month as usize] || !days[day as usize] || !weekdays[weekday as usize] {
            t += ((24 - hour) * 60 - minute) * 60;
        } else if !hours[hour as usize] {
            t += (60 - minute) * 60;
        } else {
            if minutes[minute as usize] {
                out.push(t);
            }
            t += 60;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(at: i64) -> CalendarFields {
        let at = time::OffsetDateTime::from_unix_timestamp(at).unwrap();
        (
            at.year(),
            u32::from(u8::from(at.month())),
            u32::from(at.day()),
            u32::from(at.weekday().number_days_from_sunday()),
            u32::from(at.hour()),
            u32::from(at.minute()),
        )
    }

    fn at(y: i32, mo: u8, d: u8, h: u8, mi: u8) -> i64 {
        time::Date::from_calendar_date(y, time::Month::try_from(mo).unwrap(), d)
            .and_then(|date| date.with_hms(h, mi, 0))
            .unwrap()
            .assume_utc()
            .unix_timestamp()
    }

    #[test]
    fn cron_next_runs_follow_the_timer_calendar() {
        // 2026-12-16 is a Wednesday.
        let from = at(2026, 12, 16, 10, 7);
        let runs = cron_next_runs("*/15 * * * *", from, 3, utc).unwrap();
        assert_eq!(
            runs,
            [
                at(2026, 12, 16, 10, 15),
                at(2026, 12, 16, 10, 30),
                at(2026, 12, 16, 10, 45)
            ]
        );
        let runs = cron_next_runs("30 2 * * 1-5", from, 3, utc).unwrap();
        assert_eq!(
            runs,
            [
                at(2026, 12, 17, 2, 30),
                at(2026, 12, 18, 2, 30),
                at(2026, 12, 21, 2, 30)
            ]
        );
        let runs = cron_next_runs("@monthly", from, 2, utc).unwrap();
        assert_eq!(runs, [at(2027, 1, 1, 0, 0), at(2027, 2, 1, 0, 0)]);
        // Sunday is 0 or 7; a run exactly at `from` is not "next".
        let sunday = cron_next_runs("0 0 * * 7", at(2026, 12, 20, 0, 0), 1, utc).unwrap();
        assert_eq!(sunday, [at(2026, 12, 27, 0, 0)]);
        // Both day fields set: the rendered calendar needs both, as the timer does.
        assert_eq!(
            cron_to_on_calendar("0 0 13 * 5").unwrap(),
            "Fri *-*-13 0:0:00"
        );
        let runs = cron_next_runs("0 0 13 * 5", from, 1, utc).unwrap();
        assert_eq!(runs, [at(2027, 8, 13, 0, 0)]);
        assert!(
            cron_next_runs("0 0 30 2 *", from, 1, utc)
                .unwrap()
                .is_empty()
        );
        for bad in [
            "61 * * * *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "* * *",
        ] {
            assert!(cron_next_runs(bad, from, 1, utc).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_schedule_makes_a_calendar_systemd_accepts_or_is_refused() {
        for (cron, calendar) in [
            ("*/15 * * * *", "*-*-* *:0/15:00"),
            ("0 9-17 * * 1-5", "Mon..Fri *-*-* 9..17:0:00"),
            ("5,10-20/5 0 */2 */3 *", "*-1/3-1/2 0:5,10..20/5:00"),
            ("0 0 * * 0-5", "Sun,Mon,Tue,Wed,Thu,Fri *-*-* 0:0:00"),
            ("0 0 * * */2", "Sun,Tue,Thu,Sat *-*-* 0:0:00"),
            ("0 0 * * 0-6", "*-*-* 0:0:00"),
            ("*,5 */90 31/5 * *", "*-*-31 0:*:00"),
            ("0 0 1 JAN,jul Mon-FRI", "Mon..Fri *-1,7-1 0:0:00"),
        ] {
            assert_eq!(cron_to_on_calendar(cron).unwrap(), calendar, "{cron}");
        }
        for bad in [
            "99 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "1,,2 * * * *",
            "* * * * someday",
            "@reboot",
        ] {
            assert!(cron_to_on_calendar(bad).is_err(), "{bad}");
        }
    }
}
