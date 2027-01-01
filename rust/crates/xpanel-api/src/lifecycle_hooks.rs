//! Lifecycle hooks (cPanel Manage Hooks): root registers reviewed programs for account and service
//! events, and every account change of the panel runs its hooks here. Hooks that run before a
//! change may stop it; hooks that run after never change its outcome. The agent reviews, runs and
//! audits each program. After its hooks a change is told outside the server: the agent sends the
//! webhooks and the notice of the customer.

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_state::integrations::{WEBHOOKS_FILE, subscribers};
use xpanel_state::lifecycle_hooks::{
    HOOK_POINTS, HOOKS_DIRECTORY, HOOKS_FILE, HOOKS_MAX, HookEntry, HookRegistry,
    read_hook_registry,
};
use xpanel_state::notification_templates::{ACCOUNT_EVENTS, TEMPLATES_FILE, is_sent};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{StateStore, StoredAccount};

use crate::mail_filters::{invalid, is_revision};
use crate::session::{format_ms_iso, now_ms};
use crate::{ApiError, AppState, CallerContext, account_enhancements};

const RUN_PATH: &str = "/host/lifecycle-hooks/run";
const EVENT_PATH: &str = "/host/server-events/account";

fn revision(registry: &HookRegistry) -> String {
    panel_config_revision("hooks", &json!(registry))
}

fn registry_of(store: &StateStore) -> Result<HookRegistry> {
    read_hook_registry(store.server_settings().state_root())
}

/// `GET /api/server/hooks`; the route adds what the host observes of each program.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    let points: Vec<Value> = HOOK_POINTS
        .iter()
        .map(|(point, stages)| json!({ "point": point, "stages": stages }))
        .collect();
    let (state, registry) = match registry_of(store) {
        Ok(registry) => ("saved", registry),
        Err(_) => ("invalid", HookRegistry::default()),
    };
    Ok(json!({
        "state": state,
        "revision": revision(&registry),
        "updatedAt": registry.updated_at,
        "hooks": registry.hooks,
        "points": points,
        "directory": HOOKS_DIRECTORY,
    }))
}

/// The id a list that cannot be read is deleted under, whole: until then it stops every change
/// that could have had a hook.
const UNREADABLE: &str = "unreadable";

/// Registers, switches, moves or deletes one hook under the observed revision.
pub(crate) fn change(store: &StateStore, op: &str, id: &str, body: &Value) -> Result<Value> {
    if op == "server.hooks.delete" && id == UNREADABLE && registry_of(store).is_err() {
        store
            .server_settings()
            .write_json(HOOKS_FILE, &HookRegistry::default())?;
        return view(store);
    }
    let mut registry = registry_of(store)?;
    let expected = body["expectedRevision"]
        .as_str()
        .filter(|r| is_revision(r))
        .ok_or_else(|| invalid("the observed hooks revision is required"))?;
    let conflict = |message: &str| XpanelError::new(ErrorCode::Conflict, message);
    if revision(&registry) != expected {
        return Err(conflict(
            "the hooks changed since they were read; reload before saving",
        ));
    }
    let hooks = &mut registry.hooks;
    if op == "server.hooks.create" {
        if hooks.len() >= HOOKS_MAX {
            return Err(conflict("the list of hooks is full"));
        }
        let mut raw = body.clone();
        if let Some(fields) = raw.as_object_mut() {
            fields.remove("expectedRevision");
            fields.insert("id".to_owned(), json!(uuid::Uuid::new_v4().to_string()));
            for (key, default) in [
                ("args", json!([])),
                ("timeoutSeconds", json!(10)),
                ("enabled", json!(true)),
                ("blocking", json!(false)),
                ("description", json!("")),
            ] {
                fields.entry(key).or_insert(default);
            }
        }
        let entry: HookEntry = serde_json::from_value(raw)
            .map_err(|_| invalid("the hook event, stage and program are required"))?;
        entry.check()?;
        hooks.push(entry);
    } else {
        let at = hooks
            .iter()
            .position(|hook| hook.id == id)
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "hook not found"))?;
        match op {
            "server.hooks.delete" => {
                hooks.remove(at);
            }
            "server.hooks.move" => {
                // Order matters only among the hooks of one event and stage.
                let peer = |other: &usize| {
                    hooks[*other].point == hooks[at].point && hooks[*other].stage == hooks[at].stage
                };
                let other = match body["direction"].as_str() {
                    Some("up") => (0..at).rev().find(peer),
                    Some("down") => (at + 1..hooks.len()).find(peer),
                    _ => return Err(invalid("the direction is up or down")),
                }
                .ok_or_else(|| conflict("the hook already is at that end of its event"))?;
                hooks.swap(at, other);
            }
            _ => {
                hooks[at].enabled = body["enabled"]
                    .as_bool()
                    .ok_or_else(|| invalid("choose whether the hook is enabled"))?;
            }
        }
    }
    registry.updated_at = Some(format_ms_iso(now_ms()));
    store.server_settings().write_json(HOOKS_FILE, &registry)?;
    view(store)
}

