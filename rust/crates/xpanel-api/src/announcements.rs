//! Server announcements (`/api/server/announcements`): root writes bilingual notices addressed
//! to all accounts, one plan, one reseller's accounts or named accounts; an account owner sees
//! the live ones addressed to it (`/api/account/announcements`). Saved in
//! `server/accounts/announcements.json`; every change is checked against the read revision. An
//! archived one leaves every account and stays in the list; a deleted one is gone.

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{StateStore, WriterLease, format_iso_utc};

const REL: &str = "accounts/announcements.json";
const SEVERITIES: [&str; 3] = ["info", "warning", "maintenance"];
const TITLE_MAX: usize = 140;
const BODY_MAX: usize = 2000;
const USERNAMES_MAX: usize = 100;
const ACTIVE_MAX: usize = 50;
const RECORDS_MAX: usize = 100;
const INPUT_KEYS: [&str; 7] = [
    "audience",
    "body",
    "endsAt",
    "expectedRevision",
    "severity",
    "startsAt",
    "title",
];

/// One change of the announcements list.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    Create,
    Update(&'a str),
    Archive(&'a str),
    Delete(&'a str),
}

fn invalid(message: impl Into<String>) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

fn refused(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

fn exact_keys(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

fn is_uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|u| u.hyphenated().to_string() == s)
}

fn is_username(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=16).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// C0/C1 controls (line feed only in bodies), bidi embedding, override and isolate controls,
/// and markup brackets are refused.
fn forbidden(c: char) -> bool {
    (c.is_control() && c != '\n')
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
        || c == '<'
        || c == '>'
}

fn text_of(v: Option<&Value>, what: &str, max: usize, multiline: bool) -> Result<String> {
    let raw = v
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{what} is required")))?;
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    let len = text.chars().count();
    if len == 0 || len > max {
        return Err(invalid(format!("{what} must be 1 to {max} characters")));
    }
    if text.chars().any(forbidden) || (!multiline && text.contains('\n')) {
        return Err(invalid(format!(
            "{what} must be plain text without HTML or control characters"
        )));
    }
    Ok(text.to_owned())
}

fn localized_of(v: Option<&Value>, what: &str, max: usize, multiline: bool) -> Result<Value> {
    let obj = v
        .and_then(Value::as_object)
        .filter(|o| exact_keys(o, &["ar", "en"]))
        .ok_or_else(|| invalid(format!("{what} needs English and Arabic text")))?;
    Ok(json!({
        "en": text_of(obj.get("en"), &format!("English {what}"), max, multiline)?,
        "ar": text_of(obj.get("ar"), &format!("Arabic {what}"), max, multiline)?,
    }))
}

/// A UTC time written `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn stamp_of(s: &str) -> Option<OffsetDateTime> {
    let b = s.as_bytes();
    let shape = b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    shape.then(|| OffsetDateTime::parse(s, &Rfc3339).ok())?
}

fn time_of(v: Option<&Value>, what: &str) -> Result<Option<OffsetDateTime>> {
    match v {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => stamp_of(s).map(Some).ok_or_else(|| {
            invalid(format!(
                "{what} must be a UTC time such as 2026-11-01T09:00:00.000Z, or null"
            ))
        }),
        _ => Err(invalid(format!(
            "{what} must be a UTC time such as 2026-11-01T09:00:00.000Z, or null"
        ))),
    }
}

fn audience_of(v: Option<&Value>) -> Result<Value> {
    let bad = || {
        invalid(format!(
            "audience must be all accounts, one plan, one reseller, or 1 to {USERNAMES_MAX} different account usernames"
        ))
    };
    let obj = v.and_then(Value::as_object).ok_or_else(bad)?;
    let uuid_at = |key: &str| obj.get(key).and_then(Value::as_str).filter(|s| is_uuid(s));
    match obj.get("kind").and_then(Value::as_str) {
        Some("all") if exact_keys(obj, &["kind"]) => Ok(json!({ "kind": "all" })),
        Some("plan") if exact_keys(obj, &["kind", "planId"]) => uuid_at("planId")
            .map(|id| json!({ "kind": "plan", "planId": id }))
            .ok_or_else(bad),
        Some("reseller") if exact_keys(obj, &["kind", "resellerId"]) => uuid_at("resellerId")
            .map(|id| json!({ "kind": "reseller", "resellerId": id }))
            .ok_or_else(bad),
        Some("accounts") if exact_keys(obj, &["kind", "usernames"]) => {
            let names: Vec<&str> = obj["usernames"]
                .as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|n| n.as_str().filter(|s| is_username(s)).ok_or_else(bad))
                .collect::<Result<_>>()?;
            let distinct: std::collections::BTreeSet<&&str> = names.iter().collect();
            if names.is_empty() || names.len() > USERNAMES_MAX || distinct.len() != names.len() {
                return Err(bad());
            }
            Ok(json!({ "kind": "accounts", "usernames": names }))
        }
        _ => Err(bad()),
    }
}

