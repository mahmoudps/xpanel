//! Saved staging records of an account (`paths::AccountSetting::Staging`): which domains have
//! a staging copy, in what state, and when it was promoted. The host work itself runs in the
//! agent (`/accounts/<username>/staging/<domainId>/<action>`); these records change only after
//! the agent answers.

use serde_json::{Value, json};
use xpanel_core::{DomainKind, ErrorCode, Result, XpanelError};
use xpanel_state::paths::AccountSetting;
use xpanel_state::server_settings::revision_of;
use xpanel_state::{Domain, StateStore, now_iso_utc};

const MAX_RECORDS: usize = 100;
const KEYS: [&str; 7] = [
    "createdAt",
    "createdBy",
    "domain",
    "domainId",
    "files",
    "promotedAt",
    "state",
];

const SETTING: AccountSetting = AccountSetting::Staging;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn is_stamp(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let b = s.as_bytes();
        b.len() == 24
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b'T',
                13 | 16 => *c == b':',
                19 => *c == b'.',
                23 => *c == b'Z',
                _ => c.is_ascii_digit(),
            })
    })
}

fn valid_record(item: &Value) -> bool {
    let Some(obj) = item.as_object() else {
        return false;
    };
    obj.len() == KEYS.len()
        && KEYS.iter().all(|k| obj.contains_key(*k))
        && obj["domainId"].as_str().is_some_and(is_uuid)
        && obj["domain"].as_str().is_some_and(|d| {
            (1..=253).contains(&d.len())
                && d.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        })
        && matches!(
            obj["state"].as_str(),
            Some("ready" | "incomplete" | "unknown")
        )
        && obj["files"].is_u64()
        && is_stamp(&obj["createdAt"])
        && obj["createdBy"]
            .as_str()
            .is_some_and(|u| (1..=64).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_graphic()))
        && (obj["promotedAt"].is_null() || is_stamp(&obj["promotedAt"]))
}

/// The saved file and its records; `null` is "nothing saved". Anything unreadable is refused so
/// no record is invented.
fn load(store: &StateStore, aid: &str) -> Result<(Value, Vec<Value>)> {
    let raw: Value = store
        .read_account_setting(aid, SETTING)?
        .unwrap_or(Value::Null);
    let records = match &raw {
        Value::Null => Vec::new(),
        Value::Array(items)
            if items.len() <= MAX_RECORDS
                && items.iter().all(valid_record)
                && items
                    .iter()
                    .map(|r| r["domainId"].as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == items.len() =>
        {
            items.clone()
        }
        _ => {
            return Err(unchanged(
                ErrorCode::ServiceUnavailable,
                "saved staging records could not be verified",
            ));
        }
    };
    Ok((raw, records))
}

/// Domains of the account that can be staged: owned, served, with their own document root.
fn eligible(store: &StateStore, aid: &str) -> Result<Vec<Domain>> {
    let mut domains: Vec<Domain> = store
        .list_domains(Some(aid))?
        .into_iter()
        .filter(|d| {
            d.account_id == aid
                && d.kind != DomainKind::Alias
                && d.redirect.is_none()
                && !d.suspended
        })
        .collect();
    domains.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(domains)
}

/// `GET /api/account/staging` (`StagingWorkspaceResponse`).
pub(crate) fn list(store: &StateStore, aid: &str) -> Result<Value> {
    let acc = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let (raw, records) = load(store, aid)?;
    let domains: Vec<Value> = eligible(store, aid)?
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.kind }))
        .collect();
    Ok(json!({
        "context": { "accountId": acc.id, "username": acc.username },
        "domains": domains,
        "records": records,
        "revision": revision_of(&raw),
        "capabilities": { "agent": true },
    }))
}

/// The records, their revision and the staged domain (`null` when it cannot be staged).
pub(crate) fn records(store: &StateStore, aid: &str, domain_id: &str) -> Result<Value> {
    let (raw, records) = load(store, aid)?;
    let domain = eligible(store, aid)?
        .into_iter()
        .find(|d| d.id == domain_id)
        .map(|d| json!({ "id": d.id, "name": d.name }));
    Ok(json!({ "records": records, "revision": revision_of(&raw), "domain": domain }))
}

