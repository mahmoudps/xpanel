//! The week of one hosting account in a few lines, mailed to its customer on Monday morning when
//! root switched the notice on: first what somebody has to do something about, then the numbers.
//! Everything in it is read from records other work left behind; nothing is measured for it but
//! the disk space.

use std::collections::BTreeMap;

use time::format_description::well_known::Rfc3339;
use time::{Date, Duration, OffsetDateTime};
use xpanel_core::AccountStatus;
use xpanel_core::i18n::{Locale, translator};
use xpanel_core::msgid;

use crate::backups::{archive_made_at, list_account_backups};
use crate::ports::{AccountRecord, StateSnapshot};
use crate::routes::AgentAppState;

/// Monday, in UTC, from this hour on.
const HOUR: u8 = 8;
const CERTIFICATE_DAYS: i64 = 14;
const DOMAIN_DAYS: i64 = 30;
/// Names in one line before it says how many more there are.
const NAMED: usize = 5;

/// The Monday whose report is the latest one that is due at `now`.
pub(crate) fn monday(now: OffsetDateTime) -> Date {
    let now = now - Duration::hours(i64::from(HOUR));
    let since_monday = now.weekday().number_days_from_monday();
    now.date() - Duration::days(i64::from(since_monday))
}

#[derive(Debug, Default)]
struct Week {
    /// Attacks refused at the websites of the account.
    refused: u64,
    /// Harmful files taken out, those that wait for a decision, and programs with a newer
    /// version; `None` when nobody looked yet.
    code: Option<crate::site_cleaner::Week>,
    backup: Option<OffsetDateTime>,
    /// Bytes used, and the limit.
    disk: Option<(u64, Option<u64>)>,
    /// Names and the day they end, the nearest first.
    certificates: Vec<(Date, String)>,
    domains: Vec<(Date, String)>,
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    if mb < 1024.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{:.1} GB", mb / 1024.0)
    }
}

/// `a.com (2027-01-20), b.com (2027-01-22) +3`.
fn named(ends: &[(Date, String)]) -> String {
    let some = ends.iter().take(NAMED);
    let mut text = some
        .map(|(day, name)| format!("{name} ({day})"))
        .collect::<Vec<_>>()
        .join(", ");
    if ends.len() > NAMED {
        text.push_str(&format!(" +{}", ends.len() - NAMED));
    }
    text
}

/// What somebody has to do something about, and the numbers of the week.
fn lines(week: &Week) -> (Vec<String>, Vec<String>) {
    let (mut needs, mut numbers) = (Vec::new(), Vec::new());
    let code = week.code.as_ref();
    if let Some(waiting) = code.map(|c| c.waiting).filter(|n| *n > 0) {
        needs.push(format!("Harmful files in your websites: {waiting}"));
    }
    if !week.domains.is_empty() {
        let names = named(&week.domains);
        needs.push(format!("Domain registrations that end soon: {names}"));
    }
    if !week.certificates.is_empty() {
        let names = named(&week.certificates);
        needs.push(format!("Certificates that end soon: {names}"));
    }
    if let Some(updates) = code.map(|c| c.updates).filter(|n| *n > 0) {
        needs.push(format!(
            "WordPress and plugins with a newer version: {updates}"
        ));
    }
    let refused = week.refused;
    numbers.push(format!("Attacks stopped at your websites: {refused}"));
    if let Some(cleaned) = code.map(|c| c.cleaned) {
        numbers.push(format!("Harmful files taken out: {cleaned}"));
    }
    if let Some(at) = week.backup {
        let time = at.time();
        let at = format!("{} {:02}:{:02}", at.date(), time.hour(), time.minute());
        numbers.push(format!("Last good backup: {at} UTC"));
    }
    match week.disk.map(|(used, limit)| (size(used), limit.map(size))) {
        Some((used, Some(limit))) => {
            numbers.push(format!("Disk space used: {used} of {limit}"));
        }
        Some((used, None)) => numbers.push(format!("Disk space used: {used}")),
        None => {}
    }
    (needs, numbers)
}

fn text(week: &Week, locale: Locale) -> String {
    let t = translator(locale);
    let (needs, numbers) = lines(week);
    let said = |line: String| format!("- {}", t.translation(&line).unwrap_or(line));
    let mut out = Vec::new();
    if needs.is_empty() {
        out.push(t.t(msgid("Nothing needs you this week.")));
    } else {
        out.push(t.t(msgid("What needs you:")));
        out.extend(needs.into_iter().map(said));
    }
    out.push(String::new());
    out.push(t.t(msgid("The week in numbers:")));
    out.extend(numbers.into_iter().map(said));
    out.join("\n")
}

