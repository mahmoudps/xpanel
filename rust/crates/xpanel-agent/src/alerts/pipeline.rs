//! One pass of the alert pipeline, every minute: the event sources after their cursors, the state of
//! the services, the other condition sources every five minutes, then merge, escalate, route and take the due deliveries
//! under the alerting lock; the sends run without it and their results are recorded under it
//! again; then one live event per changed scope. Files are rewritten only when they changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::{AccountStatus, Result};
use xpanel_state::monitoring_alerts::{
    AlertRule, CONDITION_EVERY_MINUTES, RuleSettings, default_rules, read_saved_rules,
};
use xpanel_state::paths::{AlertingFile, server_alerting_file};

use super::delivery::{
    Job, Owners, flush_held, gone_browsers, record_results, route, send_jobs, take_due,
};
use super::engine::{Change, Reading, RuleBook, escalations, merge};
use super::model::{
    AlertState, AlertsFile, Cursors, read_alerts, read_cursors, read_deliveries,
    remove_gone_browsers, write_alerts, write_cursors, write_deliveries,
};
use super::sources;
use crate::alerts::{AlertTransport, Panel};
use crate::ports::{LiveEvent, LiveEventScope, StateSnapshot};
use crate::routes::AgentAppState;
use crate::server_health::iso_millis;
use crate::state_store::read_json_if_exists;

/// Serializes every read-modify-write of the alerting files: the pipeline and each route.
pub(crate) static ALERTING_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The saved rules: `Ok(None)` when none are saved (the defaults run), an error when the file
/// cannot be verified.
pub(crate) fn saved_rules(root: &Path) -> std::result::Result<Option<RuleSettings>, ()> {
    let path = root
        .join(xpanel_state::paths::SERVER_DIR)
        .join(server_alerting_file(AlertingFile::Rules));
    match read_json_if_exists::<Value>(&path) {
        Ok(None) => Ok(None),
        Ok(Some(raw)) => read_saved_rules(&raw).map(Some).ok_or(()),
        Err(_) => Err(()),
    }
}

pub fn rules_in_force(root: &Path) -> Option<Vec<AlertRule>> {
    match saved_rules(root) {
        Ok(Some(s)) => Some(s.rules),
        Ok(None) => Some(default_rules()),
        Err(()) => None,
    }
}

fn conditions_due(cursors: &Cursors, now: OffsetDateTime) -> bool {
    let every = Duration::minutes(CONDITION_EVERY_MINUTES as i64) - Duration::seconds(10);
    xpanel_state::saved_time(cursors.conditions_at.as_deref(), now).is_none_or(|t| t + every <= now)
}

/// Readings of the account rules: disk once per filesystem, bandwidth and certificates from state.
async fn account_readings(
    st: &AgentAppState,
    snapshot: &StateSnapshot,
    book: &RuleBook<'_>,
    now: OffsetDateTime,
) -> Vec<Reading> {
    let mut out = Vec::new();
    let mut usage: BTreeMap<String, crate::host_info::QuotaUsageRead> = BTreeMap::new();
    let disk = book.enabled("account-disk");
    for acc in &snapshot.accounts {
        let account = sources::account_of(acc);
        if disk {
            let a = &acc.account;
            let parent = a.home.rsplit_once('/').map_or("/", |(p, _)| p).to_owned();
            if !usage.contains_key(&parent) {
                let read = crate::host_info::read_quota_usage(&st.executor, &a.home).await;
                usage.insert(parent.clone(), read);
            }
            let used = usage
                .get(&parent)
                .filter(|u| u.state == "read")
                .and_then(|u| u.users.iter().find(|r| r.username == a.username))
                .map(|r| r.used_bytes);
            let limit = snapshot
                .plans
                .iter()
                .find(|p| p.id == a.plan_id)
                .map(|p| acc.effective_resources(p).disk_mb);
            out.extend(sources::disk_reading(
                &account,
                limit,
                used,
                book.threshold("account-disk"),
            ));
        }
        out.push(sources::bandwidth_reading(acc));
    }
    let front = crate::front_certificates::shown(st.store.root_dir(), snapshot);
    out.extend(sources::certificate_readings(
        snapshot,
        front.as_deref(),
        book.threshold("account-certificate"),
        now,
    ));
    out.extend(sources::domain_readings(
        snapshot,
        &crate::reputation::ends(),
        book.threshold("account-domain"),
        now,
    ));
    out
}

