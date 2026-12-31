//! Turns source readings into alert changes: one alert per fingerprint, repeats join it, a
//! condition resolves after two clear evaluations, an event closes when its window passes, and an
//! alert that returns within the reopen window reopens with its notice limited to one an hour.

use std::collections::BTreeSet;

use time::{Duration, OffsetDateTime};
use xpanel_state::monitoring_alerts::{AlertRule, RuleKind, Severity, rule_spec};

use super::model::{
    Alert, AlertAccount, AlertState, AlertsFile, NoticeKind, RESOLVED_KEPT, RESOLVED_KEPT_DAYS,
};
use crate::server_health::iso_millis;

pub const CLEAR_EVALUATIONS: u8 = 2;
pub const REOPEN_WINDOW_MINUTES: i64 = 30;
pub const REOPEN_NOTICE_MINUTES: i64 = 60;

/// What a source found.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub rule: &'static str,
    pub severity: Severity,
    pub account: Option<AlertAccount>,
    pub subject: String,
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    pub matches: Vec<String>,
    pub evidence: String,
}

impl Finding {
    pub fn new(rule: &'static str, severity: Severity, subject: impl Into<String>) -> Self {
        Self {
            rule,
            severity,
            account: None,
            subject: subject.into(),
            value: None,
            threshold: None,
            matches: vec![],
            evidence: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// A condition holds.
    Firing(Finding),
    /// Every open alert of the rule for the account (`None`: the server) that did not fire in this
    /// pass was proven clear. A condition that could not be read sends neither.
    Clear {
        rule: &'static str,
        account: Option<String>,
    },
    /// An event happened.
    Event(Finding),
}

/// A notice to route, about one alert as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub kind: NoticeKind,
    pub alert: Alert,
    /// Only this owner's channels (an escalation); `None` routes to every recipient.
    pub only: Option<String>,
}

/// The saved rules: which run and the severity each overrides.
pub struct RuleBook<'a> {
    pub rules: &'a [AlertRule],
    pub ssh_login: bool,
}

impl RuleBook<'_> {
    pub fn enabled(&self, id: &str) -> bool {
        match rule_spec(id) {
            Some(spec) if spec.ssh_switch => self.ssh_login,
            Some(_) => self.rules.iter().any(|r| r.id == id && r.enabled),
            None => false,
        }
    }

    pub fn severity(&self, id: &str, found: Severity) -> Severity {
        self.rules
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.severity)
            .unwrap_or(found)
    }

    pub fn threshold(&self, id: &str) -> Option<f64> {
        self.rules
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.threshold)
    }
}

pub fn fingerprint(rule: &str, account: Option<&AlertAccount>, subject: &str) -> String {
    let scope = account.map_or_else(|| "server".to_owned(), |a| format!("account:{}", a.id));
    format!("{rule}|{scope}|{subject}")
}

fn at_of(s: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
}

/// Whether `at` lies `minutes` back. A time well ahead of now was written while the clock ran ahead,
/// so it counts as old too; the ten minutes are for a clock that was put right by a little.
fn older_than(at: Option<&str>, now: OffsetDateTime, minutes: i64) -> bool {
    at.and_then(at_of)
        .is_none_or(|t| t + Duration::minutes(minutes) <= now || t > now + Duration::minutes(10))
}

fn refresh(alert: &mut Alert, f: &Finding, now: &str) {
    alert.value = f.value;
    alert.threshold = f.threshold;
    alert.matches = f.matches.clone();
    alert.evidence = f.evidence.clone();
    alert.last_seen_at = now.to_owned();
    alert.clear_count = 0;
}

fn close(alert: &mut Alert, by: &str, now: &str) {
    alert.state = AlertState::Resolved;
    alert.resolved_at = Some(now.to_owned());
    alert.resolved_by = Some(by.to_owned());
}

/// Whether a notice that `alert` fires again is due: one an hour, however often it comes and goes.
/// One that is not due is sent later if the alert still fires then.
fn tell_again(alert: &mut Alert, now: OffsetDateTime) -> bool {
    let due = older_than(
        alert.reopen_noticed_at.as_deref(),
        now,
        REOPEN_NOTICE_MINUTES,
    );
    if due {
        alert.reopen_noticed_at = Some(iso_millis(now));
    }
    alert.untold = !due;
    due
}

