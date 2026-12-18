//! Autoresponders. A mailbox answers with its own vacation record
//! (`mail/<domain>/vacations/<mailbox>.json` of its account, set from its webmail login); any other
//! address of an account's domains answers through a hidden user, saved in the account's
//! `mail/<domain>/autoresponders.json`. A change is saved only when the routing plan the host
//! compiles from accepts it.

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result};
use xpanel_os::mail_routing::{RoutingContext, RoutingRecords, check_change, plan_mail_routing};
use xpanel_os::validate::normalize_email;
use xpanel_state::{MailRoutingState, MutationOptions, StateStore, now_iso_utc};

use xpanel_state::server_settings::revision_of;

use crate::mail_filters::{
    account_of, err, invalid, is_revision, known_keys, mailbox_binding, object,
};
use crate::mail_routing::{context, records};
use crate::routes::CallerContext;

const FIELDS: [&str; 7] = [
    "enabled",
    "subject",
    "body",
    "htmlBody",
    "startDate",
    "endDate",
    "replyIntervalHours",
];
const MAX_ADDRESS_RESPONDERS: usize = 500;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

fn message_text(v: Option<&Value>, label: &str) -> Result<String> {
    v.and_then(Value::as_str)
        .filter(|s| {
            s.len() <= MAX_MESSAGE_BYTES
                && !s
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{label} must be safe text of at most 64 KiB UTF-8")))
}

/// `null`, or a whole-second UTC time written `YYYY-MM-DDTHH:MM:SS.000Z`.
fn schedule(v: Option<&Value>, label: &str) -> Result<Value> {
    let bad = || invalid(format!("{label} must be null or a whole-second UTC time"));
    match v {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(s)) => {
            let shape = s.len() == 24
                && s.ends_with(".000Z")
                && s.bytes().enumerate().take(19).all(|(i, b)| match i {
                    4 | 7 => b == b'-',
                    10 => b == b'T',
                    13 | 16 => b == b':',
                    _ => b.is_ascii_digit(),
                });
            if !shape || OffsetDateTime::parse(&format!("{}Z", &s[..19]), &Rfc3339).is_err() {
                return Err(bad());
            }
            Ok(Value::String(s.clone()))
        }
        _ => Err(bad()),
    }
}

/// The reply fields shared by mailbox vacations and address autoresponders.
fn reply_fields(m: &Map<String, Value>) -> Result<Map<String, Value>> {
    let enabled = m
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("enabled must be a boolean"))?;
    let subject = m
        .get("subject")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        })
        .ok_or_else(|| invalid("subject must be text without header controls"))?
        .trim()
        .to_owned();
    if subject.chars().count() > 256 {
        return Err(invalid("subject must be at most 256 characters"));
    }
    let body = message_text(m.get("body"), "body")?;
    let html_body = message_text(m.get("htmlBody"), "htmlBody")?;
    if enabled && (subject.is_empty() || body.trim().is_empty() && html_body.trim().is_empty()) {
        return Err(invalid("an enabled reply requires a subject and a message"));
    }
    let hours = m
        .get("replyIntervalHours")
        .and_then(Value::as_i64)
        .filter(|h| (1..=8760).contains(h))
        .ok_or_else(|| invalid("replyIntervalHours must be an integer from 1 to 8760"))?;
    let start = schedule(m.get("startDate"), "startDate")?;
    let end = schedule(m.get("endDate"), "endDate")?;
    if let (Some(s), Some(e)) = (start.as_str(), end.as_str())
        && e <= s
    {
        return Err(invalid("endDate must be later than startDate"));
    }
    let fields = json!({
        "enabled": enabled, "subject": subject, "body": body, "htmlBody": html_body,
        "startDate": start, "endDate": end, "replyIntervalHours": hours,
    });
    Ok(fields.as_object().cloned().unwrap_or_default())
}

fn mailbox_of(v: &Value) -> String {
    v.get("mailbox")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// The saved vacation of `mailbox` when it was saved for the mailbox that holds the address now.
fn visible<'a>(vacations: &'a [Value], mailbox: &str, authority: &Value) -> Option<&'a Value> {
    vacations
        .iter()
        .find(|v| mailbox_of(v) == mailbox && v.get("ownerAuthority") == Some(authority))
}

fn authority(account_id: &str, service_user_id: &str) -> Value {
    json!({ "accountId": account_id, "serviceUserId": service_user_id })
}

/// The mailbox script the host renders for this vacation alone; `None` when it sends no reply.
fn vacation_script(
    rec: &Value,
    mailbox: &str,
    account_id: &str,
    service_user_id: &str,
) -> Option<String> {
    let mut ctx = RoutingContext::default();
    ctx.mailbox_owner
        .insert(mailbox.to_owned(), account_id.to_owned());
    ctx.mailbox_id
        .insert(mailbox.to_owned(), service_user_id.to_owned());
    let vacations = std::slice::from_ref(rec);
    plan_mail_routing(
        &ctx,
        &RoutingRecords {
            vacations,
            ..RoutingRecords::default()
        },
    )
    .scripts
    .into_iter()
    .find(|s| s.address == mailbox)
    .map(|s| s.script)
}

