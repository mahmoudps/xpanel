//! The administrator's own xWHM home: pinned pages, and the failed operations not read yet.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Locale, XpanelError, audit::audit_action_label};
use xpanel_db::Db;
use xpanel_db::repos::audit::{AuditQuery, list_audit};
use xpanel_db::repos::jobs::{JobQuery, JobStatus, list_jobs};

type Result<T> = xpanel_core::Result<T>;

const MAX_FAVORITES: usize = 24;
const MAX_INBOX: usize = 100;
const MAX_READ: usize = 500;
/// Recorded with a failed outcome although nothing failed: the upgrade waits for its last step.
const NOT_A_FAILURE: &str = "upgrade.retirement_pending";

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn is_route(value: &str) -> bool {
    let segments: Vec<&str> = value.split('/').skip(1).collect();
    value.starts_with('/')
        && (1..=5).contains(&segments.len())
        && segments.iter().all(|s| {
            (1..=64).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        })
}

/// The saved pages, or none when nothing valid is saved.
pub(crate) fn favorites_view(saved: Option<Value>) -> Value {
    saved
        .and_then(|v| favorites(&v).ok())
        .unwrap_or_else(|| json!({ "routes": [] }))
}

/// `{ routes }`: at most 24 different xWHM pages, in the administrator's order.
pub(crate) fn favorites(body: &Value) -> Result<Value> {
    let routes: Option<Vec<&str>> = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("routes"))
        .and_then(Value::as_array)
        .and_then(|list| list.iter().map(Value::as_str).collect());
    routes
        .filter(|r| {
            r.len() <= MAX_FAVORITES
                && r.iter().all(|v| is_route(v))
                && r.iter().collect::<BTreeSet<_>>().len() == r.len()
        })
        .map(|routes| json!({ "routes": routes }))
        .ok_or_else(|| invalid("favourites are at most 24 different xWHM pages"))
}

fn is_item(id: &str) -> bool {
    id.split_once(':').is_some_and(|(kind, rest)| {
        matches!(kind, "job" | "audit")
            && (1..=64).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn read_ids(saved: Option<&Value>) -> Vec<String> {
    saved
        .and_then(|v| v["readIds"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| is_item(id))
        .take(MAX_READ)
        .map(str::to_owned)
        .collect()
}

/// Marks `{ ids }` read; the newest marks come first and the oldest fall away.
pub(crate) fn mark_read(saved: Option<&Value>, body: &Value) -> Result<Value> {
    let ids: Vec<String> = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("ids"))
        .and_then(Value::as_array)
        .filter(|l| (1..=MAX_INBOX).contains(&l.len()))
        .and_then(|l| {
            l.iter()
                .map(|v| v.as_str().filter(|id| is_item(id)).map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| invalid("ids lists the notifications that were read"))?;
    let mut seen = BTreeSet::new();
    let merged: Vec<String> = ids
        .into_iter()
        .chain(read_ids(saved))
        .filter(|id| seen.insert(id.clone()))
        .take(MAX_READ)
        .collect();
    Ok(json!({ "readIds": merged }))
}

/// Failed jobs and failed audited changes, newest first.
pub(crate) fn inbox(db: &Db, saved: Option<&Value>, locale: Locale) -> Result<Value> {
    let read: BTreeSet<String> = read_ids(saved).into_iter().collect();
    let mut items: BTreeMap<(String, String), Value> = BTreeMap::new();
    let mut add = |id: String, at: String, title: String, target: Option<String>| {
        let item = json!({
            "id": id, "at": at, "title": title, "target": target, "read": read.contains(&id),
        });
        items.insert((at, id), item);
    };
    let failed_jobs = JobQuery {
        status: Some(JobStatus::Failed),
        limit: Some(MAX_INBOX),
        ..JobQuery::default()
    };
    for job in list_jobs(db, &failed_jobs)? {
        let at = job.finished_at.clone().unwrap_or(job.updated_at.clone());
        add(
            format!("job:{}", job.id),
            at,
            job.summary_in(locale).0,
            job.reference_code,
        );
    }
    let failed = AuditQuery {
        limit: Some(MAX_READ),
        outcome: Some(AuditOutcome::Failed),
        ..AuditQuery::default()
    };
    for e in list_audit(db, &failed)?
        .into_iter()
        .filter(|e| e.action != NOT_A_FAILURE)
    {
        let title = audit_action_label(&e.action, locale, Some(&e.actor), Some(&e.detail));
        add(format!("audit:{}", e.id), e.at, title, Some(e.target));
    }
    let items: Vec<Value> = items.into_values().rev().take(MAX_INBOX).collect();
    let unread = items.iter().filter(|i| i["read"] == false).count();
    Ok(json!({ "items": items, "unread": unread }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favourites_are_distinct_panel_pages() {
        assert!(favorites(&json!({ "routes": ["/accounts", "/security/firewall"] })).is_ok());
        for bad in [
            json!({ "routes": ["/accounts", "/accounts"] }),
            json!({ "routes": ["https://example.test/"] }),
            json!({ "routes": ["//example.test"] }),
            json!({ "routes": ["/a"], "other": 1 }),
            json!({ "routes": vec!["/a"; 25] }),
        ] {
            assert!(favorites(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            favorites_view(Some(json!({ "favorites": [] }))),
            json!({ "routes": [] })
        );
    }

    #[test]
    fn reading_keeps_the_newest_marks_once() {
        let saved = json!({ "readIds": ["audit:1", "job:a"] });
        let next = mark_read(Some(&saved), &json!({ "ids": ["audit:2", "job:a"] })).unwrap();
        assert_eq!(next["readIds"], json!(["audit:2", "job:a", "audit:1"]));
        assert!(mark_read(None, &json!({ "ids": ["../x"] })).is_err());
        assert!(mark_read(None, &json!({ "ids": [] })).is_err());
    }
}
