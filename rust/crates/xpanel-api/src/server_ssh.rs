//! The xWHM SSH page: the sign-in policy and port, the login alarm and starting or stopping the
//! daemon. A policy that would leave no way in is refused before it is saved, and an apply the
//! host refuses restores the previous policy. A port move keeps the old port open beside the new
//! one (the compiler accepts both in the firewall and sshd listens on both), closes the old one
//! only after the new one has answered with an SSH banner, and undoes everything otherwise.

use axum::http::Method;
use serde_json::{Map, Value, json};
use xpanel_core::{AuditOutcome, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_state::validate::{
    FirewallPorts, SSH_ROOT_LOGINS, panel_config_revision, validate_firewall_rule_set,
    validate_server_settings,
};
use xpanel_state::{MutationOptions, ServerSettings, ServerSshSettings, StateStore};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const LOCKOUT_REASONS: [&str; 3] = [
    "root_has_no_key",
    "root_has_no_password",
    "no_other_administrator",
];

fn err(code: ErrorCode, message: impl Into<String>, detail: &[(&str, Value)]) -> ApiError {
    let mut e = ApiError::unchanged(code, message);
    for (k, v) in detail {
        e.detail.insert((*k).to_owned(), v.clone());
    }
    e
}

fn xp(e: xpanel_core::XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn unverified() -> ApiError {
    err(
        ErrorCode::PreconditionFailed,
        "the SSH host read could not be verified",
        &[("verificationRequired", json!(true))],
    )
}

/// The saved policy, or the defaults the host renders while none is saved.
pub(crate) fn effective(settings: &ServerSettings) -> ServerSshSettings {
    settings.ssh.clone().unwrap_or_default()
}

/// What the page reviewed: the login alarm and the shell jail have their own routes, so a change
/// of either never makes a sign-in save stale.
pub(crate) fn revision(settings: &ServerSettings) -> String {
    let ssh = effective(settings);
    panel_config_revision(
        "server-ssh",
        &json!({
            "port": settings.ssh_port,
            "passwordAuth": ssh.password_auth,
            "pubkeyAuth": ssh.pubkey_auth,
            "rootLogin": ssh.root_login,
        }),
    )
}

pub(crate) fn settings_view(settings: &ServerSettings) -> Value {
    let ssh = effective(settings);
    json!({
        "port": settings.ssh_port,
        "passwordAuth": ssh.password_auth,
        "pubkeyAuth": ssh.pubkey_auth,
        "rootLogin": ssh.root_login,
        "loginAlarm": ssh.login_alarm,
        "previousPort": ssh.previous_port,
        "revision": revision(settings),
    })
}

/// The names of the server's channels that a root SSH sign-in alert reaches: enabled, taking
/// security alerts at the rule's severity in force, and not kept for escalations only.
pub(crate) fn alarm_channels(store: &StateStore) -> xpanel_core::Result<Vec<String>> {
    use xpanel_state::monitoring_alerts::{
        Category, Channel, Severity, read_saved_rules, rule_spec,
    };
    use xpanel_state::paths::{AlertingFile, server_alerting_file};
    let ext = store.server_settings();
    let saved = ext
        .read_value_if_exists(&server_alerting_file(AlertingFile::Rules))?
        .and_then(|raw| read_saved_rules(&raw));
    let severity = saved
        .and_then(|s| s.rules.into_iter().find(|r| r.id == "ssh-login"))
        .and_then(|r| r.severity)
        .or_else(|| rule_spec("ssh-login").and_then(|r| r.severity))
        .unwrap_or(Severity::Warning);
    let channels: Vec<Channel> = ext
        .read_value_if_exists(&server_alerting_file(AlertingFile::Channels))?
        .and_then(|raw| serde_json::from_value(raw["channels"].clone()).ok())
        .unwrap_or_default();
    Ok(channels
        .into_iter()
        .filter(|c| !c.escalation && c.wants(severity, Category::Security, false))
        .map(|c| c.name)
        .collect())
}

/// The body has exactly these keys, so a misspelt field is refused rather than ignored.
fn exact<'a>(body: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, ApiError> {
    body.as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| err(ErrorCode::Validation, "unsupported SSH request field", &[]))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "SSH worker failed"))?
}