fn project_vacation(rec: &Value, account_id: &str, service_user_id: &str) -> Value {
    let mailbox = mailbox_of(rec);
    let mut out = json!({
        "mailbox": mailbox,
        "compiledSieve": vacation_script(rec, &mailbox, account_id, service_user_id),
        "updatedAt": rec.get("updatedAt").cloned().unwrap_or(Value::Null),
    });
    for key in FIELDS {
        out[key] = rec.get(key).cloned().unwrap_or(Value::Null);
    }
    out
}

fn vacation_revision(rec: Option<&Value>) -> String {
    revision_of(&json!({ "vacation": rec }))
}

/// The vacation of the caller's own mailbox.
pub fn vacation_get(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let (mailbox, account_id, su_id) = mailbox_binding(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let current = visible(
        &routing.vacations,
        &mailbox,
        &authority(&account_id, &su_id),
    );
    Ok(json!({
        "context": { "mailbox": mailbox },
        "vacation": current.map(|v| project_vacation(v, &account_id, &su_id)),
        "revision": vacation_revision(current),
    }))
}

/// Saves the vacation of the caller's own mailbox. A record left from an earlier mailbox of the
/// same address is not shown and is replaced.
pub fn vacation_put(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    let m = object(body, "vacation request")?;
    let exact: Vec<&str> = FIELDS.iter().copied().chain(["expectedRevision"]).collect();
    if m.len() != exact.len() || exact.iter().any(|k| !m.contains_key(*k)) {
        return Err(invalid(
            "exactly the vacation fields and expectedRevision are required",
        ));
    }
    let expected = m
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|s| is_revision(s))
        .ok_or_else(|| invalid("expectedRevision must be a lowercase SHA-256 revision"))?;
    let fields = reply_fields(m)?;
    let (mailbox, account_id, su_id) = mailbox_binding(store, caller)?;
    let owner = authority(&account_id, &su_id);
    let plan = context(store)?;
    store.update_mail_routing(&MutationOptions::default(), |routing| {
        let before = routing.clone();
        if vacation_revision(visible(&routing.vacations, &mailbox, &owner)) != expected {
            return Err(err(
                ErrorCode::Conflict,
                "vacation configuration changed; reload before saving",
            ));
        }
        let mut rec = Value::Object(fields.clone());
        rec["mailbox"] = json!(mailbox);
        rec["ownerAuthority"] = owner.clone();
        rec["updatedAt"] = json!(now_iso_utc());
        routing.vacations.retain(|v| mailbox_of(v) != mailbox);
        routing.vacations.push(rec.clone());
        check_change(&plan, &records(&before), &records(routing))?;
        Ok(json!({
            "context": { "mailbox": mailbox },
            "vacation": project_vacation(&rec, &account_id, &su_id),
            "revision": vacation_revision(Some(&rec)),
            "stateChanged": true,
        }))
    })
}

fn forbid_mailbox(caller: &CallerContext) -> Result<()> {
    if caller.is_mailbox {
        return Err(err(
            ErrorCode::Forbidden,
            "mailbox principals manage their own vacation responder",
        ));
    }
    Ok(())
}

fn address_responders(routing: &MailRoutingState) -> &[Value] {
    routing.autoresponders.as_deref().unwrap_or_default()
}

/// The account's active autoresponders: mailbox vacations, then addresses without a mailbox.
fn account_view(store: &StateStore, account_id: &str) -> Result<Value> {
    let mut boxes: Vec<(String, String)> = store
        .list_stored_service_users(Some(account_id))?
        .into_iter()
        .filter(|u| u.services.email)
        .map(|u| (u.login.to_ascii_lowercase(), u.id))
        .collect();
    boxes.sort();
    let routing = store.get_mail_routing()?.unwrap_or_default();
    let mut responders = Vec::new();
    for (mailbox, su_id) in &boxes {
        if let Some(v) = visible(&routing.vacations, mailbox, &authority(account_id, su_id))
            .filter(|v| v["enabled"] == true)
        {
            let mut entry = project_vacation(v, account_id, su_id);
            entry["kind"] = json!("mailbox");
            entry["address"] = json!(mailbox);
            entry["revision"] = json!(vacation_revision(Some(v)));
            responders.push(entry);
        }
    }
    for r in address_responders(&routing)
        .iter()
        .filter(|r| r["accountId"] == account_id && r["enabled"] == true)
    {
        let mut entry = json!({
            "kind": "address",
            "mailbox": null,
            "address": r["address"],
            "updatedAt": r["updatedAt"],
            "revision": revision_of(r),
        });
        for key in FIELDS {
            entry[key] = r.get(key).cloned().unwrap_or(Value::Null);
        }
        responders.push(entry);
    }
    Ok(json!({
        "context": { "accountId": account_id },
        "mailboxes": boxes.into_iter().map(|(m, _)| m).collect::<Vec<_>>(),
        "autoresponders": responders,
    }))
}

