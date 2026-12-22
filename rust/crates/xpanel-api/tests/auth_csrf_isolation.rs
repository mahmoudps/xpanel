use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;
use xpanel_api::{
    ApiConfig, AuthContextResponse, IngressGateOutcome, XMAIL_BACKEND_PORT, XPANEL_BACKEND_PORT,
    XWHM_BACKEND_PORT,
};
use xpanel_core::{EntryPoint, Principal};

const TEST_SECRET: &str = "xpanel-rust-contract-server-secret-32b";
const TEST_INGRESS_SECRET: &str = "xpanel-ingress-shared-secret-32-bytes";

fn entry_point_name(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => "xpanel",
        EntryPoint::Xwhm => "xwhm",
        EntryPoint::Xmail => "xmail",
    }
}

fn entry_point_origin(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => "https://panel.example.test:2083",
        EntryPoint::Xwhm => "https://panel.example.test:2087",
        EntryPoint::Xmail => "https://panel.example.test:2096",
    }
}

fn is_mailbox_principal_username(username: &str) -> bool {
    let bytes = username.as_bytes();
    let is_mbx_hash = bytes.len() == 31
        && username.starts_with("mbx")
        && bytes[3..].iter().all(|b| b.is_ascii_hexdigit());
    is_mbx_hash || username.contains('@')
}

fn entry_point_admits_principal(ep: EntryPoint, principal: &Principal) -> bool {
    match (ep, principal) {
        (EntryPoint::Xpanel, Principal::User { username, .. }) => {
            !is_mailbox_principal_username(username)
        }
        (EntryPoint::Xwhm, Principal::Root { .. } | Principal::Reseller { .. }) => true,
        (EntryPoint::Xmail, Principal::User { username, .. }) => {
            is_mailbox_principal_username(username)
        }
        _ => false,
    }
}

fn session_token_hash(raw_token: &str, ep: EntryPoint) -> String {
    let input = format!("xpanel-session:v1:{}\0{}", entry_point_name(ep), raw_token);
    hex::encode(Sha256::digest(input.as_bytes()))
}

fn derive_csrf_token(session_token: &str, secret: &str, ep: EntryPoint) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    let msg = format!("csrf:v1:{}\0{}", entry_point_name(ep), session_token);
    mac.update(msg.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn verify_csrf_token(
    session_token: &str,
    csrf_header: Option<&str>,
    secret: &str,
    ep: EntryPoint,
) -> bool {
    let Some(header) = csrf_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let expected = derive_csrf_token(session_token, secret, ep);
    constant_time_eq(&expected, header)
}

/// Parity implementation of `apps/api/src/entry-points.ts` `entryPointAllowsApiRoute`.
fn entry_point_allows_api_route(ep: EntryPoint, pathname: &str, method: &Method) -> bool {
    if method == Method::GET && pathname == "/api/health" {
        return true;
    }
    if pathname == "/api/auth/context" {
        return true;
    }
    if pathname == "/api/auth/login" || pathname == "/api/auth/logout" || pathname == "/api/auth/me"
    {
        return true;
    }
    if pathname == "/api/auth/sessions" {
        return ep == EntryPoint::Xpanel && method == Method::GET;
    }
    if pathname == "/api/handoff/xpanel" {
        return ep == EntryPoint::Xwhm && method == Method::POST;
    }
    if pathname == "/api/handoff/xmail" {
        return ep == EntryPoint::Xpanel && method == Method::POST;
    }
    if pathname == "/api/dav/authorize" {
        return ep == EntryPoint::Xpanel && method == Method::GET;
    }
    if pathname == "/api/mail/ips" {
        return ep == EntryPoint::Xwhm;
    }
    if pathname == "/api/webmail" || pathname.starts_with("/api/webmail/") {
        return ep == EntryPoint::Xmail;
    }
    if pathname == "/api/ws" {
        return method == Method::GET;
    }
    if ep == EntryPoint::Xmail {
        return false;
    }
    if pathname == "/api/accounts/disk-quotas" || pathname.starts_with("/api/accounts/admin/") {
        return ep == EntryPoint::Xwhm;
    }
    if pathname == "/api/accounts" {
        return match ep {
            EntryPoint::Xwhm => true,
            EntryPoint::Xpanel => false, // unprivileged panel cannot list or create all server accounts
            EntryPoint::Xmail => false,
        };
    }
    if pathname == "/api/server" || pathname.starts_with("/api/server/") {
        return ep == EntryPoint::Xwhm;
    }
    if pathname == "/api/account" || pathname.starts_with("/api/account/") {
        return ep == EntryPoint::Xpanel;
    }
    false
}

#[derive(Clone)]
struct ContractAppState {
    entry_point: EntryPoint,
    server_secret: String,
    ingress_secret: String,
    session_token: String,
    gate_mode: IngressGateOutcome,
}

async fn handle_auth_context(
    State(state): State<Arc<ContractAppState>>,
    method: Method,
) -> Response {
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [("allow", "GET"), ("cache-control", "no-store")],
        )
            .into_response();
    }
    let body = AuthContextResponse {
        surface: state.entry_point,
        entry_point: state.entry_point,
        mfa_mode: "disabled".into(),
        offline_mode: false,
        handoff_failed: false,
    };
    (
        StatusCode::OK,
        [
            ("cache-control", "private, no-store"),
            ("x-content-type-options", "nosniff"),
        ],
        axum::Json(body),
    )
        .into_response()
}