/// Saves the record of one domain after the agent answered `action` with `outcome`, only while
/// the records still match `expectedRecordsRevision`.
pub(crate) fn record(store: &StateStore, actor: &str, params: &Value) -> Result<Value> {
    let text = |key: &str| {
        params[key]
            .as_str()
            .ok_or_else(|| unchanged(ErrorCode::Validation, &format!("{key} is required")))
    };
    let aid = text("accountId")?;
    let (domain_id, domain, action, outcome) = (
        text("domainId")?,
        text("domain")?,
        text("action")?,
        text("outcome")?,
    );
    let files = params["files"].as_u64().unwrap_or(0);
    let (raw, records) = load(store, aid)?;
    if revision_of(&raw) != text("expectedRecordsRevision")? {
        return Err(unchanged(
            ErrorCode::Conflict,
            "staging records changed since they were read; reload before continuing",
        ));
    }
    let at = now_iso_utc();
    let current = records.iter().find(|r| r["domainId"] == domain_id).cloned();
    let mut next: Vec<Value> = records
        .into_iter()
        .filter(|r| r["domainId"] != domain_id)
        .collect();
    let fresh = || {
        json!({ "domainId": domain_id, "domain": domain, "state": "unknown", "files": files,
            "createdAt": at, "createdBy": actor, "promotedAt": null })
    };
    match action {
        "discard" if outcome == "discarded" => {}
        "discard" => {
            let mut item = current.unwrap_or_else(fresh);
            item["state"] = json!("unknown");
            next.push(item);
        }
        "copy" => {
            let mut item = fresh();
            item["state"] = json!(match outcome {
                "copied" => "ready",
                "incomplete" => "incomplete",
                _ => "unknown",
            });
            next.push(item);
        }
        "promote" => {
            let mut item = current.unwrap_or_else(fresh);
            if outcome == "unknown" {
                item["state"] = json!("unknown");
            }
            if outcome == "promoted" {
                item["promotedAt"] = json!(at);
            }
            next.push(item);
        }
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                "action must be copy, promote or discard",
            ));
        }
    }
    let next = Value::Array(next);
    store.write_account_setting(aid, SETTING, &next)?;
    let (saved, _) = load(store, aid)?;
    if saved != next {
        let mut err = XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the staging record could not be verified",
        );
        err.detail.insert("stateChanged".to_owned(), json!(true));
        err.detail
            .insert("verificationRequired".to_owned(), json!(true));
        return Err(err);
    }
    Ok(json!({ "records": next, "recordsRevision": revision_of(&saved) }))
}

/// The agent reply must stay bound to this account and domain and carry a known outcome.
pub(crate) fn verified_reply(
    action: &str,
    value: &Value,
    account_id: &str,
    username: &str,
    domain: &Value,
) -> bool {
    let ctx = &value["context"];
    let count = |v: &Value| v.is_u64();
    let hex = |v: &Value| {
        v.as_str().is_some_and(|s| {
            s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    if ctx["accountId"] != account_id
        || ctx["username"] != username
        || ctx["domainId"] != domain["id"]
        || ctx["domain"] != domain["name"]
    {
        return false;
    }
    let side = |s: &Value| {
        s["path"].is_string() && count(&s["files"]) && count(&s["bytes"]) && count(&s["links"])
    };
    let verified = value["verificationRequired"].as_bool();
    match action {
        "review" => {
            side(&value["live"])
                && side(&value["staging"])
                && value["staging"]["exists"].is_boolean()
                && hex(&value["revision"])
                && value["rows"].as_array().is_some_and(|rows| {
                    rows.len() <= 1000
                        && rows.iter().all(|r| {
                            r["path"].is_string()
                                && matches!(r["change"].as_str(), Some("add" | "change" | "remove"))
                                && count(&r["bytes"])
                        })
                })
        }
        "discard" => matches!(
            (value["outcome"].as_str(), verified),
            (Some("discarded"), Some(false)) | (Some("unknown"), Some(true))
        ),
        "copy" => {
            verified.is_some()
                && matches!(
                    value["outcome"].as_str(),
                    Some("copied" | "incomplete" | "unknown")
                )
                && ["files", "copied", "failed", "notAttempted"]
                    .iter()
                    .all(|k| count(&value["counts"][*k]))
        }
        "promote" => {
            verified.is_some()
                && matches!(
                    value["outcome"].as_str(),
                    Some("promoted" | "incomplete" | "unknown")
                )
                && value["results"].as_array().is_some_and(|r| r.len() <= 1000)
                && value["counts"].is_object()
                && hex(&value["revision"])
        }
        _ => false,
    }
}