/// The report of every active account that has a contact address: account, its main domain, the
/// address and the lines.
pub(crate) async fn all(
    st: &AgentAppState,
    snapshot: &StateSnapshot,
    locale: Locale,
    now: OffsetDateTime,
) -> Vec<(String, String, String, String)> {
    let since = now - Duration::days(7);
    let refused = crate::protection::stopped(now, 7 * 24).await;
    let ends = crate::reputation::ends();
    let near = |end: OffsetDateTime, days: i64| end > now && end < now + Duration::days(days);
    let mut usage = BTreeMap::new();
    let mut out = Vec::new();
    let active = |a: &&AccountRecord| {
        a.account.status == AccountStatus::Active && !a.account.contact_email.is_empty()
    };
    for acc in snapshot.accounts.iter().filter(active) {
        let a = &acc.account;
        let own: Vec<_> = snapshot
            .domains
            .iter()
            .filter(|d| d.account_id == a.id)
            .collect();
        let mut domains: Vec<(Date, String)> = own
            .iter()
            .filter_map(|d| Some((*ends.get(&d.name)?, &d.name)))
            .filter(|(end, _)| near(*end, DOMAIN_DAYS))
            .map(|(end, name)| (end.date(), name.clone()))
            .collect();
        domains.sort();
        let mut certificates: Vec<(Date, String)> = snapshot
            .certificates
            .iter()
            .filter(|c| c.account_id.as_deref() == Some(&a.id))
            .filter_map(|c| {
                let end = OffsetDateTime::parse(&c.not_after, &Rfc3339).ok()?;
                near(end, CERTIFICATE_DAYS).then(|| Some((end.date(), c.names.first()?.clone())))?
            })
            .collect();
        certificates.sort();
        let archives = list_account_backups(&st.backup_root, acc).unwrap_or_default();
        let good = archives.iter().filter(|a| a.problem.is_none());
        let limit = snapshot.plans.iter().find(|p| p.id == a.plan_id);
        let limit = limit.and_then(|p| match acc.effective_resources(p).disk_mb {
            xpanel_core::Limit::Bounded(mb) => Some(mb << 20),
            xpanel_core::Limit::Unlimited => None,
        });
        let parent = a.home.rsplit_once('/').map_or("/", |(p, _)| p).to_owned();
        if !usage.contains_key(&parent) {
            let read = crate::host_info::read_quota_usage(&st.executor, &a.home).await;
            usage.insert(parent.clone(), read);
        }
        let used = usage[&parent].users.iter();
        let used = used
            .clone()
            .find(|u| u.username == a.username)
            .filter(|_| usage[&parent].state == "read");
        let week = Week {
            refused: own.iter().filter_map(|d| refused.get(&d.name)).sum(),
            code: crate::site_cleaner::week(&a.id, since.date()),
            backup: good.filter_map(|a| archive_made_at(&a.file)).max(),
            disk: used.map(|u| (u.used_bytes, limit)),
            certificates,
            domains,
        };
        let main = own
            .iter()
            .find(|d| d.kind == xpanel_core::DomainKind::Primary);
        out.push((
            a.username.clone(),
            main.map(|d| d.name.clone()).unwrap_or_default(),
            a.contact_email.clone(),
            text(&week, locale),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    #[test]
    fn a_report_is_due_on_monday_at_eight() {
        // 2026-12-28 is a Monday.
        assert_eq!(
            monday(datetime!(2026-12-28 07:59 UTC)),
            date!(2026 - 12 - 21)
        );
        assert_eq!(
            monday(datetime!(2026-12-28 08:00 UTC)),
            date!(2026 - 12 - 28)
        );
        assert_eq!(
            monday(datetime!(2027-01-03 23:00 UTC)),
            date!(2026 - 12 - 28)
        );
    }

    #[test]
    fn what_needs_the_customer_comes_first_in_their_language() {
        let day = date!(2027 - 01 - 20);
        let week = Week {
            refused: 128,
            code: Some(crate::site_cleaner::Week {
                cleaned: 2,
                waiting: 0,
                updates: 3,
            }),
            backup: Some(datetime!(2027-01-04 02:14 UTC)),
            disk: Some((3 << 30, Some(10 << 30))),
            certificates: Vec::new(),
            domains: (0..7).map(|i| (day, format!("d{i}.com"))).collect(),
        };
        let english = text(&week, Locale::En);
        assert_eq!(
            english,
            "What needs you:\n\
             - Domain registrations that end soon: d0.com (2027-01-20), d1.com (2027-01-20), d2.com (2027-01-20), d3.com (2027-01-20), d4.com (2027-01-20) +2\n\
             - WordPress and plugins with a newer version: 3\n\
             \n\
             The week in numbers:\n\
             - Attacks stopped at your websites: 128\n\
             - Harmful files taken out: 2\n\
             - Last good backup: 2027-01-04 02:14 UTC\n\
             - Disk space used: 3.0 GB of 10.0 GB"
        );
        let arabic = text(&week, Locale::Ar);
        assert!(!arabic.contains("Attacks") && !arabic.contains("Disk"));
        assert!(arabic.contains("3.0 GB") && arabic.contains("d0.com (2027-01-20)"));
        let quiet = text(&Week::default(), Locale::En);
        assert!(quiet.starts_with("Nothing needs you this week.\n\n"));
        assert_eq!(size(700 << 20), "700 MB");
    }
}