async fn handle_ingress_gate(
    State(state): State<Arc<ContractAppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let supplied = headers
        .get("x-xpanel-ingress-secret")
        .and_then(|v| v.to_str().ok());
    if !supplied.is_some_and(|s| constant_time_eq(s, &state.ingress_secret)) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "code": "FORBIDDEN",
                "detail": "valid ingress authentication credential is required"
            })),
        )
            .into_response();
    }
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [("allow", "GET"), ("cache-control", "no-store")],
        )
            .into_response();
    }
    let orig_uri = headers
        .get("x-original-uri")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !orig_uri.starts_with('/')
        || orig_uri.starts_with("//")
        || orig_uri.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return (StatusCode::FORBIDDEN, [("cache-control", "no-store")]).into_response();
    }
    match state.gate_mode {
        IngressGateOutcome::Allow => {
            (StatusCode::OK, [("cache-control", "no-store")]).into_response()
        }
        IngressGateOutcome::BasicAuthChallenge => (
            StatusCode::UNAUTHORIZED,
            [
                ("cache-control", "no-store"),
                (
                    "www-authenticate",
                    "Basic realm=\"Restricted\", charset=\"UTF-8\"",
                ),
            ],
        )
            .into_response(),
        IngressGateOutcome::ProxyToBackend => (
            StatusCode::FORBIDDEN,
            [
                ("cache-control", "no-store"),
                ("x-xpanel-gate-action", "proxy"),
            ],
        )
            .into_response(),
    }
}

async fn handle_api_fallback(
    State(state): State<Arc<ContractAppState>>,
    req: Request<Body>,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if !entry_point_allows_api_route(state.entry_point, &path, &method) {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({
                "code": "NOT_FOUND",
                "detail": "route is unavailable on this entry point"
            })),
        )
            .into_response();
    }

    // Enforce session + CSRF + same-origin Origin on mutations
    let is_mutation = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if is_mutation {
        let expected_origin = entry_point_origin(state.entry_point);
        let req_origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
        if req_origin != Some(expected_origin) {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(
                    json!({ "code": "FORBIDDEN", "detail": "cross-origin request rejected" }),
                ),
            )
                .into_response();
        }
        let csrf = req
            .headers()
            .get("x-xpanel-csrf")
            .or_else(|| req.headers().get("x-csrf-token"))
            .and_then(|v| v.to_str().ok());
        if !verify_csrf_token(
            &state.session_token,
            csrf,
            &state.server_secret,
            state.entry_point,
        ) {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(
                    json!({ "code": "FORBIDDEN", "detail": "invalid or missing CSRF token" }),
                ),
            )
                .into_response();
        }
    }

    (
        StatusCode::OK,
        axum::Json(json!({ "ok": true, "path": path })),
    )
        .into_response()
}

fn build_contract_router(state: Arc<ContractAppState>) -> Router {
    Router::new()
        .route("/api/auth/context", any(handle_auth_context))
        .route("/api/internal/ingress-gate", any(handle_ingress_gate))
        .route(
            "/api/accounts",
            get(handle_api_fallback).post(handle_api_fallback),
        )
        .route("/api/accounts/disk-quotas", get(handle_api_fallback))
        .route("/api/webmail/context", get(handle_api_fallback))
        .route("/api/webmail/folders", get(handle_api_fallback))
        .route("/api/webmail/send", post(handle_api_fallback))
        .route("/api/account/home", get(handle_api_fallback))
        .route("/api/server/overview", get(handle_api_fallback))
        .route("/api/handoff/xpanel", post(handle_api_fallback))
        .route("/api/handoff/xmail", post(handle_api_fallback))
        .route("/api/auth/sessions", get(handle_api_fallback))
        .route("/api/mail/ips", axum::routing::put(handle_api_fallback))
        .with_state(state)
}

