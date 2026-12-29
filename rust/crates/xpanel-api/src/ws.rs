//! Role-scoped live event hub (`LiveEventHub`) and `/api/ws` WebSocket handler
//! (`apps/api/src/ws.ts`, `packages/core/src/rules/events.ts`).

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use xpanel_core::counted::Counted;

use crate::AppState;
use crate::config::is_mailbox_principal_username;
use crate::csrf::is_origin_permitted;
use crate::session::{AuthCheckOptions, RequestMeta};

pub const WS_MAX_FRAME_BYTES: usize = 64 * 1024;
pub const WS_MAX_QUEUED_EVENTS: usize = 32;
pub const WS_MAX_HISTORY_BYTES: usize = 1024 * 1024;
pub const WS_MAX_HISTORY_LEN: usize = 100;
pub const WS_MAX_NETWORK_CLIENTS: usize = 256;
/// Of those, the connections one account, with its mailboxes, or one reseller holds at most.
const WS_OWNER_CLIENTS: usize = 64;
/// Of those, the places only the administrator takes.
const WS_ROOT_PLACES: usize = 16;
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

/// Event kind published after every saved-state change.
pub const STATE_CHANGED: &str = "state.changed";
/// Event kind the agent publishes when a sampled host fact changed.
pub const HOST_CHANGED: &str = "host.changed";
/// Event kind published when the agent stops answering and when it answers again: what every page
/// shows of the server may be different then.
pub const AGENT_CHANGED: &str = "agent.changed";
/// Event kind published when a job's status or progress changed.
pub const JOB_CHANGED: &str = "job.changed";
/// Above this many accounts one change is announced once, without account scope.
pub const STATE_CHANGE_MAX_ACCOUNT_EVENTS: usize = 32;

/// Who saved a state change, which decides who may hear about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeActor<'a> {
    Root,
    Reseller {
        id: &'a str,
    },
    User {
        account_id: &'a str,
        mailbox: Option<&'a str>,
    },
}

/// The `state.changed` events of one saved mutation. The payload names only the operation and
/// its resource family; a page refetches through its own authorized API.
pub fn state_changed_events(
    actor: ChangeActor<'_>,
    op: &str,
    account_ids: &[String],
) -> Vec<LiveEvent> {
    let resource = op.rsplit_once('.').map_or(op, |(family, _)| family);
    let event = |scope: LiveEventScope| LiveEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: crate::session::now_iso_utc(),
        kind: STATE_CHANGED.to_owned(),
        scope,
        data: serde_json::json!({ "op": op, "resource": resource }),
    };
    let reseller_id = match actor {
        ChangeActor::Reseller { id } => Some(id.to_owned()),
        _ => None,
    };
    if let ChangeActor::User {
        account_id,
        mailbox,
    } = actor
    {
        let account = LiveEventScope {
            account_id: Some(account_id.to_owned()),
            ..LiveEventScope::default()
        };
        let mut out = vec![event(account.clone())];
        if let Some(login) = mailbox {
            out.push(event(LiveEventScope {
                mailbox_login: Some(login.to_owned()),
                ..account
            }));
        }
        return out;
    }
    let mut ids: Vec<&String> = account_ids.iter().filter(|id| !id.is_empty()).collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() || ids.len() > STATE_CHANGE_MAX_ACCOUNT_EVENTS {
        return vec![event(LiveEventScope {
            reseller_id,
            ..LiveEventScope::default()
        })];
    }
    ids.into_iter()
        .map(|id| {
            event(LiveEventScope {
                account_id: Some(id.clone()),
                reseller_id: reseller_id.clone(),
                mailbox_login: None,
            })
        })
        .collect()
}

