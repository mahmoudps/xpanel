//! Migration grants. A linked node cannot read the accounts of the other by being linked: root
//! on the source grants it, for a window or until revoked. The grant is an API token with
//! `lifecycle:read` (the scope of the source transfer routes) that the source mints and hands
//! over the pinned peer channel; the node keeps it sealed as a transfer credential of kind
//! `node-grant`, and a transfer session from that node uses it. The source records which token
//! it granted to which node in `server/migration-grants.json` (mode 0600) so root can revoke it,
//! and unlinking revokes it too.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};
use crate::server_nodes::{self as nodes, api, exact, host_of};
use crate::session::{format_ms_iso, now_ms, parse_iso_ms};

const PATH: &str = "migration-grants.json";
const CREDENTIALS: &str = "transfers/credentials.json";
pub const GRANT_PATH: &str = "/api/server/nodes/peer/migration-grant";
pub const WITHDRAW_PATH: &str = "/api/server/nodes/peer/migration-grant/revoke";
const SCOPES: [&str; 1] = ["lifecycle:read"];
pub const MAX_HOURS: u64 = 7 * 24;
/// A standing grant lasts as long as a link token.
const STANDING_MS: i64 = 365 * 86_400_000;

type Api<T> = std::result::Result<T, ApiError>;

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Grant {
    token_id: String,
    expires_at: String,
    standing: bool,
    granted_at: String,
    granted_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    grants: BTreeMap<String, Grant>,
}

fn xp(e: XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn read(store: &StateStore) -> Result<Grants> {
    let Some(raw) = store.server_settings().read_value_if_exists(PATH)? else {
        return Ok(Grants::default());
    };
    serde_json::from_value::<Grants>(raw)
        .ok()
        .filter(|g| {
            g.grants.iter().all(|(id, x)| {
                nodes::is_node_id(id)
                    && uuid::Uuid::parse_str(&x.token_id).is_ok()
                    && parse_iso_ms(&x.expires_at).is_some()
                    && parse_iso_ms(&x.granted_at).is_some()
            })
        })
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the stored migration grants need review",
            )
        })
}

fn write(store: &StateStore, grants: &Grants) -> Result<()> {
    store
        .server_settings()
        .write_json_with_mode(PATH, &json!(grants), 0o600)
}

/// The window a request asks for: `{ "hours": 1..=168 }` or `{ "standing": true }`.
fn window(body: &Value) -> Result<(i64, bool)> {
    match (body.get("hours"), body.get("standing")) {
        (Some(h), None) => h
            .as_u64()
            .filter(|h| (1..=MAX_HOURS).contains(h))
            .map(|h| (i64::try_from(h).unwrap_or(1) * 3_600_000, false))
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("a migration grant lasts 1 to {MAX_HOURS} hours"),
                )
            }),
        (None, Some(Value::Bool(true))) => Ok((STANDING_MS, true)),
        _ => Err(XpanelError::new(
            ErrorCode::Validation,
            "give hours, or standing true for a grant until revoked",
        )),
    }
}

/// The live grant of each node, for the nodes page; an expired one is not shown.
pub fn view(store: &StateStore) -> Result<BTreeMap<String, Value>> {
    let now = now_ms();
    Ok(read(store)?
        .grants
        .into_iter()
        .filter(|(_, g)| parse_iso_ms(&g.expires_at).is_some_and(|at| at > now))
        .map(|(id, g)| {
            (
                id,
                json!({
                    "expiresAt": g.expires_at,
                    "standing": g.standing,
                    "grantedAt": g.granted_at,
                    "grantedBy": g.granted_by,
                }),
            )
        })
        .collect())
}

/// The live grant each node gave this server, for the nodes and migration pages.
pub fn received_view(store: &StateStore) -> Result<BTreeMap<String, Value>> {
    let now = now_ms();
    Ok(credentials(store)?["credentials"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["kind"] == "node-grant")
        .filter_map(|c| {
            let at = c["expiresAt"].as_str()?;
            (parse_iso_ms(at)? > now).then(|| {
                (
                    c["nodeId"].as_str().unwrap_or_default().to_owned(),
                    json!({ "expiresAt": at }),
                )
            })
        })
        .collect())
}

fn take(store: &StateStore, id: &str) -> Api<Option<Grant>> {
    let _guard = LOCK
        .lock()
        .map_err(|_| api(ErrorCode::ServiceUnavailable, "migration grant lock", None))?;
    let mut all = read(store).map_err(xp)?;
    let old = all.grants.remove(id);
    if old.is_some() {
        write(store, &all).map_err(xp)?;
    }
    Ok(old)
}

// ---- Source side: root's page -------------------------------------------------------------------

