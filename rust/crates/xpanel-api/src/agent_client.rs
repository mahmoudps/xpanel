//! Bounded local IPC client (`AgentClient`) communicating with
//! `xpanel-agent` over AF_UNIX `/run/xpanel/agent.sock` (`apps/api/src/agent-client.ts`).

use axum::body::Body;
use bytes::Bytes;
use futures::StreamExt;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::watch;
use xpanel_core::{EntryPoint, ErrorCode, Result, XpanelError};

pub const MAX_AGENT_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_AGENT_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_EVENT_LINE_BYTES: usize = 128 * 1024;
pub const MAX_EVENT_PENDING_BYTES: usize = 256 * 1024;
pub const DEFAULT_AGENT_TIMEOUT_MS: u64 = 30_000;

pub fn is_download_path(path_and_query: &str) -> bool {
    let clean = path_and_query.split('?').next().unwrap_or(path_and_query);
    clean.ends_with("/download")
        || clean.contains("/logs/archives/")
        || clean.starts_with("/host/logs/raw/")
        || clean.starts_with("/host/panel-backups/")
        || clean.starts_with("/files/share/")
        || clean.starts_with("/transfers/packages/")
        || clean.ends_with("/dump")
        || clean.contains("/attachment-download/")
        || clean == "/host/support/bundle"
        || (clean.starts_with("/accounts/") && clean.ends_with("/files"))
}

#[derive(Debug, Clone)]
pub struct AgentClient {
    pub socket_path: PathBuf,
    token: String,
    pub timeout: Duration,
    pub strict_socket_ownership: bool,
    /// The listener whose callers this client speaks for: on xWHM the agent knows an account's
    /// login only as a reseller.
    entry_point: Option<EntryPoint>,
}

