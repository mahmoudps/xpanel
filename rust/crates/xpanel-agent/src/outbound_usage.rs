//! The mail log tick: each minute it reads the deliveries since the last tick once, gives campaign
//! results to `mail_marketing`, and counts each sender's remote deliveries against the outbound
//! limits (`xpanel_state::mail_outbound`). A sender over its limit is held: the hold is saved, the
//! mail policy `outbound` section is rendered from all holds, and the generation applies it.
//! Detection follows the log, so mail sent inside the minute it passed the limit goes out.

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::mail_policy;
use xpanel_state::mail_outbound::{
    Hold, POLICY_FILE, Policy, USAGE_FILE, Usage, apply_usage, domain_owners, hold_maps,
};
use xpanel_state::{MutationOptions, StateSnapshot, StateStore, format_iso_utc};

use crate::mail_policy::{LogQuery, log_outcomes};
use crate::routes::AgentAppState;

pub const INTERVAL_SECS: u64 = 60;
/// Earlier log lines name a message's sender and login.
const LOOK_BACK: time::Duration = time::Duration::minutes(5);
/// A tick after a long stop counts at most the last hour.
const MAX_CATCH_UP: time::Duration = time::Duration::hours(1);
const ACTOR: &str = "system:outbound";

/// The saved limits: the defaults until the page saves them, `None` when the saved record is not
/// a policy (nothing is held then).
pub fn read_policy(store: &StateStore) -> Option<Policy> {
    match store.server_settings().read_value_if_exists(POLICY_FILE) {
        Ok(None) => Some(Policy::default()),
        Ok(Some(v)) => serde_json::from_value(v).ok(),
        Err(_) => None,
    }
}

pub fn read_usage(store: &StateStore) -> Usage {
    store
        .server_settings()
        .read_value_if_exists(USAGE_FILE)
        .ok()
        .flatten()
        .as_ref()
        .and_then(Usage::parse)
        .unwrap_or_default()
}

fn save_usage(store: &StateStore, usage: &Usage) -> Result<()> {
    // Counted each minute: a move of the revision would make every opened page old.
    store.write_setting_json(&format!("server/{USAGE_FILE}"), usage, 0o640)
}

/// The mail policy `outbound` section for these holds.
pub fn save_section(store: &StateStore, holds: &[Hold], snapshot: &StateSnapshot) -> Result<()> {
    let (senders, uids) = hold_maps(holds, &snapshot.accounts, &snapshot.domains);
    let policy = mail_policy::parse("outbound", &json!({ "senders": senders, "uids": uids }))
        .map_err(|field| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("the holds do not form a valid outbound policy ({field})"),
            )
        })?;
    store.write_json(
        &format!("server/{}", mail_policy::section_path("outbound")),
        &json!({
            "section": "outbound",
            "policy": policy,
            "updatedAt": format_iso_utc(OffsetDateTime::now_utc()),
            "updatedBy": ACTOR,
        }),
        0o640,
        &MutationOptions::default(),
    )?;
    Ok(())
}

/// The start of the window to count: the last cursor, at most an hour back; `None` when there is
/// nothing new.
pub fn window_start(cursor: Option<&str>, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let start = xpanel_state::saved_time(cursor, now)
        .unwrap_or(now - time::Duration::minutes(1))
        .max(now - MAX_CATCH_UP);
    (start < now).then_some(start)
}