/// `POST /api/server/nodes/{id}/migration-grant`: lets node `id` read this server's accounts for a
/// transfer. A grant already given to the node is replaced and its token revoked.
pub async fn grant(state: &AppState, caller: &CallerContext, id: &str, body: &Value) -> Api<Value> {
    nodes::interactive(caller)?;
    exact(body, &[], &["hours", "standing"]).map_err(xp)?;
    let (ttl, standing) = window(body).map_err(xp)?;
    let node = nodes::node(&state.store, id).map_err(xp)?;
    let (token_id, token) =
        nodes::mint(state, caller.principal_id(), "migration", &SCOPES, ttl).await?;
    let expires_at = format_ms_iso(now_ms() + ttl);
    if let Err(e) = nodes::call_node(
        state,
        &node,
        "POST",
        GRANT_PATH,
        Some(json!({ "token": token, "expiresAt": expires_at })),
    )
    .await
    {
        nodes::revoke(state, &token_id).await?;
        return Err(e);
    }
    let replaced = {
        let _guard = LOCK
            .lock()
            .map_err(|_| api(ErrorCode::ServiceUnavailable, "migration grant lock", None))?;
        let mut all = read(&state.store).map_err(xp)?;
        let old = all.grants.insert(
            id.to_owned(),
            Grant {
                token_id,
                expires_at: expires_at.clone(),
                standing,
                granted_at: crate::session::now_iso_utc(),
                granted_by: caller.username().to_owned(),
            },
        );
        write(&state.store, &all).map_err(xp)?;
        old
    };
    if let Some(old) = replaced {
        nodes::revoke(state, &old.token_id).await?;
    }
    nodes::audit(
        state,
        Some(caller),
        "server.nodes.migration_granted",
        host_of(&node),
        json!({ "id": id, "expiresAt": expires_at, "standing": standing }),
        true,
    )
    .await;
    nodes::read_view(state)
}

/// `DELETE /api/server/nodes/{id}/migration-grant`: the token stops working at once; the node is
/// told so it drops its copy, and a node that cannot be told holds a token that no longer works.
pub async fn withdraw(state: &AppState, caller: &CallerContext, id: &str) -> Api<Value> {
    nodes::interactive(caller)?;
    let node = nodes::node(&state.store, id).map_err(xp)?;
    let old = take(&state.store, id)?.ok_or_else(|| {
        api(
            ErrorCode::NotFound,
            "this node has no migration grant",
            Some("migration_grant_missing"),
        )
    })?;
    nodes::revoke(state, &old.token_id).await?;
    let peer_notified = nodes::call_node(state, &node, "POST", WITHDRAW_PATH, Some(json!({})))
        .await
        .is_ok();
    nodes::audit(
        state,
        Some(caller),
        "server.nodes.migration_revoked",
        host_of(&node),
        json!({ "id": id, "peerNotified": peer_notified }),
        true,
    )
    .await;
    let mut v = nodes::read_view(state)?;
    v["peerNotified"] = json!(peer_notified);
    Ok(v)
}

/// Unlinking revokes what this server granted the node and drops what the node granted us.
pub async fn forget(state: &AppState, id: &str) -> Api<()> {
    if let Some(old) = take(&state.store, id)? {
        nodes::revoke(state, &old.token_id).await?;
    }
    drop_credential(&state.store, id).map_err(xp)?;
    Ok(())
}

// ---- Destination side: the peer hands its grant over --------------------------------------------

/// `POST peer/migration-grant` from node `from`: keeps its token sealed as the transfer credential
/// of that node, replacing an earlier one.
pub fn receive(state: &AppState, from: &Value, body: &Value) -> Api<Value> {
    exact(body, &["token", "expiresAt"], &[]).map_err(xp)?;
    let token = body["token"]
        .as_str()
        .filter(|t| nodes::is_token(t))
        .ok_or_else(|| api(ErrorCode::Validation, "a migration token is required", None))?;
    let expires_at = body["expiresAt"]
        .as_str()
        .filter(|at| parse_iso_ms(at).is_some_and(|ms| ms > now_ms()))
        .ok_or_else(|| api(ErrorCode::Validation, "a future expiry is required", None))?;
    let sealed = crate::session::seal_secret_blob(
        "transfer-credential-seal",
        token.as_bytes(),
        state.server_secret(),
    )?;
    let id = save_credential(
        &state.store,
        from,
        &crate::session::sha256_hex(token)[..16],
        &hex::encode(sealed),
        expires_at,
    )
    .map_err(xp)?;
    Ok(json!({ "received": true, "credentialId": id }))
}

/// `POST peer/migration-grant/revoke` from node `from`.
pub fn received_revoked(state: &AppState, from: &Value) -> Api<Value> {
    let id = from["id"].as_str().unwrap_or_default();
    Ok(json!({ "removed": drop_credential(&state.store, id).map_err(xp)? }))
}

fn credentials(store: &StateStore) -> Result<Value> {
    store
        .server_settings()
        .read_or_default(CREDENTIALS, json!({ "credentials": [] }))
}