/// The fields a root writes: title, body, severity, audience, startsAt, endsAt.
fn fields_of(obj: &Map<String, Value>) -> Result<Map<String, Value>> {
    let severity = obj
        .get("severity")
        .and_then(Value::as_str)
        .filter(|s| SEVERITIES.contains(s))
        .ok_or_else(|| invalid("severity must be info, warning or maintenance"))?;
    let starts = time_of(obj.get("startsAt"), "startsAt")?;
    let ends = time_of(obj.get("endsAt"), "endsAt")?;
    if let (Some(s), Some(e)) = (starts, ends)
        && e <= s
    {
        return Err(invalid("the end must be after the start"));
    }
    let mut out = Map::new();
    out.insert(
        "title".into(),
        localized_of(obj.get("title"), "title", TITLE_MAX, false)?,
    );
    out.insert(
        "body".into(),
        localized_of(obj.get("body"), "body", BODY_MAX, true)?,
    );
    out.insert("severity".into(), json!(severity));
    out.insert("audience".into(), audience_of(obj.get("audience"))?);
    out.insert("startsAt".into(), obj["startsAt"].clone());
    out.insert("endsAt".into(), obj["endsAt"].clone());
    Ok(out)
}

/// A saved record, or `None` when it does not read back as one this module wrote.
fn record_of(raw: &Value) -> Option<Map<String, Value>> {
    let obj = raw.as_object()?;
    let fields = fields_of(obj).ok()?;
    let id = obj.get("id")?.as_str().filter(|s| is_uuid(s))?;
    let status = obj
        .get("status")?
        .as_str()
        .filter(|s| matches!(*s, "active" | "archived"))?;
    if fields["title"] != obj["title"] || fields["body"] != obj["body"] {
        return None;
    }
    let mut out = fields;
    out.insert("id".into(), json!(id));
    out.insert("status".into(), json!(status));
    for key in ["createdAt", "updatedAt"] {
        stamp_of(obj.get(key)?.as_str()?)?;
        out.insert(key.into(), obj[key].clone());
    }
    for key in ["createdBy", "updatedBy"] {
        out.insert(key.into(), json!(obj.get(key)?.as_str()?));
    }
    Some(out)
}

type Notices = Vec<Map<String, Value>>;

/// The saved list, newest first; `None` when the file is not a list this module wrote.
fn saved_list(raw: Option<&Value>) -> Option<Notices> {
    let Some(raw) = raw else {
        return Some(Vec::new());
    };
    let items = raw.get("announcements")?.as_array()?;
    if items.len() > RECORDS_MAX {
        return None;
    }
    items.iter().map(record_of).collect()
}

fn time_at(record: &Map<String, Value>, key: &str) -> Option<OffsetDateTime> {
    record.get(key).and_then(Value::as_str).and_then(stamp_of)
}

fn phase(record: &Map<String, Value>, now: OffsetDateTime) -> &'static str {
    if record["status"] == "archived" {
        "archived"
    } else if time_at(record, "startsAt").is_some_and(|s| s > now) {
        "scheduled"
    } else if time_at(record, "endsAt").is_some_and(|e| e <= now) {
        "ended"
    } else {
        "live"
    }
}

fn revision(raw: Option<&Value>) -> String {
    panel_config_revision("announcements", raw.unwrap_or(&Value::Null))
}

fn read(store: &StateStore) -> Result<Option<Value>> {
    store.server_settings().read_value_if_exists(REL)
}

