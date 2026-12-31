//! Spam Filters of a hosting account and each mailbox's own spam preferences, saved together in the
//! account's `mail/spam-policies.json` files (`xpanel_state::account_mail`). The host renders them
//! as the mailbox policy script Dovecot runs before the mailbox's own filters; a change is saved
//! only when that plan accepts it.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::mail_routing::check_change;
use xpanel_os::mail_spam::{account_defaults, account_settings, inherited, mailbox_preferences};
use xpanel_state::{MailRoutingState, MutationOptions, StateStore, now_iso_utc};

use crate::mail_filters::{account_of, err, invalid, is_revision, mailbox_binding, object};
use crate::mail_routing::{context, records};
use crate::routes::CallerContext;

fn policies(routing: &MailRoutingState) -> &[Value] {
    routing.spam_policies.as_deref().unwrap_or_default()
}

fn account_record<'a>(list: &'a [Value], account_id: &str) -> Option<&'a Value> {
    list.iter()
        .find(|r| r["scope"] == "account" && r["accountId"] == account_id)
}

fn authority(account_id: &str, service_user_id: &str) -> Value {
    json!({ "accountId": account_id, "serviceUserId": service_user_id })
}

/// The saved preferences of `mailbox` when they were saved for the mailbox that holds it now.
fn mailbox_record<'a>(list: &'a [Value], mailbox: &str, owner: &Value) -> Option<&'a Value> {
    list.iter().find(|r| {
        r["scope"] == "mailbox" && r["mailbox"] == mailbox && r.get("ownerAuthority") == Some(owner)
    })
}

/// What an account has until it saves its own settings.
pub(crate) fn unsaved(store: &StateStore) -> Result<Value> {
    let server = crate::mail_policy::stored(store, "spam")?;
    Ok(account_defaults(server.as_ref().map(|s| &s["policy"])))
}

fn settings_view(settings: &Value) -> Value {
    let mut settings = settings.clone();
    if let Some(o) = settings.as_object_mut() {
        o.remove("scope");
        o.remove("accountId");
        o.entry("updatedAt").or_insert(Value::Null);
    }
    json!({
        "settings": settings,
        // the score thresholds decide when the spam milter marks or refuses mail; the policy
        // script acts on its marks
        "enforcement": {
            "sieve": ["enabled", "spamBoxEnabled", "autoDeleteSpam", "autoDeleteScore", "allowlist", "blocklist"],
            "milter": ["rewriteSubjectScore", "addHeaderScore", "greylistScore", "rejectScore"],
        },
    })
}

fn requested_account(params: &Value) -> Option<String> {
    params
        .get("query")
        .and_then(Value::as_str)
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("accountId=")))
        .map(str::to_owned)
}

pub fn account_get(store: &StateStore, caller: &CallerContext, params: &Value) -> Result<Value> {
    let account_id = account_of(store, caller, requested_account(params).as_deref())?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    Ok(settings_view(
        account_record(policies(&routing), &account_id).unwrap_or(&unsaved(store)?),
    ))
}

pub fn account_put(
    store: &StateStore,
    caller: &CallerContext,
    params: &Value,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let change = object(body, "spam settings")?;
    let account_id = account_of(store, caller, requested_account(params).as_deref())?;
    let ctx = context(store)?;
    let unsaved = unsaved(store)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let list = routing.spam_policies.get_or_insert_with(Vec::new);
        let current = account_record(list, &account_id)
            .unwrap_or(&unsaved)
            .clone();
        let mut rec = account_settings(&current, change).map_err(invalid)?;
        rec["scope"] = json!("account");
        rec["accountId"] = json!(account_id);
        rec["updatedAt"] = json!(now_iso_utc());
        list.retain(|r| !(r["scope"] == "account" && r["accountId"] == account_id.as_str()));
        list.push(rec.clone());
        check_change(&ctx, &records(&before), &records(routing))?;
        Ok(settings_view(&rec))
    })
}

