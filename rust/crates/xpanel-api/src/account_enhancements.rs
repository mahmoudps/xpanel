//! Account enhancements (WHM): root defines flags and limits, assigns them to plans and accounts,
//! and gives resellers a per-enhancement cap on the direct account assignments they make. The
//! document lives in `server/enhancements.json`; the panel grants nothing from it, it is
//! saved entitlement data handed to lifecycle hooks.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

use crate::mail_filters::{invalid, is_revision};

const FILE: &str = "enhancements.json";
const MAX_DEFINITIONS: usize = 50;
const MAX_LABEL: usize = 80;
const MAX_VALUE: u64 = 1_000_000_000;
const MAX_TARGETS: usize = 5000;
const DOCUMENT_KEYS: [&str; 4] = [
    "definitions",
    "planAssignments",
    "accountAssignments",
    "resellerLimits",
];

fn empty() -> Value {
    json!({ "definitions": [], "planAssignments": {}, "accountAssignments": {}, "resellerLimits": {} })
}

fn revision(document: &Value) -> String {
    panel_config_revision("enhancements", document)
}

fn exact_keys(m: &Map<String, Value>, keys: &[&str]) -> bool {
    m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k))
}

fn is_id(s: &str) -> bool {
    s.len() <= 48
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_uuid(s: &str) -> bool {
    crate::routes::is_canonical_uuid(s)
}

fn count(v: &Value, what: &str) -> Result<u64> {
    v.as_u64().filter(|n| *n <= MAX_VALUE).ok_or_else(|| {
        invalid(format!(
            "{what} must be a whole number from 0 to {MAX_VALUE}"
        ))
    })
}

/// `(kind, min, max)` per enhancement id.
type Definitions = HashMap<String, (bool, u64, u64)>;

fn definition(raw: &Value) -> Result<(String, Value, bool, u64, u64)> {
    let m = raw
        .as_object()
        .filter(|m| exact_keys(m, &["id", "label", "kind", "min", "max"]))
        .ok_or_else(|| invalid("each enhancement needs exactly id, label, kind, min and max"))?;
    let id = m["id"].as_str().filter(|s| is_id(s)).ok_or_else(|| {
        invalid("an enhancement id is 1 to 48 lowercase letters, digits or hyphens and starts with a letter")
    })?;
    let label = m["label"]
        .as_str()
        .filter(|l| {
            !l.is_empty()
                && l.trim() == *l
                && l.chars().count() <= MAX_LABEL
                && !l.chars().any(|c| {
                    c.is_control()
                        || matches!(c, '<' | '>' | '\u{2028}' | '\u{2029}')
                        || ('\u{200b}'..='\u{200f}').contains(&c)
                        || ('\u{202a}'..='\u{202e}').contains(&c)
                        || ('\u{2066}'..='\u{2069}').contains(&c)
                })
        })
        .ok_or_else(|| {
            invalid(format!(
                "an enhancement label is 1 to {MAX_LABEL} characters of plain text"
            ))
        })?;
    match m["kind"].as_str() {
        Some("flag") => {
            if !m["min"].is_null() || !m["max"].is_null() {
                return Err(invalid("a flag enhancement has no minimum or maximum"));
            }
            Ok((
                id.to_owned(),
                json!({ "id": id, "label": label, "kind": "flag", "min": null, "max": null }),
                true,
                0,
                0,
            ))
        }
        Some("limit") => {
            let (min, max) = (
                count(&m["min"], "the minimum")?,
                count(&m["max"], "the maximum")?,
            );
            if min > max {
                return Err(invalid("the minimum must not exceed the maximum"));
            }
            Ok((
                id.to_owned(),
                json!({ "id": id, "label": label, "kind": "limit", "min": min, "max": max }),
                false,
                min,
                max,
            ))
        }
        _ => Err(invalid("an enhancement kind is flag or limit")),
    }
}

fn values(raw: &Value, defs: &Definitions, where_: &str) -> Result<Value> {
    let m = raw
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid(format!("{where_} must list at least one enhancement value")))?;
    let mut out = BTreeMap::new();
    for (id, value) in m {
        let (flag, min, max) = *defs.get(id).ok_or_else(|| {
            let mut e = invalid(format!("{where_} uses an undefined enhancement"));
            e.detail.insert(
                "enhancement".to_owned(),
                json!(id.chars().take(48).collect::<String>()),
            );
            e
        })?;
        if flag {
            if value != &Value::Bool(true) {
                return Err(invalid(format!("{where_}: a flag is assigned as true")));
            }
            out.insert(id.clone(), Value::Bool(true));
            continue;
        }
        let amount = count(value, &format!("{where_} {id}"))?;
        if amount < min || amount > max {
            return Err(invalid(format!(
                "{where_}: {id} must be between {min} and {max}"
            )));
        }
        out.insert(id.clone(), json!(amount));
    }
    Ok(json!(out))
}