/// How often systemd had started each unit again at the pass before.
static RESTARTS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The applications and containers of every account, their states read in one call. A suspended
/// account runs none.
async fn app_readings(
    st: &AgentAppState,
    snapshot: &StateSnapshot,
    now: OffsetDateTime,
) -> Vec<Reading> {
    use crate::account_runtime::{expected_units, read_registry, read_unit_states};
    let mut expected = Vec::new();
    for acc in &snapshot.accounts {
        let a = &acc.account;
        let units = match a.status {
            AccountStatus::Active => match read_registry(st.store.root_dir(), &a.username) {
                Ok(reg) => expected_units(&a.username, &reg),
                Err(_) => continue,
            },
            _ => vec![],
        };
        expected.push((sources::account_of(acc), units));
    }
    let all: Vec<String> = expected
        .iter()
        .flat_map(|(_, units)| units.iter().map(|(_, unit)| unit.clone()))
        .collect();
    let mut states = read_unit_states(st, &all).await;
    {
        let mut seen = RESTARTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *seen = sources::restarts_since(&mut states, &seen);
    }
    let mut out = Vec::new();
    for (account, units) in &expected {
        let units: Vec<_> = units
            .iter()
            .map(|(name, unit)| (name.clone(), states.get(unit)))
            .collect();
        out.extend(sources::app_readings(account, &units, now));
    }
    out
}

/// Whether every account has a good archive as young as the schedule makes them, and whether the
/// archives agree with the clock. A schedule for chosen accounts is asked about those only.
fn archive_readings(
    st: &AgentAppState,
    snapshot: &StateSnapshot,
    now: OffsetDateTime,
) -> Vec<Reading> {
    use crate::backups::{archive_made_at, archives_expected_since, list_account_backups};
    let Ok(schedule) = st.store.backup_schedule() else {
        return vec![];
    };
    let schedule = schedule.filter(|s| s.enabled);
    let chosen = schedule
        .as_ref()
        .map_or(&[][..], |s| &s.selected_account_ids);
    let latest = now + xpanel_state::CLOCK_SLACK;
    let parse =
        |t: &str| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok();
    let (mut accounts, mut ahead) = (Vec::new(), Vec::new());
    for acc in &snapshot.accounts {
        let a = &acc.account;
        let (Ok(archives), Some(created)) = (
            list_account_backups(&st.backup_root, acc),
            parse(&a.created_at),
        ) else {
            continue;
        };
        let mut newest = None;
        for archive in archives.iter().filter(|a| a.problem.is_none()) {
            match archive_made_at(&archive.file) {
                Some(at) if at > latest => ahead.push(archive.file.clone()),
                made => newest = newest.max(made),
            }
        }
        if chosen.is_empty() || chosen.contains(&a.id) {
            accounts.push((a.username.clone(), created, newest));
        }
    }
    let since = archives_expected_since(schedule.as_ref(), now);
    sources::archive_readings(&accounts, since, ahead)
}

