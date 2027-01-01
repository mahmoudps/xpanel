//! The alerting routes on the host. The owner of a request comes from the authenticated caller,
//! never from its body: root is the server, a reseller its own folder, an account user its
//! account. Each caller sees the alerts inside its boundary and only its own settings and log;
//! secrets are written here and never read back out.

use std::io::Read;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::monitoring_alerts::{
    Browser, Channel, ChannelKind, MAX_BROWSERS, MAX_CHANNELS, Secret, actor_of, catalog_json,
    parse_channel, parse_policy, parse_rules, parse_subscription,
};
use xpanel_state::paths::{AlertingFile, server_alerting_file};

use super::delivery::send_test;
use super::engine::act;
use super::model::{
    Alert, AlertState, Owner, OwnerSettings, read_alerts, read_cursors, read_deliveries,
    read_owner, remove_gone_browsers, write_alerts, write_channels, write_deliveries, write_policy,
    write_secrets,
};
use super::pipeline::{ALERTING_LOCK, emit_changed, saved_rules};
use super::web_push::{self, PushKey};
use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::peer_auth::{AgentCallerIdentity, CallerRole};
use crate::routes::AgentAppState;
use crate::server_health::iso_millis;
use crate::state_store::atomic_write_json;

const RESOLVED_LISTED: usize = 100;
const LOG_LISTED: usize = 200;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut err = xpanel_err(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

/// The caller's own scope.
pub fn owner_of(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Owner> {
    let denied = || {
        unchanged(
            ErrorCode::Forbidden,
            "alerting is not available to this caller",
        )
    };
    match caller.role {
        CallerRole::Root => Ok(Owner::Server),
        CallerRole::Reseller => {
            let id = caller.reseller_id.as_deref().ok_or_else(denied)?;
            let r = st.store.get_reseller(id)?.ok_or_else(denied)?;
            Ok(Owner::Reseller(r.username))
        }
        CallerRole::User => {
            let id = caller.account_id.as_deref().ok_or_else(denied)?;
            let a = st.store.get_account(id)?.ok_or_else(denied)?;
            Ok(Owner::Account(a.account.username))
        }
    }
}

/// Root sees every alert, a reseller the alerts of its accounts, an account user its own.
fn visible(a: &Alert, caller: &AgentCallerIdentity) -> bool {
    match caller.role {
        CallerRole::Root => true,
        CallerRole::Reseller => a
            .account
            .as_ref()
            .is_some_and(|acc| acc.reseller_id.is_some() && acc.reseller_id == caller.reseller_id),
        CallerRole::User => a
            .account
            .as_ref()
            .is_some_and(|acc| Some(&acc.id) == caller.account_id.as_ref()),
    }
}

fn alert_view(a: &Alert) -> Value {
    json!({
        "id": a.id, "rule": a.rule, "category": a.category, "severity": a.severity,
        "state": a.state,
        "account": a.account.as_ref().map(|x| json!({ "id": x.id, "username": x.username })),
        "subject": a.subject, "value": a.value, "threshold": a.threshold, "matches": a.matches,
        "evidence": a.evidence, "count": a.count, "openedAt": a.opened_at,
        "lastSeenAt": a.last_seen_at, "acknowledgedAt": a.acknowledged_at,
        "acknowledgedBy": a.acknowledged_by, "resolvedAt": a.resolved_at,
        "resolvedBy": a.resolved_by, "reopened": a.reopened,
    })
}

/// Open alerts and the newest resolved ones, with counts by state.
pub async fn list_alerts(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    let root = st.store.root_dir();
    let file = read_alerts(root)?;
    let cursors = read_cursors(root)?;
    let mine: Vec<&Alert> = file.alerts.iter().filter(|a| visible(a, caller)).collect();
    let count = |s: AlertState| mine.iter().filter(|a| a.state == s).count();
    let mut resolved = 0;
    let listed: Vec<Value> = mine
        .iter()
        .filter(|a| {
            a.is_open() || {
                resolved += 1;
                resolved <= RESOLVED_LISTED
            }
        })
        .map(|a| alert_view(a))
        .collect();
    Ok(json!({
        "alerts": listed,
        "counts": {
            "firing": count(AlertState::Firing),
            "acknowledged": count(AlertState::Acknowledged),
            "resolved": count(AlertState::Resolved),
        },
        "evaluatedAt": cursors.conditions_at,
    }))
}

/// `acknowledge` or `resolve` an open alert the caller can see.
pub async fn act_on(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
    action: &str,
) -> Result<Value> {
    let acknowledge = match action {
        "acknowledge" => true,
        "resolve" => false,
        _ => return Err(unchanged(ErrorCode::NotFound, "unknown alert action")),
    };
    let root = st.store.root_dir();
    let _guard = ALERTING_LOCK.lock().await;
    let mut file = read_alerts(root)?;
    let alert = file
        .alerts
        .iter_mut()
        .find(|a| a.id == id && visible(a, caller))
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "alert not found"))?;
    if !act(
        alert,
        acknowledge,
        &actor_of(&caller.actor),
        OffsetDateTime::now_utc(),
    ) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the alert is not in a state that allows this action",
        ));
    }
    let view = alert_view(alert);
    let account = alert.account.as_ref().map(|a| a.id.clone());
    write_alerts(root, &file)?;
    emit_changed(st, account.as_deref(), None);
    Ok(json!({ "alert": view }))
}