fn targets(
    raw: &Value,
    what: &str,
    mut read: impl FnMut(&Value) -> Result<Value>,
) -> Result<Value> {
    let m = raw
        .as_object()
        .filter(|m| m.len() <= MAX_TARGETS)
        .ok_or_else(|| invalid(format!("{what} must be a bounded object keyed by identity")))?;
    let mut out = BTreeMap::new();
    for (target, value) in m {
        if !is_uuid(target) {
            return Err(invalid(format!("{what} must be keyed by identity")));
        }
        out.insert(target.clone(), read(value)?);
    }
    Ok(json!(out))
}

/// The strict document grammar: shape, bounds and references to defined enhancements.
fn parse_document(raw: &Map<String, Value>) -> Result<(Value, Definitions)> {
    if !exact_keys(raw, &DOCUMENT_KEYS) {
        return Err(invalid(
            "exactly definitions, planAssignments, accountAssignments and resellerLimits are required",
        ));
    }
    let list = raw["definitions"]
        .as_array()
        .filter(|a| a.len() <= MAX_DEFINITIONS)
        .ok_or_else(|| {
            invalid(format!(
                "at most {MAX_DEFINITIONS} enhancements can be defined"
            ))
        })?;
    let mut defs = Definitions::new();
    let mut definitions = Vec::with_capacity(list.len());
    for item in list {
        let (id, view, flag, min, max) = definition(item)?;
        if defs.insert(id, (flag, min, max)).is_some() {
            return Err(invalid("enhancement ids must be unique"));
        }
        definitions.push(view);
    }
    let plan_assignments = targets(&raw["planAssignments"], "plan assignments", |v| {
        values(v, &defs, "a plan assignment")
    })?;
    let account_assignments = targets(&raw["accountAssignments"], "account assignments", |v| {
        values(v, &defs, "an account assignment")
    })?;
    let reseller_limits = targets(&raw["resellerLimits"], "reseller limits", |v| {
        let m = v
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("a reseller limit lists at least one enhancement"))?;
        let mut out = BTreeMap::new();
        for (id, limit) in m {
            if !defs.contains_key(id) {
                return Err(invalid("a reseller limit uses an undefined enhancement"));
            }
            let limit = if limit.is_null() {
                Value::Null
            } else {
                json!(count(limit, "a reseller limit")?)
            };
            out.insert(id.clone(), limit);
        }
        Ok(json!(out))
    })?;
    Ok((
        json!({
            "definitions": definitions,
            "planAssignments": plan_assignments,
            "accountAssignments": account_assignments,
            "resellerLimits": reseller_limits,
        }),
        defs,
    ))
}

