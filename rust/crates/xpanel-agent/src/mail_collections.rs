//! The owner's collection settings (`/email/calendars-contacts`): each mailbox's calendars,
//! address books and task lists are its DAV collections, the ones devices sync, so a change here
//! reaches a phone. Only the choice of default collection is kept beside the store, in the
//! account's mail state.

use std::path::PathBuf;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::mail_calendar::{
    Collection, DavRequest, Session, account_sessions, invalid, kind_of, prop, read_store, refuse,
    xml_escape,
};
use crate::mail_contacts::ADDRESS_BOOK;
use crate::ports::AccountRecord;
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};

const LIMIT_ITEMS: usize = 50;
const LIMIT_CALENDARS: usize = 25;
const LIMIT_NAME: usize = 200;
const LIMIT_DESCRIPTION: usize = 500;
const CAL_DESCRIPTION: &str = "C:calendar-description";
const BOOK_DESCRIPTION: &str = "CR:addressbook-description";
const NAMESPACES: &str = "xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:CR=\"urn:ietf:params:xml:ns:carddav\"";

fn defaults_path(store: &FileDesiredStateStore, account_id: &str) -> PathBuf {
    crate::mail_ops::mail_state_root(store.root_dir())
        .join("accounts")
        .join(account_id)
        .join("collection-defaults.json")
}

/// Bounded one-line text without control or bidi override characters.
fn text_ok(v: &str, max: usize, empty: bool) -> bool {
    v.chars().count() <= max
        && (empty || !v.trim().is_empty())
        && v == v.trim()
        && !v.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
}

fn description(c: &Collection, kind: &str) -> String {
    let key = if kind == "addressbook" {
        BOOK_DESCRIPTION
    } else {
        CAL_DESCRIPTION
    };
    prop(c, key).unwrap_or("").to_owned()
}

fn name_of(c: &Collection) -> String {
    prop(c, "D:displayname").unwrap_or(&c.name).to_owned()
}

/// Address books or task lists sorted by name, with the saved default or the first one chosen.
fn listed(all: &[Collection], kind: &str, chosen: Option<&str>) -> Vec<Value> {
    let mut shown: Vec<&Collection> = all.iter().filter(|c| kind_of(c) == Some(kind)).collect();
    shown.sort_by_key(|c| name_of(c));
    shown.truncate(LIMIT_ITEMS);
    let selected = shown
        .iter()
        .find(|c| Some(c.name.as_str()) == chosen)
        .or_else(|| shown.iter().find(|c| c.name == ADDRESS_BOOK))
        .or(shown.first())
        .map(|c| c.name.clone());
    shown
        .iter()
        .map(|c| {
            json!({
                "id": c.name,
                "name": name_of(c),
                "description": description(c, kind),
                "isDefault": Some(&c.name) == selected.as_ref(),
                "removable": c.name != ADDRESS_BOOK,
            })
        })
        .collect()
}

fn mailbox_view(s: &Session, all: &[Collection], saved: &Value) -> Value {
    let calendars: Vec<Value> = all
        .iter()
        .filter(|c| kind_of(c) == Some("calendar"))
        .take(LIMIT_CALENDARS)
        .map(|c| json!({ "id": c.name, "name": name_of(c), "description": description(c, "calendar") }))
        .collect();
    let entry = &saved["mailboxes"][&s.mailbox];
    // settings saved for an earlier mailbox with the same address are not carried over
    let entry = if entry["serviceUserId"] == s.principal.as_str() {
        entry.clone()
    } else {
        Value::Null
    };
    let default_calendar = entry["defaultCalendar"]
        .as_str()
        .filter(|d| calendars.iter().any(|c| c["id"] == *d));
    let current = json!({
        "defaultCalendar": default_calendar,
        "calendars": calendars,
        "addressBooks": listed(all, "addressbook", entry["defaultAddressBook"].as_str()),
        "taskLists": listed(all, "tasks", entry["defaultTaskList"].as_str()),
    });
    let revision = sha256_hex(
        json!(["mailx-collections", s.principal, current])
            .to_string()
            .as_bytes(),
    );
    let mut view = json!({ "mailbox": s.mailbox, "revision": revision });
    if let (Some(v), Some(c)) = (view.as_object_mut(), current.as_object()) {
        v.extend(c.clone());
    }
    view
}