pub fn autoresponders_get(
    store: &StateStore,
    caller: &CallerContext,
    query: &Map<String, Value>,
) -> Result<Value> {
    forbid_mailbox(caller)?;
    let account_id = account_of(
        store,
        caller,
        query.get("accountId").and_then(Value::as_str),
    )?;
    account_view(store, &account_id)
}

/// Sets (`remove == false`) or removes the autoresponder of an address without a mailbox.
pub fn autoresponder_change(
    store: &StateStore,
    caller: &CallerContext,
    query: &Map<String, Value>,
    body: &Value,
    remove: bool,
) -> Result<Value> {
    forbid_mailbox(caller)?;
    let account_id = account_of(
        store,
        caller,
        query.get("accountId").and_then(Value::as_str),
    )?;
    let m = object(body, "request body")?;
    if remove {
        known_keys(m, &["address", "expectedRevision"], "removal")?;
    } else {
        let allowed: Vec<&str> = FIELDS
            .iter()
            .copied()
            .chain(["address", "expectedRevision"])
            .collect();
        known_keys(m, &allowed, "autoresponder")?;
    }
    let raw = m.get("address").and_then(Value::as_str).unwrap_or("");
    let address = normalize_email(raw, "address")?;
    if !store
        .list_domains(Some(&account_id))?
        .iter()
        .any(|d| d.name.eq_ignore_ascii_case(&address.domain))
    {
        return Err(err(ErrorCode::NotFound, "domain not found"));
    }
    let address = address.address;
    let expected = match m.get("expectedRevision") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if is_revision(s) => Some(s.clone()),
        Some(_) => {
            return Err(invalid(
                "expectedRevision must be null or a SHA-256 revision",
            ));
        }
    };
    let fields = if remove { None } else { Some(reply_fields(m)?) };
    if fields.is_some()
        && store
            .get_service_user_by_login(&address)?
            .is_some_and(|u| u.services.email)
    {
        return Err(err(
            ErrorCode::Conflict,
            "this address is a mailbox; set the mailbox autoresponder instead",
        ));
    }
    let plan = context(store)?;
    store.update_mail_routing(&MutationOptions::default(), |routing| {
        let before = routing.clone();
        let mut list = routing.autoresponders.take().unwrap_or_default();
        let pos = list.iter().position(|r| r["address"] == address.as_str());
        let current = pos.map(|i| &list[i]);
        if current.is_some_and(|r| r["accountId"] != account_id.as_str()) {
            return Err(err(ErrorCode::NotFound, "autoresponder not found"));
        }
        if current.map(revision_of) != expected {
            return Err(err(
                ErrorCode::Conflict,
                "autoresponder changed; reload before saving",
            ));
        }
        match (&fields, pos) {
            (None, None) => return Err(err(ErrorCode::NotFound, "autoresponder not found")),
            (None, Some(i)) => {
                list.remove(i);
            }
            (Some(fields), _) => {
                if routing.forwarders.iter().any(|f| {
                    f["action"] == "reject"
                        && f["sourceAddress"]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&address))
                }) {
                    return Err(err(ErrorCode::Conflict, "this address rejects mail"));
                }
                let mine = list
                    .iter()
                    .filter(|r| r["accountId"] == account_id.as_str())
                    .count();
                if pos.is_none() && mine >= MAX_ADDRESS_RESPONDERS {
                    return Err(err(
                        ErrorCode::LimitExceeded,
                        format!(
                            "an account has at most {MAX_ADDRESS_RESPONDERS} address autoresponders"
                        ),
                    ));
                }
                let now = now_iso_utc();
                let mut rec = Value::Object(fields.clone());
                rec["id"] = pos.map_or_else(
                    || json!(uuid::Uuid::new_v4().to_string()),
                    |i| list[i]["id"].clone(),
                );
                rec["accountId"] = json!(account_id);
                rec["address"] = json!(address);
                rec["createdAt"] = pos.map_or_else(|| json!(now), |i| list[i]["createdAt"].clone());
                rec["updatedAt"] = json!(now);
                match pos {
                    Some(i) => list[i] = rec,
                    None => list.push(rec),
                }
            }
        }
        routing.autoresponders = Some(list);
        check_change(&plan, &records(&before), &records(routing))
    })?;
    account_view(store, &account_id)
}