async fn load(state: &AppState) -> Result<ServerSettings, ApiError> {
    let store = state.store.clone();
    blocking(move || {
        store
            .get_server_settings()
            .map_err(xp)?
            .map(|s| s.settings)
            .ok_or_else(|| {
                err(
                    ErrorCode::PreconditionFailed,
                    "save the server settings first",
                    &[],
                )
            })
    })
    .await
}

async fn save(state: &AppState, next: &ServerSettings) -> Result<(), ApiError> {
    let (store, next) = (state.store.clone(), next.clone());
    blocking(move || {
        store
            .save_server_settings(&next, None, &MutationOptions::default())
            .map(|_| ())
            .map_err(xp)
    })
    .await
}

/// The agent renders the saved state, runs `sshd -t` and the other config tests, and rolls the
/// generation back itself when one fails.
async fn applied(state: &AppState, caller: &CallerContext) -> bool {
    state
        .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
        .await
        .is_ok()
}

async fn audit(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    target: &str,
    detail: Value,
    ok: bool,
) {
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: target.to_owned(),
                detail: detail
                    .as_object()
                    .map(|m| m.clone().into_iter().collect())
                    .unwrap_or_default(),
                outcome: if ok {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

/// The agent's access facts, the lockout verdict and whether the new port is free; any other
/// shape is an unverified read, never a pass.
fn prepared_of(v: &Value) -> Result<(Option<&'static str>, Option<bool>), ApiError> {
    let count = |x: &Value| x.is_null() || x.is_u64();
    let access = &v["access"];
    if !count(&access["rootKeys"])
        || !count(&access["otherAdministrators"])
        || !(access["rootPassword"].is_null() || access["rootPassword"].is_boolean())
        || !(v["portInUse"].is_null() || v["portInUse"].is_boolean())
    {
        return Err(unverified());
    }
    let lockout = match &v["lockout"] {
        Value::Null => None,
        Value::String(r) => Some(
            *LOCKOUT_REASONS
                .iter()
                .find(|k| **k == r)
                .ok_or_else(unverified)?,
        ),
        _ => return Err(unverified()),
    };
    Ok((lockout, v["portInUse"].as_bool()))
}

/// Refuses a policy that leaves no way to sign in over SSH, and a port that another service holds.
pub(crate) async fn assert_reachable(
    state: &AppState,
    caller: &CallerContext,
    before: &ServerSettings,
    after: &ServerSettings,
) -> Result<(), ApiError> {
    let ssh = effective(after);
    let moving = after.ssh_port != before.ssh_port;
    let prepared = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/security/ssh/prepare",
            Some(json!({
                "port": moving.then_some(after.ssh_port),
                "passwordAuth": ssh.password_auth,
                "pubkeyAuth": ssh.pubkey_auth,
                "rootLogin": ssh.root_login,
            })),
        )
        .await?;
    let (lockout, port_in_use) = prepared_of(&prepared)?;
    if let Some(reason) = lockout {
        return Err(err(
            ErrorCode::SelfLockout,
            "this policy would leave no way to sign in over SSH",
            &[("reason", json!(reason))],
        ));
    }
    if moving && port_in_use != Some(false) {
        let (message, reason) = match port_in_use {
            None => ("the listening ports could not be read", "port_unread"),
            Some(_) => ("another service listens on that port", "port_in_use"),
        };
        return Err(err(
            ErrorCode::Conflict,
            message,
            &[("reason", json!(reason))],
        ));
    }
    Ok(())
}

/// `PUT /api/server/ssh` with `{port, passwordAuth, pubkeyAuth, rootLogin, expectedRevision}`.
pub(crate) async fn put(
    state: &AppState,
    caller: &CallerContext,
    client_ip: Option<String>,
    body: &Value,
) -> Result<Value, ApiError> {
    let o = exact(
        body,
        &[
            "port",
            "passwordAuth",
            "pubkeyAuth",
            "rootLogin",
            "expectedRevision",
        ],
    )?;
    let port = o["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p >= 1)
        .ok_or_else(|| err(ErrorCode::Validation, "port must be 1-65535", &[]))?;
    let (Some(password_auth), Some(pubkey_auth)) =
        (o["passwordAuth"].as_bool(), o["pubkeyAuth"].as_bool())
    else {
        return Err(err(
            ErrorCode::Validation,
            "passwordAuth and pubkeyAuth must be booleans",
            &[],
        ));
    };
    let root_login = o["rootLogin"]
        .as_str()
        .filter(|r| SSH_ROOT_LOGINS.contains(r))
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "rootLogin is not a supported root sign-in policy",
                &[],
            )
        })?;

    // One SSH or firewall change at a time; a pending firewall change is confirmed first.
    let _guard = crate::firewall_workspace::FIREWALL_LOCK.lock().await;
    let settings = load(state).await?;
    if o["expectedRevision"].as_str() != Some(revision(&settings).as_str()) {
        return Err(err(
            ErrorCode::Conflict,
            "the SSH settings changed since they were read; reload before saving",
            &[("currentRevision", json!(revision(&settings)))],
        ));
    }
    let before = effective(&settings);
    let ssh = ServerSshSettings {
        password_auth,
        pubkey_auth,
        root_login: root_login.to_owned(),
        previous_port: None,
        login_alarm: before.login_alarm,
        jail: before.jail.clone(),
    };
    let moving = port != settings.ssh_port;
    let target = ServerSettings {
        ssh_port: port,
        ssh: Some(ssh.clone()),
        ..settings.clone()
    };
    let target = validate_server_settings(&target, true).map_err(xp)?;
    if crate::firewall_workspace::has_pending(&state.store)? {
        return Err(err(
            ErrorCode::Conflict,
            "a firewall change is waiting for confirmation; confirm it before changing SSH",
            &[],
        ));
    }
    let firewall = state.store.get_firewall_state().map_err(xp)?;
    validate_firewall_rule_set(
        &firewall.rules,
        &FirewallPorts {
            ssh_port: port,
            panel_port: settings.panel_port,
            backend_ports: vec![settings.backend_port, settings.backend_tls_port],
        },
    )
    .map_err(xp)?;
    if revision(&target) == revision(&settings) && before.previous_port.is_none() {
        return Ok(
            json!({ "settings": settings_view(&settings), "application": { "changed": false } }),
        );
    }

    assert_reachable(state, caller, &settings, &target).await?;

    let refused = |detail: Value| {
        audit(
            state,
            caller,
            "server.ssh.settings.refused",
            "ssh:settings",
            detail,
            false,
        )
    };
    if !moving {
        save(state, &target).await?;
        if !applied(state, caller).await {
            save(state, &settings).await?;
            let restored = applied(state, caller).await;
            refused(json!({ "port": port })).await;
            return Err(restore_failed(
                ErrorCode::ConfigTestFailed,
                "sshd refused the new policy; the previous policy stays in force",
                restored,
            ));
        }
    } else {
        let session_ip = client_ip.ok_or_else(|| {
            err(
                ErrorCode::PreconditionFailed,
                "trusted transport peer is required for SSH port changes",
                &[],
            )
        })?;
        // New port first: the firewall opens it and sshd listens on both; only an SSH banner on
        // the new port closes the old one.
        let both = ServerSettings {
            ssh: Some(ServerSshSettings {
                previous_port: Some(before.previous_port.unwrap_or(settings.ssh_port)),
                ..ssh.clone()
            }),
            ..target.clone()
        };
        let undo = async || {
            save(state, &settings).await?;
            Ok::<bool, ApiError>(applied(state, caller).await)
        };
        save(state, &both).await?;
        if !applied(state, caller).await {
            let restored = undo().await?;
            refused(json!({ "port": port, "sessionIp": session_ip })).await;
            return Err(restore_failed(
                ErrorCode::ConfigTestFailed,
                "sshd refused the new port; the previous port stays in use",
                restored,
            ));
        }
        let answer = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                "/host/security/ssh/probe",
                Some(json!({ "port": port })),
            )
            .await
            .ok()
            .and_then(|v| v["answer"].as_str().map(str::to_owned));
        if answer.as_deref() != Some("banner") {
            let restored = undo().await?;
            refused(json!({ "port": port, "answer": answer, "sessionIp": session_ip })).await;
            let mut e = restore_failed(
                ErrorCode::ServiceUnavailable,
                "sshd did not answer on the new port; the previous port stays in use",
                restored,
            );
            e.detail
                .insert("reason".to_owned(), json!("port_not_answering"));
            return Err(e);
        }
        save(state, &target).await?;
        if !applied(state, caller).await {
            save(state, &both).await?;
            applied(state, caller).await;
            refused(json!({ "port": port, "closingOldPort": false, "sessionIp": session_ip }))
                .await;
            return Err(err(
                ErrorCode::ServiceUnavailable,
                "the old port could not be closed; both ports stay open until the change is retried",
                &[
                    ("stateChanged", json!(true)),
                    ("verificationRequired", json!(true)),
                    ("reason", json!("old_port_open")),
                ],
            ));
        }
    }
    audit(
        state,
        caller,
        "server.ssh.settings.updated",
        "ssh:settings",
        json!({ "port": port, "passwordAuth": password_auth, "pubkeyAuth": pubkey_auth, "rootLogin": root_login }),
        true,
    )
    .await;
    let mut application = json!({ "changed": true });
    if moving {
        application["portAnswered"] = json!(true);
    }
    Ok(json!({ "settings": settings_view(&target), "application": application }))
}