async fn workspace(sessions: &[Session], account: &AccountRecord, saved: &Value) -> Value {
    let mut mailboxes = Vec::with_capacity(sessions.len());
    for s in sessions {
        mailboxes.push(match read_store(&s.user, &s.principal).await {
            Ok(all) => mailbox_view(s, &all, saved),
            Err(e) => json!({
                "mailbox": s.mailbox,
                "refused": e.detail.get("reason").cloned().unwrap_or(json!("dav_store_unavailable")),
            }),
        });
    }
    json!({
        "context": { "account": account.account.username },
        "mailboxes": mailboxes,
        "limits": { "items": LIMIT_ITEMS, "calendars": LIMIT_CALENDARS,
            "description": LIMIT_DESCRIPTION, "name": LIMIT_NAME },
        "application": { "status": "dav_store", "davServed": true },
    })
}

/// A requested address book or task list: `id` is null for a new collection.
struct Requested {
    id: Option<String>,
    name: String,
    description: String,
    default: bool,
}

fn requested(raw: Option<&Value>, saved: &[Value], field: &str) -> Result<Vec<Requested>> {
    let bad = || {
        xpanel_err_detail(
            ErrorCode::Validation,
            format!("invalid collection field: {field}"),
            &[("stateChanged", json!(false)), ("field", json!(field))],
        )
    };
    let list = raw
        .and_then(Value::as_array)
        .filter(|l| l.len() <= LIMIT_ITEMS)
        .ok_or_else(bad)?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let m = item.as_object().ok_or_else(bad)?;
        if m.get("color").is_some_and(|c| !c.is_null()) {
            return Err(xpanel_err_detail(
                ErrorCode::LimitExceeded,
                "color is only supported for calendars",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("COLOR_NOT_SUPPORTED")),
                ],
            ));
        }
        let keys = ["id", "name", "description", "isDefault"];
        if m.len() != keys.len() || keys.iter().any(|k| !m.contains_key(*k)) {
            return Err(bad());
        }
        let name = m["name"].as_str().filter(|v| text_ok(v, LIMIT_NAME, false));
        let desc = m["description"]
            .as_str()
            .filter(|v| text_ok(v, LIMIT_DESCRIPTION, true));
        let id = match &m["id"] {
            Value::Null => None,
            Value::String(id) if saved.iter().any(|s| s["id"] == id.as_str()) => Some(id.clone()),
            _ => return Err(bad()),
        };
        let (Some(name), Some(desc), Some(default)) = (name, desc, m["isDefault"].as_bool()) else {
            return Err(bad());
        };
        out.push(Requested {
            id,
            name: name.to_owned(),
            description: desc.to_owned(),
            default,
        });
    }
    let names: std::collections::BTreeSet<String> =
        out.iter().map(|r| r.name.to_lowercase()).collect();
    let ids: Vec<&String> = out.iter().filter_map(|r| r.id.as_ref()).collect();
    let unique_ids: std::collections::BTreeSet<&&String> = ids.iter().collect();
    if names.len() != out.len()
        || unique_ids.len() != ids.len()
        || (!out.is_empty() && out.iter().filter(|r| r.default).count() != 1)
    {
        return Err(bad());
    }
    Ok(out)
}