fn view_of(store: &StateStore, raw: Option<&Value>, now: OffsetDateTime) -> Result<Value> {
    let list = saved_list(raw);
    let state = match (raw, &list) {
        (None, _) => "default",
        (Some(_), Some(_)) => "saved",
        (Some(_), None) => "invalid",
    };
    let announcements: Vec<Value> = list
        .unwrap_or_default()
        .into_iter()
        .map(|mut r| {
            r.insert("phase".into(), json!(phase(&r, now)));
            Value::Object(r)
        })
        .collect();
    let plans: Vec<Value> = store
        .list_plans(None)?
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    let resellers: Vec<Value> = store
        .list_resellers()?
        .into_iter()
        .map(|r| json!({ "id": r.id, "username": r.username }))
        .collect();
    Ok(json!({
        "state": state,
        "revision": revision(raw),
        "announcements": announcements,
        "choices": { "plans": plans, "resellers": resellers },
    }))
}

/// `GET /api/server/announcements`.
pub fn view(store: &StateStore) -> Result<Value> {
    view_of(store, read(store)?.as_ref(), OffsetDateTime::now_utc())
}

fn assert_audience_known(store: &StateStore, audience: &Value) -> Result<()> {
    match audience["kind"].as_str() {
        Some("plan") => {
            if !store
                .list_plans(None)?
                .iter()
                .any(|p| audience["planId"] == p.id.as_str())
            {
                return Err(invalid("the selected plan does not exist"));
            }
        }
        Some("reseller") => {
            if !store
                .list_resellers()?
                .iter()
                .any(|r| audience["resellerId"] == r.id.as_str())
            {
                return Err(invalid("the selected reseller does not exist"));
            }
        }
        Some("accounts") => {
            let known: Vec<String> = store
                .list_stored_accounts(None)?
                .into_iter()
                .map(|a| a.username)
                .collect();
            let missing: Vec<&str> = audience["usernames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|n| !known.iter().any(|k| k == n))
                .take(10)
                .collect();
            if !missing.is_empty() {
                let mut e = invalid(format!(
                    "these accounts do not exist: {}",
                    missing.join(", ")
                ));
                e.detail.insert("missing".into(), json!(missing));
                return Err(e);
            }
        }
        _ => {}
    }
    Ok(())
}

/// One create, update, archive or delete against the read revision. Answers the new view and the id
/// it changed.
pub fn change(store: &StateStore, actor: &str, change: Change<'_>, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    let now = OffsetDateTime::now_utc();
    let fields = match change {
        Change::Archive(_) | Change::Delete(_) => {
            if !exact_keys(obj, &["expectedRevision"]) {
                return Err(invalid(
                    "only the observed announcements revision is accepted",
                ));
            }
            None
        }
        Change::Create | Change::Update(_) => {
            if !exact_keys(obj, &INPUT_KEYS) {
                return Err(invalid(
                    "exactly title, body, severity, audience, startsAt, endsAt and expectedRevision are required",
                ));
            }
            let fields = fields_of(obj)?;
            if time_at(&fields, "endsAt").is_some_and(|e| e <= now) {
                return Err(invalid("the end must be in the future"));
            }
            Some(fields)
        }
    };
    let expected = obj
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("the observed announcements revision is required"))?;

    let mut lease = store.acquire_writer_lease()?;
    let raw = read(store)?;
    if revision(raw.as_ref()) != expected {
        return Err(refused(
            ErrorCode::Conflict,
            "announcements changed since they were read; reload before saving",
        ));
    }
    let mut list = saved_list(raw.as_ref()).ok_or_else(|| {
        refused(
            ErrorCode::PreconditionFailed,
            "the saved announcements require review before they can be changed",
        )
    })?;
    if let Some(f) = &fields {
        assert_audience_known(store, &f["audience"])?;
    }
    let stamp = format_iso_utc(now);
    let changed = match change {
        Change::Create => {
            if list.iter().filter(|r| r["status"] == "active").count() >= ACTIVE_MAX {
                return Err(invalid(format!(
                    "at most {ACTIVE_MAX} announcements can be active; archive one first"
                )));
            }
            let id = Uuid::new_v4().to_string();
            let mut record = fields.unwrap_or_default();
            record.insert("id".into(), json!(id));
            record.insert("status".into(), json!("active"));
            record.insert("createdAt".into(), json!(stamp));
            record.insert("createdBy".into(), json!(actor));
            record.insert("updatedAt".into(), json!(stamp));
            record.insert("updatedBy".into(), json!(actor));
            list.insert(0, record);
            // Active records are capped above, so the oldest archived one is always dropped.
            while list.len() > RECORDS_MAX {
                match list.iter().rposition(|r| r["status"] == "archived") {
                    Some(at) => list.remove(at),
                    None => break,
                };
            }
            id
        }
        Change::Delete(id) => {
            let count = list.len();
            list.retain(|r| r["id"] != id);
            if list.len() == count {
                return Err(refused(ErrorCode::NotFound, "announcement not found"));
            }
            id.to_owned()
        }
        Change::Update(id) | Change::Archive(id) => {
            let record = list
                .iter_mut()
                .find(|r| r["id"] == id)
                .ok_or_else(|| refused(ErrorCode::NotFound, "announcement not found"))?;
            if record["status"] == "archived" {
                return Err(refused(ErrorCode::Conflict, "the announcement is archived"));
            }
            match fields {
                Some(f) => record.extend(f),
                None => {
                    record.insert("status".into(), json!("archived"));
                }
            }
            record.insert("updatedAt".into(), json!(stamp));
            record.insert("updatedBy".into(), json!(actor));
            id.to_owned()
        }
    };
    let next = json!({ "announcements": list });
    store
        .server_settings()
        .write_json_under(&mut lease, REL, &next)?;
    lease.release()?;
    let mut out = view_of(store, Some(&next), now)?;
    out["changed"] = json!(changed);
    Ok(out)
}

