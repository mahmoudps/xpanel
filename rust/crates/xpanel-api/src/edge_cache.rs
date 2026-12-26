//! NGINX cache control of one account: the response cache of every site of the account on or off,
//! and a purge that moves the account to a new cache key epoch, so old responses are never served
//! again and age out of the cache. The agent renders the saved record into the account's sites.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::now_iso_utc;
use xpanel_state::paths::AccountSetting;
use xpanel_state::validate::panel_config_revision;

/// Saved in the account folder (`AccountSetting::EdgeCache`), read by the agent's compiler.
fn read(store: &StateStore, aid: &str) -> Result<Value> {
    Ok(store
        .read_account_setting(aid, AccountSetting::EdgeCache)?
        .unwrap_or(Value::Null))
}

fn revision(aid: &str, raw: &Value) -> String {
    panel_config_revision(&format!("edge-cache-{aid}"), raw)
}

/// `GET /api/account/edge-cache` (`EdgeCacheView`); no saved record means the cache is on.
pub fn view(store: &StateStore, aid: &str) -> Result<Value> {
    let raw = read(store, aid)?;
    Ok(json!({
        "enabled": raw.get("enabled").and_then(Value::as_bool).unwrap_or(raw.is_null()),
        "purgedAt": raw.get("purgedAt").cloned().unwrap_or(Value::Null),
        "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        "revision": revision(aid, &raw),
    }))
}

/// The cache column of one account in the WHM reverse proxy overview.
pub fn row(store: &StateStore, aid: &str) -> Result<Value> {
    let raw = read(store, aid)?;
    Ok(json!({
        "state": if raw.is_null() { "default" } else { "saved" },
        "revision": revision(aid, &raw),
        "enabled": raw.get("enabled").and_then(Value::as_bool).unwrap_or(raw.is_null()),
        "purgedAt": raw.get("purgedAt").cloned().unwrap_or(Value::Null),
    }))
}

/// `POST /api/server/nginx-proxy/cache`: `{op, accounts: [{username, expectedRevision}]}` changes
/// the cache of 1 to 100 accounts at once; an account whose cache already has the setting is left
/// as it is. Every revision is checked before anything is saved.
pub fn change_many(store: &StateStore, body: &Value) -> Result<usize> {
    let invalid = || {
        XpanelError::new(
            ErrorCode::Validation,
            "a change takes op purge, enable or disable and 1 to 100 accounts with their read revisions",
        )
    };
    let obj = body
        .as_object()
        .filter(|o| o.len() == 2)
        .ok_or_else(invalid)?;
    let op = obj
        .get("op")
        .and_then(Value::as_str)
        .filter(|op| matches!(*op, "purge" | "enable" | "disable"))
        .ok_or_else(invalid)?;
    let asked = obj
        .get("accounts")
        .and_then(Value::as_array)
        .filter(|a| (1..=100).contains(&a.len()))
        .ok_or_else(invalid)?;
    let mut plan = Vec::with_capacity(asked.len());
    for item in asked {
        let (Some(username), Some(expected), Some(2)) = (
            item.get("username").and_then(Value::as_str),
            item.get("expectedRevision").and_then(Value::as_str),
            item.as_object().map(|o| o.len()),
        ) else {
            return Err(invalid());
        };
        if plan
            .iter()
            .any(|(u, _, _): &(&str, String, String)| *u == username)
        {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "an account is listed twice",
            ));
        }
        let account = store
            .get_account(username)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        if revision(&account.id, &read(store, &account.id)?) != expected {
            return Err(XpanelError::new(
                ErrorCode::Conflict,
                "saved cache settings changed; read them before saving",
            ));
        }
        plan.push((username, account.id, expected.to_owned()));
    }
    let mut changed = 0;
    for (_, aid, expected) in plan {
        let raw = read(store, &aid)?;
        let enabled = raw.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if op != "purge" && enabled == (op == "enable") {
            continue;
        }
        change(
            store,
            &aid,
            &json!({ "op": op, "expectedRevision": expected }),
        )?;
        changed += 1;
    }
    Ok(changed)
}

/// A new epoch per purge: the purge time in base 36, always different from the previous one.
fn next_epoch(now_ms: u128, previous: Option<&str>) -> String {
    let base36 = |mut n: u128| {
        let mut out = Vec::new();
        loop {
            out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
            n /= 36;
            if n == 0 {
                break;
            }
        }
        out.reverse();
        String::from_utf8(out).unwrap_or_default()
    };
    let epoch = base36(now_ms);
    if Some(epoch.as_str()) == previous {
        base36(now_ms + 1)
    } else {
        epoch
    }
}

/// Saves one `purge`, `enable` or `disable` against the read revision; the caller applies it.
pub fn change(store: &StateStore, aid: &str, body: &Value) -> Result<Value> {
    let keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let op = body.get("op").and_then(Value::as_str);
    let expected = body.get("expectedRevision").and_then(Value::as_str);
    let (Some(op), Some(expected), 2) = (op, expected, keys.len()) else {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "a change takes expectedRevision and op purge, enable or disable",
        ));
    };
    if !matches!(op, "purge" | "enable" | "disable") {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "a change takes expectedRevision and op purge, enable or disable",
        ));
    }
    let raw = read(store, aid)?;
    if revision(aid, &raw) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "saved edge settings changed; read them before saving",
        ));
    }
    let enabled = raw.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let epoch = raw.get("epoch").and_then(Value::as_str);
    if op != "purge" && enabled == (op == "enable") {
        return Err(crate::ip_blocker::field_error(
            "the cache already has this setting",
            "op",
            "unchanged",
        ));
    }
    let now = now_iso_utc();
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    // Off only stops the reads: the copies stay on disk. Whatever changed meanwhile would come back
    // old, so switching on starts from an empty cache as a purge does.
    let empty = op != "disable";
    let next = json!({
        "version": 1,
        "enabled": if op == "purge" { enabled } else { op == "enable" },
        "epoch": if empty { json!(next_epoch(ms, epoch)) } else { json!(epoch) },
        "purgedAt": if empty { json!(now) } else { raw.get("purgedAt").cloned().unwrap_or(Value::Null) },
        "updatedAt": now,
    });
    store.write_account_setting(aid, AccountSetting::EdgeCache, &next)?;
    view(store, aid)
}

#[cfg(test)]
mod tests {
    use super::next_epoch;

    #[test]
    fn epochs_are_base36_and_never_repeat() {
        assert_eq!(next_epoch(35, None), "z");
        assert_eq!(next_epoch(36, None), "10");
        assert_eq!(next_epoch(36, Some("10")), "11");
        assert!(next_epoch(1_765_000_000_000, None).len() <= 16);
    }
}