fn props_update(props: &[(&str, &str)]) -> String {
    let p: String = props
        .iter()
        .map(|(k, v)| format!("<{k}>{}</{k}>", xml_escape(v)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:propertyupdate {NAMESPACES}><D:set><D:prop>{p}</D:prop></D:set></D:propertyupdate>"
    )
}

async fn send(
    s: &Session,
    method: &'static str,
    collection: &str,
    body: Option<String>,
    ok: &[u16],
) -> Result<()> {
    s.send(
        DavRequest {
            method,
            path: s.path(collection, None),
            body: body.map(|b| (b, "application/xml")),
            if_match: None,
            if_none_match: false,
        },
        ok,
    )
    .await
    .map(|_| ())
}

/// Creates, renames and deletes the collections of one kind; returns the chosen default.
async fn apply_kind(
    s: &Session,
    kind: &str,
    wanted: &[Requested],
    existing: &[Value],
) -> Result<Option<String>> {
    let key = if kind == "addressbook" {
        BOOK_DESCRIPTION
    } else {
        CAL_DESCRIPTION
    };
    let mut chosen = None;
    for item in wanted {
        let id = match &item.id {
            Some(id) => {
                let prev = existing.iter().find(|e| e["id"] == id.as_str());
                if prev.is_some_and(|p| {
                    p["name"] != item.name.as_str() || p["description"] != item.description.as_str()
                }) {
                    let xml =
                        props_update(&[("D:displayname", &item.name), (key, &item.description)]);
                    send(s, "PROPPATCH", id, Some(xml), &[207]).await?;
                }
                id.clone()
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let props = format!(
                    "<D:displayname>{}</D:displayname><{key}>{}</{key}>",
                    xml_escape(&item.name),
                    xml_escape(&item.description)
                );
                let (method, xml) = if kind == "addressbook" {
                    (
                        "MKCOL",
                        format!(
                            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:mkcol {NAMESPACES}><D:set><D:prop><D:resourcetype><D:collection/><CR:addressbook/></D:resourcetype>{props}</D:prop></D:set></D:mkcol>"
                        ),
                    )
                } else {
                    (
                        "MKCALENDAR",
                        format!(
                            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<C:mkcalendar {NAMESPACES}><D:set><D:prop>{props}<C:supported-calendar-component-set><C:comp name=\"VTODO\"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"
                        ),
                    )
                };
                send(s, method, &id, Some(xml), &[201]).await?;
                id
            }
        };
        if item.default {
            chosen = Some(id);
        }
    }
    for e in existing {
        let id = e["id"].as_str().unwrap_or_default();
        if !wanted.iter().any(|w| w.id.as_deref() == Some(id)) {
            send(s, "DELETE", id, None, &[200, 204]).await?;
        }
    }
    Ok(chosen)
}

/// `collaboration.collections.get` and `.put` for the account owner.
pub async fn handle(
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let sessions = account_sessions(store, account)?;
    let path = defaults_path(store, &account.account.id);
    let saved: Value = read_json_if_exists(&path)?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "mailboxes": {} }));
    if op == "collaboration.collections.get" {
        return Ok(workspace(&sessions, account, &saved).await);
    }
    let body = payload
        .get("body")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("a JSON body is required"))?;
    let keys = [
        "mailbox",
        "expectedRevision",
        "defaultCalendar",
        "descriptions",
        "addressBooks",
        "taskLists",
    ];
    let revision = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .unwrap_or("");
    if body.len() != keys.len()
        || keys.iter().any(|k| !body.contains_key(*k))
        || revision.len() != 64
        || !revision.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid(
            "the selected mailbox, its current revision and supported collection fields are required",
        ));
    }
    let mailbox = body["mailbox"].as_str().unwrap_or("").trim().to_lowercase();
    let s = sessions
        .iter()
        .find(|s| s.mailbox == mailbox)
        .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))?;
    let all = read_store(&s.user, &s.principal).await?;
    let view = mailbox_view(s, &all, &saved);
    if view["revision"] != revision {
        return Err(refuse(
            ErrorCode::Conflict,
            "mailbox collections changed; reload before saving",
        ));
    }
    let cal_ids: Vec<&str> = view["calendars"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str())
        .collect();
    let default_calendar = match &body["defaultCalendar"] {
        Value::Null => None,
        Value::String(d) if cal_ids.contains(&d.as_str()) => Some(d.clone()),
        _ => return Err(invalid("invalid collection field: defaultCalendar")),
    };
    let descriptions: Map<String, Value> = body["descriptions"]
        .as_object()
        .filter(|d| {
            d.iter().all(|(k, v)| {
                cal_ids.contains(&k.as_str())
                    && v.as_str()
                        .is_some_and(|t| text_ok(t, LIMIT_DESCRIPTION, true))
            })
        })
        .cloned()
        .ok_or_else(|| invalid("invalid collection field: descriptions"))?;
    let empty = Vec::new();
    let books_saved = view["addressBooks"].as_array().unwrap_or(&empty);
    let tasks_saved = view["taskLists"].as_array().unwrap_or(&empty);
    let books = requested(body.get("addressBooks"), books_saved, "addressBooks")?;
    let tasks = requested(body.get("taskLists"), tasks_saved, "taskLists")?;
    if books_saved.iter().any(|b| {
        b["removable"] == false && !books.iter().any(|r| r.id.as_deref() == b["id"].as_str())
    }) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the default address book cannot be removed",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("dav_default_collection")),
            ],
        ));
    }
    for c in view["calendars"].as_array().into_iter().flatten() {
        let id = c["id"].as_str().unwrap_or_default();
        let next = descriptions.get(id).and_then(Value::as_str).unwrap_or("");
        if c["description"] != next {
            send(
                s,
                "PROPPATCH",
                id,
                Some(props_update(&[(CAL_DESCRIPTION, next)])),
                &[207],
            )
            .await?;
        }
    }
    let default_book = apply_kind(s, "addressbook", &books, books_saved).await?;
    let default_tasks = apply_kind(s, "tasks", &tasks, tasks_saved).await?;
    let mut next = saved.clone();
    if !next["mailboxes"].is_object() {
        next["mailboxes"] = json!({});
    }
    next["mailboxes"][&mailbox] = json!({
        "serviceUserId": s.principal,
        "defaultCalendar": default_calendar,
        "defaultAddressBook": default_book,
        "defaultTaskList": default_tasks,
    });
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            xpanel_core::XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("collection settings could not be saved: {e}"),
            )
        })?;
    }
    atomic_write_json(&path, &next, 0o640)?;
    let mut out = workspace(&sessions, account, &next).await;
    out["stateChanged"] = json!(true);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, tag: &str, extra: Value) -> Collection {
        let mut props = json!({ "tag": tag });
        if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        Collection {
            name: name.into(),
            props: props.as_object().cloned().unwrap_or_default(),
            items: vec![],
        }
    }

    #[test]
    fn the_view_splits_kinds_and_keeps_the_default_address_book() {
        let all = vec![
            col(
                "calendar",
                "VCALENDAR",
                json!({ "D:displayname": "Work", "C:calendar-description": "d" }),
            ),
            col(
                "t1",
                "VCALENDAR",
                json!({ "C:supported-calendar-component-set": "VTODO", "D:displayname": "Todo" }),
            ),
            col("addressbook", "VADDRESSBOOK", json!({})),
            col("b2", "VADDRESSBOOK", json!({ "D:displayname": "Clients" })),
        ];
        let s = Session {
            user: "alice".into(),
            principal: "p1".into(),
            mailbox: "a@x.test".into(),
        };
        let saved = json!({ "mailboxes": { "a@x.test": { "serviceUserId": "p1", "defaultAddressBook": "b2", "defaultCalendar": "gone" } } });
        let v = mailbox_view(&s, &all, &saved);
        assert_eq!(
            v["calendars"],
            json!([{ "id": "calendar", "name": "Work", "description": "d" }])
        );
        assert_eq!(v["taskLists"][0]["id"], "t1");
        assert_eq!(v["taskLists"][0]["isDefault"], true);
        assert!(
            v["defaultCalendar"].is_null(),
            "a missing default calendar is not shown"
        );
        let books = v["addressBooks"].as_array().unwrap();
        assert_eq!(books.len(), 2);
        let b2 = books.iter().find(|b| b["id"] == "b2").unwrap();
        assert_eq!(b2["isDefault"], true);
        let main = books.iter().find(|b| b["id"] == "addressbook").unwrap();
        assert_eq!(main["removable"], false);
        // another service user with the same address does not inherit the choice
        let other = Session {
            principal: "p2".into(),
            ..s
        };
        let v2 = mailbox_view(&other, &all, &saved);
        assert_eq!(
            v2["addressBooks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["id"] == "addressbook")
                .unwrap()["isDefault"],
            true
        );
    }

    #[tokio::test]
    async fn a_change_without_its_fields_is_refused() {
        let dir = std::env::temp_dir().join(format!("xpanel-collections-{}", uuid::Uuid::new_v4()));
        let store = FileDesiredStateStore::new(dir.clone());
        let account = crate::account_runtime::tests::account();
        for body in [json!({}), json!({ "mailbox": "a@x.test" })] {
            let refused = handle(
                &store,
                &account,
                "collaboration.collections.put",
                &json!({ "body": body }),
            )
            .await
            .unwrap_err();
            assert_eq!(refused.code, ErrorCode::Validation);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn requested_items_need_unique_names_and_one_default() {
        let saved = vec![json!({ "id": "b2" })];
        let ok = json!([{ "id": "b2", "name": "A", "description": "", "isDefault": true }, { "id": null, "name": "B", "description": "x", "isDefault": false }]);
        assert_eq!(
            requested(Some(&ok), &saved, "addressBooks").unwrap().len(),
            2
        );
        for bad in [
            json!([{ "id": "zz", "name": "A", "description": "", "isDefault": true }]),
            json!([{ "id": null, "name": "A", "description": "", "isDefault": false }]),
            json!([{ "id": null, "name": "A", "description": "", "isDefault": true }, { "id": null, "name": "a", "description": "", "isDefault": false }]),
            json!([{ "id": null, "name": " A", "description": "", "isDefault": true }]),
        ] {
            assert!(
                requested(Some(&bad), &saved, "addressBooks").is_err(),
                "{bad}"
            );
        }
        assert!(requested(Some(&json!([{ "id": null, "name": "A", "description": "", "isDefault": true, "color": "#fff" }])), &saved, "x").is_err());
    }
}