/// The previous policy was saved back; whether the host took it decides if the outcome is known.
fn restore_failed(code: ErrorCode, message: &str, restored: bool) -> ApiError {
    if restored {
        return err(code, message, &[]);
    }
    err(
        ErrorCode::ServiceUnavailable,
        format!("{message}, but applying the previous policy also failed"),
        &[
            ("stateChanged", json!(true)),
            ("verificationRequired", json!(true)),
        ],
    )
}

/// `POST /api/server/ssh/service` with `{action: start|stop}`.
pub(crate) async fn service(
    state: &AppState,
    caller: &CallerContext,
    body: &Value,
) -> Result<Value, ApiError> {
    let o = exact(body, &["action"])?;
    let action = o["action"]
        .as_str()
        .filter(|a| matches!(*a, "start" | "stop"))
        .ok_or_else(|| err(ErrorCode::Validation, "action must be start or stop", &[]))?;
    let res = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/security/ssh/service",
            Some(json!({ "action": action })),
        )
        .await;
    let view = res.as_ref().ok().and_then(|r| {
        let active = &r["active"];
        (r["action"] == action
            && r["verified"].is_boolean()
            && matches!(r["answer"].as_str(), Some("banner" | "refused" | "silent"))
            && (active.is_null() || active.as_str().is_some_and(|s| s.len() <= 32)))
        .then(|| {
            json!({ "action": action, "active": active, "answer": r["answer"], "verified": r["verified"] })
        })
    });
    audit(
        state,
        caller,
        "security.ssh.service",
        "ssh",
        json!({ "action": action, "answer": view.as_ref().map(|v| v["answer"].clone()), "verified": view.as_ref().map(|v| v["verified"].clone()) }),
        view.as_ref().is_some_and(|v| v["verified"] == true),
    )
    .await;
    res?;
    view.ok_or_else(|| {
        err(
            ErrorCode::ServiceUnavailable,
            "the SSH service outcome requires review",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
                ("unknownOutcome", json!(true)),
            ],
        )
    })
}