#[test]
fn default_api_config_binds_three_isolated_listeners() {
    assert_eq!(XPANEL_BACKEND_PORT, 12083);
    assert_eq!(XWHM_BACKEND_PORT, 12087);
    assert_eq!(XMAIL_BACKEND_PORT, 12096);

    let cfg = ApiConfig::default();
    assert_eq!(cfg.listeners.len(), 3);
    assert_eq!(cfg.listeners[0].entry_point, EntryPoint::Xpanel);
    assert_eq!(
        cfg.listeners[0].addr,
        SocketAddr::from(([127, 0, 0, 1], 12083))
    );
    assert_eq!(cfg.listeners[1].entry_point, EntryPoint::Xwhm);
    assert_eq!(
        cfg.listeners[1].addr,
        SocketAddr::from(([127, 0, 0, 1], 12087))
    );
    assert_eq!(cfg.listeners[2].entry_point, EntryPoint::Xmail);
    assert_eq!(
        cfg.listeners[2].addr,
        SocketAddr::from(([127, 0, 0, 1], 12096))
    );
}

#[tokio::test]
async fn entry_point_isolation_blocks_cross_portal_routes_and_principals() {
    let raw_token = "raw-session-token-fixture-001";
    let h_xpanel = session_token_hash(raw_token, EntryPoint::Xpanel);
    let h_xwhm = session_token_hash(raw_token, EntryPoint::Xwhm);
    let h_xmail = session_token_hash(raw_token, EntryPoint::Xmail);
    assert_ne!(h_xpanel, h_xwhm);
    assert_ne!(h_xpanel, h_xmail);
    assert_ne!(h_xwhm, h_xmail);

    let root = Principal::Root {
        id: "00000000-0000-4000-8000-000000000001".into(),
        username: "root".into(),
    };
    let reseller = Principal::Reseller {
        id: "00000000-0000-4000-8000-000000000002".into(),
        username: "reseller".into(),
        account_id: None,
    };
    let owner = Principal::User {
        id: "00000000-0000-4000-8000-000000000003".into(),
        username: "alice".into(),
        account_id: "00000000-0000-4000-8000-000000000010".into(),
    };
    let mailbox = Principal::User {
        id: "00000000-0000-4000-8000-000000000004".into(),
        username: "inbox@alice.example.test".into(),
        account_id: "00000000-0000-4000-8000-000000000010".into(),
    };

    assert!(entry_point_admits_principal(EntryPoint::Xpanel, &owner));
    assert!(!entry_point_admits_principal(EntryPoint::Xpanel, &root));
    assert!(!entry_point_admits_principal(EntryPoint::Xpanel, &reseller));
    assert!(!entry_point_admits_principal(EntryPoint::Xpanel, &mailbox));

    assert!(entry_point_admits_principal(EntryPoint::Xwhm, &root));
    assert!(entry_point_admits_principal(EntryPoint::Xwhm, &reseller));
    assert!(!entry_point_admits_principal(EntryPoint::Xwhm, &owner));
    assert!(!entry_point_admits_principal(EntryPoint::Xwhm, &mailbox));

    assert!(entry_point_admits_principal(EntryPoint::Xmail, &mailbox));
    assert!(!entry_point_admits_principal(EntryPoint::Xmail, &owner));
    assert!(!entry_point_admits_principal(EntryPoint::Xmail, &root));

    let make_app = |ep: EntryPoint| {
        build_contract_router(Arc::new(ContractAppState {
            entry_point: ep,
            server_secret: TEST_SECRET.into(),
            ingress_secret: TEST_INGRESS_SECRET.into(),
            session_token: raw_token.into(),
            gate_mode: IngressGateOutcome::Allow,
        }))
    };

    // xpanel MUST NOT access /api/accounts, /api/server/*, or /api/webmail/*
    for (method, path) in [
        (Method::GET, "/api/accounts"),
        (Method::POST, "/api/accounts"),
        (Method::GET, "/api/accounts/disk-quotas"),
        (Method::GET, "/api/server/overview"),
        (Method::GET, "/api/webmail/context"),
        (Method::GET, "/api/webmail/folders"),
        (Method::POST, "/api/handoff/xpanel"),
    ] {
        let res = make_app(EntryPoint::Xpanel)
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "xpanel must block {method} {path}"
        );
    }

    // xwhm MUST NOT access /api/webmail/*, /api/auth/sessions, or /api/account/home
    for (method, path) in [
        (Method::GET, "/api/webmail/context"),
        (Method::GET, "/api/webmail/folders"),
        (Method::POST, "/api/webmail/send"),
        (Method::GET, "/api/auth/sessions"),
        (Method::GET, "/api/account/home"),
        (Method::POST, "/api/handoff/xmail"),
    ] {
        let res = make_app(EntryPoint::Xwhm)
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "xwhm must block {method} {path}"
        );
    }

    // xmail MUST NOT access /api/accounts, /api/server/*, /api/account/home, /api/auth/sessions
    for (method, path) in [
        (Method::GET, "/api/accounts"),
        (Method::GET, "/api/server/overview"),
        (Method::GET, "/api/account/home"),
        (Method::GET, "/api/auth/sessions"),
    ] {
        let res = make_app(EntryPoint::Xmail)
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "xmail must block {method} {path}"
        );
    }

    // Permitted GETs succeed on their respective entryPoints
    for (ep, path) in [
        (EntryPoint::Xpanel, "/api/account/home"),
        (EntryPoint::Xwhm, "/api/accounts"),
        (EntryPoint::Xwhm, "/api/server/overview"),
        (EntryPoint::Xmail, "/api/webmail/context"),
    ] {
        let res = make_app(ep)
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{ep:?} must allow GET {path}");
    }
}