/// The `job.changed` event of one job row, scoped to the job's account (root only otherwise).
pub fn job_changed_event(change: &xpanel_db::repos::jobs::JobChange) -> LiveEvent {
    LiveEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: change.updated_at.clone(),
        kind: JOB_CHANGED.to_owned(),
        scope: LiveEventScope {
            account_id: change.account_id.clone(),
            ..LiveEventScope::default()
        },
        data: serde_json::json!({
            "jobId": change.id,
            "kind": change.kind,
            "status": change.status,
            "progress": change.progress,
        }),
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
    /// Whose share of the live connections this one counts to; `None` for the administrator.
    fn owner(&self) -> Option<&str> {
        match self {
            Self::Root { .. } => None,
            Self::Reseller { id, .. } => Some(id),
            Self::User { account_id, .. } => Some(account_id),
            Self::Service { login, .. } => Some(login),
        }
    }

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
    if event.kind == AGENT_CHANGED {
        return true;
    }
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
    features: Option<AccountFeatures>,
}

#[derive(Clone)]
struct AccountFeatures {
    plan_id: String,
    checked_at: u64,
    disabled: Option<u64>,
}

// Short-lived change detection only. The API always authorizes against saved state.
fn fingerprint<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

struct FeatureRead {
    account: u64,
    disabled: Option<u64>,
    at: Instant,
}

struct HubInner {
    max_history: usize,
    history: VecDeque<HistoryEntry>,
    history_bytes: usize,
    last_seq: u64,
    last_feature_write: u64,
    feature_reads: VecDeque<FeatureRead>,
    next_client_id: u64,
    clients: std::collections::HashMap<u64, RegisteredClient>,
}