/// What the event and condition sources found, with the cursors to save after it is recorded.
async fn read_sources(
    st: &AgentAppState,
    book: &RuleBook<'_>,
    snapshot: Option<&StateSnapshot>,
    cursors: &mut Cursors,
    force_conditions: bool,
    now: OffsetDateTime,
) -> (Vec<Reading>, Option<String>) {
    let at = iso_millis(now);
    cursors.not_after(now);
    let mut readings = Vec::new();
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let ssh_on = book.enabled("ssh-login");
    let ssh_cursor = match crate::ssh_login_alarm::read_host_logins(st, &server_dir, ssh_on).await {
        Ok((logins, next)) => {
            readings.extend(sources::login_readings(&logins));
            next
        }
        Err(e) => {
            tracing::warn!(error = %e.message, "alert source ssh-login unread");
            None
        }
    };
    let conditions = force_conditions || conditions_due(cursors, now);
    let since = iso_millis(now - Duration::minutes(sources::FAILURE_WINDOW_MINUTES));
    let lockouts_after = cursors.lockouts_at.clone().unwrap_or_else(|| at.clone());
    match st
        .db
        .alert_signals(
            cursors.audit_id,
            sources::AUDIT_ACTIONS,
            lockouts_after,
            since,
        )
        .await
    {
        Ok(mut signals) => {
            signals.lockouts.retain(|l| l.created_at <= at);
            readings.extend(sources::audit_readings(&signals.audit));
            if cursors.lockouts_at.is_some() {
                readings.extend(sources::lockout_readings(&signals.lockouts));
            }
            cursors.lockouts_at = signals
                .lockouts
                .last()
                .map(|l| l.created_at.clone())
                .or(cursors.lockouts_at.take())
                .or_else(|| Some(at.clone()));
            cursors.audit_id = Some(signals.audit_cursor);
            if conditions {
                readings.extend(sources::failure_readings(
                    &signals.failures,
                    book.threshold("panel-login-failures"),
                ));
            }
        }
        Err(e) => tracing::warn!(error = %e.message, "alert source operational log unread"),
    }
    let bans = crate::host_security_tools::read_tool_state(st, "ssh-autoban-bans");
    match (bans, cursors.bans_since) {
        (Ok(ledger), Some(after)) => {
            let ledger = ledger.unwrap_or(Value::Null);
            let (found, newest) = sources::ban_readings(&ledger, after, now.unix_timestamp());
            readings.extend(found);
            cursors.bans_since = Some(newest);
        }
        (Ok(_), None) => cursors.bans_since = Some(now.unix_timestamp()),
        (Err(e), _) => tracing::warn!(error = %e.message, "alert source ssh-ban unread"),
    }
    let backups: std::result::Result<Option<Value>, _> =
        read_json_if_exists(Path::new(crate::backups::BACKUP_RUN_LEDGER_PATH));
    match (backups, cursors.backups_at.clone()) {
        (Ok(ledger), Some(after)) => {
            let ledger = ledger.unwrap_or(Value::Null);
            let (found, newest) = sources::backup_readings(&ledger, &after, &at);
            readings.extend(found);
            cursors.backups_at = Some(newest);
        }
        (Ok(_), None) => cursors.backups_at = Some(at.clone()),
        (Err(e), _) => tracing::warn!(error = %e.message, "alert source backup-failed unread"),
    }
    let failed = st.db.list_durable_jobs(None, Some("failed"), 20).await;
    let scans = st
        .db
        .list_durable_jobs(Some(crate::antivirus::SCAN_JOB_KIND), Some("succeeded"), 20)
        .await;
    match (failed, scans, cursors.jobs_at.clone()) {
        (Ok(mut jobs), Ok(scans), Some(after)) => {
            jobs.extend(scans);
            let accounts = snapshot.map(sources::accounts_by_id).unwrap_or_default();
            let (found, newest) = sources::job_readings(&jobs, &after, &at, &accounts);
            readings.extend(found);
            cursors.jobs_at = Some(newest);
        }
        (Ok(_), Ok(_), None) => cursors.jobs_at = Some(at.clone()),
        _ => tracing::warn!("alert source jobs unread"),
    }
    match (snapshot, cursors.cleaner_at.clone()) {
        (Some(snapshot), Some(after)) => {
            let notices = crate::site_cleaner::notices(snapshot);
            let accounts = sources::accounts_by_id(snapshot);
            let (found, newest) = sources::cleaner_readings(&notices, &after, &at, &accounts);
            readings.extend(found);
            cursors.cleaner_at = Some(newest);
        }
        (_, None) => cursors.cleaner_at = Some(at.clone()),
        (None, Some(_)) => {}
    }
    if conditions {
        let report = crate::server_health::evaluate(st).await;
        readings.extend(sources::health_readings(&report.checks, book));
        if book.enabled("mail-queue")
            && let Ok(queue) = crate::mail_queue::listing(&st.executor).await
        {
            let threshold = book.threshold("mail-queue");
            readings.extend(sources::mail_queue_reading(&queue, threshold));
        }
        let updater: std::result::Result<Option<crate::updater::UpdaterLedger>, _> =
            read_json_if_exists(Path::new(crate::updater::UPDATER_LEDGER));
        readings.extend(sources::update_readings(updater.ok().flatten().as_ref()));
        readings.extend(sources::repair_readings(&crate::repair_areas::needs()));
        readings.extend(sources::listed_readings(crate::reputation::listed()));
        readings.push(sources::mail_policy_reading(crate::mail_domains::broken()));
        if let Some(snapshot) = snapshot {
            readings.extend(account_readings(st, snapshot, book, now).await);
            if book.enabled("account-app") {
                readings.extend(app_readings(st, snapshot, now).await);
            }
            if book.enabled("backup-failed") {
                readings.extend(archive_readings(st, snapshot, now));
            }
        }
        cursors.conditions_at = Some(at);
    } else if book.enabled("services") {
        let services = crate::server_health::services(st).await;
        readings.extend(sources::health_readings(&[services], book));
    }
    (readings, ssh_cursor)
}