fn scope_event(st: &AgentAppState, owner: &Owner, caller: &AgentCallerIdentity) {
    match owner {
        Owner::Server => emit_changed(st, None, None),
        Owner::Reseller(_) => emit_changed(st, None, caller.reseller_id.as_deref()),
        Owner::Account(_) => emit_changed(st, caller.account_id.as_deref(), None),
    }
}

/// The rule catalog the caller can act on, the rules in force and whether root saved them.
pub fn rules_view(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    let root = st.store.root_dir();
    let account_scope = caller.role != CallerRole::Root;
    let saved = saved_rules(root);
    let rules = match &saved {
        Ok(Some(s)) => s.rules.clone(),
        _ => xpanel_state::monitoring_alerts::default_rules(),
    };
    let catalog: Vec<Value> = catalog_json()
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !account_scope || r["accounts"] == true)
        .collect();
    let rules: Vec<_> = rules
        .into_iter()
        .filter(|r| catalog.iter().any(|c| c["id"] == r.id.as_str()))
        .collect();
    Ok(json!({
        "catalog": catalog,
        "rules": rules,
        "state": match &saved { Ok(Some(_)) => "saved", Ok(None) => "default", Err(()) => "invalid" },
        "updatedAt": saved.as_ref().ok().and_then(Option::as_ref).map(|s| s.updated_at.clone()),
        "updatedBy": saved.as_ref().ok().and_then(Option::as_ref).map(|s| s.updated_by.clone()),
        "sshLoginAlarm": crate::ssh_login_alarm::alarm_on(st).unwrap_or(false),
        "editable": caller.role == CallerRole::Root,
        "evaluatedAt": read_cursors(root)?.conditions_at,
    }))
}

/// Root saves which rules run, their thresholds and severities.
pub async fn put_rules(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    body: &Value,
) -> Result<Value> {
    let rules = parse_rules(&body["rules"])?;
    let root = st.store.root_dir();
    let file = json!({
        "rules": rules,
        "updatedAt": iso_millis(OffsetDateTime::now_utc()),
        "updatedBy": actor_of(&caller.actor),
    });
    let path = root
        .join(xpanel_state::paths::SERVER_DIR)
        .join(server_alerting_file(AlertingFile::Rules));
    {
        let _guard = ALERTING_LOCK.lock().await;
        atomic_write_json(&path, &file, 0o640)?;
    }
    emit_changed(st, None, None);
    rules_view(st, caller)
}

pub fn policy_view(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let settings = read_owner(st.store.root_dir(), &owner)?;
    Ok(json!({ "policy": settings.policy }))
}