#[derive(Debug, Clone)]
pub struct AgentHttpResponse {
    pub status: StatusCode,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

impl AgentClient {
    pub fn new(socket_path: PathBuf, token: String) -> Result<Self> {
        let trimmed = token.trim().to_string();
        if trimmed.len() < 32 {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "protected agent service credentials are required",
            ));
        }
        Ok(Self {
            socket_path,
            token: trimmed,
            timeout: Duration::from_millis(DEFAULT_AGENT_TIMEOUT_MS),
            strict_socket_ownership: true,
            entry_point: None,
        })
    }

    pub fn for_entry_point(mut self, entry_point: EntryPoint) -> Self {
        self.entry_point = Some(entry_point);
        self
    }

    pub fn with_strict_ownership(mut self, strict: bool) -> Self {
        self.strict_socket_ownership = strict;
        self
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn assert_socket_path(&self) -> Result<()> {
        if !self.socket_path.is_absolute() {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "agent socket path must be absolute",
            ));
        }
        let meta = std::fs::symlink_metadata(&self.socket_path).map_err(|_| unavailable())?;
        if !meta.file_type().is_socket() {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "agent socket path must be a UNIX socket",
            ));
        }
        if self.strict_socket_ownership {
            if let Some(parent) = self.socket_path.parent() {
                assert_root_owned_dir(parent)?;
            }
            let mode = meta.permissions().mode() & 0o7777;
            if meta.uid() != 0 || meta.gid() == 0 || mode != 0o660 {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "agent socket must be root-owned with dedicated group and mode 0660",
                ));
            }
        }
        Ok(())
    }

    pub async fn request_raw(
        &self,
        method: Method,
        path_and_query: &str,
        principal_id: Option<&str>,
        body: Option<Bytes>,
        extra_headers: &[(&str, &str)],
        timeout_override: Option<Duration>,
    ) -> Result<AgentHttpResponse> {
        let resp = self
            .open_stream(
                method,
                path_and_query,
                principal_id,
                body,
                extra_headers,
                timeout_override,
            )
            .await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let limit = if is_download_path(path_and_query) {
            MAX_AGENT_DOWNLOAD_BYTES
        } else {
            MAX_AGENT_MESSAGE_BYTES
        };
        let bytes = axum::body::to_bytes(axum::body::Body::new(resp.into_body()), limit)
            .await
            .map_err(|_| {
                XpanelError::new(
                    ErrorCode::LimitExceeded,
                    "agent response exceeds the transport limit",
                )
            })?;
        Ok(AgentHttpResponse {
            status,
            headers,
            body: bytes,
        })
    }

    pub async fn open_stream(
        &self,
        method: Method,
        path_and_query: &str,
        principal_id: Option<&str>,
        body: Option<Bytes>,
        extra_headers: &[(&str, &str)],
        timeout_override: Option<Duration>,
    ) -> Result<hyper::Response<hyper::body::Incoming>> {
        self.assert_socket_path().map_err(|_| unavailable())?;
        let wait_timeout = timeout_override
            .unwrap_or_else(|| route_timeout(path_and_query).unwrap_or(self.timeout));

        let stream = tokio::time::timeout(wait_timeout, UnixStream::connect(&self.socket_path))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;

        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|_| unavailable())?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut builder = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", "agent.local")
            .header("x-xpanel-agent-token", &self.token)
            .header("connection", "close");

        if let Some(pid) = principal_id {
            builder = builder.header("x-xpanel-principal-id", pid);
            if let Some(ep) = self.entry_point {
                builder = builder.header("x-xpanel-entry-point", ep.as_str());
            }
        }
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }

        let req_body = match body {
            Some(bytes) => {
                if bytes.len() > MAX_AGENT_MESSAGE_BYTES {
                    return Err(XpanelError::new(
                        ErrorCode::LimitExceeded,
                        "agent message exceeds the transport limit",
                    ));
                }
                builder = builder.header("content-length", bytes.len().to_string());
                Body::from(bytes)
            }
            None => {
                builder = builder.header("content-length", "0");
                Body::empty()
            }
        };

        let req = builder
            .body(req_body)
            .map_err(|_| XpanelError::new(ErrorCode::Validation, "invalid agent request"))?;

        tokio::time::timeout(wait_timeout, sender.send_request(req))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())
    }

    pub async fn call_json(
        &self,
        method: Method,
        path_and_query: &str,
        principal_id: Option<&str>,
        body: Option<Value>,
    ) -> Result<Value> {
        let payload = match body {
            Some(val) => {
                let encoded = serde_json::to_vec(&val).map_err(|e| {
                    XpanelError::new(ErrorCode::Validation, format!("invalid JSON payload: {e}"))
                })?;
                Some(Bytes::from(encoded))
            }
            None => None,
        };
        let extra = if payload.is_some() {
            [("content-type", "application/json")].as_slice()
        } else {
            &[]
        };
        let resp = self
            .request_raw(method, path_and_query, principal_id, payload, extra, None)
            .await?;

        if resp.status.is_success() {
            if resp.body.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_slice(&resp.body).map_err(|_| {
                XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    "protected host response could not be verified",
                )
            });
        }

        Err(map_agent_problem(resp.status, &resp.body))
    }

    /// Forwards the agent's events into `hub` until the API stops. The agent samples the host only
    /// while someone reads `/internal/host-changes`, so that stream is open only while a live
    /// client is connected; saved-state events always come, because the hub keeps their history.
    pub fn spawn_event_subscriber(
        self: Arc<Self>,
        hub: Arc<crate::ws::LiveEventHub>,
        shutdown: watch::Receiver<bool>,
    ) {
        let (agent, events, stop) = (self.clone(), hub.clone(), shutdown.clone());
        tokio::spawn(async move {
            let link = Some(AgentLink::default());
            agent.follow("/internal/events", &events, stop, link).await
        });
        let mut stop = shutdown.clone();
        tokio::spawn(async move {
            let follow = || self.follow("/internal/host-changes", &hub, shutdown.clone(), None);
            tokio::select! {
                () = while_watched(hub.watch_clients(), follow) => {}
                _ = stop.wait_for(|stopping| *stopping) => {}
            }
        });
    }

    /// Reads one NDJSON stream of `/run/xpanel/agent.sock` into `hub`, connecting again with
    /// exponential backoff (`1s..30s`), until the API stops.
    async fn follow(
        &self,
        path: &str,
        hub: &crate::ws::LiveEventHub,
        mut shutdown: watch::Receiver<bool>,
        mut link: Option<AgentLink>,
    ) {
        let mut retry_ms = 1_000u64;
        while !*shutdown.borrow() {
            let connected = self
                .pump_event_stream(path, hub, &mut retry_ms, &mut shutdown, &mut link)
                .await;
            if *shutdown.borrow() {
                return;
            }
            if !connected {
                tracing::debug!(path, retry_ms, "agent event stream disconnected; retrying");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(retry_ms)) => {}
                _ = shutdown.changed() => {}
            }
            retry_ms = (retry_ms * 2).min(30_000);
        }
    }

    async fn pump_event_stream(
        &self,
        path: &str,
        hub: &crate::ws::LiveEventHub,
        retry_ms: &mut u64,
        shutdown: &mut watch::Receiver<bool>,
        link: &mut Option<AgentLink>,
    ) -> bool {
        let resp = match self
            .open_stream(
                Method::GET,
                path,
                None,
                None,
                &[],
                Some(Duration::from_secs(45)),
            )
            .await
        {
            Ok(r) => r,
            Err(_) => {
                if let Some(link) = link {
                    link.away(hub);
                }
                return false;
            }
        };

        if resp.status() != StatusCode::OK {
            if resp.status() == StatusCode::UNAUTHORIZED || resp.status() == StatusCode::FORBIDDEN {
                tracing::warn!(status = %resp.status(), path, "agent event stream rejected token");
                *retry_ms = 30_000;
            }
            return false;
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct.starts_with("application/x-ndjson") {
            return false;
        }

        *retry_ms = 1_000;
        if let Some(link) = link {
            link.answers(hub);
        }
        let mut body_stream = axum::body::Body::new(resp.into_body()).into_data_stream();
        let mut pending = String::new();

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return true;
                    }
                }
                chunk = tokio::time::timeout(Duration::from_secs(45), body_stream.next()) => {
                    match chunk {
                        Ok(Some(Ok(bytes))) => {
                            let Ok(s) = std::str::from_utf8(&bytes) else {
                                return false;
                            };
                            pending.push_str(s);
                            if pending.len() > MAX_EVENT_PENDING_BYTES {
                                return false;
                            }
                            while let Some(pos) = pending.find('\n') {
                                let line = pending[..pos].trim().to_string();
                                pending.drain(..=pos);
                                if line.len() > MAX_EVENT_LINE_BYTES {
                                    return false;
                                }
                                if line.is_empty() {
                                    continue;
                                }
                                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                                    return false;
                                };
                                if val.get("type").and_then(Value::as_str) == Some("ready") {
                                    continue;
                                }
                                if matches!(
                                    val.get("kind").and_then(Value::as_str),
                                    Some("stream.keepalive" | "stream.lagged")
                                ) {
                                    continue;
                                }
                                let ev_val = val.get("event").cloned().unwrap_or(val);
                                if let Ok(event) = serde_json::from_value::<crate::ws::LiveEvent>(ev_val) {
                                    hub.broadcast(event);
                                } else {
                                    return false;
                                }
                            }
                        }
                        _ => return false,
                    }
                }
            }
        }
    }
}