pub struct LiveEventHub {
    inner: Mutex<HubInner>,
    /// How many clients are registered, for work that runs only while someone watches.
    connected: watch::Sender<usize>,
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
                last_feature_write: 0,
                feature_reads: VecDeque::new(),
                next_client_id: 1,
                clients: std::collections::HashMap::new(),
            }),
            connected: watch::Sender::new(0),
            active_network_clients: AtomicUsize::new(0),
            pending_upgrades: AtomicUsize::new(0),
            heartbeat_interval: Duration::from_millis(WS_HEARTBEAT_INTERVAL_MS),
            pong_timeout: Duration::from_millis(WS_PONG_TIMEOUT_MS),
        }
    }

    pub fn client_count(&self) -> usize {
        *self.connected.borrow()
    }

    pub fn watch_clients(&self) -> watch::Receiver<usize> {
        self.connected.subscribe()
    }

    fn count_clients(&self, inner: &HubInner) {
        self.connected.send_if_modified(|count| {
            let now = inner.clients.len();
            std::mem::replace(count, now) != now
        });
    }

    pub fn latest_seq(&self) -> u64 {
        self.inner.lock().map(|g| g.last_seq).unwrap_or(0)
    }

    pub fn broadcast(&self, event: LiveEvent) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.last_seq += 1;
        let seq = guard.last_seq;
        // A plan or feature list may affect more accounts than a scoped event can name.
        // Mark the catalog dirty without disclosing that write to other subscribers.
        if event.kind == STATE_CHANGED
            && matches!(
                event.data.get("op").and_then(serde_json::Value::as_str),
                Some(
                    "feature_lists.update"
                        | "plans.update"
                        | "transfers.cpanel_settings.apply"
                        | "server.config_as_code.apply"
                )
            )
        {
            guard.last_feature_write = seq;
        }
        let sequenced = SequencedLiveEvent { event, seq };
        let bytes = serde_json::to_string(&sequenced)
            .map(|s| s.len())
            .unwrap_or(WS_MAX_FRAME_BYTES + 1);
        // Host and account feature hints are refreshed on reconnect. Replaying a stale
        // hint at login would duplicate the session read.
        let ephemeral = matches!(sequenced.event.kind.as_str(), HOST_CHANGED | AGENT_CHANGED)
            || (sequenced.event.kind == STATE_CHANGED
                && sequenced
                    .event
                    .data
                    .get("op")
                    .and_then(serde_json::Value::as_str)
                    == Some("account.features.changed"));
        if bytes <= WS_MAX_FRAME_BYTES && !ephemeral {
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
        self.count_clients(&guard);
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

    /// Whether one more connection of the subscriber opens: its owner keeps to its share, and
    /// everyone leaves the administrator's places free.
    fn has_place(&self, subscriber: &EventSubscriber) -> bool {
        let Some(owner) = subscriber.owner() else {
            return true;
        };
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let own = guard
            .clients
            .values()
            .filter(|c| c.subscriber.owner() == Some(owner))
            .count();
        own < WS_OWNER_CLIENTS && guard.clients.len() < WS_MAX_NETWORK_CLIENTS - WS_ROOT_PLACES
    }

    fn register(&self, subscriber: EventSubscriber) -> (u64, mpsc::Receiver<SequencedLiveEvent>) {
        let (tx, rx) = mpsc::channel(WS_MAX_QUEUED_EVENTS);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let id = guard.next_client_id;
        guard.next_client_id += 1;
        guard.clients.insert(
            id,
            RegisteredClient {
                subscriber,
                tx,
                features: None,
            },
        );
        self.count_clients(&guard);
        (id, rx)
    }

    /// Bridge the read-to-subscribe gap without storing session identifiers or
    /// overwriting a different observation made by another tab of the same account.
    pub(crate) fn record_feature_read(&self, account_id: &str, disabled: Option<&[String]>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let account = fingerprint(account_id);
        let disabled = disabled.map(fingerprint);
        guard.feature_reads.retain(|r| {
            r.at.elapsed() < self.heartbeat_interval
                && (r.account != account || r.disabled != disabled)
        });
        if guard.feature_reads.len() >= WS_MAX_NETWORK_CLIENTS {
            guard.feature_reads.pop_front();
        }
        guard.feature_reads.push_back(FeatureRead {
            account,
            disabled,
            at: Instant::now(),
        });
    }

    fn feature_check_due(&self, id: u64, plan_id: &str) -> Option<u64> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let last = guard.last_feature_write;
        let previous = guard.clients.get(&id)?.features.as_ref();
        previous
            .is_none_or(|p| p.plan_id != plan_id || p.checked_at != last || p.disabled.is_none())
            .then_some(last)
    }

    fn observe_features(&self, id: u64, next: AccountFeatures) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if next.checked_at != guard.last_feature_write
            && guard.clients.get(&id).is_some_and(|c| c.features.is_some())
        {
            return;
        }
        let Some(EventSubscriber::User {
            account_id,
            mailbox_login: None,
            ..
        }) = guard.clients.get(&id).map(|c| &c.subscriber)
        else {
            return;
        };
        let account_id = account_id.clone();
        // One observation covers all open tabs for this hosting account. Never include
        // the plan, feature keys or another account in a refresh hint.
        let account = fingerprint(&account_id);
        let mut changed = guard.clients.get(&id).is_some_and(|c| c.features.is_none())
            && guard.feature_reads.iter().any(|r| {
                r.account == account
                    && r.at.elapsed() < self.heartbeat_interval
                    && r.disabled != next.disabled
            });
        for client in guard.clients.values_mut() {
            if matches!(&client.subscriber, EventSubscriber::User { account_id: aid, mailbox_login: None, .. } if aid == &account_id)
            {
                changed |= client
                    .features
                    .as_ref()
                    .is_some_and(|p| p.disabled != next.disabled);
                client.features = Some(next.clone());
            }
        }
        drop(guard);
        if changed {
            let actor = ChangeActor::User {
                account_id: &account_id,
                mailbox: None,
            };
            for event in state_changed_events(actor, "account.features.changed", &[]) {
                self.broadcast(event);
            }
        }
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
        self.count_clients(&guard);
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
    let full = || {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [("cache-control", "no-store")],
            "WebSocket capacity reached",
        )
            .into_response()
    };
    if cur_pending >= WS_MAX_PENDING_UPGRADES || cur_clients + cur_pending >= WS_MAX_NETWORK_CLIENTS
    {
        return full();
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

    let Some(pending) = Counted::below(&state.hub.pending_upgrades, WS_MAX_PENDING_UPGRADES) else {
        return full();
    };
    let auth_res = tokio::time::timeout(
        Duration::from_secs(10),
        authenticate_ws_subscriber(&state, &headers, &meta),
    )
    .await;
    drop(pending);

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

    if !state.hub.has_place(&initial_subscriber.subscriber) {
        return full();
    }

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

struct VerifiedSubscriber {
    subscriber: EventSubscriber,
    plan_id: Option<String>,
}

fn active_plan(
    account_id: &str,
    read: Result<Option<xpanel_core::Account>, crate::routes::ApiError>,
) -> xpanel_core::Result<Option<String>> {
    let account = read.map_err(|_| {
        xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::ServiceUnavailable,
            "hosting account could not be verified",
        )
    })?;
    Ok(account
        .filter(|a| {
            a.id == account_id
                && a.status == xpanel_core::AccountStatus::Active
                && !a.plan_id.is_empty()
        })
        .map(|a| a.plan_id))
}