pub async fn put_policy(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    body: &Value,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let policy = parse_policy(body, owner != Owner::Server)?;
    {
        let _guard = ALERTING_LOCK.lock().await;
        write_policy(st.store.root_dir(), &owner, &policy)?;
    }
    scope_event(st, &owner, caller);
    Ok(json!({ "policy": policy }))
}

/// A short, non-reversible identifier of a key, so a receiver's copy can be matched.
pub fn key_fingerprint(key: &str) -> String {
    sha256_hex(key.as_bytes())[..16].to_owned()
}

/// A channel as the API shows it: its settings, whether it can send, and of its secret only
/// whether it is set (a webhook key also by fingerprint). Where a browser receives is a secret and
/// is left out.
fn channel_view(c: &Channel, s: &OwnerSettings) -> Value {
    let secret = s.secrets.get(&c.id);
    let needs = c.kind.secret_field();
    let mut v = serde_json::to_value(c).unwrap_or(Value::Null);
    v["configured"] = json!(c.kind.configured(secret.is_some()));
    v["secret"] = match (needs, secret) {
        (None, _) => Value::Null,
        (Some(field), s) => json!({
            "field": field,
            "set": s.is_some(),
            "updatedAt": s.map(|s| s.updated_at.clone()),
            "fingerprint": s
                .filter(|_| matches!(c.kind, ChannelKind::Webhook { .. }))
                .map(|s| key_fingerprint(&s.value)),
        }),
    };
    v
}

pub fn channels_view(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let s = read_owner(st.store.root_dir(), &owner)?;
    let channels: Vec<Value> = s.channels.iter().map(|c| channel_view(c, &s)).collect();
    Ok(json!({ "channels": channels, "limit": MAX_CHANNELS }))
}

/// `whsec_` and the URL-safe base64 of 32 random bytes, as the webhook receivers expect.
fn new_signing_key() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| {
            unchanged(
                ErrorCode::ServiceUnavailable,
                "no random source for the signing key",
            )
        })?;
    Ok(format!(
        "whsec_{}",
        crate::crypto_util::base64url_encode(&bytes)
    ))
}

fn new_id(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..16]
    )
}

/// Applies a secret change. `rebound` is true for a new channel and for one moved to another
/// receiver or credential (`ChannelKind::secret_binding`): such a channel keeps no saved secret,
/// so the request sets a new one or the channel is not configured, and a webhook gets a new
/// signing key, returned this once.
fn apply_secret(
    s: &mut OwnerSettings,
    c: &Channel,
    input: xpanel_state::monitoring_alerts::SecretInput,
    rebound: bool,
    now: &str,
) -> Result<Option<String>> {
    let set = |s: &mut OwnerSettings, value: String| {
        s.secrets.insert(
            c.id.clone(),
            Secret {
                value,
                updated_at: now.to_owned(),
            },
        );
    };
    if matches!(c.kind, ChannelKind::Webhook { .. }) {
        if !rebound {
            return Ok(None);
        }
        let key = new_signing_key()?;
        set(s, key.clone());
        return Ok(Some(key));
    }
    match input {
        None if !rebound => {}
        None | Some(None) => {
            s.secrets.remove(&c.id);
        }
        Some(Some(v)) => set(s, v),
    }
    Ok(None)
}

fn save(st: &AgentAppState, owner: &Owner, s: &OwnerSettings) -> Result<()> {
    let root = st.store.root_dir();
    write_secrets(root, owner, &s.secrets)?;
    write_channels(root, owner, &s.channels)
}

pub async fn create_channel(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    body: &Value,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let now = iso_millis(OffsetDateTime::now_utc());
    let by = actor_of(&caller.actor);
    let id = new_id("ch");
    let (channel, input) = parse_channel(body, None, owner.is_account(), &id, &by, &now)?;
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    if s.channels.len() >= MAX_CHANNELS {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "an owner keeps at most 10 alert channels",
        ));
    }
    let key = apply_secret(&mut s, &channel, input, true, &now)?;
    s.channels.push(channel.clone());
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    Ok(json!({ "channel": channel_view(&channel, &s), "signingKey": key }))
}