/// The saved document: `None` when nothing is saved, `Err` when the file does not read back as a
/// document this grammar wrote (it needs review before any change).
fn saved(store: &StateStore) -> Result<Option<Value>> {
    let Some(raw) = store.server_settings().read_value_if_exists(FILE)? else {
        return Ok(None);
    };
    let parsed = raw.as_object().map(parse_document);
    match parsed {
        Some(Ok((doc, _))) if doc == raw => Ok(Some(doc)),
        _ => Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            "the saved enhancements file requires review before it can be changed",
        )),
    }
}

struct Directory {
    plans: Vec<(String, String)>,
    /// `(id, username, planId, ownerId)`
    accounts: Vec<(String, String, String, Option<String>)>,
    resellers: Vec<(String, String)>,
}

fn directory(store: &StateStore) -> Result<Directory> {
    Ok(Directory {
        plans: store
            .list_plans(None)?
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect(),
        accounts: store
            .list_stored_accounts(None)?
            .into_iter()
            .map(|a| (a.id, a.username, a.plan_id, a.owner_id))
            .collect(),
        resellers: store
            .list_resellers()?
            .into_iter()
            .map(|r| (r.id, r.username))
            .collect(),
    })
}

/// Direct assignments the reseller's accounts hold, per enhancement.
fn reseller_usage(document: &Value, dir: &Directory, reseller: &str) -> BTreeMap<String, u64> {
    let mut usage = BTreeMap::new();
    for (id, _, _, owner) in &dir.accounts {
        if owner.as_deref() != Some(reseller) {
            continue;
        }
        if let Some(vals) = document["accountAssignments"][id].as_object() {
            for key in vals.keys() {
                *usage.entry(key.clone()).or_insert(0) += 1;
            }
        }
    }
    usage
}