fn mailbox_view(
    list: &[Value],
    unsaved: &Value,
    mailbox: &str,
    account_id: &str,
    su_id: &str,
) -> Value {
    let inherited = inherited(account_record(list, account_id), unsaved);
    let mine = mailbox_record(list, mailbox, &authority(account_id, su_id));
    let preferences = mine.map(|r| {
        let mut p = r.clone();
        if let Some(o) = p.as_object_mut() {
            for k in ["scope", "mailbox", "ownerAuthority"] {
                o.remove(k);
            }
        }
        p
    });
    let custom = preferences.as_ref().filter(|p| p["inherit"] == false);
    let pick = |k: &str| custom.map_or(inherited[k].clone(), |p| p[k].clone());
    // a record of an earlier mailbox of this address is replaced, never shown
    let stale = list
        .iter()
        .any(|r| r["scope"] == "mailbox" && r["mailbox"] == mailbox)
        && mine.is_none();
    let revision = xpanel_state::server_settings::revision_of(
        &json!({ "inherited": inherited, "preferences": preferences, "stale": stale }),
    );
    json!({
        "context": { "mailbox": mailbox },
        "revision": revision,
        "inherited": inherited,
        "effective": {
            "enabled": inherited["enabled"] == true && custom.is_none_or(|p| p["enabled"] == true),
            "addHeaderScore": pick("addHeaderScore"),
            "spamBoxEnabled": pick("spamBoxEnabled"),
            "source": if custom.is_some() { "mailbox" } else { "account" },
        },
        "preferences": preferences,
        "capabilities": { "canSave": true, "mta": "unverified", "sieve": "rendered" },
        "application": { "state": "unverified", "reason": null },
    })
}

pub fn mailbox_get(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let (mailbox, account_id, su_id) = mailbox_binding(store, caller)?;
    let routing = store.get_mail_routing()?.unwrap_or_default();
    Ok(mailbox_view(
        policies(&routing),
        &unsaved(store)?,
        &mailbox,
        &account_id,
        &su_id,
    ))
}

pub fn mailbox_put(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let mut m = object(body, "spam preferences")?.clone();
    let expected = m
        .remove("expectedRevision")
        .and_then(|v| v.as_str().filter(|s| is_revision(s)).map(str::to_owned))
        .ok_or_else(|| invalid("expectedRevision must be the captured revision"))?;
    let fields = mailbox_preferences(&m).map_err(invalid)?;
    let (mailbox, account_id, su_id) = mailbox_binding(store, caller)?;
    let owner = authority(&account_id, &su_id);
    let ctx = context(store)?;
    let unsaved = unsaved(store)?;
    store.update_mail_routing(opts, |routing| {
        let before = routing.clone();
        let list = routing.spam_policies.get_or_insert_with(Vec::new);
        let view = mailbox_view(list, &unsaved, &mailbox, &account_id, &su_id);
        if view["revision"] != expected.as_str() {
            return Err(err(
                ErrorCode::Conflict,
                "spam policy changed; reload before saving",
            ));
        }
        let floor = view["inherited"]["autoDeleteFloor"].as_u64();
        if let (Some(score), Some(floor)) = (fields["autoDeleteScore"].as_u64(), floor)
            && score < floor
        {
            return Err(invalid(
                "the spam auto-delete threshold is below the limit the account owner set",
            ));
        }
        let mut rec = fields.clone();
        rec["scope"] = json!("mailbox");
        rec["mailbox"] = json!(mailbox);
        rec["ownerAuthority"] = owner.clone();
        rec["updatedAt"] = json!(now_iso_utc());
        list.retain(|r| !(r["scope"] == "mailbox" && r["mailbox"] == mailbox.as_str()));
        list.push(rec);
        check_change(&ctx, &records(&before), &records(routing))?;
        let mut out = mailbox_view(policies(routing), &unsaved, &mailbox, &account_id, &su_id);
        out["stateChanged"] = json!(true);
        Ok(out)
    })
}
