//! Role-scoped live event hub (`LiveEventHub`) and `/api/ws` WebSocket handler
//! (`apps/api/src/ws.ts`, `packages/core/src/rules/events.ts`).

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

use crate::AppState;
use crate::config::is_mailbox_principal_username;
use crate::csrf::is_origin_permitted;
use crate::session::{AuthCheckOptions, RequestMeta};

pub const WS_MAX_FRAME_BYTES: usize = 64 * 1024;
pub const WS_MAX_QUEUED_EVENTS: usize = 32;
pub const WS_MAX_QUEUED_BYTES: usize = 256 * 1024;
pub const WS_MAX_HISTORY_BYTES: usize = 1024 * 1024;
pub const WS_MAX_HISTORY_LEN: usize = 100;
pub const WS_MAX_NETWORK_CLIENTS: usize = 256;
pub const WS_MAX_PENDING_UPGRADES: usize = 32;
pub const WS_HEARTBEAT_INTERVAL_MS: u64 = 30_000;
pub const WS_PONG_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEventScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reseller_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_login: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvent {
    pub id: String,
    pub at: String,
    pub kind: String,
    pub scope: LiveEventScope,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequencedLiveEvent {
    #[serde(flatten)]
    pub event: LiveEvent,
    pub seq: u64,
}

impl SequencedLiveEvent {
    pub fn scope_label(&self) -> &'static str {
        if self.event.scope.mailbox_login.is_some() {
            "mailbox"
        } else if self.event.scope.account_id.is_some() {
            "account"
        } else if self.event.scope.reseller_id.is_some() {
            "reseller"
        } else {
            "global"
        }
    }

    pub fn to_wire_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.event.id,
            "seq": self.seq,
            "type": self.event.kind,
            "scope": self.scope_label(),
            "accountId": self.event.scope.account_id,
            "timestamp": self.event.at,
            "payload": self.event.data,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventSubscriber {
    Root {
        id: String,
        username: String,
    },
    Reseller {
        id: String,
        username: String,
        owned_account_ids: HashSet<String>,
    },
    User {
        id: String,
        username: String,
        account_id: String,
        mailbox_login: Option<String>,
    },
    Service {
        id: Option<String>,
        login: String,
    },
}

impl EventSubscriber {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Root { .. } => "root",
            Self::Reseller { .. } => "reseller",
            Self::User { .. } => "user",
            Self::Service { .. } => "service",
        }
    }

    pub fn matches_identity(&self, initial: &Self) -> bool {
        if self.kind_name() != initial.kind_name() {
            return false;
        }
        match (self, initial) {
            (Self::Root { id: a, .. }, Self::Root { id: b, .. }) => a == b,
            (Self::Reseller { id: a, .. }, Self::Reseller { id: b, .. }) => a == b,
            (
                Self::User {
                    id: id_a,
                    account_id: acc_a,
                    mailbox_login: mbx_a,
                    ..
                },
                Self::User {
                    id: id_b,
                    account_id: acc_b,
                    mailbox_login: mbx_b,
                    ..
                },
            ) => {
                id_a == id_b
                    && acc_a == acc_b
                    && mbx_a.as_deref().map(str::to_ascii_lowercase)
                        == mbx_b.as_deref().map(str::to_ascii_lowercase)
            }
            (Self::Service { login: a, .. }, Self::Service { login: b, .. }) => {
                a.eq_ignore_ascii_case(b)
            }
            _ => false,
        }
    }
}