/// Listing and dismissing use the same audience and schedule checks.
fn addressed_notices(store: &StateStore, account_id: &str) -> Result<(String, Notices)> {
    let account = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| refused(ErrorCode::NotFound, "account not found"))?;
    let list = saved_list(read(store)?.as_ref()).ok_or_else(|| {
        refused(
            ErrorCode::ServiceUnavailable,
            "announcements could not be verified",
        )
    })?;
    let now = OffsetDateTime::now_utc();
    let addressed = |a: &Value| match a["kind"].as_str() {
        Some("all") => true,
        Some("plan") => a["planId"] == account.plan_id.as_str(),
        Some("reseller") => account
            .owner_id
            .as_deref()
            .is_some_and(|o| a["resellerId"] == o),
        Some("accounts") => a["usernames"]
            .as_array()
            .is_some_and(|n| n.iter().any(|u| u == account.username.as_str())),
        _ => false,
    };
    let path = xpanel_state::paths::account_setting(
        &account.username,
        xpanel_state::paths::AccountSetting::AnnouncementDismissals,
    );
    let live = list
        .into_iter()
        .filter(|r| phase(r, now) == "live" && addressed(&r["audience"]))
        .collect();
    Ok((path, live))
}

fn dismissals(store: &StateStore, path: &str) -> Result<Vec<String>> {
    let Some(saved) = store.read_json_value(path)? else {
        return Ok(Vec::new());
    };
    let invalid = || {
        refused(
            ErrorCode::ServiceUnavailable,
            "announcements could not be verified",
        )
    };
    saved["dismissedIds"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|s| is_uuid(s))
                .map(str::to_owned)
                .ok_or_else(invalid)
        })
        .collect()
}

pub fn dismiss(store: &StateStore, account_id: &str, id: &str) -> Result<Value> {
    let mut lease = store.acquire_writer_lease()?;
    let (path, list) = addressed_notices(store, account_id)?;
    if !list.iter().any(|r| r["id"] == id) {
        return Err(refused(ErrorCode::NotFound, "announcement not found"));
    }
    let mut ids = dismissals(store, &path)?;
    if !ids.iter().any(|saved| saved == id) {
        ids.push(id.to_owned());
        xpanel_state::lock::write_setting_under(
            &mut lease,
            &path,
            &json!({ "dismissedIds": ids }),
            0o600,
        )?;
    }
    lease.release()?;
    Ok(json!({ "dismissedIds": ids }))
}

