//! WHM Manage Demo Mode (`/api/server/demo-mode`): the listed accounts keep working for reading,
//! but none of their users (owner, team members, mailboxes, API tokens or the command-line API)
//! can change anything. Every authenticated request passes [`admits`] in
//! `AppState::authenticate_headers`, never only the pages. State: `server/panel/demo-mode.json`.

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::authz::{ScopeAccess, policy_for_request};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

use crate::routes::CallerContext;

pub(crate) const DEMO_MODE_FILE: &str = "panel/demo-mode.json";
const NAMESPACE: &str = "demo-mode:v1";
const MAX_ACCOUNTS: usize = 5000;
/// File manager operations that only read; the files route decides from its body.
pub(crate) const FILE_READ_OPS: &[&str] = &["list", "browse", "read", "list-trash", "get-bytes"];

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn refused(message: &str, reason: &str) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::Forbidden, message);
    err.detail.insert("reason".to_owned(), json!(reason));
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn is_account_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// At most 5000 distinct account ids, sorted.
fn parse_ids(raw: &Value) -> Option<Vec<String>> {
    let arr = raw.as_array().filter(|a| a.len() <= MAX_ACCOUNTS)?;
    let mut ids = arr
        .iter()
        .map(|v| v.as_str().filter(|s| is_account_id(s)).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    ids.sort();
    ids.dedup();
    (ids.len() == arr.len()).then_some(ids)
}

/// The saved record `{ version: 1, accountIds (sorted), updatedAt }`, or `None` when it fails validation.
fn parse_record(raw: &Value) -> Option<Vec<String>> {
    let obj = raw.as_object().filter(|o| {
        o.len() == 3
            && o.get("version") == Some(&json!(1))
            && o.get("updatedAt").is_some_and(Value::is_string)
    })?;
    let ids = parse_ids(obj.get("accountIds")?)?;
    (obj["accountIds"] == json!(ids)).then_some(ids)
}

/// The saved file and its parsed list: no file is an empty list, an invalid file is `None`.
fn read(store: &StateStore) -> Result<(Option<Value>, Option<Vec<String>>)> {
    let raw = store
        .server_settings()
        .read_value_if_exists(DEMO_MODE_FILE)?;
    let ids = match &raw {
        None => Some(Vec::new()),
        Some(r) => parse_record(r),
    };
    Ok((raw, ids))
}

fn accounts(store: &StateStore) -> Result<Vec<Value>> {
    let mut list = store.live().list_stored_accounts(None)?;
    list.retain(|a| a.status != AccountStatus::Terminating);
    list.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(list
        .into_iter()
        .take(MAX_ACCOUNTS)
        .map(|a| {
            json!({
                "id": a.id,
                "username": a.username,
                "primaryDomain": a.primary_domain,
                "status": a.status,
            })
        })
        .collect())
}

fn view_of(raw: Option<&Value>, ids: Option<&Vec<String>>, accounts: Vec<Value>) -> Value {
    json!({
        "state": match (raw, ids) { (None, _) => "default", (Some(_), Some(_)) => "saved", _ => "invalid" },
        "accountIds": ids,
        "updatedAt": raw.filter(|_| ids.is_some()).map_or(Value::Null, |r| r["updatedAt"].clone()),
        "revision": panel_config_revision(NAMESPACE, raw.unwrap_or(&Value::Null)),
        "accounts": accounts,
    })
}

/// `DemoModeView`: `state`, `accountIds`, `updatedAt`, `revision` and the current accounts.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    let (raw, ids) = read(store)?;
    Ok(view_of(raw.as_ref(), ids.as_ref(), accounts(store)?))
}