/// Applies one pass of readings. `accounts` lists the saved account ids when they could be read;
/// alerts about an account no longer saved then close without a notice.
pub fn merge(
    file: &mut AlertsFile,
    readings: Vec<Reading>,
    book: &RuleBook<'_>,
    accounts: Option<&BTreeSet<String>>,
    now: OffsetDateTime,
) -> Vec<Change> {
    let at = iso_millis(now);
    let mut changes = Vec::new();
    let fired: BTreeSet<String> = readings
        .iter()
        .filter_map(|r| match r {
            Reading::Firing(f) => Some(fingerprint(f.rule, f.account.as_ref(), &f.subject)),
            _ => None,
        })
        .collect();
    for reading in readings {
        match reading {
            Reading::Firing(f) | Reading::Event(f) => {
                if !book.enabled(f.rule) {
                    continue;
                }
                let Some(spec) = rule_spec(f.rule) else {
                    continue;
                };
                let severity = book.severity(f.rule, f.severity);
                let fp = fingerprint(f.rule, f.account.as_ref(), &f.subject);
                if let Some(a) = file
                    .alerts
                    .iter_mut()
                    .find(|a| a.fingerprint == fp && a.is_open())
                {
                    refresh(a, &f, &at);
                    a.count = a.count.saturating_add(1);
                    if a.untold && tell_again(a, now) {
                        changes.push(Change {
                            kind: NoticeKind::Reopened,
                            alert: a.clone(),
                            only: None,
                        });
                    }
                    if severity > a.severity {
                        a.severity = severity;
                        changes.push(Change {
                            kind: NoticeKind::Worsened,
                            alert: a.clone(),
                            only: None,
                        });
                    }
                    continue;
                }
                let recent = file.alerts.iter_mut().find(|a| {
                    a.fingerprint == fp
                        && !older_than(a.resolved_at.as_deref(), now, REOPEN_WINDOW_MINUTES)
                });
                if let Some(a) = recent {
                    refresh(a, &f, &at);
                    a.state = AlertState::Firing;
                    a.severity = severity;
                    a.count = a.count.saturating_add(1);
                    a.reopened += 1;
                    a.acknowledged_at = None;
                    a.acknowledged_by = None;
                    a.resolved_at = None;
                    a.resolved_by = None;
                    a.escalated.clear();
                    if tell_again(a, now) {
                        changes.push(Change {
                            kind: NoticeKind::Reopened,
                            alert: a.clone(),
                            only: None,
                        });
                    }
                    continue;
                }
                let alert = Alert {
                    id: crate::alerts::notice_id(&[&fp, &at]),
                    fingerprint: fp,
                    rule: f.rule.to_owned(),
                    category: spec.category,
                    severity,
                    state: AlertState::Firing,
                    account: f.account.clone(),
                    subject: f.subject.clone(),
                    value: f.value,
                    threshold: f.threshold,
                    matches: f.matches.clone(),
                    evidence: f.evidence.clone(),
                    count: 1,
                    opened_at: at.clone(),
                    last_seen_at: at.clone(),
                    clear_count: 0,
                    acknowledged_at: None,
                    acknowledged_by: None,
                    resolved_at: None,
                    resolved_by: None,
                    reopened: 0,
                    reopen_noticed_at: None,
                    untold: false,
                    escalated: vec![],
                };
                changes.push(Change {
                    kind: NoticeKind::Fired,
                    alert: alert.clone(),
                    only: None,
                });
                file.alerts.insert(0, alert);
            }
            Reading::Clear { rule, account } => {
                for a in file.alerts.iter_mut().filter(|a| {
                    a.is_open()
                        && a.rule == rule
                        && a.account.as_ref().map(|x| &x.id) == account.as_ref()
                        && !fired.contains(&a.fingerprint)
                }) {
                    a.clear_count = a.clear_count.saturating_add(1);
                    if a.clear_count >= CLEAR_EVALUATIONS {
                        close(a, "auto", &at);
                        // Who was not told that it fires again has nothing to be told now.
                        if !a.untold {
                            changes.push(Change {
                                kind: NoticeKind::Resolved,
                                alert: a.clone(),
                                only: None,
                            });
                        }
                    }
                }
            }
        }
    }
    for a in file.alerts.iter_mut().filter(|a| a.is_open()) {
        let spec = rule_spec(&a.rule);
        let gone = a
            .account
            .as_ref()
            .zip(accounts)
            .is_some_and(|(acc, ids)| !ids.contains(&acc.id));
        if gone {
            close(a, "account-removed", &at);
        } else if !book.enabled(&a.rule) {
            close(a, "rules", &at);
        } else if let Some(spec) = spec.filter(|s| s.kind == RuleKind::Event)
            && older_than(Some(&a.last_seen_at), now, i64::from(spec.window_minutes))
        {
            close(a, "window", &at);
        }
    }
    prune(file, now);
    changes
}