/// `GET /api/account/announcements`: the live announcements addressed to this account that it
/// has not dismissed, without their audience.
pub fn for_account(store: &StateStore, account_id: &str) -> Result<Value> {
    let (path, list) = addressed_notices(store, account_id)?;
    let ids = dismissals(store, &path)?;
    let items: Vec<Value> = list
        .iter()
        .filter(|r| !ids.iter().any(|id| r["id"] == *id))
        .map(|r| {
            json!({
                "id": r["id"], "severity": r["severity"], "title": r["title"], "body": r["body"],
                "startsAt": r["startsAt"], "endsAt": r["endsAt"],
            })
        })
        .collect();
    Ok(json!({ "announcements": items }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Map<String, Value> {
        json!({
            "title": { "en": " Maintenance ", "ar": "صيانة" },
            "body": { "en": "Line one\r\nLine two", "ar": "نص" },
            "severity": "maintenance",
            "audience": { "kind": "accounts", "usernames": ["alice", "bob"] },
            "startsAt": "2026-11-01T09:00:00.000Z",
            "endsAt": null,
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn dismissals_are_scoped_idempotent_and_keep_concurrent_changes() {
        use crate::transfer_runs::tests::{add_account, ready_for_accounts, scratch};
        use xpanel_state::paths::AccountSetting::AnnouncementDismissals;
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let alice = add_account(&store, "alice");
        let bob = add_account(&store, "bob");
        let publish = || {
            let mut fields = input();
            fields.insert(
                "audience".into(),
                json!({"kind":"accounts","usernames":["alice"]}),
            );
            fields.insert("startsAt".into(), json!("2020-01-01T00:00:00.000Z"));
            fields.insert(
                "expectedRevision".into(),
                view(&store).unwrap()["revision"].clone(),
            );
            let made = change(&store, "root", Change::Create, &Value::Object(fields)).unwrap();
            made["changed"].as_str().unwrap().to_owned()
        };
        let ids = [publish(), publish()];
        assert_eq!(
            dismiss(&store, &bob, &ids[0]).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert!(
            store
                .read_account_setting::<Value>(&bob, AnnouncementDismissals)
                .unwrap()
                .is_none()
        );
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            for id in &ids {
                threads.spawn(|| {
                    barrier.wait();
                    dismiss(&store, &alice, id).unwrap();
                });
            }
        });
        let again = dismiss(&store, &alice, &ids[0]).unwrap();
        assert_eq!(again["dismissedIds"].as_array().unwrap().len(), 2);
        assert_eq!(
            for_account(&store, &alice).unwrap()["announcements"],
            json!([])
        );
        let bad = json!({"dismissedIds":false});
        store
            .write_account_setting(&alice, AnnouncementDismissals, &bad)
            .unwrap();
        assert_eq!(
            dismiss(&store, &alice, &ids[0]).unwrap_err().code,
            ErrorCode::ServiceUnavailable
        );
        assert_eq!(
            store
                .read_account_setting::<Value>(&alice, AnnouncementDismissals)
                .unwrap(),
            Some(bad)
        );
    }

    #[test]
    fn fields_are_normalised_and_markup_or_bidi_controls_are_refused() {
        let f = fields_of(&input()).unwrap();
        assert_eq!(f["title"]["en"], "Maintenance");
        assert_eq!(f["body"]["en"], "Line one\nLine two");
        for (key, value) in [
            ("title", json!({ "en": "<b>x</b>", "ar": "x" })),
            ("title", json!({ "en": "a\u{202E}b", "ar": "x" })),
            ("title", json!({ "en": "two\nlines", "ar": "x" })),
            ("title", json!({ "en": "x" })),
            ("severity", json!("urgent")),
            ("startsAt", json!("2026-11-01T09:00:00Z")),
            (
                "audience",
                json!({ "kind": "accounts", "usernames": ["alice", "alice"] }),
            ),
            (
                "audience",
                json!({ "kind": "plan", "planId": "not-a-uuid" }),
            ),
        ] {
            let mut bad = input();
            bad.insert(key.into(), value.clone());
            assert!(fields_of(&bad).is_err(), "{key} {value}");
        }
        let mut reversed = input();
        reversed.insert("endsAt".into(), json!("2026-10-01T09:00:00.000Z"));
        assert!(fields_of(&reversed).is_err());
    }

    #[test]
    fn phase_follows_the_schedule() {
        let mut r = fields_of(&input()).unwrap();
        r.insert("status".into(), json!("active"));
        let at = |s: &str| stamp_of(s).unwrap();
        assert_eq!(phase(&r, at("2026-10-01T00:00:00.000Z")), "scheduled");
        assert_eq!(phase(&r, at("2026-12-01T00:00:00.000Z")), "live");
        r.insert("endsAt".into(), json!("2026-11-02T00:00:00.000Z"));
        assert_eq!(phase(&r, at("2026-12-01T00:00:00.000Z")), "ended");
        r.insert("status".into(), json!("archived"));
        assert_eq!(phase(&r, at("2026-11-01T10:00:00.000Z")), "archived");
    }
}
