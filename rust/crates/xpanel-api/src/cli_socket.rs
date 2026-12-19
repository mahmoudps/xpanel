//! CLI UNIX domain socket listeners (`/run/xpanel-api/{xuapi,xwhmapi}.sock`)
//! supporting `SO_PEERCRED` peer UID resolution and `x-xpanel-act-as`.

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request, Response, StatusCode};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tower::ServiceExt;
use xpanel_core::{EntryPoint, ErrorCode, Result, XpanelError};
use xpanel_peer_identity::KernelPeerCredentials;

use crate::config::cli_command_for;
use crate::session::RequestMeta;
use xpanel_core::authz::cli_api_allows_route;

pub const CLI_ACT_AS_HEADER: &str = "x-xpanel-act-as";
pub const MAX_CLI_CONNECTIONS: usize = 32;
pub const MAX_CLI_REQUESTS_PER_UID: usize = 4;
pub const CLI_BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// As long as the panel's nginx waits for the API (`proxy_read_timeout 300s`), so a host change
/// that reconciles answers the CLI as it answers the browser.
pub const CLI_RESPONSE_TIMEOUT: Duration = Duration::from_secs(300);

const FORWARDED_HEADERS: &[&str] = &[
    "accept",
    "accept-language",
    "content-type",
    "idempotency-key",
    "user-agent",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliActAsKind {
    User,
    Reseller,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliActAs {
    pub kind: CliActAsKind,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliPeer {
    pub uid: u32,
    pub act_as: Option<CliActAs>,
}

/// Parses `user:<name>` or `reseller:<name>`; `Ok(None)` when absent, `Err` when malformed.
pub fn parse_act_as(value: Option<&str>) -> Result<Option<CliActAs>> {
    let invalid = || {
        XpanelError::new(
            ErrorCode::Validation,
            "x-xpanel-act-as must be user:<name> or reseller:<name>",
        )
    };
    let Some(raw) = value else {
        return Ok(None);
    };
    let Some((kind_str, name)) = raw.split_once(':') else {
        return Err(invalid());
    };
    let kind = match kind_str {
        "user" => CliActAsKind::User,
        "reseller" => CliActAsKind::Reseller,
        _ => return Err(invalid()),
    };
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(invalid());
    }
    Ok(Some(CliActAs {
        kind,
        name: name.to_string(),
    }))
}

/// Reads Linux `SO_PEERCRED` (`uid`, `gid`, `pid`) directly from an accepted `UnixStream`.
pub fn read_socket_peer_cred(stream: &UnixStream) -> Result<KernelPeerCredentials> {
    let fd = stream.as_raw_fd();
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `fd` is a valid AF_UNIX socket and `cred` is properly sized and aligned.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(XpanelError::new(
            ErrorCode::Unauthenticated,
            "kernel peer credentials are unavailable",
        ));
    }
    Ok(KernelPeerCredentials {
        uid: cred.uid,
        gid: cred.gid,
        pid: cred.pid,
    })
}

pub async fn spawn_cli_socket_listener<S>(
    entry_point: EntryPoint,
    socket_dir: PathBuf,
    origin: String,
    router: S,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()>
where
    S: tower::Service<Request<Body>, Response = Response<Body>, Error = std::convert::Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send + 'static,
{
    let Some(command) = cli_command_for(entry_point) else {
        return Ok(());
    };
    std::fs::create_dir_all(&socket_dir).map_err(|e| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!(
                "failed to create CLI socket dir {}: {e}",
                socket_dir.display()
            ),
        )
    })?;
    let socket_path = socket_dir.join(format!("{command}.sock"));
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).map_err(|e| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("failed to bind CLI socket {}: {e}", socket_path.display()),
        )
    })?;
    // Any local user may connect; kernel peer UID decides caller identity.
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o666)).map_err(
        |e| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("failed to chmod CLI socket {}: {e}", socket_path.display()),
            )
        },
    )?;

    tracing::info!(
        entry_point = ?entry_point,
        path = %socket_path.display(),
        "listening on CLI UNIX socket"
    );

    let active_connections = Arc::new(AtomicUsize::new(0));
    let in_flight: Arc<Mutex<HashMap<u32, usize>>> = Arc::new(Mutex::new(HashMap::new()));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(err) => {
                            tracing::warn!(error = %err, "CLI UNIX socket accept error");
                            continue;
                        }
                    };
                    if active_connections.load(Ordering::Relaxed) >= MAX_CLI_CONNECTIONS {
                        drop(stream);
                        continue;
                    }
                    let Ok(cred) = read_socket_peer_cred(&stream) else {
                        drop(stream);
                        continue;
                    };
                    active_connections.fetch_add(1, Ordering::Relaxed);
                    let conn_counter = active_connections.clone();
                    let uid_map = in_flight.clone();
                    let router_clone = router.clone();
                    let origin_clone = origin.clone();

                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let router = router_clone.clone();
                            let uid_map = uid_map.clone();
                            let origin = origin_clone.clone();
                            async move {
                                crate::LISTENER_ENTRY_POINT
                                    .scope(
                                        entry_point,
                                        handle_cli_http(req, router, cred.uid, &origin, uid_map),
                                    )
                                    .await
                            }
                        });
                        let _ = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(10))
                            .serve_connection(io, svc)
                            .await;
                        conn_counter.fetch_sub(1, Ordering::Relaxed);
                    });
                }
            }
        }
        let _ = std::fs::remove_file(&socket_path);
    });

    Ok(())
}

