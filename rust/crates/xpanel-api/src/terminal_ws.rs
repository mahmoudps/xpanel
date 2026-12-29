//! WebSocket terminal bridge (`/api/terminal/ws`), single-use `TerminalTickets`,
//! and `TerminalRegistry` (`apps/api/src/{terminal-bridge,terminal-sessions}.ts`).

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD},
};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use xpanel_core::AuditOutcome;
use xpanel_core::counted::Counted;
use xpanel_db::NewAuditEntry;

use crate::AppState;
use crate::config::entry_point_admits_principal;
use crate::csrf::is_origin_permitted;
use crate::session::{AuthCheckOptions, RequestMeta};

pub const TERMINAL_WS_PATH: &str = "/api/terminal/ws";

/// The next input for the agent: every keystroke already waiting, joined up to the agent's
/// per-message limit, so typing faster than one agent round trip per key never fills the queue.
/// An input that would pass the limit waits in `carry` for the next batch.
async fn next_input_batch(
    rx: &mut mpsc::Receiver<String>,
    carry: &mut Option<String>,
) -> Option<String> {
    let mut data = match carry.take() {
        Some(d) => d,
        None => rx.recv().await?,
    };
    while let Ok(more) = rx.try_recv() {
        if data.len() + more.len() > TERMINAL_MAX_INPUT_BYTES {
            *carry = Some(more);
            break;
        }
        data.push_str(&more);
    }
    Some(data)
}
pub const TERMINAL_TICKET_TTL_MS: u64 = 60_000;
pub const TERMINAL_MAX_INPUT_BYTES: usize = 4096;
pub const TERMINAL_MAX_FRAME_BYTES: usize = 8192;
pub const TERMINAL_MAX_PENDING_INPUTS: usize = 32;
pub const TERMINAL_REAUTH_INTERVAL_MS: u64 = 30_000;
pub const TERMINAL_OPEN_DEADLINE_MS: u64 = 10_000;
pub const TERMINAL_MAX_PENDING_UPGRADES: usize = 16;
pub const TERMINAL_MAX_AGENT_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalKind {
    Root,
    Account,
    Container,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalContainer {
    pub id: String,
    pub shell: String,
    pub as_root: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalGrant {
    pub kind: TerminalKind,
    pub principal_id: String,
    pub actor: String,
    pub panel_session_id: String,
    pub origin: String,
    pub account_id: Option<String>,
    pub account_username: Option<String>,
    pub container: Option<TerminalContainer>,
}

#[derive(Debug, Clone)]
pub struct TerminalPresenter<'a> {
    pub principal_id: &'a str,
    pub panel_session_id: &'a str,
    pub origin: Option<&'a str>,
}

struct StoredTicket {
    grant: TerminalGrant,
    expires_at_ms: u64,
}

pub struct TerminalTickets {
    by_hash: Mutex<HashMap<String, StoredTicket>>,
    ttl_ms: u64,
}

impl Default for TerminalTickets {
    fn default() -> Self {
        Self::new(TERMINAL_TICKET_TTL_MS)
    }
}

impl TerminalTickets {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            by_hash: Mutex::new(HashMap::new()),
            ttl_ms,
        }
    }

    pub fn issue(&self, grant: TerminalGrant) -> (String, String) {
        let now = now_ms();
        let mut raw = [0u8; 32];
        rand::RngExt::fill(&mut rand::rng(), &mut raw);
        let ticket = URL_SAFE_NO_PAD.encode(raw);
        let digest = sha256_hex(&ticket);
        let expires_at_ms = now + self.ttl_ms;

        let mut guard = self.by_hash.lock().unwrap_or_else(|p| p.into_inner());
        guard.retain(|_, v| v.expires_at_ms > now && v.grant.principal_id != grant.principal_id);
        guard.insert(
            digest,
            StoredTicket {
                grant,
                expires_at_ms,
            },
        );
        (ticket, iso_from_ms(expires_at_ms))
    }

    pub fn consume(&self, ticket: &str, presenter: TerminalPresenter<'_>) -> Option<TerminalGrant> {
        let now = now_ms();
        let mut guard = self.by_hash.lock().unwrap_or_else(|p| p.into_inner());
        guard.retain(|_, v| v.expires_at_ms > now);
        if ticket.len() != 43
            || !ticket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        let digest = sha256_hex(ticket);
        let entry = guard.remove(&digest)?;
        if entry.expires_at_ms <= now
            || entry.grant.principal_id != presenter.principal_id
            || entry.grant.panel_session_id != presenter.panel_session_id
            || (!entry.grant.origin.is_empty()
                && Some(entry.grant.origin.as_str()) != presenter.origin)
        {
            return None;
        }
        Some(entry.grant)
    }
}