fn find(s: &OwnerSettings, id: &str) -> Result<usize> {
    s.channels
        .iter()
        .position(|c| c.id == id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "alert channel not found"))
}

pub async fn update_channel(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
    body: &Value,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let now = iso_millis(OffsetDateTime::now_utc());
    let by = actor_of(&caller.actor);
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    let at = find(&s, id)?;
    let saved = &s.channels[at];
    let (channel, input) = parse_channel(body, Some(saved), owner.is_account(), id, &by, &now)?;
    let rebound = saved.kind.secret_binding() != channel.kind.secret_binding();
    let key = apply_secret(&mut s, &channel, input, rebound, &now)?;
    s.channels[at] = channel.clone();
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    Ok(json!({ "channel": channel_view(&channel, &s), "signingKey": key }))
}

pub async fn delete_channel(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    let at = find(&s, id)?;
    let removed = s.channels.remove(at);
    s.secrets.remove(id);
    if let ChannelKind::Browser { browsers } = &removed.kind {
        for browser in browsers {
            s.secrets.remove(&browser.id);
        }
    }
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    Ok(json!({ "deleted": removed.id }))
}

/// A new signing key for a webhook channel, returned this once.
pub async fn rotate_signing_key(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let now = iso_millis(OffsetDateTime::now_utc());
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    let at = find(&s, id)?;
    let channel = s.channels[at].clone();
    if !matches!(channel.kind, ChannelKind::Webhook { .. }) {
        return Err(unchanged(
            ErrorCode::Validation,
            "only a webhook channel has a signing key",
        ));
    }
    let key = apply_secret(&mut s, &channel, None, true, &now)?;
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    let key = key.unwrap_or_default();
    Ok(json!({ "signingKey": key, "fingerprint": key_fingerprint(&key), "createdAt": now }))
}

/// The key a browser subscribes with, made on the first request.
pub async fn push_key_view(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    owner_of(st, caller)?;
    let _guard = ALERTING_LOCK.lock().await;
    let key = PushKey::read_or_make(st.store.root_dir(), OffsetDateTime::now_utc())?;
    Ok(json!({ "publicKey": key.public() }))
}

/// Puts a browser on a browser channel; one that is there already takes its own place again.
fn add_browser_to(
    s: &mut OwnerSettings,
    channel: &str,
    body: &Value,
    by: &str,
    now: &str,
) -> Result<String> {
    let refused = || {
        unchanged(
            ErrorCode::Validation,
            "only a browser channel takes browsers",
        )
    };
    find(s, channel)?;
    s.browsers_mut(channel).ok_or_else(refused)?;
    let (subscription, label) = parse_subscription(body)?;
    if web_push::encrypt(&subscription, b"").is_none() {
        return Err(unchanged(
            ErrorCode::Validation,
            "the browser's push keys are not valid",
        ));
    }
    if let Some(old) = s.browser_at(channel, &subscription.endpoint) {
        s.remove_browser(&old);
    }
    let id = new_id("br");
    let browsers = s.browsers_mut(channel).ok_or_else(refused)?;
    if browsers.len() >= MAX_BROWSERS {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "a channel notifies at most 10 browsers",
        ));
    }
    browsers.push(Browser {
        id: id.clone(),
        label,
        added_by: by.to_owned(),
        added_at: now.to_owned(),
    });
    s.secrets.insert(
        id.clone(),
        Secret {
            value: serde_json::to_string(&subscription).unwrap_or_default(),
            updated_at: now.to_owned(),
        },
    );
    Ok(id)
}

pub async fn add_browser(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
    body: &Value,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let now = iso_millis(OffsetDateTime::now_utc());
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    let browser = add_browser_to(&mut s, id, body, &actor_of(&caller.actor), &now)?;
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    let channel = channel_view(&s.channels[find(&s, id)?], &s);
    Ok(json!({ "channel": channel, "browser": browser }))
}