/// `PUT /api/server/demo-mode`: exactly `accountIds` and `expectedRevision`; every id must name a
/// current account.
pub(crate) fn put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .filter(|o| o.len() == 2 && o.contains_key("accountIds"))
        .ok_or_else(|| invalid("exactly accountIds and expectedRevision are required"))?;
    let expected = obj
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| crate::mail_filters::is_revision(r))
        .ok_or_else(|| invalid("exactly accountIds and expectedRevision are required"))?;
    let ids = parse_ids(&obj["accountIds"])
        .ok_or_else(|| invalid("accountIds must list at most 5000 distinct account ids"))?;
    // A demo account keeps its place in the list while it is in the Trash.
    let current = store.list_stored_accounts(None)?;
    if ids.iter().any(|id| !current.iter().any(|a| &a.id == id)) {
        let mut err = invalid("every demo account must be a current account");
        err.detail
            .insert("reason".to_owned(), json!("unknown_account"));
        return Err(err);
    }
    let (raw, saved) = read(store)?;
    if raw.is_some() && saved.is_none() {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            "the saved demo mode list requires review before it can be changed",
        ));
    }
    if panel_config_revision(NAMESPACE, raw.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the demo mode list changed; reload before saving",
        ));
    }
    let next = json!({ "version": 1, "accountIds": ids, "updatedAt": xpanel_state::now_iso_utc() });
    store.server_settings().write_json(DEMO_MODE_FILE, &next)?;
    let (raw, saved) = read(store)?;
    if raw.as_ref() != Some(&next) {
        return Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the saved demo mode list could not be verified",
        ));
    }
    Ok(view_of(raw.as_ref(), saved.as_ref(), accounts(store)?))
}

/// Whether a request only reads, by its declared route policy or else its method. `None` for a
/// files request, whose route decides from the operation in its body.
pub(crate) fn request_reads(method: &Method, path: &str) -> Option<bool> {
    if method == Method::POST
        && path
            .strip_prefix("/api/accounts/")
            .is_some_and(|rest| rest.ends_with("/files") && rest.matches('/').count() == 1)
    {
        return None;
    }
    // A terminal changes files and processes even though it opens with a GET.
    if path == crate::terminal_ws::TERMINAL_WS_PATH {
        return Some(false);
    }
    let by_method = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    Some(match policy_for_request(path, method.as_str()) {
        Ok(policy) => policy
            .scope_access
            .map_or(by_method, |s| s == ScopeAccess::Read),
        Err(_) => by_method,
    })
}

/// Refuses a change by a user of a demo account. Root and resellers are never limited; sign-out
/// stays open. A list that cannot be verified refuses every user change, since a showcase account
/// usually has published credentials.
pub(crate) fn admits(
    store: &StateStore,
    caller: &CallerContext,
    path: &str,
    reads: bool,
) -> Result<()> {
    let Some(account_id) = caller.account_id() else {
        return Ok(());
    };
    if reads || path == "/api/auth/logout" {
        return Ok(());
    }
    match read(store).ok().and_then(|(_, ids)| ids) {
        None => Err(refused(
            "the demo mode list cannot be verified; changes are refused until root reviews it",
            "demo_mode_unverified",
        )),
        Some(ids) if ids.iter().any(|id| id == account_id) => Err(refused(
            "this account is in demo mode: it can be viewed but not changed",
            "demo_mode_readonly",
        )),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_follow_the_route_policy_and_files_defer_to_their_body() {
        assert_eq!(request_reads(&Method::GET, "/api/account/home"), Some(true));
        assert_eq!(
            request_reads(&Method::PATCH, "/api/account/preferences"),
            Some(false)
        );
        assert_eq!(
            request_reads(&Method::POST, "/api/account/cron/preview"),
            Some(true)
        );
        assert_eq!(
            request_reads(&Method::POST, "/api/accounts/alice/files"),
            None
        );
        assert_eq!(
            request_reads(&Method::GET, crate::terminal_ws::TERMINAL_WS_PATH),
            Some(false)
        );
    }

    #[test]
    fn saved_records_must_be_exact_sorted_and_distinct() {
        let a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let ok = json!({ "version": 1, "accountIds": [a, b], "updatedAt": "x" });
        assert_eq!(parse_record(&ok), Some(vec![a.to_owned(), b.to_owned()]));
        for bad in [
            json!({ "version": 1, "accountIds": [b, a], "updatedAt": "x" }),
            json!({ "version": 1, "accountIds": [a, a], "updatedAt": "x" }),
            json!({ "version": 1, "accountIds": ["alpha"], "updatedAt": "x" }),
            json!({ "version": 2, "accountIds": [], "updatedAt": "x" }),
            json!({ "version": 1, "accountIds": [], "updatedAt": "x", "extra": 1 }),
        ] {
            assert_eq!(parse_record(&bad), None, "{bad}");
        }
    }
}