#[derive(Debug, Clone)]
struct HookAccount {
    id: String,
    username: String,
    domain: String,
    contact: String,
    enhancements: Value,
}

fn hook_account(store: &StateStore, account: &StoredAccount) -> HookAccount {
    HookAccount {
        id: account.id.clone(),
        username: account.username.clone(),
        domain: account.primary_domain.clone(),
        contact: account.contact_email.clone(),
        enhancements: account_enhancements::effective(store, &account.id, &account.plan_id),
    }
}

/// The account event a state operation is, if any.
fn point_of(op: &str) -> Option<&'static str> {
    Some(match op {
        "accounts.create" | "transfers.accounts.import" | "transfers.cpanel_imports.import" => {
            "account.create"
        }
        "accounts.suspend" | "resellers.suspend" => "account.suspend",
        "accounts.unsuspend" | "resellers.unsuspend" => "account.unsuspend",
        "accounts.trash" => "account.trash",
        "accounts.restore" => "account.restore",
        "accounts.delete" | "accounts.trash.delete" => "account.terminate",
        _ => return None,
    })
}

/// The event an account change is told as, if anyone outside asked for it.
fn told_event(store: &StateStore, point: &str) -> Option<&'static str> {
    let told = match point {
        "account.create" => "account.created",
        "account.suspend" => "account.suspended",
        "account.unsuspend" => "account.unsuspended",
        "account.terminate" => "account.deleted",
        _ => return None,
    };
    let (event, notice) = ACCOUNT_EVENTS
        .into_iter()
        .find(|(event, _)| *event == told)?;
    let read = |file| {
        store
            .server_settings()
            .read_value_if_exists(file)
            .ok()
            .flatten()
    };
    let wanted = !subscribers(read(WEBHOOKS_FILE).as_ref(), event).is_empty()
        || is_sent(read(TEMPLATES_FILE).as_ref(), notice);
    wanted.then_some(event)
}

/// The accounts an operation is about to change: the named one, or those a reseller change reaches.
fn targets(store: &StateStore, op: &str, params: &Value) -> Result<Vec<HookAccount>> {
    let accounts = if op.starts_with("resellers.") {
        let owner = params["id"].as_str().unwrap_or("");
        let from = if op == "resellers.suspend" {
            AccountStatus::Active
        } else {
            AccountStatus::Suspended
        };
        store
            .live()
            .list_stored_accounts(None)?
            .into_iter()
            .filter(|a| a.owner_id.as_deref() == Some(owner) && a.status == from)
            .collect()
    } else {
        store
            .get_account_by_id(params["accountId"].as_str().unwrap_or(""))?
            .into_iter()
            .collect::<Vec<_>>()
    };
    Ok(accounts.iter().map(|a| hook_account(store, a)).collect())
}

/// The hooks of one account change: made before it, finished after the host applied it.
pub(crate) struct AccountChange {
    point: &'static str,
    /// The accounts as they were; a terminated one no longer exists when its hooks run.
    accounts: Vec<HookAccount>,
    /// Whether the account came from another server: its customer is not told about the steps.
    moved: bool,
}