/// Escalations of every owner whose policy sets a delay.
fn escalate(file: &mut AlertsFile, owners: &mut Owners<'_>, now: OffsetDateTime) -> Vec<Change> {
    let mut reached: BTreeSet<super::model::Owner> = BTreeSet::new();
    for a in file.alerts.iter().filter(|a| a.state == AlertState::Firing) {
        reached.extend(owners.recipients(a).into_iter().map(|(o, _)| o));
    }
    let mut out = Vec::new();
    for owner in reached {
        let Some(after) = owners.get(&owner).policy.escalate_after_minutes else {
            continue;
        };
        let key = owner.key();
        let reaches =
            |a: &super::model::Alert| owners.recipients(a).iter().any(|(o, _)| *o == owner);
        out.extend(escalations(file, &key, after, reaches, now));
    }
    out
}

/// Sends the taken deliveries without the alerting lock, then records their results under it, so
/// a slow receiver never holds up a route or the next pass. A browser whose subscription ended
/// leaves its channel.
pub(crate) async fn send_and_record<T: AlertTransport>(
    root: &Path,
    jobs: Vec<Job>,
    t: &T,
    now: OffsetDateTime,
) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let done = send_jobs(t, jobs).await;
    let _guard = ALERTING_LOCK.lock().await;
    remove_gone_browsers(root, &gone_browsers(&done))?;
    let mut deliveries = read_deliveries(root)?;
    record_results(&mut deliveries, done, now);
    write_deliveries(root, &deliveries)
}

/// The live event of an alert change, in the scope that may see it.
pub fn emit_changed(st: &AgentAppState, account_id: Option<&str>, reseller_id: Option<&str>) {
    st.reconciler.emit_event(LiveEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: crate::ports::now_iso_utc(),
        kind: "alert.changed".to_owned(),
        scope: LiveEventScope {
            account_id: account_id.map(str::to_owned),
            reseller_id: reseller_id.map(str::to_owned),
        },
        data: json!({}),
    });
}