pub async fn remove_browser(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    browser: &str,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let _guard = ALERTING_LOCK.lock().await;
    let mut s = read_owner(st.store.root_dir(), &owner)?;
    let at = s
        .remove_browser(browser)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "this browser is not on the channel"))?;
    save(st, &owner, &s)?;
    drop(_guard);
    scope_event(st, &owner, caller);
    Ok(json!({ "channel": channel_view(&s.channels[at], &s), "removed": browser }))
}

/// One test message on a channel now; each recipient's real result. The sends run without the
/// alerting lock; only recording them in the log takes it.
pub async fn test_channel(
    st: &AgentAppState,
    caller: &AgentCallerIdentity,
    id: &str,
) -> Result<Value> {
    let owner = owner_of(st, caller)?;
    let root = st.store.root_dir();
    let (transport, server) = crate::alerts::host_transport(st);
    let panel = crate::alerts::Panel::of_host(root, server);
    let s = read_owner(root, &owner)?;
    let channel = s.channels[find(&s, id)?].clone();
    let (results, gone) = send_test(
        &owner,
        &s,
        &channel,
        &transport,
        &panel,
        OffsetDateTime::now_utc(),
    )
    .await;
    {
        let _guard = ALERTING_LOCK.lock().await;
        let gone: Vec<_> = gone
            .into_iter()
            .map(|browser| (owner.clone(), browser))
            .collect();
        remove_gone_browsers(root, &gone)?;
        let mut d = read_deliveries(root)?;
        d.record(results.clone());
        write_deliveries(root, &d)?;
    }
    scope_event(st, &owner, caller);
    let results: Vec<Value> = results
        .iter()
        .map(|e| {
            json!({
                "to": e.to, "result": e.result, "error": e.error, "status": e.status,
                "providerMessage": e.provider_message,
            })
        })
        .collect();
    Ok(json!({ "results": results }))
}

/// The caller's own delivery log, newest first, with what waits in the outbox and the holds.
pub fn deliveries_view(st: &AgentAppState, caller: &AgentCallerIdentity) -> Result<Value> {
    let owner = owner_of(st, caller)?.key();
    let d = read_deliveries(st.store.root_dir())?;
    let entries: Vec<_> = d
        .log
        .iter()
        .filter(|e| e.owner == owner)
        .take(LOG_LISTED)
        .collect();
    let pending = d.outbox.iter().filter(|o| o.owner == owner).count();
    let prefix = format!("{owner}|");
    let held: usize = d
        .held
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(_, v)| v.len())
        .sum();
    Ok(json!({ "entries": entries, "pending": pending, "held": held }))
}

