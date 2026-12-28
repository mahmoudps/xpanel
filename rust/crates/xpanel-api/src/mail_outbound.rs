//! Outbound sending holds (WHM, Email, Outbound limits). The agent holds a sender over its limit
//! in `server/mail/outbound-usage.json` (`xpanel_state::mail_outbound`); the holds render the
//! mail policy `outbound` section, which Postfix applies as a sender (and local UID) hold. Lifting
//! a hold rewrites that section from the remaining holds; the caller then applies it and releases
//! or deletes the held messages.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_policy;
use xpanel_state::mail_outbound::{USAGE_FILE, Usage, hold_maps};
use xpanel_state::{MutationOptions, StateStore, now_iso_utc};

use crate::routes::CallerContext;

/// `server.mail_outbound.lift`: drops one hold and its counter, and saves the outbound section
/// from the holds that remain. Returns the senders and system users the lifted hold covered, and
/// those that stay held.
pub fn lift(
    store: &StateStore,
    caller: &CallerContext,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let key = params["key"].as_str().unwrap_or("");
    let not_held = || XpanelError::new(ErrorCode::NotFound, "this sender is not held");
    let mut usage = store
        .server_settings()
        .read_value_if_exists(USAGE_FILE)?
        .as_ref()
        .and_then(Usage::parse)
        .ok_or_else(not_held)?;
    let (lifted, remaining): (Vec<_>, Vec<_>) = usage.holds.drain(..).partition(|h| h.key == key);
    let hold = lifted.into_iter().next().ok_or_else(not_held)?;
    let accounts = store.list_stored_accounts(None)?;
    let domains = store.list_domains(None)?;
    let (senders, lifted_uids) = hold_maps(std::slice::from_ref(&hold), &accounts, &domains);
    let (kept_senders, kept_uids) = hold_maps(&remaining, &accounts, &domains);
    let kept = json!({ "senders": kept_senders, "uids": kept_uids });
    let section = mail_policy::parse("outbound", &kept).map_err(|field| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("the remaining holds do not form a valid outbound policy ({field})"),
        )
    })?;
    store.write_json(
        &format!("server/{}", mail_policy::section_path("outbound")),
        &json!({
            "section": "outbound",
            "policy": section,
            "updatedAt": now_iso_utc(),
            "updatedBy": caller.username(),
        }),
        0o640,
        opts,
    )?;
    // A lifted sender starts from zero, so a release does not hold it again in the same window.
    match hold.scope.as_str() {
        "mailbox" => usage.mailboxes.remove(key),
        "domain" => usage.domains.remove(key),
        _ => usage.accounts.remove(key),
    };
    usage.holds = remaining;
    store.write_json(&format!("server/{USAGE_FILE}"), &usage, 0o640, opts)?;
    let held = json!({
        "senders": senders,
        "uids": lifted_uids,
        "keptSenders": kept_senders,
        "keptUids": kept_uids,
    });
    Ok(json!({ "key": key, "scope": hold.scope, "held": held }))
}