/// Directory references and reseller caps; a cap of 0 means the reseller's accounts may not hold it.
fn assert_against_directory(document: &Value, dir: &Directory) -> Result<()> {
    let plans: HashSet<&str> = dir.plans.iter().map(|p| p.0.as_str()).collect();
    let accounts: HashSet<&str> = dir.accounts.iter().map(|a| a.0.as_str()).collect();
    let resellers: HashSet<&str> = dir.resellers.iter().map(|r| r.0.as_str()).collect();
    let keys = |k: &str| {
        document[k]
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    };
    let mut missing: Vec<String> = keys("planAssignments")
        .into_iter()
        .filter(|id| !plans.contains(id.as_str()))
        .collect();
    missing.extend(
        keys("accountAssignments")
            .into_iter()
            .filter(|id| !accounts.contains(id.as_str())),
    );
    missing.extend(
        keys("resellerLimits")
            .into_iter()
            .filter(|id| !resellers.contains(id.as_str())),
    );
    if !missing.is_empty() {
        missing.truncate(10);
        let mut e = invalid("assignments name plans, accounts or resellers that no longer exist");
        e.detail.insert("missing".to_owned(), json!(missing));
        return Err(e);
    }
    if let Some(limits) = document["resellerLimits"].as_object() {
        for (reseller, caps) in limits {
            let usage = reseller_usage(document, dir, reseller);
            for (id, limit) in caps.as_object().into_iter().flatten() {
                let used = usage.get(id).copied().unwrap_or(0);
                if let Some(limit) = limit.as_u64().filter(|l| used > *l) {
                    let mut e = XpanelError::new(
                        ErrorCode::LimitExceeded,
                        format!(
                            "the reseller's accounts hold {id} {used} times; its limit is {limit}"
                        ),
                    );
                    e.detail.insert("enhancement".to_owned(), json!(id));
                    e.detail.insert("limit".to_owned(), json!(limit));
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

fn expected_revision(body: &Map<String, Value>) -> Result<&str> {
    body.get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| is_revision(r))
        .ok_or_else(|| invalid("the observed enhancements revision is required"))
}

fn check_revision(current: &Value, expected: &str) -> Result<()> {
    if revision(current) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "enhancements changed since they were read; reload before saving",
        ));
    }
    Ok(())
}

/// `GET /api/server/account-enhancements` for root, `GET /api/accounts/enhancements` for a
/// reseller (what it may assign and its accounts' values).
pub(crate) fn view(store: &StateStore, reseller_id: Option<&str>) -> Result<Value> {
    let (state, document) = match saved(store) {
        Ok(Some(doc)) => ("saved", doc),
        Ok(None) => ("default", empty()),
        Err(_) => ("invalid", empty()),
    };
    let dir = directory(&store.live())?;
    let rev = revision(&document);
    if let Some(rid) = reseller_id {
        let limits = document["resellerLimits"]
            .get(rid)
            .cloned()
            .unwrap_or_else(|| json!({}));
        let definitions: Vec<Value> = document["definitions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["id"].as_str().is_some_and(|id| limits.get(id).is_some()))
            .cloned()
            .collect();
        let accounts: Vec<Value> = dir
            .accounts
            .iter()
            .filter(|a| a.3.as_deref() == Some(rid))
            .map(|(id, username, _, _)| {
                json!({
                    "id": id,
                    "username": username,
                    "values": document["accountAssignments"].get(id).cloned().unwrap_or_else(|| json!({})),
                })
            })
            .collect();
        return Ok(json!({
            "revision": rev,
            "definitions": definitions,
            "limits": limits,
            "usage": reseller_usage(&document, &dir, rid),
            "accounts": accounts,
        }));
    }
    Ok(json!({
        "state": state,
        "revision": rev,
        "document": document,
        "directory": {
            "plans": dir.plans.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
            "accounts": dir.accounts.iter().map(|(id, username, plan, owner)| {
                json!({ "id": id, "username": username, "planId": plan, "ownerId": owner })
            }).collect::<Vec<_>>(),
            "resellers": dir.resellers.iter().map(|(id, username)| json!({ "id": id, "username": username })).collect::<Vec<_>>(),
        },
        // Saved entitlements for lifecycle hooks; the panel itself grants nothing from them.
        "application": { "enforced": false, "resellerAssignment": true },
    }))
}

/// What an account holds: its plan's values, replaced by its own. Null when the saved document
/// cannot be verified, so a hook never takes it for "none".
pub(crate) fn effective(store: &StateStore, account_id: &str, plan_id: &str) -> Value {
    let Ok(document) = saved(store).map(|d| d.unwrap_or_else(empty)) else {
        return Value::Null;
    };
    let mut held = Map::new();
    for values in [
        &document["planAssignments"][plan_id],
        &document["accountAssignments"][account_id],
    ] {
        held.extend(values.as_object().cloned().unwrap_or_default());
    }
    Value::Object(held)
}

/// Root replaces the whole document under the observed revision.
pub(crate) fn put_document(store: &StateStore, body: &Value) -> Result<Value> {
    let body = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    let expected = expected_revision(body)?;
    let mut rest = body.clone();
    rest.remove("expectedRevision");
    let (document, _) = parse_document(&rest)?;
    let current = saved(store)?.unwrap_or_else(empty);
    check_revision(&current, expected)?;
    assert_against_directory(&document, &directory(store)?)?;
    store.server_settings().write_json(FILE, &document)?;
    view(store, None)
}

/// One account's assignment (`value: null` removes it). A reseller assigns only what root gave it
/// a limit for, and only up to that limit.
pub(crate) fn assign(
    store: &StateStore,
    reseller_id: Option<&str>,
    account_id: &str,
    body: &Value,
) -> Result<Value> {
    let body = body
        .as_object()
        .filter(|m| exact_keys(m, &["enhancement", "value", "expectedRevision"]))
        .ok_or_else(|| invalid("exactly enhancement, value and expectedRevision are required"))?;
    let expected = expected_revision(body)?;
    let id = body["enhancement"]
        .as_str()
        .ok_or_else(|| invalid("exactly enhancement, value and expectedRevision are required"))?;
    let mut document = saved(store)?.unwrap_or_else(empty);
    check_revision(&document, expected)?;
    let raw = document
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("the saved enhancements are not a document"))?;
    let (_, defs) = parse_document(&raw)?;
    if !defs.contains_key(id) {
        return Err(invalid("this enhancement is not defined"));
    }
    let dir = directory(store)?;
    let mut account_values = document["accountAssignments"]
        .get(account_id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let value = &body["value"];
    if value.is_null() {
        account_values.remove(id);
    } else {
        if let Some(rid) = reseller_id {
            let limit = document["resellerLimits"]
                .get(rid)
                .and_then(|l| l.get(id))
                .ok_or_else(|| {
                    let mut e = XpanelError::new(
                        ErrorCode::Forbidden,
                        "root has not given this reseller the enhancement",
                    );
                    e.detail
                        .insert("reason".to_owned(), json!("enhancement_not_granted"));
                    e
                })?;
            if let Some(limit) = limit.as_u64() {
                let held = dir
                    .accounts
                    .iter()
                    .filter(|a| {
                        a.3.as_deref() == Some(rid)
                            && a.0 != account_id
                            && document["accountAssignments"][&a.0].get(id).is_some()
                    })
                    .count() as u64;
                if held + 1 > limit {
                    let mut e = XpanelError::new(
                        ErrorCode::LimitExceeded,
                        format!("the limit for {id} is {limit}"),
                    );
                    e.detail.insert("enhancement".to_owned(), json!(id));
                    e.detail.insert("limit".to_owned(), json!(limit));
                    return Err(e);
                }
            }
        }
        let checked = values(&json!({ id: value }), &defs, "the assignment")?;
        account_values.insert(id.to_owned(), checked[id].clone());
    }
    let assignments = document["accountAssignments"]
        .as_object_mut()
        .ok_or_else(|| invalid("the saved enhancements are not a document"))?;
    if account_values.is_empty() {
        assignments.remove(account_id);
    } else {
        assignments.insert(account_id.to_owned(), Value::Object(account_values));
    }
    assert_against_directory(&document, &dir)?;
    store.server_settings().write_json(FILE, &document)?;
    Ok(json!({
        "revision": revision(&document),
        "values": document["accountAssignments"].get(account_id).cloned().unwrap_or_else(|| json!({})),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Map<String, Value> {
        json!({
            "definitions": [
                { "id": "backup", "label": "Backups", "kind": "flag", "min": null, "max": null },
                { "id": "sites", "label": "Sites", "kind": "limit", "min": 1, "max": 10 },
            ],
            "planAssignments": {},
            "accountAssignments": { "00000000-0000-4000-8000-000000000001": { "sites": 3 } },
            "resellerLimits": {},
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn grammar_accepts_bounded_documents_and_refuses_the_rest() {
        let (parsed, defs) = parse_document(&doc()).unwrap();
        assert_eq!(
            parsed["accountAssignments"]["00000000-0000-4000-8000-000000000001"]["sites"],
            3
        );
        assert_eq!(defs["sites"], (false, 1, 10));
        for (path, bad) in [
            ("/definitions/0/kind", json!("toggle")),
            ("/definitions/1/min", json!(20)),
            ("/definitions/0/label", json!("<b>x</b>")),
            (
                "/accountAssignments/00000000-0000-4000-8000-000000000001/sites",
                json!(11),
            ),
            (
                "/accountAssignments/00000000-0000-4000-8000-000000000001",
                json!({ "backup": false }),
            ),
        ] {
            let mut v = Value::Object(doc());
            *v.pointer_mut(path).unwrap_or_else(|| panic!("{path}")) = bad;
            assert!(parse_document(v.as_object().unwrap()).is_err(), "{path}");
        }
        let mut extra = doc();
        extra.insert("other".to_owned(), json!(1));
        assert!(parse_document(&extra).is_err());
    }
}