async fn authenticate_ws_subscriber(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
) -> xpanel_core::Result<Option<VerifiedSubscriber>> {
    if state.admission.is_managed() {
        let adm = state.admission.clone();
        let allowed = tokio::task::spawn_blocking(move || adm.assert_writes_allowed())
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        if !allowed {
            return Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::ServiceUnavailable,
                xpanel_core::protocol::PANEL_CLOSED,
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

    let mailbox_identity = caller.is_mailbox
        || (caller.kind_str() == "user" && is_mailbox_principal_username(caller.username()));

    if mailbox_identity || state.entry_point() == Some(xpanel_core::EntryPoint::Xmail) {
        let mailbox = caller
            .mailbox
            .clone()
            .unwrap_or_else(|| caller.username().to_string());
        let account_id = caller.account_id().unwrap_or("").to_string();
        return Ok(Some(VerifiedSubscriber {
            plan_id: None,
            subscriber: EventSubscriber::User {
                id: caller.principal_id().to_string(),
                username: caller.username().to_string(),
                account_id,
                mailbox_login: Some(mailbox),
            },
        }));
    }

    let mut plan_id = None;
    let subscriber = match caller.kind_str() {
        "root" => EventSubscriber::Root {
            id: caller.principal_id().to_string(),
            username: caller.username().to_string(),
        },
        "reseller" => {
            let owned = state
                .list_reseller_active_account_ids(caller.principal_id())
                .await
                .unwrap_or_default();
            EventSubscriber::Reseller {
                id: caller.principal_id().to_string(),
                username: caller.username().to_string(),
                owned_account_ids: owned.into_iter().collect(),
            }
        }
        "user" => {
            let Some(account_id) = caller.account_id().filter(|id| !id.is_empty()) else {
                return Ok(None);
            };
            let Some(plan) = active_plan(account_id, state.read_account_by_id(account_id).await)?
            else {
                return Ok(None);
            };
            plan_id = Some(plan);
            EventSubscriber::User {
                id: caller.principal_id().to_string(),
                username: caller.username().to_string(),
                account_id: account_id.to_owned(),
                mailbox_login: None,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(VerifiedSubscriber {
        subscriber,
        plan_id,
    }))
}

async fn refresh_features(state: &AppState, id: u64, plan_id: Option<String>) {
    // Reuse the account already read by the handshake or heartbeat. An unchanged
    // subscription needs no further state access.
    if let Some(plan_id) = plan_id
        && let Some(checked_at) = state.hub.feature_check_due(id, &plan_id)
    {
        let disabled = state
            .disabled_plan_features(&plan_id)
            .await
            .ok()
            .as_deref()
            .map(fingerprint);
        state.hub.observe_features(
            id,
            AccountFeatures {
                plan_id,
                checked_at,
                disabled,
            },
        );
    }
}

async fn run_ws_session(
    socket: WebSocket,
    state: AppState,
    headers: HeaderMap,
    meta: RequestMeta,
    query: WsQueryParams,
    verified: VerifiedSubscriber,
) {
    let initial = verified.subscriber;
    state
        .hub
        .active_network_clients
        .fetch_add(1, Ordering::Relaxed);
    let (client_id, mut rx) = state.hub.register(initial.clone());
    refresh_features(&state, client_id, verified.plan_id).await;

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
                let fresh = fresh.subscriber;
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
                if !fresh.subscriber.matches_identity(&initial) {
                    break;
                }
                state.hub.update_subscriber(client_id, fresh.subscriber);
                refresh_features(&state, client_id, fresh.plan_id).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn user(account: &str, mailbox: Option<&str>) -> EventSubscriber {
        EventSubscriber::User {
            id: "u".into(),
            username: "u".into(),
            account_id: account.into(),
            mailbox_login: mailbox.map(str::to_owned),
        }
    }

    fn reseller(id: &str, owned: &[&str]) -> EventSubscriber {
        EventSubscriber::Reseller {
            id: id.into(),
            username: id.into(),
            owned_account_ids: owned.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn hosting_subscription_requires_a_readable_active_account() {
        use xpanel_core::{Account, AccountStatus, ErrorCode, ShellAccess};
        let account = Account {
            id: "a1".into(),
            username: "test".into(),
            uid: 1200,
            gid: 1200,
            home: "/home/test".into(),
            primary_domain: "example.test".into(),
            plan_id: "basic".into(),
            owner_id: None,
            status: AccountStatus::Active,
            suspend_reason: None,
            contact_email: "test@example.test".into(),
            ipv4: "192.0.2.1".into(),
            ipv6: None,
            shell: ShellAccess::None,
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        assert_eq!(
            active_plan("a1", Ok(Some(account.clone())))
                .unwrap()
                .as_deref(),
            Some("basic")
        );
        assert!(
            active_plan("other", Ok(Some(account.clone())))
                .unwrap()
                .is_none()
        );
        for status in [AccountStatus::Suspended, AccountStatus::Terminating] {
            assert!(
                active_plan(
                    "a1",
                    Ok(Some(Account {
                        status,
                        ..account.clone()
                    }))
                )
                .unwrap()
                .is_none()
            );
        }
        assert!(active_plan("a1", Ok(None)).unwrap().is_none());
        let error =
            crate::routes::ApiError::unchanged(ErrorCode::ServiceUnavailable, "unavailable");
        assert!(active_plan("a1", Err(error)).is_err());
    }

    #[test]
    fn account_feature_reads_cover_a_change_before_two_sessions_subscribe() {
        let hub = LiveEventHub::default();
        let denied = vec!["file-manager".to_owned()];
        hub.record_feature_read("a1", Some(&[]));
        hub.record_feature_read("a1", Some(&denied));
        hub.record_feature_read("a2", Some(&denied));
        let (first, mut tab) = hub.register(user("a1", None));
        let (second, mut other_tab) = hub.register(user("a1", None));
        let (other, mut neighbor) = hub.register(user("a2", None));
        for id in [other, first] {
            hub.observe_features(
                id,
                AccountFeatures {
                    plan_id: "restricted".into(),
                    checked_at: 0,
                    disabled: Some(fingerprint(denied.as_slice())),
                },
            );
        }
        assert_eq!(tab.try_recv().unwrap(), other_tab.try_recv().unwrap());
        assert!(neighbor.try_recv().is_err());
        assert_eq!(hub.feature_check_due(second, "restricted"), None);
        assert!(
            hub.resync_for(&user("a1", None), &EventResyncOptions::default())
                .events
                .is_empty()
        );
    }

    #[test]
    fn the_client_count_follows_every_connection_that_opens_leaves_or_dies() {
        let hub = LiveEventHub::default();
        let watched = hub.watch_clients();
        let (first, _tab) = hub.register(user("a1", None));
        let (_, closed) = hub.register(user("a1", None));
        assert_eq!((*watched.borrow(), hub.client_count()), (2, 2));
        drop(closed);
        hub.broadcast(LiveEvent {
            id: "e1".into(),
            at: "2026-12-22T00:00:00Z".into(),
            kind: STATE_CHANGED.into(),
            scope: LiveEventScope {
                account_id: Some("a1".into()),
                ..Default::default()
            },
            data: serde_json::json!({}),
        });
        assert_eq!(*watched.borrow(), 1);
        hub.unregister(first);
        assert_eq!(*watched.borrow(), 0);
    }

    #[test]
    fn one_account_at_its_share_leaves_live_connections_to_the_others() {
        let hub = LiveEventHub::default();
        let root = EventSubscriber::Root {
            id: "r".into(),
            username: "root".into(),
        };
        let mut open: Vec<_> = (0..WS_OWNER_CLIENTS)
            .map(|_| hub.register(user("a1", Some("inbox@example.test"))))
            .collect();
        assert!(!hub.has_place(&user("a1", None)));
        assert!(hub.has_place(&user("a2", None)));
        while open.len() < WS_MAX_NETWORK_CLIENTS - WS_ROOT_PLACES {
            open.push(hub.register(user(&format!("b{}", open.len()), None)));
        }
        assert!(!hub.has_place(&user("a2", None)));
        assert!(hub.has_place(&root));
        hub.unregister(open[0].0);
        assert!(hub.has_place(&user("a1", None)));
    }

    #[test]
    fn account_feature_changes_refresh_only_affected_hosting_sessions() {
        let hub = LiveEventHub::default();
        let (alice, mut owner) = hub.register(user("a1", None));
        let (second, mut tab) = hub.register(user("a1", None));
        let (bob, mut neighbor) = hub.register(user("a2", None));
        let (_, mut mailbox) = hub.register(user("a1", Some("inbox@example.test")));
        let observe = |id, plan: &str, disabled: &[&str]| {
            let checked_at = hub.feature_check_due(id, plan).expect("plan needs a check");
            hub.observe_features(
                id,
                AccountFeatures {
                    plan_id: plan.into(),
                    checked_at,
                    disabled: Some(fingerprint(disabled)),
                },
            );
        };
        observe(alice, "basic", &[]);
        observe(bob, "other", &[]);
        assert_eq!(hub.feature_check_due(second, "basic"), None);
        assert!(owner.try_recv().is_err());
        observe(alice, "restricted", &["file-manager"]);
        let hint = owner.try_recv().unwrap();
        assert_eq!(hint.event.kind, STATE_CHANGED);
        assert_eq!(
            hint.event.data,
            serde_json::json!({"op":"account.features.changed","resource":"account.features"})
        );
        assert_eq!(hint.event.scope.account_id.as_deref(), Some("a1"));
        assert_eq!(tab.try_recv().unwrap(), hint);
        assert_eq!(hub.feature_check_due(second, "restricted"), None);
        assert_eq!(hub.feature_check_due(bob, "other"), None);
        for event in state_changed_events(ChangeActor::Root, "feature_lists.update", &[]) {
            hub.broadcast(event);
        }
        observe(bob, "other", &[]);
        observe(second, "restricted", &[]);
        assert_eq!(owner.try_recv().unwrap(), tab.try_recv().unwrap());
        assert!(owner.try_recv().is_err());
        assert!(neighbor.try_recv().is_err());
        assert!(mailbox.try_recv().is_err());
    }

    #[test]
    fn root_changes_reach_only_the_changed_accounts() {
        let ids = vec!["a1".to_owned(), "a2".to_owned(), "a1".to_owned()];
        let events = state_changed_events(ChangeActor::Root, "account.domains.create", &ids);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].data,
            serde_json::json!({ "op": "account.domains.create", "resource": "account.domains" })
        );
        assert!(can_receive_live_event(&user("a1", None), &events[0]));
        assert!(!can_receive_live_event(&user("a3", None), &events[0]));
        assert!(!can_receive_live_event(&reseller("r1", &[]), &events[0]));
        assert!(can_receive_live_event(&reseller("r1", &["a2"]), &events[1]));
    }

    #[test]
    fn a_change_without_accounts_reaches_root_only() {
        let events = state_changed_events(ChangeActor::Root, "server.ssh.put", &[]);
        assert_eq!(events.len(), 1);
        let root = EventSubscriber::Root {
            id: "r".into(),
            username: "root".into(),
        };
        assert!(can_receive_live_event(&root, &events[0]));
        assert!(!can_receive_live_event(&user("a1", None), &events[0]));
        assert!(!can_receive_live_event(
            &reseller("r1", &["a1"]),
            &events[0]
        ));
    }

    #[test]
    fn reseller_changes_carry_the_reseller_scope() {
        let events = state_changed_events(
            ChangeActor::Reseller { id: "r1" },
            "accounts.create",
            &["new".to_owned()],
        );
        // The reseller's own sessions hear it before their owned-account list catches up.
        assert!(can_receive_live_event(&reseller("r1", &[]), &events[0]));
        assert!(!can_receive_live_event(&reseller("r2", &[]), &events[0]));
        let many: Vec<String> = (0..=STATE_CHANGE_MAX_ACCOUNT_EVENTS)
            .map(|i| format!("a{i}"))
            .collect();
        let events = state_changed_events(
            ChangeActor::Reseller { id: "r1" },
            "resellers.suspend",
            &many,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].scope.account_id, None);
    }

    #[test]
    fn user_and_mailbox_changes_stay_in_their_account() {
        let events = state_changed_events(
            ChangeActor::User {
                account_id: "a1",
                mailbox: None,
            },
            "ui_preferences.put",
            &["a2".to_owned()],
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].scope.account_id.as_deref(), Some("a1"));
        let events = state_changed_events(
            ChangeActor::User {
                account_id: "a1",
                mailbox: Some("info@a1.test"),
            },
            "mail.filters.put",
            &[],
        );
        assert_eq!(events.len(), 2);
        assert!(can_receive_live_event(&user("a1", None), &events[0]));
        assert!(!can_receive_live_event(
            &user("a1", Some("info@a1.test")),
            &events[0]
        ));
        assert!(can_receive_live_event(
            &user("a1", Some("INFO@a1.test")),
            &events[1]
        ));
        assert!(!can_receive_live_event(
            &user("a1", Some("other@a1.test")),
            &events[1]
        ));
        assert!(!can_receive_live_event(&user("a1", None), &events[1]));
    }

    #[test]
    fn job_events_follow_the_job_account() {
        let change = xpanel_db::repos::jobs::JobChange {
            id: "j1".into(),
            kind: "backup.create".into(),
            account_id: Some("a1".into()),
            status: "running".into(),
            progress: 40,
            updated_at: "2026-12-16T00:00:00.000Z".into(),
        };
        let event = job_changed_event(&change);
        assert_eq!(event.kind, JOB_CHANGED);
        assert!(can_receive_live_event(&user("a1", None), &event));
        assert!(!can_receive_live_event(&user("a2", None), &event));
        assert!(can_receive_live_event(&reseller("r1", &["a1"]), &event));
        assert!(!can_receive_live_event(&reseller("r2", &["a2"]), &event));
        let host_job = job_changed_event(&xpanel_db::repos::jobs::JobChange {
            account_id: None,
            ..change
        });
        assert!(!can_receive_live_event(&user("a1", None), &host_job));
        assert!(!can_receive_live_event(&reseller("r1", &["a1"]), &host_job));
    }

    #[test]
    fn host_observations_are_delivered_but_not_kept_for_replay() {
        let hub = LiveEventHub::default();
        hub.broadcast(LiveEvent {
            id: "h".into(),
            at: "2026-12-16T00:00:00.000Z".into(),
            kind: HOST_CHANGED.into(),
            scope: LiveEventScope::default(),
            data: serde_json::json!({ "facet": "ssh" }),
        });
        let root = EventSubscriber::Root {
            id: "r".into(),
            username: "root".into(),
        };
        let snap = hub.resync_for(&root, &EventResyncOptions::default());
        assert!(snap.events.is_empty());
        assert_eq!(snap.cursor, 1);
    }
}