/// `PUT /api/server/ssh/login-alarm` with `{enabled}`. The agent's alarm cycle drops its journal
/// cursor while the switch is off, so turning it on reports sign-ins from then on, never history.
pub(crate) async fn login_alarm(
    state: &AppState,
    caller: &CallerContext,
    body: &Value,
) -> Result<Value, ApiError> {
    let enabled = exact(body, &["enabled"])?["enabled"]
        .as_bool()
        .ok_or_else(|| err(ErrorCode::Validation, "enabled must be a boolean", &[]))?;
    let store = state.store.clone();
    blocking(move || {
        if enabled && alarm_channels(&store).map_err(xp)?.is_empty() {
            return Err(err(
                ErrorCode::PreconditionFailed,
                "add a notification recipient or webhook first",
                &[("reason", json!("no_notification_channel"))],
            ));
        }
        let settings = store
            .get_server_settings()
            .map_err(xp)?
            .map(|s| s.settings)
            .ok_or_else(|| {
                err(
                    ErrorCode::PreconditionFailed,
                    "save the server settings first",
                    &[],
                )
            })?;
        let next = ServerSettings {
            ssh: Some(ServerSshSettings {
                login_alarm: enabled,
                ..effective(&settings)
            }),
            ..settings
        };
        store
            .save_server_settings(&next, None, &MutationOptions::default())
            .map_err(xp)
    })
    .await?;
    audit(
        state,
        caller,
        "server.ssh.login_alarm",
        "ssh:login-alarm",
        json!({ "enabled": enabled }),
        true,
    )
    .await;
    Ok(json!({ "enabled": enabled }))
}