/// What the open pages were told about the agent. A change it announced while the stream was cut is
/// lost, so they read again when it answers, and once when it does not.
#[derive(Default)]
struct AgentLink {
    seen: bool,
    told_away: bool,
}

impl AgentLink {
    fn away(&mut self, hub: &crate::ws::LiveEventHub) {
        if !std::mem::replace(&mut self.told_away, true) {
            announce_agent(hub);
        }
    }

    fn answers(&mut self, hub: &crate::ws::LiveEventHub) {
        let told_away = std::mem::take(&mut self.told_away);
        if std::mem::replace(&mut self.seen, true) || told_away {
            announce_agent(hub);
        }
    }
}

fn announce_agent(hub: &crate::ws::LiveEventHub) {
    hub.broadcast(crate::ws::LiveEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: crate::session::now_iso_utc(),
        kind: crate::ws::AGENT_CHANGED.to_owned(),
        scope: crate::ws::LiveEventScope::default(),
        data: serde_json::json!({}),
    });
}

/// Runs `work` while at least one client is connected and drops it when the last one leaves.
/// Returns when `work` itself ends.
async fn while_watched<F: Future<Output = ()>>(
    mut clients: watch::Receiver<usize>,
    work: impl Fn() -> F,
) {
    while clients.wait_for(|count| *count > 0).await.is_ok() {
        tokio::select! {
            () = work() => return,
            _ = clients.wait_for(|count| *count == 0) => {}
        }
    }
}