/// Exact RBAC filter matching `packages/core/src/rules/events.ts` `canReceiveLiveEvent`.
pub fn can_receive_live_event(subscriber: &EventSubscriber, event: &LiveEvent) -> bool {
    let mailbox_event = matches!(
        event.kind.as_str(),
        "mail.received" | "mail.flags" | "mail.changed"
    );
    if mailbox_event {
        let has_acc = event
            .scope
            .account_id
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let has_mbx = event
            .scope
            .mailbox_login
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        if !has_acc || !has_mbx {
            return false;
        }
    }
    if event.kind == "mail.changed" {
        let Some(obj) = event.data.as_object() else {
            return false;
        };
        if obj.len() != 1 || obj.get("folder").and_then(|v| v.as_str()) != Some("INBOX") {
            return false;
        }
    }
    if event.kind == "mail.flags" {
        let Some(obj) = event.data.as_object() else {
            return false;
        };
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "mailbox" | "folder" | "uid" | "flags"))
        {
            return false;
        }
        if obj.get("folder").and_then(|v| v.as_str()) != Some("INBOX") {
            return false;
        }
        let scope_mbx = event.scope.mailbox_login.as_deref().unwrap_or("");
        let Some(data_mbx) = obj.get("mailbox").and_then(|v| v.as_str()) else {
            return false;
        };
        if !data_mbx.eq_ignore_ascii_case(scope_mbx) {
            return false;
        }
        let Some(uid) = obj.get("uid").and_then(|v| v.as_u64()) else {
            return false;
        };
        if uid < 1 || uid > u32::MAX as u64 {
            return false;
        }
        let Some(flags) = obj.get("flags").and_then(|v| v.as_array()) else {
            return false;
        };
        if flags.len() > 128
            || flags.iter().any(|f| {
                f.as_str()
                    .map(|s| s.len() > 128 || s.chars().any(|c| matches!(c, '\r' | '\n' | '\0')))
                    .unwrap_or(true)
            })
        {
            return false;
        }
    }

    match subscriber {
        EventSubscriber::Root { .. } => true,
        EventSubscriber::Reseller {
            id,
            owned_account_ids,
            ..
        } => {
            if mailbox_event || event.scope.mailbox_login.is_some() {
                return false;
            }
            if event.scope.reseller_id.as_deref() == Some(id.as_str()) {
                return true;
            }
            if let Some(acc) = &event.scope.account_id {
                return owned_account_ids.contains(acc);
            }
            false
        }
        EventSubscriber::User {
            account_id,
            mailbox_login,
            ..
        } => {
            if event.scope.account_id.as_deref() != Some(account_id.as_str()) {
                return false;
            }
            if mailbox_event || event.scope.mailbox_login.is_some() || mailbox_login.is_some() {
                return match (
                    mailbox_login.as_deref(),
                    event.scope.mailbox_login.as_deref(),
                ) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => false,
                };
            }
            true
        }
        EventSubscriber::Service { login, .. } => event
            .scope
            .mailbox_login
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(login)),
    }
}

#[derive(Debug, Clone, Default)]
pub struct EventResyncOptions {
    pub limit: Option<usize>,
    pub after_seq: Option<u64>,
    pub after_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventResyncSnapshot {
    pub events: Vec<SequencedLiveEvent>,
    pub cursor: u64,
    pub oldest_retained_seq: Option<u64>,
    pub resync_required: bool,
}

struct HistoryEntry {
    seq: u64,
    event: SequencedLiveEvent,
    bytes: usize,
}

struct RegisteredClient {
    subscriber: EventSubscriber,
    tx: mpsc::Sender<SequencedLiveEvent>,
}

struct HubInner {
    max_history: usize,
    history: VecDeque<HistoryEntry>,
    history_bytes: usize,
    last_seq: u64,
    next_client_id: u64,
    clients: std::collections::HashMap<u64, RegisteredClient>,
}

pub struct LiveEventHub {
    inner: Mutex<HubInner>,
    active_network_clients: AtomicUsize,
    pending_upgrades: AtomicUsize,
    heartbeat_interval: Duration,
    pong_timeout: Duration,
}

impl Default for LiveEventHub {
    fn default() -> Self {
        Self::new(WS_MAX_HISTORY_LEN)
    }
}

impl LiveEventHub {
    pub fn new(max_history: usize) -> Self {
        let clamped = max_history.clamp(1, WS_MAX_HISTORY_LEN);
        Self {
            inner: Mutex::new(HubInner {
                max_history: clamped,
                history: VecDeque::with_capacity(clamped),
                history_bytes: 0,
                last_seq: 0,
                next_client_id: 1,
                clients: std::collections::HashMap::new(),
            }),
            active_network_clients: AtomicUsize::new(0),
            pending_upgrades: AtomicUsize::new(0),
            heartbeat_interval: Duration::from_millis(WS_HEARTBEAT_INTERVAL_MS),
            pong_timeout: Duration::from_millis(WS_PONG_TIMEOUT_MS),
        }
    }