/// The scheduler.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    let store = crate::autossl::open_store(st);
    let now = OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap_or_else(|_| OffsetDateTime::now_utc());
    let policy = read_policy(&store).filter(|p| p.enabled);
    let marketing = store
        .server_settings()
        .read_value_if_exists(xpanel_state::mail_marketing::FILE)?
        .is_some();
    if policy.is_none() && !marketing {
        return Ok("idle".to_owned());
    }
    let Some(start) = window_start(read_usage(&store).cursor.as_deref(), now) else {
        return Ok("idle".to_owned());
    };
    let query = LogQuery {
        since: start - LOOK_BACK,
        until: now,
        recipient: None,
        statuses: Vec::new(),
    };
    let log = query.read(&st.executor).await.ok_or_else(|| {
        XpanelError::new(
            ErrorCode::EngineUnavailable,
            "the mail log could not be read; this window is counted on the next tick",
        )
    })?;
    let (sent, campaign) = log_outcomes(&log, start);
    let at = format_iso_utc(now);
    crate::mail_marketing::apply_outcomes(&store, &campaign, &at)?;

    // Read again here: a hold lifted while the log was read must not come back.
    let mut usage = read_usage(&store);
    usage.cursor = Some(at.clone());
    let Some(policy) = policy else {
        save_usage(&store, &usage)?;
        return Ok(format!("{} campaign results", campaign.len()));
    };
    let snapshot = store.read_snapshot()?;
    let added = apply_usage(
        &mut usage,
        &sent,
        &policy,
        domain_owners(&snapshot.accounts, &snapshot.domains, &snapshot.plans),
        &at,
    );
    if added.is_empty() && !usage.unapplied {
        save_usage(&store, &usage)?;
        return Ok(format!("{} senders counted", sent.len()));
    }
    // A hold Postfix has not taken is retried each tick; the page already lists it.
    usage.unapplied = true;
    save_section(&store, &usage.holds, &snapshot)?;
    save_usage(&store, &usage)?;
    let applied = st
        .reconciler
        .reconcile_async(false, ACTOR, Default::default())
        .await
        .is_ok();
    if applied {
        let mut usage = read_usage(&store);
        usage.unapplied = false;
        save_usage(&store, &usage)?;
    }
    let (transport, server) = crate::alerts::host_transport(st);
    let server_dir = st.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    for hold in &added {
        if applied {
            let contact = hold_contact(&snapshot, hold);
            crate::server_events::mail_held(&server_dir, &transport, &server, contact, hold).await;
        }
        let _ = st
            .db
            .append_audit(NewAuditEntry {
                actor: ACTOR.to_owned(),
                action: "mail.outbound.held".to_owned(),
                target: format!("{}:{}", hold.scope, hold.key),
                detail: [
                    ("window".to_owned(), json!(hold.window)),
                    ("count".to_owned(), json!(hold.count)),
                    ("limit".to_owned(), json!(hold.limit)),
                ]
                .into(),
                outcome: if applied {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: None,
                ip: None,
            })
            .await;
    }
    if !applied {
        return Err(XpanelError::new(
            ErrorCode::ConfigTestFailed,
            "a new outbound hold was saved but the mail policy did not apply; it is retried",
        ));
    }
    Ok(format!(
        "{} senders counted, {} held",
        sent.len(),
        added.len()
    ))
}

/// The contact address of the account a held sender belongs to.
fn hold_contact<'a>(snapshot: &'a StateSnapshot, hold: &Hold) -> &'a str {
    let domain = hold.key.rsplit('@').next().unwrap_or_default();
    let owner = domain_owners(&snapshot.accounts, &snapshot.domains, &snapshot.plans)(domain);
    let username = owner.map_or(hold.key.as_str(), |(username, _)| username);
    snapshot
        .accounts
        .iter()
        .find(|a| a.username == username)
        .map_or("", |a| &a.contact_email)
}

/// `GET /host/security-tools/outbound-spam`: the holds and the busiest counters.
pub fn view(store: &StateStore) -> Value {
    let usage = read_usage(store);
    json!({ "holds": usage.holds, "usage": usage.rows() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_count_leaves_the_revision_of_the_settings() {
        let dir = crate::test_dir::TestDir::new("xpanel-outbound-usage");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let revision = || xpanel_state::DesiredStateStore::read_authority_metadata(&store);
        let before = revision().unwrap().revision;
        let usage = Usage {
            cursor: Some("2026-12-16T10:00:00.000Z".to_owned()),
            ..Usage::default()
        };
        save_usage(&store, &usage).unwrap();
        assert_eq!(read_usage(&store).cursor, usage.cursor);
        assert_eq!(revision().unwrap().revision, before);
    }

    #[test]
    fn each_tick_counts_from_the_last_cursor_and_at_most_an_hour_back() {
        let now = datetime!(2026-12-16 10:00 UTC);
        assert_eq!(
            window_start(None, now),
            Some(datetime!(2026-12-16 9:59 UTC))
        );
        assert_eq!(
            window_start(Some("2026-12-16T09:58:30.000Z"), now),
            Some(datetime!(2026-12-16 9:58:30 UTC))
        );
        assert_eq!(
            window_start(Some("2026-12-15T00:00:00.000Z"), now),
            Some(datetime!(2026-12-16 9:00 UTC))
        );
        assert_eq!(window_start(Some("2026-12-16T10:00:00.000Z"), now), None);
        // Saved while the clock ran ahead: counting goes on.
        assert_eq!(
            window_start(Some("2026-12-18T10:00:00.000Z"), now),
            Some(datetime!(2026-12-16 9:59 UTC))
        );
    }
}
