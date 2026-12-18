//! Measured disk and traffic per account and per reseller, from the agent's user quota report
//! (`/host/quota`) and this month's web bandwidth meter (`/host/monitoring/bandwidth`).
//! A source that could not be read is `unavailable`, never zero; an account a read source does
//! not list is counted as unmeasured.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

pub(crate) const QUOTA_PATH: &str = "/host/quota";
pub(crate) const BANDWIDTH_PATH: &str = "/host/monitoring/bandwidth";

/// Disk used per username, from a quota report in state `read`.
pub(crate) struct Quota {
    observed_at: String,
    used: BTreeMap<String, u64>,
}

/// This month's measured traffic per username; `None` where the meter has no total yet.
pub(crate) struct Traffic {
    updated_at: Value,
    month: Value,
    total: BTreeMap<String, Option<u64>>,
}

pub(crate) fn read_quota(raw: Option<&Value>) -> Option<Quota> {
    let raw = raw?;
    if raw.get("state")?.as_str()? != "read" {
        return None;
    }
    let observed_at = raw.get("observedAt")?.as_str()?.to_owned();
    let mut used = BTreeMap::new();
    for row in raw.get("users")?.as_array()? {
        let name = row.get("username")?.as_str()?;
        if used
            .insert(name.to_owned(), row.get("usedBytes")?.as_u64()?)
            .is_some()
        {
            return None;
        }
    }
    Some(Quota { observed_at, used })
}

pub(crate) fn read_traffic(raw: Option<&Value>) -> Option<Traffic> {
    let raw = raw?;
    if raw.get("state")?.as_str()? == "unavailable" {
        return None;
    }
    let mut total = BTreeMap::new();
    for row in raw.get("accounts")?.as_array()? {
        let name = row.get("username")?.as_str()?;
        total.insert(
            name.to_owned(),
            row.get("totalBytes").and_then(Value::as_u64),
        );
    }
    Some(Traffic {
        updated_at: raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        month: raw.get("month").cloned().unwrap_or(Value::Null),
        total,
    })
}

fn unavailable(unmeasured: usize) -> Value {
    json!({ "state": "unavailable", "bytes": null, "observedAt": null, "unmeasured": unmeasured })
}

/// `{disk, traffic}` for one account: bytes when its source lists it, null and unmeasured when not.
fn one(username: &str, quota: Option<&Quota>, traffic: Option<&Traffic>) -> Value {
    let disk = match quota {
        None => unavailable(1),
        Some(q) => {
            let bytes = q.used.get(username).copied();
            json!({ "state": "read", "bytes": bytes, "observedAt": q.observed_at,
                "unmeasured": usize::from(bytes.is_none()) })
        }
    };
    let traffic = match traffic {
        None => unavailable(1),
        Some(t) => {
            let bytes = t.total.get(username).copied().flatten();
            json!({ "state": "read", "bytes": bytes, "observedAt": t.updated_at,
                "unmeasured": usize::from(bytes.is_none()) })
        }
    };
    json!({ "disk": disk, "traffic": traffic })
}

/// Account id to `{disk, traffic}` for every listed `(id, username)`.
pub(crate) fn per_account(
    accounts: &[(String, String)],
    quota: Option<&Quota>,
    traffic: Option<&Traffic>,
) -> Map<String, Value> {
    accounts
        .iter()
        .map(|(id, username)| (id.clone(), one(username, quota, traffic)))
        .collect()
}