    pub fn client_count(&self) -> usize {
        self.inner.lock().map(|g| g.clients.len()).unwrap_or(0)
    }

    pub fn latest_seq(&self) -> u64 {
        self.inner.lock().map(|g| g.last_seq).unwrap_or(0)
    }

    pub fn broadcast(&self, event: LiveEvent) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.last_seq += 1;
        let seq = guard.last_seq;
        let sequenced = SequencedLiveEvent { event, seq };
        let bytes = serde_json::to_string(&sequenced)
            .map(|s| s.len())
            .unwrap_or(WS_MAX_FRAME_BYTES + 1);
        if bytes <= WS_MAX_FRAME_BYTES {
            guard.history.push_back(HistoryEntry {
                seq,
                event: sequenced.clone(),
                bytes,
            });
            guard.history_bytes += bytes;
            while guard.history.len() > guard.max_history
                || guard.history_bytes > WS_MAX_HISTORY_BYTES
            {
                if let Some(dropped) = guard.history.pop_front() {
                    guard.history_bytes = guard.history_bytes.saturating_sub(dropped.bytes);
                } else {
                    break;
                }
            }
        }
        let mut scheduled = 0usize;
        let mut dead = Vec::new();
        for (&id, client) in &guard.clients {
            if !can_receive_live_event(&client.subscriber, &sequenced.event) {
                continue;
            }
            match client.tx.try_send(sequenced.clone()) {
                Ok(()) => scheduled += 1,
                Err(_) => dead.push(id),
            }
        }
        for id in dead {
            guard.clients.remove(&id);
        }
        scheduled
    }

    pub fn resync_for(
        &self,
        subscriber: &EventSubscriber,
        opts: &EventResyncOptions,
    ) -> EventResyncSnapshot {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let max = opts
            .limit
            .unwrap_or(WS_MAX_HISTORY_LEN)
            .min(WS_MAX_HISTORY_LEN);
        let oldest_retained_seq = guard.history.front().map(|h| h.seq);
        let after_seq = opts.after_seq;
        let after_id = opts.after_id.as_deref().filter(|s| !s.is_empty());

        let mut resync_required = false;
        if let Some(aseq) = after_seq {
            if let Some(oldest) = oldest_retained_seq {
                if aseq > 0 && aseq < oldest.saturating_sub(1) {
                    resync_required = true;
                }
            } else if aseq > 0 && guard.last_seq > aseq {
                resync_required = true;
            }
            if aseq > guard.last_seq {
                resync_required = true;
            }
        }

        let mut start_index = 0usize;
        if let Some(aid) = after_id {
            if let Some(pos) = guard.history.iter().position(|h| h.event.event.id == aid) {
                start_index = pos + 1;
            } else {
                resync_required = true;
            }
        }

        if max == 0 {
            return EventResyncSnapshot {
                events: Vec::new(),
                cursor: guard.last_seq,
                oldest_retained_seq,
                resync_required,
            };
        }

        let mut matching: Vec<SequencedLiveEvent> = guard
            .history
            .iter()
            .skip(start_index)
            .filter(|h| {
                if let Some(aseq) = after_seq
                    && h.seq <= aseq
                {
                    return false;
                }
                can_receive_live_event(subscriber, &h.event.event)
            })
            .map(|h| h.event.clone())
            .collect();

        if matching.len() > max {
            let drain_count = matching.len() - max;
            matching.drain(..drain_count);
        }

        EventResyncSnapshot {
            events: matching,
            cursor: guard.last_seq,
            oldest_retained_seq,
            resync_required,
        }
    }