/// Keeps every open alert and the newest resolved ones inside the kept window.
pub fn prune(file: &mut AlertsFile, now: OffsetDateTime) {
    let cutoff = now - Duration::days(RESOLVED_KEPT_DAYS);
    let mut resolved = 0;
    file.alerts.retain(|a| {
        if a.is_open() {
            return true;
        }
        resolved += 1;
        resolved <= RESOLVED_KEPT
            && a.resolved_at
                .as_deref()
                .and_then(at_of)
                .is_some_and(|t| t >= cutoff)
    });
}

/// Alerts at or past the owner's escalation delay that are critical, firing and not yet escalated
/// to that owner; each is marked so it escalates once.
pub fn escalations(
    file: &mut AlertsFile,
    owner: &str,
    after_minutes: u32,
    reaches: impl Fn(&Alert) -> bool,
    now: OffsetDateTime,
) -> Vec<Change> {
    let mut out = Vec::new();
    for a in file.alerts.iter_mut().filter(|a| {
        a.state == AlertState::Firing
            && a.severity == Severity::Critical
            && !a.escalated.iter().any(|o| o == owner)
            && older_than(Some(&a.opened_at), now, i64::from(after_minutes))
    }) {
        if !reaches(a) {
            continue;
        }
        a.escalated.push(owner.to_owned());
        out.push(Change {
            kind: NoticeKind::Escalated,
            alert: a.clone(),
            only: Some(owner.to_owned()),
        });
    }
    out
}