#[derive(Debug, Clone)]
pub struct TerminalOwner {
    pub principal_id: String,
    pub panel_session_id: String,
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TerminalRevocation {
    pub principal_id: Option<String>,
    pub panel_session_id: Option<String>,
    pub except_panel_session_id: Option<String>,
    pub account_id: Option<String>,
}

struct LiveTerminal {
    token: u64,
    owner: TerminalOwner,
    cancel_tx: mpsc::Sender<String>,
}

#[derive(Default)]
pub struct TerminalRegistry {
    live: Mutex<HashMap<String, LiveTerminal>>,
    next_token: Mutex<u64>,
}

impl TerminalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count_approx(&self) -> usize {
        self.live.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn has(&self, principal_id: &str) -> bool {
        self.live
            .lock()
            .map(|g| g.contains_key(principal_id))
            .unwrap_or(false)
    }

    pub fn claim(&self, owner: TerminalOwner) -> Option<(u64, mpsc::Receiver<String>)> {
        let mut guard = self.live.lock().unwrap_or_else(|p| p.into_inner());
        if guard.contains_key(&owner.principal_id) {
            return None;
        }
        let mut tok_guard = self.next_token.lock().unwrap_or_else(|p| p.into_inner());
        *tok_guard += 1;
        let token = *tok_guard;
        let (tx, rx) = mpsc::channel(4);
        guard.insert(
            owner.principal_id.clone(),
            LiveTerminal {
                token,
                owner,
                cancel_tx: tx,
            },
        );
        Some((token, rx))
    }

    pub fn release(&self, principal_id: &str, token: u64) {
        let mut guard = self.live.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.get(principal_id)
            && entry.token == token
        {
            guard.remove(principal_id);
        }
    }

    pub fn close(&self, principal_id: &str) -> bool {
        let guard = self.live.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.get(principal_id) {
            let _ = entry.cancel_tx.try_send("closed".to_string());
            true
        } else {
            false
        }
    }

    pub fn revoke(&self, rev: &TerminalRevocation) -> usize {
        if rev.principal_id.is_none() && rev.panel_session_id.is_none() && rev.account_id.is_none()
        {
            return 0;
        }
        let guard = self.live.lock().unwrap_or_else(|p| p.into_inner());
        let mut count = 0;
        for entry in guard.values() {
            let matches_principal = rev
                .principal_id
                .as_ref()
                .is_none_or(|p| &entry.owner.principal_id == p);
            let matches_session = rev
                .panel_session_id
                .as_ref()
                .is_none_or(|s| &entry.owner.panel_session_id == s);
            let matches_except = rev
                .except_panel_session_id
                .as_ref()
                .is_none_or(|s| &entry.owner.panel_session_id != s);
            let matches_account = rev
                .account_id
                .as_ref()
                .is_none_or(|a| entry.owner.account_id.as_ref() == Some(a));
            if matches_principal && matches_session && matches_except && matches_account {
                let _ = entry.cancel_tx.try_send("revoked".to_string());
                count += 1;
            }
        }
        count
    }

