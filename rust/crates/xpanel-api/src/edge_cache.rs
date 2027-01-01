//! NGINX cache control of one account: the response cache of every site of the account on or off,
//! and a purge that moves the account to a new cache key epoch, so old responses are never served
//! again and age out of the cache. The agent renders the saved record into the account's sites.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::now_iso_utc;
use xpanel_state::paths::AccountSetting;
use xpanel_state::validate::{edge_cache_setting, panel_config_revision};
use xpanel_state::{StateStore, WriterLease};

/// Saved in the account folder (`AccountSetting::EdgeCache`), read by the agent's compiler.
fn read(store: &StateStore, aid: &str) -> Result<Value> {
    checked(
        aid,
        store.read_account_setting(aid, AccountSetting::EdgeCache)?,
    )
}

fn checked(aid: &str, saved: Option<Value>) -> Result<Value> {
    let Some(raw) = saved else {
        return Ok(Value::Null);
    };
    edge_cache_setting(aid, &raw)?;
    Ok(raw)
}

fn revision(aid: &str, raw: &Value) -> String {
    panel_config_revision(&format!("edge-cache-{aid}"), raw)
}

/// `GET /api/account/edge-cache` (`EdgeCacheView`); no saved record means the cache is on.
pub fn view(store: &StateStore, aid: &str) -> Result<Value> {
    Ok(view_of(aid, &read(store, aid)?))
}

fn view_of(aid: &str, raw: &Value) -> Value {
    json!({
        "enabled": raw.get("enabled").and_then(Value::as_bool).unwrap_or(raw.is_null()),
        "purgedAt": raw.get("purgedAt").cloned().unwrap_or(Value::Null),
        "updatedAt": raw.get("updatedAt").cloned().unwrap_or(Value::Null),
        "revision": revision(aid, raw),
    })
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
    let mut lease = store.acquire_writer_lease()?;
    let mut seen = std::collections::BTreeSet::new();
    let mut plan = Vec::with_capacity(asked.len());
    for item in asked {
        let (Some(username), Some(expected), Some(2)) = (
            item.get("username").and_then(Value::as_str),
            item.get("expectedRevision").and_then(Value::as_str),
            item.as_object().map(|o| o.len()),
        ) else {
            return Err(invalid());
        };
        if !seen.insert(username) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "an account is listed twice",
            ));
        }
        let account = store
            .get_account(username)?
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
        let path =
            xpanel_state::paths::account_setting(&account.username, AccountSetting::EdgeCache);
        let raw = checked(&account.id, store.read_json_value(&path)?)?;
        if revision(&account.id, &raw) != expected {
            return Err(XpanelError::new(
                ErrorCode::Conflict,
                "saved cache settings changed; read them before saving",
            ));
        }
        if let Some(next) = changed_record(&raw, op)? {
            plan.push((path, next));
        }
    }
    let settings: Vec<_> = plan
        .iter()
        .map(|(path, value)| (path.as_str(), value))
        .collect();
    xpanel_state::lock::write_settings_under(&mut lease, &settings, 0o600)?;
    lease.release()?;
    Ok(plan.len())
}

/// A purge must never revive a cached response, even if the clock moves backwards.
fn next_epoch(now_ms: u128, previous: Option<&str>) -> Result<String> {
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
    let invalid = || XpanelError::new(ErrorCode::PreconditionFailed, "invalid cache epoch");
    let next = match previous {
        Some(s)
            if (1..=16).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) =>
        {
            now_ms.max(u128::from_str_radix(s, 36).map_err(|_| invalid())? + 1)
        }
        Some(_) => return Err(invalid()),
        None => now_ms,
    };
    if next >= 36_u128.pow(16) {
        return Err(invalid());
    }
    Ok(base36(next))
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
    let mut lease = store.acquire_writer_lease()?;
    let path = store
        .account_setting_path(aid, AccountSetting::EdgeCache)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let raw = checked(aid, store.read_json_value(&path)?)?;
    if revision(aid, &raw) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "saved edge settings changed; read them before saving",
        ));
    }
    let next = changed_record(&raw, op)?.ok_or_else(|| {
        crate::ip_blocker::field_error("the cache already has this setting", "op", "unchanged")
    })?;
    xpanel_state::lock::write_setting_under(&mut lease, &path, &next, 0o600)?;
    lease.release()?;
    Ok(view_of(aid, &next))
}

fn changed_record(raw: &Value, op: &str) -> Result<Option<Value>> {
    let enabled = raw
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(raw.is_null());
    let epoch = raw.get("epoch").and_then(Value::as_str);
    if op != "purge" && enabled == (op == "enable") {
        return Ok(None);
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
        "epoch": if empty { json!(next_epoch(ms, epoch)?) } else { json!(epoch) },
        "purgedAt": if empty { json!(now) } else { raw.get("purgedAt").cloned().unwrap_or(Value::Null) },
        "updatedAt": now,
    });
    Ok(Some(next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer_runs::tests::{add_account, ready_for_accounts, scratch};

    #[test]
    fn only_one_purge_can_consume_a_revision_and_a_stale_batch_changes_nothing() {
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let alice = add_account(&store, "alice");
        let bob = add_account(&store, "bob");
        let rev = view(&store, &alice).unwrap()["revision"].clone();
        let other = view(&store, &bob).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let purge = || {
            barrier.wait();
            change(
                &store,
                &alice,
                &json!({"op":"purge", "expectedRevision":rev}),
            )
        };
        let (one, two) = std::thread::scope(|s| {
            let one = s.spawn(purge);
            let two = purge();
            (one.join().unwrap(), two)
        });
        let (saved, stale) = match (one, two) {
            (Ok(saved), Err(stale)) | (Err(stale), Ok(saved)) => (saved, stale),
            _ => panic!("exactly one purge must succeed"),
        };
        assert_eq!(stale.code, ErrorCode::Conflict);
        let batch = json!({"op":"disable", "accounts":[
            {"username":"bob","expectedRevision":other["revision"]},
            {"username":"alice","expectedRevision":rev}
        ]});
        assert_eq!(
            change_many(&store, &batch).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(view(&store, &bob).unwrap(), other);
        assert_eq!(view(&store, &alice).unwrap(), saved);
    }

    #[test]
    fn only_a_missing_cache_file_gets_the_default() {
        assert!(checked("alice", None).unwrap().is_null());
        for raw in [
            Value::Null,
            json!({}),
            json!({"enabled": "true"}),
            json!({"enabled": true, "epoch": 1}),
            json!({"enabled": false, "epoch": "ZZ"}),
            json!({"enabled": true, "epoch": "0123456789abcdef0"}),
        ] {
            assert!(checked("alice", Some(raw)).is_err());
        }
        let off = json!({"enabled": false, "epoch": null});
        assert_eq!(checked("alice", Some(off.clone())).unwrap(), off);
    }

    #[test]
    fn epochs_are_base36_and_never_repeat() {
        assert_eq!(next_epoch(35, None).unwrap(), "z");
        assert_eq!(next_epoch(36, None).unwrap(), "10");
        assert_eq!(next_epoch(36, Some("10")).unwrap(), "11");
        assert_eq!(next_epoch(36, Some("11")).unwrap(), "12");
        assert_eq!(next_epoch(5, Some("1z")).unwrap(), "20");
        assert!(next_epoch(1_765_000_000_000, None).unwrap().len() <= 16);
        assert!(next_epoch(36, Some("zzzzzzzzzzzzzzzz")).is_err());
        assert!(next_epoch(36, Some("!")).is_err());
    }
}