/// Reseller id to the totals of the accounts it owns; `accounts` holds `(owner id, username)`.
pub(crate) fn per_reseller(
    resellers: &[String],
    accounts: &[(Option<String>, String)],
    quota: Option<&Quota>,
    traffic: Option<&Traffic>,
) -> Map<String, Value> {
    resellers
        .iter()
        .map(|rid| {
            let owned: Vec<&str> = accounts
                .iter()
                .filter(|(owner, _)| owner.as_deref() == Some(rid.as_str()))
                .map(|(_, name)| name.as_str())
                .collect();
            let disk = match quota {
                None => unavailable(owned.len()),
                Some(q) => {
                    let seen: Vec<u64> = owned
                        .iter()
                        .filter_map(|n| q.used.get(*n).copied())
                        .collect();
                    json!({ "state": "read", "bytes": seen.iter().sum::<u64>(),
                        "observedAt": q.observed_at, "unmeasured": owned.len() - seen.len() })
                }
            };
            let mut sent = match traffic {
                None => unavailable(owned.len()),
                Some(t) => {
                    let seen: Vec<u64> = owned
                        .iter()
                        .filter_map(|n| t.total.get(*n).copied().flatten())
                        .collect();
                    json!({ "state": "read", "bytes": seen.iter().sum::<u64>(),
                        "observedAt": t.updated_at, "unmeasured": owned.len() - seen.len() })
                }
            };
            sent["month"] = traffic.map_or(Value::Null, |t| t.month.clone());
            (
                rid.clone(),
                json!({ "accounts": owned.len(), "disk": disk, "traffic": sent }),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota() -> Value {
        json!({ "state": "read", "reason": null, "observedAt": "2026-12-17T10:00:00Z",
            "users": [{ "username": "alice", "usedBytes": 4096 }, { "username": "bob", "usedBytes": 1024 }] })
    }

    fn traffic() -> Value {
        json!({ "state": "partial", "month": "2026-12", "updatedAt": "2026-12-17T09:00:00Z",
            "accounts": [{ "username": "alice", "totalBytes": 700 }, { "username": "bob", "totalBytes": null }] })
    }

    #[test]
    fn accounts_get_their_measured_bytes_and_unlisted_ones_are_unmeasured() {
        let (q, t) = (quota(), traffic());
        let (q, t) = (read_quota(Some(&q)), read_traffic(Some(&t)));
        let rows = [
            ("a1".to_owned(), "alice".to_owned()),
            ("a2".to_owned(), "bob".to_owned()),
            ("a3".to_owned(), "carol".to_owned()),
        ];
        let out = per_account(&rows, q.as_ref(), t.as_ref());
        assert_eq!(out["a1"]["disk"]["bytes"], json!(4096));
        assert_eq!(out["a1"]["traffic"]["bytes"], json!(700));
        assert_eq!(
            out["a2"]["traffic"],
            json!({ "state": "read", "bytes": null,
            "observedAt": "2026-12-17T09:00:00Z", "unmeasured": 1 })
        );
        assert_eq!(out["a3"]["disk"]["unmeasured"], json!(1));
    }

    #[test]
    fn an_unread_source_is_unavailable_never_zero() {
        let failed = json!({ "state": "unavailable", "reason": "quota_off", "observedAt": "x", "users": [] });
        assert!(read_quota(Some(&failed)).is_none());
        assert!(read_quota(None).is_none());
        let dup = json!({ "state": "read", "observedAt": "x",
            "users": [{ "username": "a", "usedBytes": 1 }, { "username": "a", "usedBytes": 2 }] });
        assert!(read_quota(Some(&dup)).is_none());
        let out = per_account(&[("a1".into(), "alice".into())], None, None);
        assert_eq!(out["a1"]["disk"]["state"], json!("unavailable"));
        assert_eq!(out["a1"]["traffic"]["bytes"], Value::Null);
    }

    #[test]
    fn resellers_total_only_the_accounts_they_own() {
        let (q, t) = (quota(), traffic());
        let (q, t) = (read_quota(Some(&q)), read_traffic(Some(&t)));
        let accounts = [
            (Some("r1".to_owned()), "alice".to_owned()),
            (Some("r1".to_owned()), "bob".to_owned()),
            (None, "carol".to_owned()),
        ];
        let out = per_reseller(
            &["r1".into(), "r2".into()],
            &accounts,
            q.as_ref(),
            t.as_ref(),
        );
        assert_eq!(out["r1"]["accounts"], json!(2));
        assert_eq!(out["r1"]["disk"]["bytes"], json!(5120));
        assert_eq!(out["r1"]["traffic"]["bytes"], json!(700));
        assert_eq!(out["r1"]["traffic"]["unmeasured"], json!(1));
        assert_eq!(out["r1"]["traffic"]["month"], json!("2026-12"));
        assert_eq!(out["r2"]["disk"]["bytes"], json!(0));
        let none = per_reseller(&["r1".into()], &accounts, None, None);
        assert_eq!(none["r1"]["disk"]["unmeasured"], json!(2));
    }
}