fn list_of(doc: &mut Value) -> Result<&mut Vec<Value>> {
    doc.get_mut("credentials")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "stored transfer credentials require inspection",
            )
        })
}

fn save_credential(
    store: &StateStore,
    from: &Value,
    fingerprint: &str,
    sealed: &str,
    expires_at: &str,
) -> Result<String> {
    let _guard = LOCK
        .lock()
        .map_err(|_| XpanelError::new(ErrorCode::ServiceUnavailable, "migration grant lock"))?;
    let node_id = from["id"].as_str().unwrap_or_default();
    let mut doc = credentials(store)?;
    let list = list_of(&mut doc)?;
    // A renewed grant keeps its credential id, so the sessions that use it go on.
    let kept = list
        .iter()
        .find(|c| c["nodeId"] == node_id)
        .and_then(|c| c["id"].as_str())
        .map(str::to_owned);
    list.retain(|c| c["nodeId"] != node_id);
    if list.len() >= crate::workspace_views::TRANSFER_CREDENTIAL_LIMIT {
        return Err(XpanelError::new(
            ErrorCode::LimitExceeded,
            "the transfer credential limit is reached; remove a credential first",
        ));
    }
    let id = kept.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    list.push(json!({
        "id": id,
        "label": format!("Migration from {}", from["hostname"].as_str().unwrap_or_default()),
        "kind": "node-grant",
        "nodeId": node_id,
        "fingerprint": fingerprint,
        "sealedToken": sealed,
        "expiresAt": expires_at,
        "createdAt": crate::session::now_iso_utc(),
        "createdBy": host_of(from),
    }));
    store.server_settings().write_json(CREDENTIALS, &doc)?;
    Ok(id)
}

fn drop_credential(store: &StateStore, node_id: &str) -> Result<bool> {
    let _guard = LOCK
        .lock()
        .map_err(|_| XpanelError::new(ErrorCode::ServiceUnavailable, "migration grant lock"))?;
    let mut doc = credentials(store)?;
    let list = list_of(&mut doc)?;
    let n = list.len();
    list.retain(|c| c["nodeId"] != node_id);
    let removed = list.len() != n;
    if removed {
        store.server_settings().write_json(CREDENTIALS, &doc)?;
    }
    Ok(removed)
}

/// The source of a session from node `node_id`: its management address, its pin and the
/// credential it granted us. A missing or expired grant says what root does on the source.
pub fn session_auth(store: &StateStore, node_id: &str) -> Result<Value> {
    let node = nodes::node(store, node_id)?;
    let doc = credentials(store)?;
    let cred = doc["credentials"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["kind"] == "node-grant" && c["nodeId"] == node_id)
        .ok_or_else(|| {
            nodes::refuse(
                ErrorCode::PreconditionFailed,
                "this node has not granted migration; allow it on the source under Server migration",
                Some("migration_grant_missing"),
            )
        })?;
    if !cred["expiresAt"]
        .as_str()
        .and_then(parse_iso_ms)
        .is_some_and(|at| at > now_ms())
    {
        return Err(nodes::refuse(
            ErrorCode::PreconditionFailed,
            "the migration grant of this node has expired; allow it again on the source",
            Some("migration_grant_expired"),
        ));
    }
    let target = nodes::Target::of(&node);
    Ok(json!({
        "kind": "api-token",
        "url": format!("https://{}:{}", target.hostname, target.port),
        "tokenId": cred["id"],
        "tlsFingerprint": nodes::colon_fingerprint(&target.fingerprint),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_lasts_a_bounded_window_or_stands_until_revoked() {
        assert_eq!(
            window(&json!({ "hours": 24 })).unwrap(),
            (86_400_000, false)
        );
        assert!(!window(&json!({ "hours": MAX_HOURS })).unwrap().1);
        assert_eq!(
            window(&json!({ "standing": true })).unwrap(),
            (STANDING_MS, true)
        );
        for bad in [
            json!({}),
            json!({ "hours": 0 }),
            json!({ "hours": MAX_HOURS + 1 }),
            json!({ "hours": "24" }),
            json!({ "standing": false }),
            json!({ "hours": 1, "standing": true }),
        ] {
            assert!(window(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn stored_grants_are_read_strictly() {
        let ok = json!({ "grants": { "node_aaaaaaaaaaaaaaaa": {
            "tokenId": "00000000-0000-4000-8000-000000000001",
            "expiresAt": "2026-12-20T00:00:00.000Z",
            "standing": false,
            "grantedAt": "2026-12-19T00:00:00.000Z",
            "grantedBy": "root",
        } } });
        assert!(serde_json::from_value::<Grants>(ok.clone()).is_ok());
        let mut extra = ok;
        extra["grants"]["node_aaaaaaaaaaaaaaaa"]["token"] = json!("xp_secret");
        assert!(serde_json::from_value::<Grants>(extra).is_err());
    }
}