/// One pass. `force_conditions` evaluates the condition sources now (the Evaluate action).
pub async fn run<T: AlertTransport>(
    st: &AgentAppState,
    t: &T,
    panel: &Panel,
    force_conditions: bool,
    now: OffsetDateTime,
) -> Result<String> {
    let root = st.store.root_dir().to_path_buf();
    let server_dir = root.join(xpanel_state::paths::SERVER_DIR);
    let rules = rules_in_force(&root);
    let ssh_login = crate::ssh_login_alarm::alarm_on(st).unwrap_or(false);
    let snapshot = st.store.live().read_snapshot().ok();
    let resellers: BTreeMap<String, String> = snapshot
        .as_ref()
        .map(|s| {
            s.resellers
                .iter()
                .map(|r| (r.id.clone(), r.username.clone()))
                .collect()
        })
        .unwrap_or_default();
    let guard = ALERTING_LOCK.lock().await;
    let mut cursors = read_cursors(&root)?;
    let cursors_before = cursors.clone();
    let mut file = read_alerts(&root)?;
    let before = file.clone();
    let mut owners = Owners::new(&root, resellers);
    let (changes, ssh_cursor, outcome) = match rules.as_deref() {
        Some(rules) => {
            let book = RuleBook { rules, ssh_login };
            let (readings, ssh_cursor) = read_sources(
                st,
                &book,
                snapshot.as_ref(),
                &mut cursors,
                force_conditions,
                now,
            )
            .await;
            let count = readings.len();
            let accounts = snapshot.as_ref().map(sources::account_ids);
            let mut changes = merge(&mut file, readings, &book, accounts.as_ref(), now);
            changes.extend(escalate(&mut file, &mut owners, now));
            let outcome = format!("{count} readings; {} notices", changes.len());
            (changes, ssh_cursor, outcome)
        }
        None => (vec![], None, "rules_invalid".to_owned()),
    };
    let mut deliveries = read_deliveries(&root)?;
    let deliveries_before = deliveries.clone();
    route(&mut deliveries, &changes, &mut owners, now);
    flush_held(&mut deliveries, &mut owners, now);
    let jobs = take_due(&mut deliveries, &mut owners, panel, now);
    if file != before {
        write_alerts(&root, &file)?;
    }
    if deliveries != deliveries_before {
        write_deliveries(&root, &deliveries)?;
    }
    if cursors != cursors_before {
        write_cursors(&root, &cursors)?;
    }
    if let Some(next) = ssh_cursor {
        crate::ssh_login_alarm::save_cursor(&server_dir, &next)?;
    }
    drop(guard);
    let changed: Vec<_> = file
        .alerts
        .iter()
        .filter(|a| !before.alerts.contains(a))
        .collect();
    let mut accounts: BTreeSet<&str> = BTreeSet::new();
    let mut server_alert = false;
    for a in &changed {
        match &a.account {
            Some(acc) => {
                accounts.insert(acc.id.as_str());
            }
            None => server_alert = true,
        }
    }
    if server_alert {
        emit_changed(st, None, None);
    }
    for id in accounts {
        emit_changed(st, Some(id), None);
    }
    send_and_record(&root, jobs, t, now).await?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_saved_while_the_clock_ran_ahead_holds_nothing_back() {
        let now = time::macros::datetime!(2026-12-26 3:00 UTC);
        let ahead = Some("2026-12-28T02:00:57.000Z".to_owned());
        let mut cursors = Cursors {
            jobs_at: ahead.clone(),
            backups_at: Some("2026-12-26T02:00:00.000Z".to_owned()),
            bans_since: Some(now.unix_timestamp() + 172_800),
            conditions_at: ahead,
            ..Default::default()
        };
        assert!(conditions_due(&cursors, now));
        cursors.not_after(now);
        assert_eq!(cursors.jobs_at.as_deref(), Some("2026-12-26T03:00:00.000Z"));
        assert_eq!(
            cursors.backups_at.as_deref(),
            Some("2026-12-26T02:00:00.000Z")
        );
        assert_eq!(cursors.bans_since, Some(now.unix_timestamp()));
        cursors.conditions_at = Some("2026-12-26T02:59:00.000Z".to_owned());
        assert!(!conditions_due(&cursors, now));
    }
}