#[tokio::test]
async fn csrf_token_verification_is_audience_bound_and_origin_checked() {
    let session = "session-token-csrf-test-001";
    let csrf_xpanel = derive_csrf_token(session, TEST_SECRET, EntryPoint::Xpanel);
    let csrf_xwhm = derive_csrf_token(session, TEST_SECRET, EntryPoint::Xwhm);
    let csrf_xmail = derive_csrf_token(session, TEST_SECRET, EntryPoint::Xmail);

    assert_eq!(csrf_xpanel.len(), 64);
    assert_ne!(csrf_xpanel, csrf_xwhm);
    assert_ne!(csrf_xpanel, csrf_xmail);
    assert!(verify_csrf_token(
        session,
        Some(&csrf_xpanel),
        TEST_SECRET,
        EntryPoint::Xpanel
    ));
    assert!(!verify_csrf_token(
        session,
        Some(&csrf_xwhm),
        TEST_SECRET,
        EntryPoint::Xpanel
    ));
    assert!(!verify_csrf_token(
        session,
        None,
        TEST_SECRET,
        EntryPoint::Xpanel
    ));
    assert!(!verify_csrf_token(
        session,
        Some(""),
        TEST_SECRET,
        EntryPoint::Xpanel
    ));

    let state = Arc::new(ContractAppState {
        entry_point: EntryPoint::Xwhm,
        server_secret: TEST_SECRET.into(),
        ingress_secret: TEST_INGRESS_SECRET.into(),
        session_token: session.into(),
        gate_mode: IngressGateOutcome::Allow,
    });

    // Missing CSRF -> 403
    let missing_csrf = build_contract_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/accounts")
                .header("origin", entry_point_origin(EntryPoint::Xwhm))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

    // Wrong-audience CSRF -> 403
    let wrong_audience = build_contract_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/accounts")
                .header("origin", entry_point_origin(EntryPoint::Xwhm))
                .header("x-xpanel-csrf", csrf_xpanel)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_audience.status(), StatusCode::FORBIDDEN);

    // Cross-origin Origin even with valid CSRF -> 403
    let cross_origin = build_contract_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/accounts")
                .header("origin", entry_point_origin(EntryPoint::Xpanel))
                .header("x-xpanel-csrf", &csrf_xwhm)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);

    // Valid same-origin + audience-bound X-XPanel-CSRF -> 200
    let ok = build_contract_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/accounts")
                .header("origin", entry_point_origin(EntryPoint::Xwhm))
                .header("x-xpanel-csrf", &csrf_xwhm)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn get_auth_context_is_unauthenticated_safe_and_listener_bound() {
    for ep in [EntryPoint::Xpanel, EntryPoint::Xwhm, EntryPoint::Xmail] {
        let app = build_contract_router(Arc::new(ContractAppState {
            entry_point: ep,
            server_secret: TEST_SECRET.into(),
            ingress_secret: TEST_INGRESS_SECRET.into(),
            session_token: "unused".into(),
            gate_mode: IngressGateOutcome::Allow,
        }));

        // Unauthenticated GET succeeds and ignores query/header audience overrides
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/auth/context?entryPoint=xwhm")
                    .header("x-entry-point", "xwhm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get("set-cookie").is_none());
        let body_bytes = to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        let ctx: AuthContextResponse = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(ctx.surface, ep);
        assert_eq!(ctx.entry_point, ep);
        assert_eq!(ctx.mfa_mode, "disabled");
        assert!(!ctx.offline_mode);

        let raw_val: Value = serde_json::from_slice(&body_bytes).unwrap();
        let obj = raw_val.as_object().unwrap();
        for forbidden_key in ["sessionToken", "csrfToken", "passwordHash", "secret"] {
            assert!(
                !obj.contains_key(forbidden_key),
                "unauthenticated /api/auth/context must not leak {forbidden_key}"
            );
        }

        // POST /api/auth/context returns 405 with Allow: GET
        let post_res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/context")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_res.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            post_res.headers().get("allow"),
            Some(&HeaderValue::from_static("GET"))
        );
    }
}

