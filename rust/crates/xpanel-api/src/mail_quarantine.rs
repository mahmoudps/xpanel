//! Who may see a mailbox's spam quarantine. A hosting account (or its reseller or root) selects
//! one of the account's email mailboxes; the host agent reads and changes the held messages.

use serde_json::{Map, Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_state::StateStore;

use crate::mail_filters::{account_of, err, invalid};
use crate::routes::CallerContext;

const MAX_MAILBOXES: usize = 1000;

fn query_value(query: &str, key: &str) -> Result<Option<String>> {
    let mut found = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if !["accountId", "mailbox", "beforeUid"].contains(&k.as_ref()) {
            return Err(invalid("unsupported quarantine selector"));
        }
        if k == key {
            if found.is_some() {
                return Err(invalid("unsupported quarantine selector"));
            }
            found = Some(v.into_owned());
        }
    }
    Ok(found)
}

/// `{accountId, mailbox, mailboxes}` for the caller: the named mailbox, else the account's
/// first one; `mailbox` is null when the account has none.
pub fn context(store: &StateStore, caller: &CallerContext, params: &Value) -> Result<Value> {
    if caller.is_mailbox {
        return Err(err(
            ErrorCode::Forbidden,
            "hosting account authorization is required for quarantine",
        ));
    }
    let query = params.get("query").and_then(Value::as_str).unwrap_or("");
    let requested = query_value(query, "accountId")?;
    let account_id = account_of(store, caller, requested.as_deref())?;
    let account = store
        .get_account_by_id(&account_id)?
        .filter(|a| a.status == AccountStatus::Active)
        .ok_or_else(|| err(ErrorCode::NotFound, "account is unavailable"))?;
    let mut mailboxes: Vec<String> = store
        .list_service_users(Some(&account.id))?
        .into_iter()
        .filter(|u| u.account_id == account.id && u.services.email)
        .map(|u| u.login.to_ascii_lowercase())
        .collect();
    mailboxes.sort();
    if mailboxes.len() > MAX_MAILBOXES {
        return Err(err(
            ErrorCode::LimitExceeded,
            "quarantine mailbox collection exceeds the supported bound",
        ));
    }
    let named = match params.get("mailbox") {
        Some(Value::String(m)) => Some(m.clone()),
        Some(Value::Null) | None => query_value(query, "mailbox")?,
        Some(_) => return Err(invalid("mailbox must be an address")),
    };
    let mailbox = match named {
        Some(m) => {
            let m = m.trim().to_ascii_lowercase();
            if !mailboxes.contains(&m) {
                return Err(err(ErrorCode::NotFound, "mailbox not found"));
            }
            Some(m)
        }
        None => mailboxes.first().cloned(),
    };
    Ok(json!({ "accountId": account.id, "mailbox": mailbox, "mailboxes": mailboxes }))
}

/// The page cursor of a read: a positive UID or none.
pub fn before_uid(query: &str) -> Result<Option<u64>> {
    query_value(query, "beforeUid")?
        .map(|v| {
            v.parse::<u64>()
                .ok()
                .filter(|n| (1..=u64::from(u32::MAX)).contains(n) && !v.starts_with('0'))
                .ok_or_else(|| invalid("beforeUid must be a positive UID"))
        })
        .transpose()
}

/// A mutation body holds only its own fields and a mailbox, and never selectors in the query.
pub fn mutation_body(
    action: &str,
    query: Option<&str>,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    let fields: &[&str] = if action == "expire" {
        &["mailbox", "expectedRevision", "beforeUid"]
    } else {
        &["mailbox", "locator", "expectedRevision"]
    };
    if body.keys().any(|k| !fields.contains(&k.as_str())) || !body.contains_key("mailbox") {
        return Err(invalid(
            "unsupported quarantine mutation field or missing mailbox",
        ));
    }
    if query
        .unwrap_or("")
        .split('&')
        .any(|p| p.starts_with("mailbox=") || p.starts_with("beforeUid="))
    {
        return Err(invalid("quarantine mutation selectors belong in its body"));
    }
    let revision = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    if revision.is_none() {
        return Err(invalid("saved quarantine revision is required"));
    }
    if action != "expire" && !body.get("locator").is_some_and(Value::is_object) {
        return Err(invalid("invalid quarantine message identity"));
    }
    Ok(body.clone())
}