/// Root runs one pass now, the condition sources included.
pub async fn evaluate(st: &AgentAppState) -> Result<Value> {
    let outcome = crate::alerts::tick(st, true).await?;
    Ok(json!({ "outcome": outcome }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::model::AlertAccount;

    fn caller(
        role: CallerRole,
        account: Option<&str>,
        reseller: Option<&str>,
    ) -> AgentCallerIdentity {
        AgentCallerIdentity {
            principal_id: "p".into(),
            actor: "x".into(),
            role,
            account_id: account.map(str::to_owned),
            reseller_id: reseller.map(str::to_owned),
        }
    }

    #[test]
    fn each_caller_sees_only_the_alerts_inside_its_boundary() {
        let mut a = crate::alerts::message::tests::alert();
        a.account = Some(AlertAccount {
            id: "acc-1".into(),
            username: "alice".into(),
            reseller_id: Some("res-1".into()),
        });
        let server = Alert {
            account: None,
            ..a.clone()
        };
        let root = caller(CallerRole::Root, None, None);
        let owner = caller(CallerRole::Reseller, None, Some("res-1"));
        let other = caller(CallerRole::Reseller, None, Some("res-2"));
        let alice = caller(CallerRole::User, Some("acc-1"), None);
        let bob = caller(CallerRole::User, Some("acc-2"), None);
        assert!(visible(&a, &root) && visible(&server, &root));
        assert!(visible(&a, &owner) && !visible(&server, &owner));
        assert!(!visible(&a, &other));
        assert!(visible(&a, &alice) && !visible(&server, &alice));
        assert!(!visible(&a, &bob));
        let root_owned = Alert {
            account: Some(AlertAccount {
                reseller_id: None,
                ..a.account.clone().unwrap()
            }),
            ..a.clone()
        };
        let no_reseller = caller(CallerRole::Reseller, None, None);
        assert!(!visible(&root_owned, &no_reseller));
    }

    #[test]
    fn channel_views_never_carry_a_secret() {
        let c = Channel {
            id: "ch_1".into(),
            name: "Ops".into(),
            enabled: true,
            min_severity: xpanel_state::monitoring_alerts::Severity::Warning,
            categories: vec![xpanel_state::monitoring_alerts::Category::Security],
            escalation: false,
            accounts: false,
            kind: ChannelKind::Webhook {
                url: "https://hooks.example.com/".into(),
            },
            created_at: String::new(),
            updated_at: String::new(),
            updated_by: "root".into(),
        };
        let key = format!("whsec_{}", "z".repeat(43));
        let mut s = OwnerSettings::default();
        assert_eq!(channel_view(&c, &s)["configured"], false);
        s.secrets.insert(
            "ch_1".into(),
            Secret {
                value: key.clone(),
                updated_at: "t".into(),
            },
        );
        let v = channel_view(&c, &s);
        assert_eq!(v["configured"], true);
        assert_eq!(v["secret"]["fingerprint"], key_fingerprint(&key));
        assert!(!v.to_string().contains(&key));
    }

    #[test]
    fn a_browser_is_added_once_and_what_reaches_it_is_never_shown() {
        let base = json!({ "type": "browser", "name": "Me", "enabled": true,
            "minSeverity": "info", "categories": ["security"], "settings": {} });
        let (channel, _) = parse_channel(&base, None, true, "ch_1", "alice", "t").unwrap();
        let mut s = OwnerSettings::default();
        s.channels.push(channel);
        assert_eq!(channel_view(&s.channels[0], &s)["configured"], false);
        let sent = |n: usize| {
            let at = format!("https://push.example.net/w/{n}");
            let mut body = json!(web_push::tests::subscription(&at));
            body["label"] = json!("Firefox on Linux");
            body
        };
        let first = add_browser_to(&mut s, "ch_1", &sent(0), "alice", "t").unwrap();
        let again = add_browser_to(&mut s, "ch_1", &sent(0), "alice", "t").unwrap();
        assert_ne!(first, again);
        assert_eq!(s.secrets.keys().collect::<Vec<_>>(), [&again]);
        let v = channel_view(&s.channels[0], &s);
        assert_eq!(
            (&v["configured"], &v["secret"]),
            (&json!(true), &Value::Null)
        );
        assert_eq!(v["settings"]["browsers"][0]["label"], "Firefox on Linux");
        let text = v.to_string();
        for hidden in ["push.example.net", "p256dh", "auth"] {
            assert!(!text.contains(hidden), "{hidden}");
        }
        for n in 1..MAX_BROWSERS {
            add_browser_to(&mut s, "ch_1", &sent(n), "alice", "t").unwrap();
        }
        assert!(add_browser_to(&mut s, "ch_1", &sent(99), "alice", "t").is_err());
        assert!(add_browser_to(&mut s, "ch_1", &sent(1), "alice", "t").is_ok());
        assert!(add_browser_to(&mut s, "ch_2", &sent(1), "alice", "t").is_err());
        let mut forged = sent(100);
        forged["p256dh"] = json!(format!("B{}", "a".repeat(86)));
        assert_eq!(s.remove_browser("br_none"), None);
        assert_eq!(s.remove_browser(&again), Some(0));
        assert!(add_browser_to(&mut s, "ch_1", &forged, "alice", "t").is_err());
        assert_eq!(s.secrets.len(), MAX_BROWSERS - 1);
    }
}