#[tokio::test]
async fn get_internal_ingress_gate_enforces_secret_and_gate_outcomes() {
    let make_gate_app = |mode: IngressGateOutcome| {
        build_contract_router(Arc::new(ContractAppState {
            entry_point: EntryPoint::Xpanel,
            server_secret: TEST_SECRET.into(),
            ingress_secret: TEST_INGRESS_SECRET.into(),
            session_token: "unused".into(),
            gate_mode: mode,
        }))
    };

    // Missing or wrong X-XPanel-Ingress-Secret -> 403 FORBIDDEN
    for bad_secret in [None, Some(""), Some("wrong-secret")] {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri("/api/internal/ingress-gate")
            .header("x-original-uri", "/panel")
            .header("x-original-method", "GET");
        if let Some(s) = bad_secret {
            builder = builder.header("x-xpanel-ingress-secret", s);
        }
        let res = make_gate_app(IngressGateOutcome::Allow)
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(res.headers().get("x-xpanel-gate-action").is_none());
    }

    // Non-GET with valid secret -> 405 Method Not Allowed
    let post_res = make_gate_app(IngressGateOutcome::Allow)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/internal/ingress-gate")
                .header("x-xpanel-ingress-secret", TEST_INGRESS_SECRET)
                .header("x-original-uri", "/panel")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_res.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        post_res.headers().get("allow"),
        Some(&HeaderValue::from_static("GET"))
    );

    // Malformed X-Original-URI -> 403 without X-XPanel-Gate-Action
    for bad_uri in ["//evil.example/panel", "panel", "", "/panel\tbad"] {
        let res = make_gate_app(IngressGateOutcome::Allow)
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/internal/ingress-gate")
                    .header("x-xpanel-ingress-secret", TEST_INGRESS_SECRET)
                    .header("x-original-uri", bad_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(res.headers().get("x-xpanel-gate-action").is_none());
    }

    // Valid secret: Allow -> 200
    let allow_res = make_gate_app(IngressGateOutcome::Allow)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/internal/ingress-gate")
                .header("x-xpanel-ingress-secret", TEST_INGRESS_SECRET)
                .header("x-original-uri", "/panel")
                .header("x-original-method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allow_res.status(), StatusCode::OK);

    // Valid secret: BasicAuthChallenge -> 401 with WWW-Authenticate
    let basic_res = make_gate_app(IngressGateOutcome::BasicAuthChallenge)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/internal/ingress-gate")
                .header("x-xpanel-ingress-secret", TEST_INGRESS_SECRET)
                .header("x-original-uri", "/panel")
                .header("x-original-method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(basic_res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        basic_res.headers().get("www-authenticate"),
        Some(&HeaderValue::from_static(
            "Basic realm=\"Restricted\", charset=\"UTF-8\""
        ))
    );

    // Valid secret: ProxyToBackend -> 403 with X-XPanel-Gate-Action: proxy
    let proxy_res = make_gate_app(IngressGateOutcome::ProxyToBackend)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/internal/ingress-gate")
                .header("x-xpanel-ingress-secret", TEST_INGRESS_SECRET)
                .header("x-original-uri", "/panel")
                .header("x-original-method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxy_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        proxy_res.headers().get("x-xpanel-gate-action"),
        Some(&HeaderValue::from_static("proxy"))
    );
}