    fn register(&self, subscriber: EventSubscriber) -> (u64, mpsc::Receiver<SequencedLiveEvent>) {
        let (tx, rx) = mpsc::channel(WS_MAX_QUEUED_EVENTS);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let id = guard.next_client_id;
        guard.next_client_id += 1;
        guard
            .clients
            .insert(id, RegisteredClient { subscriber, tx });
        (id, rx)
    }

    fn update_subscriber(&self, id: u64, subscriber: EventSubscriber) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = guard.clients.get_mut(&id) {
            c.subscriber = subscriber;
        }
    }

    fn unregister(&self, id: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.clients.remove(&id);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsQueryParams {
    pub replay: Option<String>,
    pub after_seq: Option<u64>,
    pub cursor: Option<u64>,
    pub after_id: Option<String>,
}

/// Axum `GET /api/ws` handler (`apps/api/src/ws.ts` + `server.ts:authenticateUpgrade`).
pub async fn handle_ws_upgrade_from_routes(
    state: AppState,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    query_str: &str,
) -> Response {
    let query: WsQueryParams = serde_json::Value::Object(
        url::form_urlencoded::parse(query_str.as_bytes())
            .into_owned()
            .filter_map(|(k, v)| match k.as_str() {
                "afterSeq" | "cursor" => v
                    .parse::<u64>()
                    .ok()
                    .map(|n| (k, serde_json::Value::Number(n.into()))),
                "afterId" | "replay" => Some((k, serde_json::Value::String(v))),
                _ => None,
            })
            .collect(),
    )
    .try_into_ws_query();
    let meta = RequestMeta {
        remote_addr: state
            .extract_client_ip(&headers)
            .and_then(|s| s.parse().ok()),
        trusted_ingress: state.is_valid_ingress_secret(&headers),
        is_tls: state.is_verified_https(&headers),
        cli_peer: None,
        method: Some("GET".to_owned()),
        path: Some("/api/ws".to_owned()),
    };
    let uri: axum::http::Uri = if query_str.is_empty() {
        "/api/ws".parse().expect("static valid URI")
    } else {
        format!("/api/ws?{query_str}")
            .parse()
            .unwrap_or_else(|_| "/api/ws".parse().expect("static valid URI"))
    };
    handle_ws_upgrade_inner(ws, state, query, headers, meta, &uri).await
}

trait IntoWsQuery {
    fn try_into_ws_query(self) -> WsQueryParams;
}

impl IntoWsQuery for serde_json::Value {
    fn try_into_ws_query(self) -> WsQueryParams {
        serde_json::from_value(self).unwrap_or(WsQueryParams {
            replay: None,
            after_seq: None,
            cursor: None,
            after_id: None,
        })
    }
}

pub async fn handle_ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<WsQueryParams>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    let meta = request
        .extensions()
        .get::<RequestMeta>()
        .cloned()
        .unwrap_or_default();
    let uri = request.uri().clone();
    handle_ws_upgrade_inner(ws, state, query, headers, meta, &uri).await
}