impl AccountChange {
    /// Runs the hooks that come before the change. `None` when the operation has no hooks; an
    /// error when a hook stopped it or a hook that may stop it could not run.
    pub(crate) async fn before(
        state: &AppState,
        caller: &CallerContext,
        op: &str,
        params: &Value,
    ) -> std::result::Result<Option<Self>, ApiError> {
        let Some(point) = point_of(op) else {
            return Ok(None);
        };
        // The copy a standby server keeps comes and goes with its account on the primary.
        if params["standby"].is_string() || params["takeBack"]["standby"] == true {
            return Ok(None);
        }
        let moved = op.starts_with("transfers.") || params["moved"] == true;
        let (store, op, params) = (state.store.clone(), op.to_owned(), params.clone());
        let (registry, accounts) = tokio::task::spawn_blocking(move || {
            let registry = registry_of(&store)?;
            let any = registry.hooks.iter().any(|h| h.enabled && h.point == point);
            // Only a hook needs the accounts to go on; the events after the change use them too.
            let accounts = match targets(&store, &op, &params) {
                Err(e) if any => return Err(e),
                found => found.unwrap_or_default(),
            };
            Ok((registry, accounts))
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "the hooks read failed"))?
        .map_err(ApiError::from_xpanel)?;
        let stops = registry.due(point, "pre").any(|hook| hook.blocking);
        if registry.due(point, "pre").next().is_some() {
            for account in &accounts {
                let reason = match run(state, caller, point, "pre", account).await {
                    Ok(reply) if reply["blocked"].is_null() => continue,
                    Ok(_) => ("hook_blocked", "a lifecycle hook stopped this change"),
                    Err(_) if !stops => continue,
                    Err(_) => (
                        "hooks_unavailable",
                        "a hook that may stop this change could not run, so nothing was changed",
                    ),
                };
                let mut refused = ApiError::unchanged(ErrorCode::PreconditionFailed, reason.1);
                refused.detail.insert("reason".to_owned(), json!(reason.0));
                refused
                    .detail
                    .insert("account".to_owned(), json!(account.username));
                return Err(refused);
            }
        }
        Ok(Some(Self {
            point,
            accounts,
            moved,
        }))
    }

    /// Runs the hooks that come after the change and tells it outside, without making the caller
    /// wait.
    pub(crate) fn after(self, state: &AppState, caller: &CallerContext, changed: &[String]) {
        let (state, caller, changed) = (state.clone(), caller.clone(), changed.to_vec());
        tokio::spawn(async move {
            let (store, point, mut accounts) = (state.store.clone(), self.point, self.accounts);
            let moved = self.moved;
            let found = tokio::task::spawn_blocking(move || {
                let hooks = registry_of(&store)?.due(point, "post").next().is_some();
                let event = told_event(&store, point);
                if !hooks && event.is_none() {
                    return Ok((false, None, Vec::new()));
                }
                if point == "account.create" {
                    for id in &changed {
                        if let Some(account) = store.get_account_by_id(id)? {
                            accounts.push(hook_account(&store, &account));
                        }
                    }
                    accounts.dedup_by(|a, b| a.id == b.id);
                } else if changed
                    .iter()
                    .any(|id| accounts.iter().any(|a| a.id == *id))
                {
                    accounts.retain(|a| changed.contains(&a.id));
                }
                Ok::<_, XpanelError>((hooks, event, accounts))
            })
            .await;
            match found {
                Ok(Ok((hooks, event, accounts))) => {
                    for account in &accounts {
                        if hooks {
                            let _ = run(&state, &caller, point, "post", account).await;
                        }
                        if let Some(event) = event {
                            tell(&state, event, account, moved).await;
                        }
                    }
                }
                _ => tracing::warn!(point, "the hooks after this change did not run"),
            }
        });
    }
}