/// A person acknowledges or resolves an open alert; `false` when it is not open.
pub fn act(alert: &mut Alert, acknowledge: bool, by: &str, now: OffsetDateTime) -> bool {
    let at = iso_millis(now);
    match (acknowledge, alert.state) {
        (true, AlertState::Firing) => {
            alert.state = AlertState::Acknowledged;
            alert.acknowledged_at = Some(at);
            alert.acknowledged_by = Some(by.to_owned());
            true
        }
        (false, AlertState::Firing | AlertState::Acknowledged) => {
            close(alert, by, &at);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;
    use xpanel_state::monitoring_alerts::default_rules;

    fn finding(rule: &'static str, severity: Severity) -> Finding {
        Finding {
            matches: vec!["/home".into()],
            ..Finding::new(rule, severity, "")
        }
    }

    fn book(rules: &[AlertRule]) -> RuleBook<'_> {
        RuleBook {
            rules,
            ssh_login: true,
        }
    }

    #[test]
    fn the_alert_of_a_fix_closes_when_the_fix_runs_and_not_when_a_newer_one_is_out() {
        let rules = default_rules();
        let mut file = AlertsFile::default();
        let start = datetime!(2026-12-21 10:00 UTC);
        let mut pass = |minute, current: &str, fixes: &[&str]| {
            let fixes = fixes.iter().map(|v| (*v).to_owned());
            let ledger = crate::updater::UpdaterLedger {
                current: Some(current.to_owned()),
                published: fixes.clone().collect(),
                security: fixes.collect(),
                ..Default::default()
            };
            let readings = crate::alerts::sources::update_readings(Some(&ledger));
            let now = start + Duration::minutes(minute);
            let told = merge(&mut file, readings, &book(&rules), None, now);
            let open = file.alerts.iter().filter(|a| a.is_open());
            let mut open: Vec<_> = open.map(|a| a.subject.clone()).collect();
            open.sort();
            (told.len(), open.join(" "))
        };
        assert_eq!(pass(0, "0.1.0", &["0.2.0"]), (1, "0.2.0".to_owned()));
        // A newer fix is out before the first one is installed: both are missing.
        for (minute, told) in [(5, 1), (10, 0), (15, 0)] {
            let both = pass(minute, "0.1.0", &["0.3.0", "0.2.0"]);
            assert_eq!(both, (told, "0.2.0 0.3.0".to_owned()));
        }
        // The first one runs, and the newer one never stops waiting.
        assert_eq!(pass(20, "0.2.0", &["0.3.0"]).0, 0);
        assert_eq!(pass(25, "0.2.0", &["0.3.0"]), (1, "0.3.0".to_owned()));
        pass(30, "0.3.0", &[]);
        assert_eq!(pass(35, "0.3.0", &[]), (1, String::new()));
    }

    #[test]
    fn a_condition_fires_once_worsens_and_resolves_after_two_clear_passes() {
        let rules = default_rules();
        let mut file = AlertsFile::default();
        let t0 = datetime!(2026-12-21 10:00 UTC);
        let step = |m: i64| t0 + Duration::minutes(m);
        let fire = |s| vec![Reading::Firing(finding("disk-space", s))];
        let clear = || {
            vec![Reading::Clear {
                rule: "disk-space",
                account: None,
            }]
        };
        let kinds = |c: Vec<Change>| c.into_iter().map(|c| c.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(merge(
                &mut file,
                fire(Severity::Warning),
                &book(&rules),
                None,
                t0
            )),
            [NoticeKind::Fired]
        );
        assert!(
            merge(
                &mut file,
                fire(Severity::Warning),
                &book(&rules),
                None,
                step(5)
            )
            .is_empty()
        );
        assert_eq!(
            kinds(merge(
                &mut file,
                fire(Severity::Critical),
                &book(&rules),
                None,
                step(10)
            )),
            [NoticeKind::Worsened]
        );
        assert!(merge(&mut file, clear(), &book(&rules), None, step(15)).is_empty());
        // An unread pass changes nothing.
        assert!(merge(&mut file, vec![], &book(&rules), None, step(20)).is_empty());
        assert_eq!(file.alerts[0].clear_count, 1);
        assert_eq!(
            kinds(merge(&mut file, clear(), &book(&rules), None, step(25))),
            [NoticeKind::Resolved]
        );
        assert_eq!(file.alerts.len(), 1);
        assert_eq!(file.alerts[0].count, 3);
        assert_eq!(file.alerts[0].resolved_by.as_deref(), Some("auto"));
    }

    #[test]
    fn a_flapping_condition_reopens_with_one_notice_an_hour() {
        let rules = default_rules();
        let mut file = AlertsFile::default();
        let t0 = datetime!(2026-12-21 10:00 UTC);
        let fire = vec![Reading::Firing(finding("load", Severity::Warning))];
        let clear = vec![Reading::Clear {
            rule: "load",
            account: None,
        }];
        merge(&mut file, fire.clone(), &book(&rules), None, t0);
        let mut notices = Vec::new();
        for cycle in 0..4 {
            let base = t0 + Duration::minutes(15 * cycle + 5);
            for (minutes, readings) in [(0, &clear), (5, &clear), (10, &fire)] {
                let now = base + Duration::minutes(minutes);
                let changes = merge(&mut file, readings.clone(), &book(&rules), None, now);
                notices.extend(changes.into_iter().map(|c| c.kind));
            }
        }
        // It came back three times more within the hour: nobody hears of that, nor of its ends.
        let told = [
            NoticeKind::Resolved,
            NoticeKind::Reopened,
            NoticeKind::Resolved,
        ];
        assert_eq!(notices, told);
        let still = |file: &mut AlertsFile, minutes| {
            let now = t0 + Duration::minutes(minutes);
            let changes = merge(file, fire.clone(), &book(&rules), None, now);
            changes.into_iter().map(|c| c.kind).collect::<Vec<_>>()
        };
        assert_eq!(still(&mut file, 70), []);
        assert_eq!(
            still(&mut file, 76),
            [NoticeKind::Reopened],
            "it stays down"
        );
        assert_eq!(still(&mut file, 77), []);
        assert_eq!(file.alerts.len(), 1, "one alert across the flaps");
        assert_eq!(file.alerts[0].reopened, 4);
    }

    #[test]
    fn an_event_seen_while_the_clock_ran_ahead_closes_like_any_other() {
        let rules = default_rules();
        let now = datetime!(2026-12-21 10:00 UTC);
        let seen = |at| {
            let mut file = AlertsFile::default();
            let event = Finding::new("backup-failed", Severity::Critical, "nightly");
            merge(
                &mut file,
                vec![Reading::Event(event)],
                &book(&rules),
                None,
                at,
            );
            merge(&mut file, vec![], &book(&rules), None, now);
            file.alerts[0].is_open()
        };
        assert!(!seen(now + Duration::days(2)));
        assert!(
            seen(now + Duration::minutes(5)),
            "a clock put right by a little"
        );
    }

    #[test]
    fn events_group_inside_their_window_then_close_silently() {
        let rules = default_rules();
        let mut file = AlertsFile::default();
        let t0 = datetime!(2026-12-21 10:00 UTC);
        let ssh = || {
            vec![Reading::Event(Finding::new(
                "ssh-login",
                Severity::Warning,
                "root@203.0.113.7",
            ))]
        };
        assert_eq!(merge(&mut file, ssh(), &book(&rules), None, t0).len(), 1);
        assert!(
            merge(
                &mut file,
                ssh(),
                &book(&rules),
                None,
                t0 + Duration::minutes(20)
            )
            .is_empty()
        );
        assert_eq!(file.alerts[0].count, 2);
        assert!(
            merge(
                &mut file,
                vec![],
                &book(&rules),
                None,
                t0 + Duration::minutes(81)
            )
            .is_empty()
        );
        assert_eq!(file.alerts[0].state, AlertState::Resolved);
        assert_eq!(file.alerts[0].resolved_by.as_deref(), Some("window"));
        let off = RuleBook {
            rules: &rules,
            ssh_login: false,
        };
        let later = t0 + Duration::hours(5);
        assert!(merge(&mut file, ssh(), &off, None, later).is_empty());
    }

    #[test]
    fn severity_overrides_disabled_rules_and_removed_accounts_apply() {
        let mut rules = default_rules();
        rules.iter_mut().find(|r| r.id == "load").unwrap().severity = Some(Severity::Critical);
        let mut file = AlertsFile::default();
        let t0 = datetime!(2026-12-21 10:00 UTC);
        let account = AlertAccount {
            id: "acc-1".into(),
            username: "alice".into(),
            reseller_id: None,
        };
        let disk = Finding {
            account: Some(account),
            ..finding("account-disk", Severity::Warning)
        };
        let readings = vec![
            Reading::Firing(finding("load", Severity::Warning)),
            Reading::Firing(disk),
        ];
        let changes = merge(&mut file, readings, &book(&rules), None, t0);
        assert_eq!(changes[0].alert.severity, Severity::Critical);
        rules.iter_mut().find(|r| r.id == "load").unwrap().enabled = false;
        let none = BTreeSet::new();
        assert!(merge(&mut file, vec![], &book(&rules), Some(&none), t0).is_empty());
        let by: Vec<_> = file.alerts.iter().map(|a| a.resolved_by.clone()).collect();
        assert!(by.contains(&Some("rules".into())));
        assert!(by.contains(&Some("account-removed".into())));
    }

    #[test]
    fn critical_alerts_escalate_once_per_owner_unless_acknowledged() {
        let rules = default_rules();
        let mut file = AlertsFile::default();
        let t0 = datetime!(2026-12-21 10:00 UTC);
        merge(
            &mut file,
            vec![Reading::Event(Finding::new(
                "backup-failed",
                Severity::Critical,
                "run-1",
            ))],
            &book(&rules),
            None,
            t0,
        );
        let at = |m| t0 + Duration::minutes(m);
        assert!(escalations(&mut file, "server", 15, |_| true, at(10)).is_empty());
        assert_eq!(
            escalations(&mut file, "server", 15, |_| true, at(15)).len(),
            1
        );
        assert!(escalations(&mut file, "server", 15, |_| true, at(20)).is_empty());
        assert!(act(&mut file.alerts[0], true, "root", at(21)));
        assert!(escalations(&mut file, "reseller:bob", 15, |_| true, at(22)).is_empty());
        assert!(!act(&mut file.alerts[0], true, "root", at(22)));
        assert!(act(&mut file.alerts[0], false, "root", at(23)));
        assert_eq!(file.alerts[0].resolved_by.as_deref(), Some("root"));
    }
}