fn unavailable() -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        "The server part of the panel is not answering. The administrator checks it with this command: systemctl status xpanel-agent.service",
    )
}

fn assert_root_owned_dir(dir: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(dir).map_err(|_| unavailable())?;
    if !meta.file_type().is_dir() || meta.uid() != 0 {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            "agent socket directory must be root-owned",
        ));
    }
    Ok(())
}

fn route_timeout(path: &str) -> Option<Duration> {
    let clean = path.split('?').next().unwrap_or(path);
    if clean == "/host/assistant/complete" {
        return Some(Duration::from_secs(255));
    }
    // The hooks of one event run in turn, each up to its own limit.
    if clean == "/host/lifecycle-hooks/run" {
        return Some(Duration::from_secs(290));
    }
    if clean == "/reconcile"
        || clean == "/state/apply"
        || clean.starts_with("/generations/")
        || clean.starts_with("/host/upgrade")
        || clean.contains("/backup")
        || clean.starts_with("/transfers/")
        || clean == "/host/domain-forwards/certificate"
        // Hooks that may stop a service restart run before it.
        || (clean.starts_with("/host/services/") && clean.ends_with("/restart"))
        // A container change or policy save reconciles, which starts units that pull images.
        || clean == "/host/software/containers/op"
        || clean == "/host/software/containers/policy"
        // A saved host control (PHP functions, process limits, DNS peers) reconciles too.
        || clean.starts_with("/host/security-tools/")
        // Host tools whose change applies a whole generation, and tools that ask a remote source
        // (a rule vendor, a DNS provider, a PEAR channel, secondary name servers).
        || clean.starts_with("/host/daemon")
        || clean.starts_with("/host/frp-")
        || clean.starts_with("/host/hooks")
        || clean.starts_with("/host/scripts")
        || clean.starts_with("/host/tasks")
        || clean.starts_with("/host/triggers")
        || clean.starts_with("/host/services/pear")
        // A software-center or PHP preview resolves the package manager's plan before any change.
        || clean.starts_with("/host/software-center/")
        || clean.starts_with("/host/php/manage/")
        // A change of an account's applications, caches or containers applies its configuration,
        // and so does a repair that renders the accounts anew.
        || (clean.starts_with("/accounts/") && clean.ends_with("/runtime"))
        || clean == "/host/application-projects"
        // An application is checked against the PHP and the folder of its site before its job.
        || (clean.starts_with("/accounts/") && clean.contains("/applications"))
        || clean.starts_with("/host/applications")
        // WordPress answers after it loaded, and may ask its makers first.
        || (clean.starts_with("/accounts/") && clean.contains("/wordpress"))
        // A saved database service setting restarts the service, which ends its open work first.
        || clean.starts_with("/host/databases/")
        || clean == "/host/accounts/repair/run"
        // The messages of a deleted mailbox are removed one by one.
        || clean == "/mail/op/mailbox.forget"
        // A look into a mailbox on another server waits for that server.
        || clean.starts_with("/mail/op/webmail.pull.")
        // So does a look at the mail servers of a domain, and the reports are read one by one.
        || clean.ends_with("/mail-domains/check")
        || clean.ends_with("/mail-domains/read-reports")
        // A cleanup dry run checks every path the cleanup would remove.
        || clean.starts_with("/host/inplace/")
        // An alert evaluation or a channel test waits for each provider's answer.
        || clean == "/host/alerting/evaluate"
        || (clean.starts_with("/host/alerting/channels/") && clean.ends_with("/test"))
    {
        return Some(Duration::from_secs(
            xpanel_core::protocol::API_APPLY_WAIT_SECS,
        ));
    }
    // A DNS cluster pass calls each member in turn; a member's commit reconciles over there.
    if clean == "/host/dns-cluster/sync" {
        return Some(Duration::from_secs(300));
    }
    if clean == "/host/dns-cluster/peer" {
        return Some(Duration::from_secs(180));
    }
    // A live transfer step on a linked node suspends or releases an account and applies it
    // there (the agent allows 280 s); the drain waits up to 30 s for running deliveries.
    if clean == "/host/nodes/call" {
        return Some(Duration::from_secs(300));
    }
    if clean == "/host/mail/queue/drain" {
        return Some(Duration::from_secs(90));
    }
    // A Git clone (120 s) or a deployment with its 240 s task limit, each with its read-backs.
    if clean.starts_with("/accounts/") && clean.ends_with("/git") {
        return Some(Duration::from_secs(300));
    }
    // Database renames and repairs, the plan of a new user name and announcement mail may run up to the agent's 280-290 s
    // budgets.
    if clean == "/host/announcements/email"
        || clean.ends_with("/databases/rename")
        || clean.ends_with("/databases/maintenance")
        || (clean.starts_with("/host/accounts/") && clean.ends_with("/rename/plan"))
    {
        return Some(Duration::from_secs(295));
    }
    None
}