async fn handle_cli_http<S>(
    req: hyper::Request<hyper::body::Incoming>,
    router: S,
    uid: u32,
    origin: &str,
    in_flight: Arc<Mutex<HashMap<u32, usize>>>,
) -> std::result::Result<Response<Body>, std::convert::Infallible>
where
    S: tower::Service<Request<Body>, Response = Response<Body>, Error = std::convert::Infallible>
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_string();
    let pathname = req.uri().path();
    let method_str = req.method().as_str();

    if !pathname.starts_with("/api/") {
        return Ok(cli_problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "only /api/ routes are served here",
        ));
    }
    if !cli_api_allows_route(pathname, method_str) {
        return Ok(cli_problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "route is unavailable to the command-line API",
        ));
    }
    if req.headers().contains_key("cookie") || req.headers().contains_key("authorization") {
        return Ok(cli_problem(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "the command-line API takes no session or token credentials",
        ));
    }
    let act_as = match parse_act_as(
        req.headers()
            .get(CLI_ACT_AS_HEADER)
            .and_then(|v| v.to_str().ok()),
    ) {
        Ok(v) => v,
        Err(_) => {
            return Ok(cli_problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION",
                "x-xpanel-act-as must be user:<name> or reseller:<name>",
            ));
        }
    };

    {
        let mut guard = in_flight.lock().unwrap_or_else(|p| p.into_inner());
        let count = guard.entry(uid).or_insert(0);
        if *count >= MAX_CLI_REQUESTS_PER_UID {
            return Ok(cli_problem(
                StatusCode::TOO_MANY_REQUESTS,
                "LIMIT_EXCEEDED",
                "too many command-line API calls are running for this user",
            ));
        }
        *count += 1;
    }

    let _release = InFlightGuard {
        uid,
        map: in_flight.clone(),
    };

    let (parts, incoming) = req.into_parts();
    let body_bytes = match tokio::time::timeout(
        CLI_BODY_TIMEOUT,
        // The same limit as the web API, so a call that works there works here too.
        axum::body::to_bytes(axum::body::Body::new(incoming), crate::MAX_API_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return Ok(cli_problem(
                StatusCode::PAYLOAD_TOO_LARGE,
                "LIMIT_EXCEEDED",
                "request body exceeds 8 MiB",
            ));
        }
        Err(_) => {
            return Ok(cli_problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                "the command-line API call timed out",
            ));
        }
    };

    let full_uri = format!("{origin}{path_and_query}");
    let Ok(parsed_uri) = full_uri.parse::<axum::http::Uri>() else {
        return Ok(cli_problem(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "invalid request path",
        ));
    };

    let parsed_path = parsed_uri.path().to_owned();
    let mut builder = Request::builder()
        .method(parts.method.clone())
        .uri(parsed_uri);
    for name in FORWARDED_HEADERS {
        if let Some(val) = parts.headers.get(*name)
            && let Ok(hn) = HeaderName::from_bytes(name.as_bytes())
        {
            builder = builder.header(hn, val.clone());
        }
    }

    let axum_body = if body_bytes.is_empty()
        || parts.method == hyper::Method::GET
        || parts.method == hyper::Method::HEAD
    {
        Body::empty()
    } else {
        Body::from(body_bytes)
    };

    let mut axum_req = match builder.body(axum_body) {
        Ok(r) => r,
        Err(_) => {
            return Ok(cli_problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                "the command-line API call failed",
            ));
        }
    };
    axum_req.extensions_mut().insert(RequestMeta {
        remote_addr: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        trusted_ingress: false,
        is_tls: true,
        cli_peer: Some(CliPeer { uid, act_as }),
        method: Some(parts.method.to_string()),
        path: Some(parsed_path),
    });

    match tokio::time::timeout(CLI_RESPONSE_TIMEOUT, router.oneshot(axum_req)).await {
        Ok(Ok(mut resp)) => {
            resp.headers_mut().remove("set-cookie");
            Ok(resp)
        }
        Err(_) => Ok(cli_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_UNAVAILABLE",
            "no answer within 300 s; the host may still be working on this request, so read its state before retrying",
        )),
        Ok(Err(_)) => Ok(cli_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "SERVICE_UNAVAILABLE",
            "the command-line API call failed",
        )),
    }
}