/// Hands one account event to the agent, which sends it to those who asked for it.
async fn tell(state: &AppState, event: &str, account: &HookAccount, moved: bool) {
    let contact = if moved { "" } else { &account.contact };
    let body = json!({
        "event": event, "username": account.username, "domain": account.domain, "contact": contact,
    });
    let sent = state
        .forward_agent_json(None, Method::POST, EVENT_PATH, Some(body))
        .await;
    if let Err(e) = sent {
        tracing::warn!(event, error = %e.message, "an account event was not told outside");
    }
}

/// Runs one event on the host. The agent audits every run; a run that never reached it is
/// recorded here.
async fn run(
    state: &AppState,
    caller: &CallerContext,
    point: &str,
    stage: &str,
    account: &HookAccount,
) -> std::result::Result<Value, ApiError> {
    let event = json!({
        "point": point,
        "stage": stage,
        "actor": caller.username(),
        "account": { "username": account.username, "domain": account.domain },
        "enhancements": account.enhancements,
    });
    let reply = state
        .forward_agent_json(None, Method::POST, RUN_PATH, Some(event))
        .await;
    if let Err(e) = &reply {
        let _ = state
            .emit_audit(
                NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: "server.hook.ran".to_owned(),
                    target: format!("hooks:{point}"),
                    detail: std::collections::BTreeMap::from([
                        ("point".to_owned(), json!(point)),
                        ("stage".to_owned(), json!(stage)),
                        ("subject".to_owned(), json!(account.username)),
                        ("error".to_owned(), crate::audit_error(e)),
                    ]),
                    outcome: AuditOutcome::Failed,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await;
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(store: &StateStore, extra: Value) -> Value {
        let mut body = extra;
        body["expectedRevision"] = view(store).unwrap()["revision"].clone();
        body
    }

    #[test]
    fn hooks_are_registered_ordered_switched_and_deleted_under_the_read_revision() {
        let dir = crate::test_dir::TestDir::new("xpanel-hooks");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let register = |name: &str, point: &str| {
            let raw = json!({
                "point": point, "stage": "pre", "blocking": true, "sha256": "a".repeat(64),
                "executable": format!("{HOOKS_DIRECTORY}/{name}"),
            });
            change(&store, "server.hooks.create", "", &body(&store, raw)).unwrap()
        };
        register("one", "account.suspend");
        register("other", "account.terminate");
        let saved = register("two", "account.suspend");
        let id = |at: usize| saved["hooks"][at]["id"].as_str().unwrap().to_owned();
        assert_eq!(saved["hooks"][0]["timeoutSeconds"], 10);

        // A move passes the hooks of other events.
        let up = body(&store, json!({ "direction": "up" }));
        let moved = change(&store, "server.hooks.move", &id(2), &up).unwrap();
        assert_eq!(moved["hooks"][0]["id"], json!(id(2)));
        assert_eq!(moved["hooks"][1]["id"], json!(id(1)));
        let stale = change(&store, "server.hooks.move", &id(0), &up).unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);

        let off = body(&store, json!({ "enabled": false }));
        change(&store, "server.hooks.update", &id(0), &off).unwrap();
        let registry = registry_of(&store).unwrap();
        assert_eq!(registry.due("account.suspend", "pre").count(), 1);
        let gone = body(&store, json!({}));
        let left = change(&store, "server.hooks.delete", &id(0), &gone).unwrap();
        assert_eq!(left["hooks"].as_array().unwrap().len(), 2);

        // A file that does not hold is reported, and only its own deletion replaces it.
        let refused = change(&store, "server.hooks.delete", UNREADABLE, &gone).unwrap_err();
        assert_ne!(refused.code, ErrorCode::PreconditionFailed);
        std::fs::write(dir.join("server/hooks.json"), "{\"hooks\":[{}]}").unwrap();
        assert_eq!(view(&store).unwrap()["state"], "invalid");
        assert!(registry_of(&store).is_err());
        assert!(change(&store, "server.hooks.delete", &id(2), &gone).is_err());
        let cleared = change(&store, "server.hooks.delete", UNREADABLE, &gone).unwrap();
        assert_eq!(
            (&cleared["state"], &cleared["hooks"]),
            (&json!("saved"), &json!([]))
        );
    }
}