fn map_agent_problem(status: StatusCode, body: &[u8]) -> XpanelError {
    if let Ok(val) = serde_json::from_slice::<Value>(body) {
        let code_str = val.get("code").and_then(|v| v.as_str()).unwrap_or("");
        let detail_msg = val
            .get("detail")
            .and_then(|v| v.as_str())
            .unwrap_or("the protected host request was refused");
        let code = match code_str {
            "VALIDATION" => ErrorCode::Validation,
            "NOT_FOUND" => ErrorCode::NotFound,
            "FORBIDDEN" => ErrorCode::Forbidden,
            "UNAUTHENTICATED" => ErrorCode::Unauthenticated,
            "CONFLICT" => ErrorCode::Conflict,
            "LIMIT_EXCEEDED" => ErrorCode::LimitExceeded,
            "OVERSELL_BLOCKED" => ErrorCode::OversellBlocked,
            "SELF_LOCKOUT" => ErrorCode::SelfLockout,
            "NO_AUTH_METHOD" => ErrorCode::NoAuthMethod,
            "ENGINE_UNAVAILABLE" => ErrorCode::EngineUnavailable,
            "SERVICE_DISABLED" => ErrorCode::ServiceDisabled,
            "UNSUPPORTED_OS" => ErrorCode::UnsupportedOs,
            "CONFIG_TEST_FAILED" => ErrorCode::ConfigTestFailed,
            "PRECONDITION_FAILED" => ErrorCode::PreconditionFailed,
            "SERVICE_UNAVAILABLE" => ErrorCode::ServiceUnavailable,
            _ => match status {
                StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
                StatusCode::FORBIDDEN => ErrorCode::Forbidden,
                StatusCode::NOT_FOUND => ErrorCode::NotFound,
                StatusCode::CONFLICT => ErrorCode::Conflict,
                StatusCode::UNPROCESSABLE_ENTITY => ErrorCode::Validation,
                StatusCode::PRECONDITION_FAILED => ErrorCode::PreconditionFailed,
                _ => ErrorCode::ServiceUnavailable,
            },
        };
        let mut detail_map = BTreeMap::new();
        if let Some(obj) = val.get("details").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                detail_map.insert(k.clone(), v.clone());
            }
        }
        return XpanelError::with_detail(code, detail_msg, detail_map);
    }

    let code = match status {
        StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
        StatusCode::FORBIDDEN => ErrorCode::Forbidden,
        StatusCode::NOT_FOUND => ErrorCode::NotFound,
        StatusCode::CONFLICT => ErrorCode::Conflict,
        StatusCode::UNPROCESSABLE_ENTITY => ErrorCode::Validation,
        StatusCode::PRECONDITION_FAILED => ErrorCode::PreconditionFailed,
        _ => ErrorCode::ServiceUnavailable,
    };
    XpanelError::new(code, "the protected host request was refused")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_pages_hear_once_that_the_agent_is_away_and_that_it_answers_again() {
        let hub = crate::ws::LiveEventHub::default();
        let user = crate::ws::EventSubscriber::User {
            id: "u".into(),
            username: "alice".into(),
            account_id: "a".into(),
            mailbox_login: None,
        };
        let told = || hub.resync_for(&user, &Default::default()).cursor;
        let mut link = super::AgentLink::default();
        link.answers(&hub);
        assert_eq!(told(), 0);
        link.away(&hub);
        link.away(&hub);
        assert_eq!(told(), 1);
        link.answers(&hub);
        assert_eq!(told(), 2);
        // The stream was cut for a moment: what the agent said meanwhile is lost.
        link.answers(&hub);
        assert_eq!(told(), 3);
    }

    #[tokio::test]
    async fn host_changes_are_followed_only_while_a_client_is_connected() {
        let (count, clients) = watch::channel(0usize);
        let (running, mut state) = watch::channel(0i32);
        let (running, starts) = (
            Arc::new(running),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        );
        let work = {
            let (running, starts) = (running.clone(), starts.clone());
            move || {
                let (running, starts) = (running.clone(), starts.clone());
                async move {
                    struct Leave(Arc<watch::Sender<i32>>);
                    impl Drop for Leave {
                        fn drop(&mut self) {
                            self.0.send_modify(|n| *n -= 1);
                        }
                    }
                    starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    running.send_modify(|n| *n += 1);
                    let _leave = Leave(running.clone());
                    std::future::pending::<()>().await;
                }
            }
        };
        let task = tokio::spawn(while_watched(clients, work));
        tokio::task::yield_now().await;
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 0);
        for expected in 1..=2 {
            count.send_replace(1);
            state.wait_for(|n| *n == 1).await.unwrap();
            // A second tab keeps the one stream.
            count.send_replace(2);
            count.send_replace(0);
            state.wait_for(|n| *n == 0).await.unwrap();
            assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), expected);
        }
        drop(count);
        task.await.unwrap();
    }

    #[test]
    fn every_caller_of_an_apply_waits_longer_than_the_one_it_asks() {
        use xpanel_core::protocol::{APPLY_WAIT_SECS, PROXY_APPLY_WAIT_SECS};
        let api = route_timeout("/state/apply").unwrap();
        let cli = crate::cli_socket::CLI_RESPONSE_TIMEOUT;
        assert!(api > Duration::from_secs(APPLY_WAIT_SECS) && cli > api);
        assert!(Duration::from_secs(PROXY_APPLY_WAIT_SECS) > cli);
    }

    #[test]
    fn host_software_changes_wait_as_long_as_the_reconcile_they_run() {
        for path in [
            "/host/software/containers/op",
            "/host/software/containers/policy",
            "/host/software-center/preview",
            "/host/php/manage/apply",
            "/host/security-tools/dns-cluster/apply",
            "/accounts/alice/runtime",
            "/host/application-projects",
            "/host/databases/quota",
            "/host/databases/tuning/apply",
            "/host/accounts/repair/run",
        ] {
            assert_eq!(route_timeout(path), route_timeout("/reconcile"), "{path}");
        }
        assert_eq!(
            route_timeout("/host/software/containers/scope?account=a"),
            None
        );
        for path in [
            "/host/alerting/evaluate",
            "/host/alerting/channels/ch_1/test",
        ] {
            assert_eq!(route_timeout(path), route_timeout("/reconcile"), "{path}");
        }
        assert_eq!(route_timeout("/host/alerting/channels/ch_1"), None);
    }
}