    pub fn close_all(&self) {
        let guard = self.live.lock().unwrap_or_else(|p| p.into_inner());
        for entry in guard.values() {
            let _ = entry.cancel_tx.try_send("closed".to_string());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalClientMessage {
    Open {
        ticket: String,
        cols: u16,
        rows: u16,
    },
    Input {
        data: String,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Close,
}

pub fn parse_terminal_client_message(raw: &str) -> Option<TerminalClientMessage> {
    if raw.len() > TERMINAL_MAX_FRAME_BYTES {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let msg_type = obj.get("type")?.as_str()?;
    match msg_type {
        "open" => {
            if obj.len() != 4 {
                return None;
            }
            let ticket = obj.get("ticket")?.as_str()?.to_string();
            let cols = obj.get("cols")?.as_u64()?;
            let rows = obj.get("rows")?.as_u64()?;
            if !(20..=500).contains(&cols) || !(5..=200).contains(&rows) {
                return None;
            }
            Some(TerminalClientMessage::Open {
                ticket,
                cols: cols as u16,
                rows: rows as u16,
            })
        }
        "input" => {
            if obj.len() != 2 {
                return None;
            }
            let data = obj.get("data")?.as_str()?;
            if data.is_empty() || data.len() > TERMINAL_MAX_INPUT_BYTES {
                return None;
            }
            Some(TerminalClientMessage::Input {
                data: data.to_string(),
            })
        }
        "resize" => {
            if obj.len() != 3 {
                return None;
            }
            let cols = obj.get("cols")?.as_u64()?;
            let rows = obj.get("rows")?.as_u64()?;
            if !(20..=500).contains(&cols) || !(5..=200).contains(&rows) {
                return None;
            }
            Some(TerminalClientMessage::Resize {
                cols: cols as u16,
                rows: rows as u16,
            })
        }
        "close" => {
            if obj.len() != 1 {
                return None;
            }
            Some(TerminalClientMessage::Close)
        }
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct TerminalIdentity {
    principal_id: String,
    panel_session_id: String,
    client_ip: Option<String>,
}

static PENDING_TERMINAL_UPGRADES: AtomicUsize = AtomicUsize::new(0);

/// Axum `GET /api/terminal/ws` handler (`apps/api/src/terminal-bridge.ts`).
pub async fn handle_terminal_ws_upgrade_from_routes(
    state: AppState,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    query_str: &str,
) -> Response {
    let meta = RequestMeta {
        remote_addr: state
            .extract_client_ip(&headers)
            .and_then(|s| s.parse().ok()),
        trusted_ingress: state.is_valid_ingress_secret(&headers),
        is_tls: state.is_verified_https(&headers),
        cli_peer: None,
        method: Some("GET".to_owned()),
        path: Some(TERMINAL_WS_PATH.to_owned()),
    };
    let has_query = !query_str.is_empty();
    let uri: axum::http::Uri = TERMINAL_WS_PATH.parse().expect("static URI");
    handle_terminal_ws_upgrade_inner(ws, state, headers, meta, has_query, &uri).await
}

async fn handle_terminal_ws_upgrade_inner(
    ws: WebSocketUpgrade,
    state: AppState,
    headers: HeaderMap,
    meta: RequestMeta,
    has_query: bool,
    uri: &axum::http::Uri,
) -> Response {
    let Some(pending) = Counted::below(&PENDING_TERMINAL_UPGRADES, TERMINAL_MAX_PENDING_UPGRADES)
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("cache-control", "no-store")],
            "Service Unavailable",
        )
            .into_response();
    };
    if has_query
        || headers
            .get("sec-websocket-version")
            .and_then(|v| v.to_str().ok())
            != Some("13")
    {
        return (
            StatusCode::BAD_REQUEST,
            [("cache-control", "no-store")],
            "Bad Request",
        )
            .into_response();
    }

    let Some(origin) = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
    else {
        return (
            StatusCode::FORBIDDEN,
            [("cache-control", "no-store")],
            "Forbidden",
        )
            .into_response();
    };
    let secure = state.use_secure_cookies(&headers, meta.is_tls, meta.cli_peer.is_some());
    if !is_origin_permitted(
        &origin,
        state.allowed_origins_slice(),
        uri,
        &headers,
        secure,
    ) {
        return (
            StatusCode::FORBIDDEN,
            [("cache-control", "no-store")],
            "Forbidden",
        )
            .into_response();
    }

    if state.admission.is_managed() {
        let adm = state.admission.clone();
        let allowed = tokio::task::spawn_blocking(move || adm.assert_writes_allowed())
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        if !allowed {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("content-type", "application/problem+json")
                .header("retry-after", "5")
                .header("cache-control", "no-store")
                .body(axum::body::Body::from(
                    serde_json::json!({ "error": xpanel_core::protocol::PANEL_CLOSED }).to_string(),
                ))
                .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
        }
    }

    let identity = authenticate_terminal_identity(&state, &headers, &meta).await;
    drop(pending);

    let Some(identity) = identity else {
        return (
            StatusCode::UNAUTHORIZED,
            [("cache-control", "no-store")],
            "Unauthorized",
        )
            .into_response();
    };

    let ep = state.entry_point();
    ws.max_message_size(TERMINAL_MAX_FRAME_BYTES)
        .max_frame_size(TERMINAL_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let fut = run_terminal_ws(socket, state, headers, meta, identity, origin);
            if let Some(ep) = ep {
                crate::LISTENER_ENTRY_POINT.scope(ep, fut).await;
            } else {
                fut.await;
            }
        })
}

async fn authenticate_terminal_identity(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
) -> Option<TerminalIdentity> {
    if state.config.require_secure_cookies
        && !state.is_verified_https_with_meta(headers, meta.is_tls, meta.cli_peer.is_some())
    {
        return None;
    }
    let uri: axum::http::Uri = TERMINAL_WS_PATH.parse().ok()?;
    let caller = state
        .authenticate_headers(
            headers,
            &Method::GET,
            &uri,
            meta,
            AuthCheckOptions {
                touch_session: false,
                allow_unverified_mfa: false,
                allow_invalid_csrf: true,
            },
        )
        .await
        .ok()?;
    if !caller.mfa_verified
        || caller.session_id.is_none()
        || caller.api_token_id.is_some()
        || caller.team.is_some()
        || caller.impersonator.is_some()
    {
        return None;
    }
    if let Some(ep) = state.entry_point()
        && !entry_point_admits_principal(ep, caller.kind_str(), caller.username())
    {
        return None;
    }
    if caller.is_user() {
        let aid = caller.account_id()?.to_owned();
        let store = state.store.clone();
        let (acct, plan) = tokio::task::spawn_blocking(move || {
            let acct = store.get_account_by_id(&aid).ok().flatten()?;
            let plan = store.get_plan(&acct.plan_id).ok().flatten()?;
            Some((acct, plan))
        })
        .await
        .ok()
        .flatten()?;
        if acct.status != xpanel_core::AccountStatus::Active
            || acct.trash.is_some()
            || acct.shell != xpanel_core::ShellAccess::Jailed
            || plan.shell != xpanel_core::ShellAccess::Jailed
        {
            return None;
        }
        let account = xpanel_core::Account::from(&acct);
        if state
            .assert_account_features(&caller, &account, &["terminal"])
            .await
            .is_err()
        {
            return None;
        }
    }
    Some(TerminalIdentity {
        principal_id: caller.principal_id().to_string(),
        panel_session_id: caller.session_id?,
        client_ip: state.extract_client_ip_with_meta(headers, meta.remote_addr),
    })
}

async fn run_terminal_ws(
    socket: WebSocket,
    state: AppState,
    headers: HeaderMap,
    meta: RequestMeta,
    identity: TerminalIdentity,
    origin: String,
) {
    let session_uuid = uuid::Uuid::new_v4().to_string();
    let (mut ws_tx, mut ws_rx) = socket.split();

    let open_deadline = tokio::time::sleep(Duration::from_millis(TERMINAL_OPEN_DEADLINE_MS));
    tokio::pin!(open_deadline);

    let (ticket, cols, rows) = tokio::select! {
        _ = &mut open_deadline => {
            let _ = ws_tx.send(Message::Text(serde_json::json!({"type":"end","reason":"denied"}).to_string().into())).await;
            let _ = ws_tx.close().await;
            return;
        }
        msg = ws_rx.next() => {
            match msg {
                Some(Ok(Message::Text(txt))) => {
                    match parse_terminal_client_message(&txt) {
                        Some(TerminalClientMessage::Open { ticket, cols, rows }) => (ticket, cols, rows),
                        Some(TerminalClientMessage::Close) => {
                            let _ = ws_tx.send(Message::Text(serde_json::json!({"type":"end","reason":"closed"}).to_string().into())).await;
                            let _ = ws_tx.close().await;
                            return;
                        }
                        _ => {
                            let _ = ws_tx.send(Message::Text(serde_json::json!({"type":"end","reason":"protocol"}).to_string().into())).await;
                            let _ = ws_tx.close().await;
                            return;
                        }
                    }
                }
                _ => {
                    let _ = ws_tx.close().await;
                    return;
                }
            }
        }
    };

    let Some(grant) = state.terminal_tickets.consume(
        &ticket,
        TerminalPresenter {
            principal_id: &identity.principal_id,
            panel_session_id: &identity.panel_session_id,
            origin: Some(&origin),
        },
    ) else {
        let _ = ws_tx
            .send(Message::Text(
                serde_json::json!({"type":"end","reason":"denied"})
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = ws_tx.close().await;
        return;
    };

    let owner = TerminalOwner {
        principal_id: grant.principal_id.clone(),
        panel_session_id: grant.panel_session_id.clone(),
        account_id: grant.account_id.clone(),
    };
    let Some((claim_token, mut revoke_rx)) = state.terminal_registry.claim(owner) else {
        let _ = ws_tx
            .send(Message::Text(
                serde_json::json!({"type":"end","reason":"busy"})
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = ws_tx.close().await;
        return;
    };

    let (opened_action, closed_action, target) = match grant.kind {
        TerminalKind::Root => (
            "server.terminal.session_opened",
            "server.terminal.session_closed",
            "server:terminal".to_string(),
        ),
        TerminalKind::Container => (
            "server.container.terminal_opened",
            "server.container.terminal_closed",
            format!(
                "account:{}",
                grant.account_username.as_deref().unwrap_or("")
            ),
        ),
        TerminalKind::Account => (
            "account.terminal.session_opened",
            "account.terminal.session_closed",
            format!(
                "account:{}",
                grant.account_username.as_deref().unwrap_or("")
            ),
        ),
    };

    let mut open_detail = BTreeMap::new();
    open_detail.insert("sessionId".to_string(), serde_json::json!(session_uuid));
    open_detail.insert(
        "clientIp".to_string(),
        serde_json::json!(identity.client_ip),
    );
    open_detail.insert(
        "account".to_string(),
        serde_json::json!(grant.account_username),
    );
    if state
        .emit_audit(
            NewAuditEntry {
                actor: grant.actor.clone(),
                action: opened_action.to_string(),
                target: target.clone(),
                detail: open_detail,
                outcome: AuditOutcome::Ok,
                principal_id: Some(grant.principal_id.clone()),
                ip: identity.client_ip.clone(),
            },
            None,
        )
        .await
        .is_err()
    {
        state
            .terminal_registry
            .release(&grant.principal_id, claim_token);
        let _ = ws_tx
            .send(Message::Text(
                serde_json::json!({"type":"end","reason":"audit_failed"})
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = ws_tx.close().await;
        return;
    }

    let open_payload = match (&grant.container, &grant.account_username) {
        (Some(c), Some(acct)) => serde_json::json!({
            "kind": grant.kind,
            "cols": cols,
            "rows": rows,
            "account": acct,
            "containerId": c.id,
            "shell": c.shell,
            "asRoot": c.as_root,
        }),
        _ => serde_json::json!({
            "kind": grant.kind,
            "cols": cols,
            "rows": rows,
        }),
    };

    let agent_open = state
        .agent
        .call_json(
            Method::POST,
            "/terminal/sessions",
            Some(&grant.principal_id),
            Some(open_payload),
        )
        .await;

    let agent_session = match agent_open {
        Ok(val) => val.get("session").cloned().unwrap_or(val),
        Err(_) => {
            finish_terminal(
                &state,
                &mut ws_tx,
                &grant,
                &identity,
                &session_uuid,
                closed_action,
                &target,
                claim_token,
                None,
                "unavailable",
                None,
                0,
            )
            .await;
            return;
        }
    };
    let agent_id = agent_session
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if agent_id.is_empty() {
        finish_terminal(
            &state,
            &mut ws_tx,
            &grant,
            &identity,
            &session_uuid,
            closed_action,
            &target,
            claim_token,
            None,
            "unavailable",
            None,
            0,
        )
        .await;
        return;
    }

    let output_stream = match state
        .agent
        .open_stream(
            Method::GET,
            &format!("/terminal/sessions/{agent_id}/stream"),
            Some(&grant.principal_id),
            None,
            &[],
            Some(Duration::from_secs(3600)),
        )
        .await
    {
        Ok(resp) if resp.status() == StatusCode::OK => resp,
        _ => {
            finish_terminal(
                &state,
                &mut ws_tx,
                &grant,
                &identity,
                &session_uuid,
                closed_action,
                &target,
                claim_token,
                Some(&agent_id),
                "unavailable",
                None,
                0,
            )
            .await;
            return;
        }
    };

    let started_ms = now_ms();
    let ready_msg = serde_json::json!({
        "type": "ready",
        "session": {
            "id": session_uuid,
            "startedAt": iso_from_ms(started_ms),
            "idleTimeoutSeconds": agent_session.get("idleTimeoutSeconds").cloned().unwrap_or(serde_json::json!(900)),
            "absoluteTimeoutSeconds": agent_session.get("absoluteTimeoutSeconds").cloned().unwrap_or(serde_json::json!(3600)),
        }
    });
    if ws_tx
        .send(Message::Text(ready_msg.to_string().into()))
        .await
        .is_err()
    {
        finish_terminal(
            &state,
            &mut ws_tx,
            &grant,
            &identity,
            &session_uuid,
            closed_action,
            &target,
            claim_token,
            Some(&agent_id),
            "closed",
            None,
            started_ms,
        )
        .await;
        return;
    }

    let (input_tx, mut input_rx) = mpsc::channel::<String>(TERMINAL_MAX_PENDING_INPUTS);
    let (input_err_tx, mut input_err_rx) = oneshot::channel::<()>();
    let agent_for_input = state.agent.clone();
    let pid_for_input = grant.principal_id.clone();
    let aid_for_input = agent_id.clone();
    tokio::spawn(async move {
        let mut carry = None;
        while let Some(data) = next_input_batch(&mut input_rx, &mut carry).await {
            let res = agent_for_input
                .call_json(
                    Method::POST,
                    &format!("/terminal/sessions/{aid_for_input}/input"),
                    Some(&pid_for_input),
                    Some(serde_json::json!({ "data": data })),
                )
                .await;
            if res.is_err() {
                let _ = input_err_tx.send(());
                break;
            }
        }
    });

    let mut reauth = tokio::time::interval(Duration::from_millis(TERMINAL_REAUTH_INTERVAL_MS));
    reauth.tick().await;
    let mut out_stream = axum::body::Body::new(output_stream.into_body()).into_data_stream();
    let mut buffered = String::new();
    let mut utf8_pending: Vec<u8> = Vec::new();
    let mut end_reason = "closed".to_string();
    let mut end_code: Option<i64> = None;

    'session: loop {
        tokio::select! {
            reason = revoke_rx.recv() => {
                end_reason = reason.unwrap_or_else(|| "revoked".to_string());
                break 'session;
            }
            _ = &mut input_err_rx => {
                end_reason = "error".to_string();
                break 'session;
            }
            _ = reauth.tick() => {
                let Some(fresh) = authenticate_terminal_identity(&state, &headers, &meta).await else {
                    end_reason = "revoked".to_string();
                    break 'session;
                };
                if fresh.principal_id != identity.principal_id
                    || fresh.panel_session_id != identity.panel_session_id
                {
                    end_reason = "revoked".to_string();
                    break 'session;
                }
            }
            chunk = out_stream.next() => {
                match chunk {
                    Some(Ok(bytes)) => {
                        let Ok(s) = std::str::from_utf8(&bytes) else {
                            end_reason = "error".to_string();
                            break 'session;
                        };
                        buffered.push_str(s);
                        if buffered.len() > TERMINAL_MAX_AGENT_LINE_BYTES {
                            end_reason = "error".to_string();
                            break 'session;
                        }
                        while let Some(pos) = buffered.find('\n') {
                            let line_str = buffered[..pos].trim().to_string();
                            buffered.drain(..=pos);
                            if line_str.is_empty() {
                                continue;
                            }
                            let Ok(line) = serde_json::from_str::<serde_json::Value>(&line_str) else {
                                end_reason = "error".to_string();
                                break 'session;
                            };
                            if let Some(b64) = line.get("o").and_then(|v| v.as_str()) {
                                if let Ok(raw) = BASE64_STANDARD.decode(b64) {
                                    utf8_pending.extend_from_slice(&raw);
                                    let text = decode_utf8_prefix(&mut utf8_pending);
                                    if !text.is_empty() {
                                        let out_msg = serde_json::json!({ "type": "output", "data": text });
                                        if ws_tx.send(Message::Text(out_msg.to_string().into())).await.is_err() {
                                            end_reason = "closed".to_string();
                                            break 'session;
                                        }
                                    }
                                }
                            } else if let Some(end_obj) = line.get("end").and_then(|v| v.as_object()) {
                                if let Some(r) = end_obj.get("reason").and_then(|v| v.as_str()) {
                                    if is_valid_reason(r) {
                                        end_reason = r.to_string();
                                    } else {
                                        end_reason = "error".to_string();
                                    }
                                }
                                end_code = end_obj.get("code").and_then(|v| v.as_i64());
                                break 'session;
                            }
                        }
                    }
                    _ => {
                        end_reason = "error".to_string();
                        break 'session;
                    }
                }
            }
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(Message::Text(txt))) => {
                        match parse_terminal_client_message(&txt) {
                            Some(TerminalClientMessage::Input { data }) => {
                                if input_tx.try_send(data).is_err() {
                                    end_reason = "overflow".to_string();
                                    break 'session;
                                }
                            }
                            Some(TerminalClientMessage::Resize { cols, rows }) => {
                                let _ = state.agent.call_json(
                                    Method::POST,
                                    &format!("/terminal/sessions/{agent_id}/resize"),
                                    Some(&grant.principal_id),
                                    Some(serde_json::json!({ "cols": cols, "rows": rows })),
                                ).await;
                            }
                            Some(TerminalClientMessage::Close) => {
                                end_reason = "closed".to_string();
                                break 'session;
                            }
                            _ => {
                                end_reason = "protocol".to_string();
                                break 'session;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(d))) => {
                        let _ = ws_tx.send(Message::Pong(d)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        end_reason = "closed".to_string();
                        break 'session;
                    }
                    _ => {
                        end_reason = "protocol".to_string();
                        break 'session;
                    }
                }
            }
        }
    }

    drop(input_tx);
    finish_terminal(
        &state,
        &mut ws_tx,
        &grant,
        &identity,
        &session_uuid,
        closed_action,
        &target,
        claim_token,
        Some(&agent_id),
        &end_reason,
        end_code,
        started_ms,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn finish_terminal(
    state: &AppState,
    ws_tx: &mut futures::stream::SplitSink<WebSocket, Message>,
    grant: &TerminalGrant,
    identity: &TerminalIdentity,
    session_uuid: &str,
    closed_action: &str,
    target: &str,
    claim_token: u64,
    agent_id: Option<&str>,
    reason: &str,
    code: Option<i64>,
    started_ms: u64,
) {
    let end_payload = match code {
        Some(c) => serde_json::json!({ "type": "end", "reason": reason, "code": c }),
        None => serde_json::json!({ "type": "end", "reason": reason }),
    };
    let _ = ws_tx
        .send(Message::Text(end_payload.to_string().into()))
        .await;
    let _ = ws_tx.close().await;

    if let Some(aid) = agent_id {
        let _ = state
            .agent
            .call_json(
                Method::DELETE,
                &format!("/terminal/sessions/{aid}"),
                Some(&grant.principal_id),
                None,
            )
            .await;
    }

    state
        .terminal_registry
        .release(&grant.principal_id, claim_token);

    let duration_secs = if started_ms > 0 {
        (now_ms().saturating_sub(started_ms) + 500) / 1000
    } else {
        0
    };
    let mut detail = BTreeMap::new();
    detail.insert("sessionId".to_string(), serde_json::json!(session_uuid));
    detail.insert(
        "clientIp".to_string(),
        serde_json::json!(identity.client_ip),
    );
    detail.insert(
        "account".to_string(),
        serde_json::json!(grant.account_username),
    );
    detail.insert("reason".to_string(), serde_json::json!(reason));
    detail.insert(
        "durationSeconds".to_string(),
        serde_json::json!(duration_secs),
    );
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: grant.actor.clone(),
                action: closed_action.to_string(),
                target: target.to_string(),
                detail,
                outcome: AuditOutcome::Ok,
                principal_id: Some(grant.principal_id.clone()),
                ip: identity.client_ip.clone(),
            },
            None,
        )
        .await;
}

fn decode_utf8_prefix(buf: &mut Vec<u8>) -> String {
    match std::str::from_utf8(buf) {
        Ok(s) => {
            let out = s.to_string();
            buf.clear();
            out
        }
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            let valid = String::from_utf8_lossy(&buf[..valid_up_to]).to_string();
            if let Some(err_len) = err.error_len() {
                buf.drain(..valid_up_to + err_len);
                format!("{valid}\u{FFFD}")
            } else {
                buf.drain(..valid_up_to);
                valid
            }
        }
    }
}

fn is_valid_reason(r: &str) -> bool {
    !r.is_empty() && r.len() <= 32 && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn iso_from_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let nanos = ((ms % 1000) * 1_000_000) as i32;
    time::OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|dt| dt.replace_nanosecond(nanos as u32).ok())
        .and_then(|dt| {
            dt.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waiting_keystrokes_reach_the_agent_as_one_input_within_the_limit() {
        let (tx, mut rx) = mpsc::channel::<String>(TERMINAL_MAX_PENDING_INPUTS);
        for c in "id; hostname\r".chars() {
            tx.try_send(c.to_string()).unwrap();
        }
        let big = "x".repeat(TERMINAL_MAX_INPUT_BYTES - 2);
        tx.try_send(big.clone()).unwrap();
        tx.try_send("ab".into()).unwrap();
        drop(tx);
        let mut carry = None;
        assert_eq!(
            next_input_batch(&mut rx, &mut carry).await.as_deref(),
            Some("id; hostname\r")
        );
        assert_eq!(
            next_input_batch(&mut rx, &mut carry).await,
            Some(format!("{big}ab"))
        );
        assert_eq!(next_input_batch(&mut rx, &mut carry).await, None);
    }
}