struct InFlightGuard {
    uid: u32,
    map: Arc<Mutex<HashMap<u32, usize>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = guard.get_mut(&self.uid) {
            if *c <= 1 {
                guard.remove(&self.uid);
            } else {
                *c -= 1;
            }
        }
    }
}

fn cli_problem(status: StatusCode, code: &str, detail: &str) -> Response<Body> {
    let body = serde_json::json!({
        "type": "about:blank",
        "title": code,
        "status": status.as_u16(),
        "code": code,
        "detail": detail,
    });
    Response::builder()
        .status(status)
        .header(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/problem+json; charset=utf-8"),
        )
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use axum::Router;
    use axum::routing::get;
    use serde_json::json;

    struct TempSocketDir(PathBuf);

    impl TempSocketDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("xp-cli-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).expect("create temp socket dir");
            Self(dir)
        }

        fn path(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempSocketDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn cli_unix_socket_get_health_returns_200_without_timer_panic() {
        let temp_dir = TempSocketDir::new();
        let router =
            Router::new().route("/api/health", get(|| async { Json(json!({ "ok": true })) }));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        spawn_cli_socket_listener(
            EntryPoint::Xpanel,
            temp_dir.path().clone(),
            "http://127.0.0.1:12083".to_string(),
            router,
            shutdown_rx,
        )
        .await
        .expect("spawn cli socket listener");

        let socket_path = temp_dir.path().join("xuapi.sock");
        let stream = UnixStream::connect(&socket_path)
            .await
            .expect("connect to cli unix socket");
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .expect("http1 handshake over unix socket");
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method("GET")
            .uri("/api/health")
            .header("host", "localhost")
            .header("connection", "close")
            .body(Body::empty())
            .expect("build request");

        let resp = sender
            .send_request(req)
            .await
            .expect("GET /api/health should succeed without timer panic");
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = axum::body::to_bytes(Body::new(resp.into_body()), 4096)
            .await
            .expect("read response body");
        let payload: serde_json::Value =
            serde_json::from_slice(&body_bytes).expect("parse json response");
        assert_eq!(payload, json!({ "ok": true }));

        let _ = shutdown_tx.send(true);
        let _ = conn_task.await;
        tokio::task::yield_now().await;
    }
}