async fn handle_ws_upgrade_inner(
    ws: WebSocketUpgrade,
    state: AppState,
    query: WsQueryParams,
    headers: HeaderMap,
    meta: RequestMeta,
    uri: &axum::http::Uri,
) -> Response {
    let cur_pending = state.hub.pending_upgrades.load(Ordering::Relaxed);
    let cur_clients = state.hub.active_network_clients.load(Ordering::Relaxed);
    if cur_pending >= WS_MAX_PENDING_UPGRADES || cur_clients + cur_pending >= WS_MAX_NETWORK_CLIENTS
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("cache-control", "no-store")],
            "WebSocket capacity reached",
        )
            .into_response();
    }

    if headers
        .get("sec-websocket-version")
        .and_then(|v| v.to_str().ok())
        != Some("13")
    {
        return (
            StatusCode::UPGRADE_REQUIRED,
            [("sec-websocket-version", "13")],
            "Sec-WebSocket-Version: 13 required",
        )
            .into_response();
    }

    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    let allowed = match origin {
        Some(orig) => {
            let secure = state.use_secure_cookies(&headers, meta.is_tls, meta.cli_peer.is_some());
            is_origin_permitted(orig, state.allowed_origins_slice(), uri, &headers, secure)
        }
        None => headers.contains_key("authorization"),
    };
    if !allowed {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    state.hub.pending_upgrades.fetch_add(1, Ordering::Relaxed);
    let auth_res = tokio::time::timeout(
        Duration::from_secs(10),
        authenticate_ws_subscriber(&state, &headers, &meta),
    )
    .await;
    state.hub.pending_upgrades.fetch_sub(1, Ordering::Relaxed);

    let initial_subscriber = match auth_res {
        Ok(Ok(Some(sub))) => sub,
        Ok(Ok(None)) => return (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
        Ok(Err(_)) | Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [("retry-after", "5"), ("cache-control", "no-store")],
                "authorization unavailable",
            )
                .into_response();
        }
    };

    let ep = state.entry_point();
    ws.max_message_size(WS_MAX_FRAME_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let fut = run_ws_session(socket, state, headers, meta, query, initial_subscriber);
            if let Some(ep) = ep {
                crate::LISTENER_ENTRY_POINT.scope(ep, fut).await;
            } else {
                fut.await;
            }
        })
}

async fn authenticate_ws_subscriber(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
) -> xpanel_core::Result<Option<EventSubscriber>> {
    if state.admission.is_managed() {
        let adm = state.admission.clone();
        let allowed = tokio::task::spawn_blocking(move || adm.assert_writes_allowed())
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        if !allowed {
            return Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "Lifecycle maintenance requires attention before this request can run.",
            ));
        }
    }
    if state.config.require_secure_cookies
        && !state.is_verified_https_with_meta(headers, meta.is_tls, meta.cli_peer.is_some())
        && (state.entry_point().is_some()
            || (!state.config.secure_cookies && !headers.contains_key("authorization")))
    {
        return Ok(None);
    }

    let uri: axum::http::Uri = "/api/ws".parse().expect("static valid URI");
    let caller = match state
        .authenticate_headers(
            headers,
            &axum::http::Method::GET,
            &uri,
            meta,
            AuthCheckOptions {
                touch_session: false,
                allow_unverified_mfa: false,
                allow_invalid_csrf: true,
            },
        )
        .await
    {
        Ok(c) => c,
        Err(_) => return Ok(None),
    };

    if !caller.mfa_verified {
        return Ok(None);
    }
    if caller.api_token_id.is_some() && !crate::session::caller_has_scope(&caller, "events:read") {
        return Ok(None);
    }

    let mailbox_identity = caller.is_mailbox
        || (caller.kind_str() == "user" && is_mailbox_principal_username(caller.username()));

    if mailbox_identity || state.entry_point() == Some(xpanel_core::EntryPoint::Xmail) {
        let mailbox = caller
            .mailbox
            .clone()
            .unwrap_or_else(|| caller.username().to_string());
        let account_id = caller.account_id().unwrap_or("").to_string();
        return Ok(Some(EventSubscriber::User {
            id: caller.principal_id().to_string(),
            username: caller.username().to_string(),
            account_id,
            mailbox_login: Some(mailbox),
        }));
    }

    match caller.kind_str() {
        "root" => Ok(Some(EventSubscriber::Root {
            id: caller.principal_id().to_string(),
            username: caller.username().to_string(),
        })),
        "reseller" => {
            let owned = state
                .list_reseller_active_account_ids(caller.principal_id())
                .await
                .unwrap_or_default();
            Ok(Some(EventSubscriber::Reseller {
                id: caller.principal_id().to_string(),
                username: caller.username().to_string(),
                owned_account_ids: owned.into_iter().collect(),
            }))
        }
        "user" => {
            let account_id = caller.account_id().unwrap_or("").to_string();
            if let Ok(Some(acct)) = state.read_account_by_id(&account_id).await
                && acct.status != xpanel_core::AccountStatus::Active
            {
                return Ok(None);
            }
            Ok(Some(EventSubscriber::User {
                id: caller.principal_id().to_string(),
                username: caller.username().to_string(),
                account_id,
                mailbox_login: None,
            }))
        }
        _ => Ok(None),
    }
}

