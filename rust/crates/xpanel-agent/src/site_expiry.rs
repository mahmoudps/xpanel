//! Site expiry: nothing on a host changes by itself when a site's expiry passes, so this tick asks
//! for one reconcile then (rendering at that time swaps the site to its stopped page) and mails the
//! reminder a site asked for before it stops. The ledger keeps a restart from repeating either.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xpanel_state::autossl::parse_iso_ms;

use crate::ports::DomainRecord;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use xpanel_core::Result;

pub const SITE_EXPIRY_LEDGER: &str = "server/site-expiry.json";
pub const SITE_EXPIRY_INTERVAL_SECS: u64 = 300;
const DAY_MS: i64 = 86_400_000;

/// Per domain id, the expiry already acted on; a new date acts again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteExpiryLedger {
    #[serde(default)]
    pub stopped: BTreeMap<String, String>,
    #[serde(default)]
    pub reminded: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    pub domain_id: String,
    pub name: String,
    pub address: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiryPlan {
    /// The ledger with entries of undated or removed domains dropped.
    pub ledger: SiteExpiryLedger,
    /// Domains whose expiry passed since the last reconcile that acted on it.
    pub due: Vec<(String, String)>,
    pub reminders: Vec<Reminder>,
}

/// What the tick does at `now_ms`, as pure logic over the saved domains and the ledger.
pub fn plan_site_expiry(
    domains: &[DomainRecord],
    saved: &SiteExpiryLedger,
    now_ms: i64,
) -> ExpiryPlan {
    let dated: Vec<(&DomainRecord, &str, i64)> = domains
        .iter()
        .filter_map(|d| {
            let at = d.expires_at.as_deref()?;
            Some((d, at, parse_iso_ms(at)?))
        })
        .collect();
    let known = |id: &String| dated.iter().any(|(d, _, _)| &d.id == id);
    let ledger = SiteExpiryLedger {
        stopped: saved
            .stopped
            .iter()
            .filter(|(id, _)| known(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        reminded: saved
            .reminded
            .iter()
            .filter(|(id, _)| known(id))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    };
    let due = dated
        .iter()
        .filter(|(d, at, ms)| {
            *ms <= now_ms && ledger.stopped.get(&d.id).map(String::as_str) != Some(*at)
        })
        .map(|(d, at, _)| (d.id.clone(), (*at).to_owned()))
        .collect();
    let reminders = dated
        .iter()
        .filter_map(|(d, at, ms)| {
            let r = d.site.as_ref()?.expiry_reminder.as_ref()?;
            let left = ms - now_ms;
            (left > 0
                && left <= i64::from(r.days) * DAY_MS
                && ledger.reminded.get(&d.id).map(String::as_str) != Some(*at))
            .then(|| Reminder {
                domain_id: d.id.clone(),
                name: d.name.clone(),
                address: r.address.clone(),
                expires_at: (*at).to_owned(),
            })
        })
        .collect();
    ExpiryPlan {
        ledger,
        due,
        reminders,
    }
}

fn utc_label(iso: &str) -> String {
    format!(
        "{} {} UTC",
        &iso[..iso.len().min(10)],
        iso.get(11..16).unwrap_or("")
    )
}

fn ledger_path(root: &Path) -> PathBuf {
    root.join(SITE_EXPIRY_LEDGER)
}

/// One run: reconciles once when an expiry passed and sends due reminders; a failed send stays
/// unmarked so the next run tries again.
pub async fn tick(st: &AgentAppState, now_ms: i64) -> Result<String> {
    let snapshot = st.store.read_snapshot()?;
    let path = ledger_path(st.store.root_dir());
    let saved: SiteExpiryLedger = read_json_if_exists(&path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let ExpiryPlan {
        mut ledger,
        due,
        reminders,
    } = plan_site_expiry(&snapshot.domains, &saved, now_ms);
    if !due.is_empty() {
        st.reconciler
            .reconcile_async(false, "system:site-expiry", Default::default())
            .await?;
        ledger.stopped.extend(due.iter().cloned());
    }
    let mut sent = 0;
    if !reminders.is_empty() {
        let host = snapshot
            .server
            .as_ref()
            .map(|s| s.settings.hostname.clone())
            .unwrap_or_default();
        for r in &reminders {
            let when = utc_label(&r.expires_at);
            let subject = format!("Site {} stops on {when}", r.name);
            let text = format!(
                "The website {} is set to stop on {when}. Change or clear the date on its Site settings page to keep it running.\n",
                r.name
            );
            let (subject, text) = crate::alerts::in_panel_language(
                &st.store.root_dir().join(xpanel_state::paths::SERVER_DIR),
                &subject,
                &text,
            );
            if crate::schedulers::send_alert(
                &st.executor,
                &format!("xpanel@{host}"),
                &r.address,
                &subject,
                &text,
            )
            .await
            .is_ok()
            {
                ledger
                    .reminded
                    .insert(r.domain_id.clone(), r.expires_at.clone());
                sent += 1;
            }
        }
    }
    if ledger != saved {
        atomic_write_json(&path, &ledger, 0o640)?;
    }
    Ok(format!(
        "{} stopped, {sent} of {} reminders sent",
        due.len(),
        reminders.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(id: &str, expires_at: Option<&str>, reminder_days: Option<u32>) -> DomainRecord {
        let mut v = serde_json::json!({
            "id": id, "accountId": "acc", "name": format!("{id}.test"), "kind": "primary",
            "docRoot": "/home/u/public_html", "siteType": "static",
        });
        if let Some(at) = expires_at {
            v["expiresAt"] = serde_json::json!(at);
        }
        if let Some(days) = reminder_days {
            v["site"] = serde_json::json!({ "expiryReminder": { "address": "ops@example.com", "days": days } });
        }
        serde_json::from_value(v).expect("domain record")
    }

    const NOW: i64 = 1_797_400_000_000; // 2026-12-16

    fn iso_at(ms: i64) -> String {
        crate::schedulers::iso(
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).unwrap(),
        )
    }

    #[test]
    fn a_passed_expiry_is_due_once_per_date() {
        let past = iso_at(NOW - 1000);
        let domains = [domain("a", Some(&past), None), domain("b", None, None)];
        let plan = plan_site_expiry(&domains, &SiteExpiryLedger::default(), NOW);
        assert_eq!(plan.due, vec![("a".to_owned(), past.clone())]);
        let mut acted = plan.ledger.clone();
        acted.stopped.extend(plan.due);
        assert!(plan_site_expiry(&domains, &acted, NOW).due.is_empty());
        // A new date acts again.
        let later = iso_at(NOW - 60_000);
        let moved = [domain("a", Some(&later), None)];
        assert_eq!(plan_site_expiry(&moved, &acted, NOW).due.len(), 1);
    }

    #[test]
    fn reminders_fall_inside_their_window_and_are_sent_once() {
        let soon = iso_at(NOW + 2 * DAY_MS);
        let far = iso_at(NOW + 9 * DAY_MS);
        let domains = [
            domain("a", Some(&soon), Some(3)),
            domain("b", Some(&far), Some(3)),
        ];
        let plan = plan_site_expiry(&domains, &SiteExpiryLedger::default(), NOW);
        assert!(plan.due.is_empty());
        assert_eq!(plan.reminders.len(), 1);
        assert_eq!(plan.reminders[0].address, "ops@example.com");
        let mut ledger = plan.ledger;
        ledger.reminded.insert("a".to_owned(), soon.clone());
        assert!(
            plan_site_expiry(&domains, &ledger, NOW)
                .reminders
                .is_empty()
        );
    }

    #[test]
    fn ledger_entries_of_cleared_dates_are_dropped() {
        let mut saved = SiteExpiryLedger::default();
        saved
            .stopped
            .insert("gone".to_owned(), "2026-01-01T00:00:00Z".to_owned());
        let plan = plan_site_expiry(&[domain("a", None, None)], &saved, NOW);
        assert!(plan.ledger.stopped.is_empty());
    }
}