async fn run_ws_session(
    socket: WebSocket,
    state: AppState,
    headers: HeaderMap,
    meta: RequestMeta,
    query: WsQueryParams,
    initial: EventSubscriber,
) {
    state
        .hub
        .active_network_clients
        .fetch_add(1, Ordering::Relaxed);
    let (client_id, mut rx) = state.hub.register(initial.clone());

    let after_seq = query.after_seq.or(query.cursor);
    let do_replay =
        query.replay.as_deref() == Some("1") || after_seq.is_some() || query.after_id.is_some();

    let (mut ws_tx, mut ws_rx) = socket.split();

    if do_replay {
        let snap = state.hub.resync_for(
            &initial,
            &EventResyncOptions {
                limit: Some(WS_MAX_QUEUED_EVENTS),
                after_seq,
                after_id: query.after_id,
            },
        );
        for ev in snap.events {
            if let Ok(payload) = serde_json::to_string(&ev.to_wire_json())
                && payload.len() <= WS_MAX_FRAME_BYTES
                && ws_tx.send(Message::Text(payload.into())).await.is_err()
            {
                state.hub.unregister(client_id);
                state
                    .hub
                    .active_network_clients
                    .fetch_sub(1, Ordering::Relaxed);
                return;
            }
        }
    }

    let mut heartbeat = tokio::time::interval(state.hub.heartbeat_interval);
    heartbeat.tick().await;
    let mut expected_pong: Option<Vec<u8>> = None;
    let pong_deadline = Arc::new(AtomicU64::new(0));

    loop {
        tokio::select! {
            maybe_event = rx.recv() => {
                let Some(ev) = maybe_event else {
                    break;
                };
                let Ok(Some(fresh)) = authenticate_ws_subscriber(&state, &headers, &meta).await else {
                    break;
                };
                if !fresh.matches_identity(&initial) {
                    break;
                }
                state.hub.update_subscriber(client_id, fresh.clone());
                if !can_receive_live_event(&fresh, &ev.event) {
                    if matches!(fresh, EventSubscriber::User { .. }) {
                        break;
                    }
                    continue;
                }
                if let Ok(payload) = serde_json::to_string(&ev.to_wire_json()) {
                    if payload.len() > WS_MAX_FRAME_BYTES {
                        break;
                    }
                    if ws_tx.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }
            }
            _ = heartbeat.tick() => {
                if expected_pong.is_some() {
                    let deadline = pong_deadline.load(Ordering::Relaxed);
                    if deadline > 0 && now_ms() >= deadline {
                        break;
                    }
                    continue;
                }
                let Ok(Some(fresh)) = authenticate_ws_subscriber(&state, &headers, &meta).await else {
                    break;
                };
                if !fresh.matches_identity(&initial) {
                    break;
                }
                state.hub.update_subscriber(client_id, fresh);
                let mut nonce = vec![0u8; 8];
                rand::RngExt::fill(&mut rand::rng(), &mut nonce[..]);
                if ws_tx.send(Message::Ping(nonce.clone().into())).await.is_err() {
                    break;
                }
                expected_pong = Some(nonce);
                pong_deadline.store(
                    now_ms() + state.hub.pong_timeout.as_millis() as u64,
                    Ordering::Relaxed,
                );
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Pong(data))) => {
                        if let Some(exp) = &expected_pong
                            && data.as_ref() == exp.as_slice() {
                                expected_pong = None;
                                pong_deadline.store(0, Ordering::Relaxed);
                            }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        let _ = ws_tx.send(Message::Pong(data)).await;
                    }
                    // Client data frames or closes terminate the read-only feed immediately.
                    _ => break,
                }
            }
        }
    }

    let _ = ws_tx.close().await;
    state.hub.unregister(client_id);
    state
        .hub
        .active_network_clients
        .fetch_sub(1, Ordering::Relaxed);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
