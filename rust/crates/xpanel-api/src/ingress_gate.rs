//! NGINX `auth_request` pre-authentication gate (`/api/internal/ingress-gate`),
//! panel access/entrance/Basic-Auth gates, public `/branding/{logo,favicon}` serving,
//! and public/machine hook dispatching (`handle_hook_op`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use xpanel_core::{EntryPoint, ErrorCode};
use xpanel_state::{
    PanelGateBasicAuth, PanelGatePolicy, PanelGateResponse, SecAccessEntry, SecPanelAccessPolicy,
    UnauthResponseKind,
};

use crate::auth::{verify_password_argon2id, verify_service_password};
use crate::csrf::{constant_time_eq, has_valid_ingress_secret};
use crate::handoff::{consume_panel_handoff_login, handle_temporary_login};
use crate::routes::{ApiError, json_response};
use crate::session::{parse_cookies, sha256_hex};
use crate::{AppState, IngressGateOutcome};
use xpanel_db::repos::lockouts::LoginSurface;
use xpanel_db::repos::principals::{find_principal_by_username, get_principal};

const GATE_COOKIE_TTL_SEC: i64 = 12 * 3600;
const BASIC_FAILURE_LIMIT: usize = 10;
const BASIC_FAILURE_WINDOW_MS: i64 = 15 * 60_000;
const SHARE_MISS_LIMIT: usize = 20;
const SHARE_MISS_WINDOW_MS: i64 = 10 * 60_000;
const FAILURES_TRACKED: usize = 4096;

/// Failures of each client address or session, with the time its count ends.
#[derive(Debug, Default)]
pub(crate) struct FailureCounts(RwLock<HashMap<String, (usize, i64)>>);

impl FailureCounts {
    pub(crate) async fn reached(&self, client: &str, limit: usize) -> bool {
        let now = crate::session::now_ms();
        let seen = self.0.read().await.get(client).copied();
        seen.is_some_and(|(count, until)| until > now && count >= limit)
    }

    pub(crate) async fn add(&self, client: &str, window_ms: i64) {
        let now = crate::session::now_ms();
        let mut map = self.0.write().await;
        if map.len() >= FAILURES_TRACKED {
            map.clear();
        }
        let entry = map.entry(client.to_owned()).or_default();
        if entry.1 <= now {
            *entry = (0, now + window_ms);
        }
        entry.0 += 1;
    }

    pub(crate) async fn clear(&self, client: &str) {
        self.0.write().await.remove(client);
    }
}

#[derive(Debug, Default)]
pub struct GateRuntimeCache {
    basic_failures: FailureCounts,
    share_misses: FailureCounts,
}

fn plain_status(status: StatusCode, extra: &[(&str, &str)]) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store");
    for (k, v) in extra {
        builder = builder.header(*k, *v);
    }
    builder
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub fn gate_listener_name(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => "xpanel",
        EntryPoint::Xwhm => "xwhm",
        EntryPoint::Xmail => "xmail",
    }
}

pub fn gate_cookie_name(listener: &str, secure: bool) -> String {
    if secure {
        format!("__Host-{listener}_gate")
    } else {
        format!("{listener}_gate")
    }
}

fn policy_fingerprint(policy: &PanelGatePolicy) -> String {
    let payload = json!([
        policy.entrance.as_ref().map(|e| e.path.as_str()),
        policy.basic_auth.as_ref().map(|b| b.username.as_str()),
        policy.basic_auth.as_ref().map(|b| b.password_hash.as_str()),
    ]);
    sha256_hex(&payload.to_string())
}

fn sign_gate_cookie(
    secret: &str,
    listener: &str,
    policy: &PanelGatePolicy,
    expires_sec: i64,
    flags: &str,
) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    let msg = format!(
        "xpanel-panel-gate:v1\0{listener}\0{expires_sec}\0{flags}\0{}",
        policy_fingerprint(policy)
    );
    mac.update(msg.as_bytes());
    B64URL.encode(mac.finalize().into_bytes())
}

pub fn issue_gate_cookie(
    secret: &str,
    listener: &str,
    policy: &PanelGatePolicy,
    flags: &str,
    secure: bool,
) -> String {
    let now_sec = crate::session::now_ms() / 1000;
    let expires = now_sec + GATE_COOKIE_TTL_SEC;
    let mut chars: Vec<char> = flags.chars().collect::<HashSet<_>>().into_iter().collect();
    chars.sort_unstable();
    let sorted_flags: String = chars.into_iter().collect();
    let sig = sign_gate_cookie(secret, listener, policy, expires, &sorted_flags);
    let name = gate_cookie_name(listener, secure);
    if secure {
        format!(
            "{name}={expires}.{sorted_flags}.{sig}; HttpOnly; SameSite=Lax; Path=/; Max-Age={GATE_COOKIE_TTL_SEC}; Secure"
        )
    } else {
        format!(
            "{name}={expires}.{sorted_flags}.{sig}; HttpOnly; SameSite=Lax; Path=/; Max-Age={GATE_COOKIE_TTL_SEC}"
        )
    }
}

fn held_gate_flags(
    cookie_header: Option<&str>,
    secret: &str,
    listener: &str,
    policy: &PanelGatePolicy,
    secure: bool,
    now_sec: i64,
) -> String {
    let cookies = parse_cookies(cookie_header);
    let Some(val) = cookies.get(&gate_cookie_name(listener, secure)) else {
        return String::new();
    };
    let mut parts = val.split('.');
    let (Some(exp_s), Some(flags), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return String::new();
    };
    let Ok(expires) = exp_s.parse::<i64>() else {
        return String::new();
    };
    if expires <= now_sec {
        return String::new();
    }
    if !(1..=2).contains(&flags.len()) || !flags.chars().all(|c| c == 'b' || c == 'e') {
        return String::new();
    }
    let want = sign_gate_cookie(secret, listener, policy, expires, flags);
    if constant_time_eq(want.as_bytes(), sig.as_bytes()) {
        flags.to_owned()
    } else {
        String::new()
    }
}

/// Paths of the API that carry their own credential. nginx sends them here without asking the gate.
fn has_own_credential(pathname: &str) -> bool {
    if matches!(
        pathname,
        "/api/health"
            | "/api/dav/authorize"
            | "/api/integrations/whmcs"
            | "/api/integrations/whmcs/provision"
            | "/nic/update"
            | "/login/handoff"
            | "/mail/unsubscribe"
    ) {
        return true;
    }
    if pathname.starts_with("/hook/")
        || pathname.starts_with("/share/")
        || pathname.starts_with("/api/account/git/webhook/")
        || pathname.starts_with("/api/cluster/dns/")
    {
        return true;
    }
    if let Some(rest) = pathname.strip_prefix("/login/temporary/") {
        return rest.len() == 43
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    }
    false
}

async fn load_panel_gate_policy(state: &AppState) -> Result<Option<PanelGatePolicy>, ApiError> {
    let raw = state.read_state_json("server/sec-panel-gate.json").await?;
    let Some(val) = raw else {
        return Ok(None);
    };
    let inner = val.get("policy").cloned().unwrap_or(val);
    let policy = serde_json::from_value::<PanelGatePolicy>(inner).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "saved panel gate policy requires review",
        )
    })?;
    Ok(Some(policy))
}

pub(crate) async fn sec_panel_access_admits(state: &AppState, client_ip: Option<&str>) -> bool {
    let val = match state.read_state_json("server/sec-panel-access.json").await {
        Ok(Some(v)) => v,
        Ok(None) => return true,
        Err(_) => return false,
    };
    let inner = val.get("policy").cloned().unwrap_or(val);
    let Ok(policy) = serde_json::from_value::<SecPanelAccessPolicy>(inner) else {
        return false;
    };
    let ep = state.entry_point().unwrap_or(EntryPoint::Xpanel);
    let entries = match ep {
        EntryPoint::Xpanel => &policy.listeners.xpanel[..],
        EntryPoint::Xwhm => &policy.listeners.xwhm[..],
        EntryPoint::Xmail => &policy.listeners.xmail[..],
    };
    listener_admits(entries, client_ip)
}

/// Whether a panel's allowlist admits an address; an empty list admits every one.
pub(crate) fn listener_admits(entries: &[SecAccessEntry], client_ip: Option<&str>) -> bool {
    entries.is_empty()
        || client_ip
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| {
                entries
                    .iter()
                    .any(|entry| crate::session::cidr_contains(&entry.cidr, ip))
            })
}

pub async fn issue_gate_cookie_for_xwhm(state: &AppState, secure: bool) -> Option<String> {
    let policy = load_panel_gate_policy(state).await.ok().flatten()?;
    Some(issue_gate_cookie(
        state.server_secret(),
        "xwhm",
        &policy,
        "be",
        secure,
    ))
}

async fn basic_auth_accepted(
    state: &AppState,
    auth_header: Option<&str>,
    policy: &PanelGateBasicAuth,
    client: &str,
) -> bool {
    let Some(raw) = auth_header else {
        return false;
    };
    let Some(b64_part) = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
    else {
        return false;
    };
    let trimmed = b64_part.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    let failures = &state.gate_cache.basic_failures;
    if failures.reached(client, BASIC_FAILURE_LIMIT).await {
        return false;
    }
    let Ok(decoded_bytes) = B64.decode(trimmed.as_bytes()) else {
        return false;
    };
    let Ok(decoded) = String::from_utf8(decoded_bytes) else {
        return false;
    };
    let Some((user, pass)) = decoded.split_once(':') else {
        return false;
    };
    let name_matches = constant_time_eq(user.as_bytes(), policy.username.as_bytes());
    // A check that could not run, as on a loaded server, is nobody's wrong password.
    let Ok(pw_ok) = verify_password_argon2id(pass, &policy.password_hash).await else {
        return false;
    };
    if name_matches && pw_ok {
        failures.clear(client).await;
        return true;
    }
    failures.add(client, BASIC_FAILURE_WINDOW_MS).await;
    false
}

fn is_bearer(authorization: &str) -> bool {
    authorization.to_ascii_lowercase().starts_with("bearer ")
}

/// Whether the browser holds a live session, which opens the gate as its pass does.
async fn has_live_session(state: &AppState, headers: &HeaderMap) -> bool {
    let mut probe = HeaderMap::new();
    for name in [
        "cookie",
        "x-xpanel-ingress-secret",
        "x-forwarded-proto",
        "x-forwarded-for",
        "x-real-ip",
        "host",
    ] {
        if let Some(val) = headers.get(name) {
            probe.insert(HeaderName::from_static(name), val.clone());
        }
    }
    state
        .authenticate_allow_unverified(&probe, &Method::GET, "/api/auth/me")
        .await
        .is_ok()
}

fn safe_gate_redirect_target(path: &str, raw_query: Option<&str>) -> String {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return "/login".to_owned();
    }
    match raw_query {
        Some(q) if !q.is_empty() && !q.bytes().any(|b| b < 0x20 || b == 0x7f) => {
            format!("{path}?{q}")
        }
        _ => path.to_owned(),
    }
}

fn unauth_gate_response(response: &PanelGateResponse, is_api: bool) -> Response {
    match response.kind {
        UnauthResponseKind::NotFound => plain_status(StatusCode::NOT_FOUND, &[]),
        UnauthResponseKind::Forbidden => plain_status(StatusCode::FORBIDDEN, &[]),
        UnauthResponseKind::Blank => {
            if is_api {
                plain_status(StatusCode::NOT_FOUND, &[])
            } else {
                plain_status(
                    StatusCode::OK,
                    &[("content-type", "text/plain; charset=utf-8")],
                )
            }
        }
        UnauthResponseKind::Redirect => match response.url.as_deref() {
            Some(url)
                if !is_api
                    && url.starts_with("https://")
                    && !url.bytes().any(|b| b < 0x20 || b == 0x7f) =>
            {
                plain_status(StatusCode::FOUND, &[("location", url)])
            }
            _ => plain_status(StatusCode::NOT_FOUND, &[]),
        },
    }
}

fn gate_cookie_redirect(cookie: &str, location: &str) -> Response {
    plain_status(
        StatusCode::SEE_OTHER,
        &[("location", location), ("set-cookie", cookie)],
    )
}

/// What the gate makes of one request.
pub(crate) enum GateAnswer {
    Refuse(Response),
    /// Let through, with the pass its answer brings where the browser lacks one.
    Admit(Option<String>),
}

/// The gate for one request. nginx asks the gate itself for pages only and sends what it refuses here;
/// the API and the branding files come here directly.
pub(crate) async fn enforce_panel_gate_on_request(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    pathname: &str,
    raw_query: Option<&str>,
    is_tls: bool,
    remote: Option<std::net::IpAddr>,
) -> GateAnswer {
    if pathname == "/api/health"
        || pathname == "/api/internal/ingress-gate"
        || has_own_credential(pathname)
    {
        return GateAnswer::Admit(None);
    }
    let Some(ep) = state.entry_point() else {
        return GateAnswer::Admit(None);
    };
    let policy = match load_panel_gate_policy(state).await {
        Ok(Some(p)) => p,
        Ok(None) => return GateAnswer::Admit(None),
        Err(_) => return GateAnswer::Refuse(plain_status(StatusCode::FORBIDDEN, &[])),
    };
    if policy.stopped.contains(&ep) {
        return GateAnswer::Refuse(plain_status(StatusCode::SERVICE_UNAVAILABLE, &[]));
    }

    let entrance = policy
        .entrance
        .as_ref()
        .filter(|e| e.listeners.contains(&ep));
    let basic = policy
        .basic_auth
        .as_ref()
        .filter(|b| b.listeners.contains(&ep));
    if entrance.is_none() && basic.is_none() {
        return GateAnswer::Admit(None);
    }

    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let client_ip = state.extract_client_ip_with_meta(headers, remote);
    // A program has its API token and no pass; the call itself checks what the token may do.
    if let Some(token) = auth_hdr.filter(|a| is_bearer(a))
        && state
            .token_holder(token, client_ip.as_deref())
            .await
            .is_ok()
    {
        return GateAnswer::Admit(None);
    }

    let listener = gate_listener_name(ep);
    let secure = state.use_secure_cookies(headers, is_tls, false);
    let cookie_hdr = headers.get("cookie").and_then(|v| v.to_str().ok());
    let now_sec = crate::session::now_ms() / 1000;
    let held = held_gate_flags(
        cookie_hdr,
        state.server_secret(),
        listener,
        &policy,
        secure,
        now_sec,
    );
    let client_key = client_ip.unwrap_or_else(|| "127.0.0.1".to_owned());
    let is_api = pathname.starts_with("/api/") || pathname.starts_with("/branding/");
    let mut flags = held.clone();

    if let Some(ent) = entrance {
        if method == Method::GET && pathname == format!("/{}", ent.path) {
            if let Some(basic_pol) = basic
                && !held.contains('b')
            {
                if basic_auth_accepted(state, auth_hdr, basic_pol, &client_key).await {
                    let cookie =
                        issue_gate_cookie(state.server_secret(), listener, &policy, "be", secure);
                    return GateAnswer::Refuse(gate_cookie_redirect(&cookie, "/login"));
                }
                let cookie =
                    issue_gate_cookie(state.server_secret(), listener, &policy, "e", secure);
                return GateAnswer::Refuse(plain_status(
                    StatusCode::UNAUTHORIZED,
                    &[
                        (
                            "www-authenticate",
                            "Basic realm=\"Restricted\", charset=\"UTF-8\"",
                        ),
                        ("set-cookie", &cookie),
                    ],
                ));
            }
            flags.push('e');
            let cookie =
                issue_gate_cookie(state.server_secret(), listener, &policy, &flags, secure);
            return GateAnswer::Refuse(gate_cookie_redirect(&cookie, "/login"));
        }
        if !held.contains('e') {
            if !has_live_session(state, headers).await {
                return GateAnswer::Refuse(unauth_gate_response(&policy.response, is_api));
            }
            flags.push('e');
        }
    }

    if let Some(basic_pol) = basic
        && !held.contains('b')
    {
        if !basic_auth_accepted(state, auth_hdr, basic_pol, &client_key).await {
            return GateAnswer::Refuse(plain_status(
                StatusCode::UNAUTHORIZED,
                &[(
                    "www-authenticate",
                    "Basic realm=\"Restricted\", charset=\"UTF-8\"",
                )],
            ));
        }
        flags.push('b');
        if !is_api && method == Method::GET {
            let cookie =
                issue_gate_cookie(state.server_secret(), listener, &policy, &flags, secure);
            let target = safe_gate_redirect_target(pathname, raw_query);
            return GateAnswer::Refuse(gate_cookie_redirect(&cookie, &target));
        }
    }

    // The pass is renewed while a session works, so its end leaves the browser at the sign-in page and
    // the extra password is not checked for every call. Files that may be kept in a cache carry none.
    let renewed = flags != held && pathname.starts_with("/api/");
    GateAnswer::Admit(
        renewed
            .then(|| issue_gate_cookie(state.server_secret(), listener, &policy, &flags, secure)),
    )
}

pub async fn evaluate_ingress_gate_outcome(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(IngressGateOutcome, Option<Response>), ApiError> {
    let raw_uri = headers
        .get("x-original-uri")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if !raw_uri.starts_with('/')
        || raw_uri.starts_with("//")
        || raw_uri.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Ok((
            IngressGateOutcome::ProxyToBackend,
            Some(plain_status(StatusCode::FORBIDDEN, &[])),
        ));
    }
    let method = headers
        .get("x-original-method")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !(3..=10).contains(&method.len()) || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Ok((
            IngressGateOutcome::ProxyToBackend,
            Some(plain_status(StatusCode::FORBIDDEN, &[])),
        ));
    }

    let pathname = raw_uri.split('?').next().unwrap_or("/");
    let client_ip = state.extract_client_ip(headers);
    if pathname != "/api/health" && !sec_panel_access_admits(state, client_ip.as_deref()).await {
        return Ok((
            IngressGateOutcome::ProxyToBackend,
            Some(plain_status(
                StatusCode::FORBIDDEN,
                &[("x-xpanel-gate-action", "proxy")],
            )),
        ));
    }
    let policy = match load_panel_gate_policy(state).await {
        Ok(Some(p)) => p,
        Ok(None) => return Ok((IngressGateOutcome::Allow, None)),
        Err(_) => {
            return Ok((
                IngressGateOutcome::ProxyToBackend,
                Some(plain_status(
                    StatusCode::FORBIDDEN,
                    &[("x-xpanel-gate-action", "proxy")],
                )),
            ));
        }
    };

    let ep = state.entry_point().unwrap_or(EntryPoint::Xpanel);
    let listener = gate_listener_name(ep);
    if policy.stopped.contains(&ep) {
        return Ok((
            IngressGateOutcome::ProxyToBackend,
            Some(plain_status(
                StatusCode::FORBIDDEN,
                &[("x-xpanel-gate-action", "proxy")],
            )),
        ));
    }
    let entrance = policy
        .entrance
        .as_ref()
        .filter(|e| e.listeners.contains(&ep));
    let basic = policy
        .basic_auth
        .as_ref()
        .filter(|b| b.listeners.contains(&ep));
    if entrance.is_none() && basic.is_none() {
        return Ok((IngressGateOutcome::Allow, None));
    }

    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    if let Some(token) = auth_hdr.filter(|a| is_bearer(a))
        && state
            .token_holder(token, client_ip.as_deref())
            .await
            .is_ok()
    {
        return Ok((IngressGateOutcome::Allow, None));
    }
    let secure = state.use_secure_cookies(headers, false, false);
    let cookie_hdr = headers.get("cookie").and_then(|v| v.to_str().ok());
    let now_sec = crate::session::now_ms() / 1000;
    let held = held_gate_flags(
        cookie_hdr,
        state.server_secret(),
        listener,
        &policy,
        secure,
        now_sec,
    );

    if let Some(ent) = entrance {
        if method == "GET" && pathname == format!("/{}", ent.path) {
            return Ok((
                IngressGateOutcome::ProxyToBackend,
                Some(plain_status(
                    StatusCode::FORBIDDEN,
                    &[("x-xpanel-gate-action", "proxy")],
                )),
            ));
        }
        if !held.contains('e') && !has_live_session(state, headers).await {
            return Ok((
                IngressGateOutcome::ProxyToBackend,
                Some(plain_status(
                    StatusCode::FORBIDDEN,
                    &[("x-xpanel-gate-action", "proxy")],
                )),
            ));
        }
    }

    if let Some(basic_pol) = basic
        && !held.contains('b')
    {
        let client_key = client_ip.unwrap_or_else(|| "127.0.0.1".to_owned());
        if !basic_auth_accepted(state, auth_hdr, basic_pol, &client_key).await {
            return Ok((
                IngressGateOutcome::BasicAuthChallenge,
                Some(plain_status(
                    StatusCode::UNAUTHORIZED,
                    &[(
                        "www-authenticate",
                        "Basic realm=\"Restricted\", charset=\"UTF-8\"",
                    )],
                )),
            ));
        }
        if method == "GET" {
            return Ok((
                IngressGateOutcome::ProxyToBackend,
                Some(plain_status(
                    StatusCode::FORBIDDEN,
                    &[("x-xpanel-gate-action", "proxy")],
                )),
            ));
        }
    }

    Ok((IngressGateOutcome::Allow, None))
}

async fn handle_ingress_gate(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    if state.require_ingress_secret() && !has_valid_ingress_secret(headers, state.ingress_secret())
    {
        return Ok(plain_status(StatusCode::FORBIDDEN, &[]));
    }
    if state.entry_point().is_some()
        && state.config.require_secure_cookies
        && !state.is_verified_https(headers)
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required for this entry point",
        ));
    }
    let (_outcome, resp) = evaluate_ingress_gate_outcome(state, headers).await?;
    Ok(resp.unwrap_or_else(|| plain_status(StatusCode::OK, &[])))
}

async fn handle_branding_asset(state: &AppState, kind: &str) -> Result<Response, ApiError> {
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::REFERRER_POLICY, "same-origin"),
            ],
            "Not Found",
        )
            .into_response()
    };
    let Ok(Some(branding)) = state.read_state_json("server/panel/branding.json").await else {
        return Ok(missing());
    };
    let Some(asset) = branding.get(kind).and_then(Value::as_object) else {
        return Ok(missing());
    };
    let Some(sha) = asset.get("sha256").and_then(Value::as_str) else {
        return Ok(missing());
    };
    let Some(ct) = asset.get("contentType").and_then(Value::as_str) else {
        return Ok(missing());
    };
    let ext = match ct {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/x-icon" => "ico",
        _ => return Ok(missing()),
    };
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(missing());
    }
    let asset_path: PathBuf = state
        .config
        .state_root
        .join(xpanel_state::paths::SERVER_DIR)
        .join("panel")
        .join("branding")
        .join(format!("{kind}-{sha}.{ext}"));
    let Ok(bytes) = tokio::fs::read(&asset_path).await else {
        return Ok(missing());
    };
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if !constant_time_eq(actual_sha.as_bytes(), sha.as_bytes()) {
        return Ok(missing());
    }
    let etag = format!("\"{sha}\"");
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(ct) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
    );
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    Ok(resp)
}

pub async fn handle_hook_op(
    state: &AppState,
    op: &str,
    headers: &HeaderMap,
    query: &str,
    body: Bytes,
    path_param: Option<&str>,
) -> Result<Response, ApiError> {
    match op {
        "ingress-gate" => handle_ingress_gate(state, headers).await,
        "branding-logo" => handle_branding_asset(state, "logo").await,
        "branding-favicon" => handle_branding_asset(state, "favicon").await,
        "login-handoff" => consume_panel_handoff_login(state, headers, body).await,
        "temporary-login-get" => {
            let tok = path_param.unwrap_or("");
            handle_temporary_login(state, headers, tok, false).await
        }
        "temporary-login-post" => {
            let tok = path_param.unwrap_or("");
            handle_temporary_login(state, headers, tok, true).await
        }
        "mail-unsubscribe-get" | "mail-unsubscribe-post" => {
            // Only the signed token and the reader's language reach the agent, which checks the
            // signature and answers the page.
            let token = url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, _)| k == "t")
                .map(|(_, v)| v.into_owned())
                .filter(|t| {
                    t.len() <= 1024
                        && t.bytes()
                            .all(|b| b.is_ascii_hexdigit() || b == b'.' || b == b'-')
                })
                .unwrap_or_default();
            let lang = xpanel_core::i18n::negotiate_locale(
                None,
                headers
                    .get(header::ACCEPT_LANGUAGE)
                    .and_then(|v| v.to_str().ok()),
            );
            let path = format!("/mail/unsubscribe?t={token}&lang={}", lang.as_str());
            let method = if op.ends_with("post") {
                Method::POST
            } else {
                Method::GET
            };
            state
                .forward_agent_raw(None, method, &path, None, None)
                .await
        }
        "nic-update-get" => {
            // The agent checks the credential: it gets the Basic header, the query and the client.
            let forwarded = json!({
                "authorization": headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
                "query": query,
                "remoteAddress": state.extract_client_ip(headers),
            });
            state
                .forward_agent_raw(
                    None,
                    Method::POST,
                    "/nic/update",
                    Some(Bytes::from(forwarded.to_string())),
                    Some("application/json"),
                )
                .await
        }
        "inbound-hook-post" => {
            let id = path_param.filter(|id| {
                id.len() == 12
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
            let key = headers.get("x-hook-key").and_then(|v| v.to_str().ok());
            // A webhook that does not exist answers like a wrong key.
            let (Some(id), Some(key)) = (id, key) else {
                return Ok(plain_status(StatusCode::FORBIDDEN, &[]));
            };
            let call = json!({ "key": key, "ip": state.extract_client_ip(headers) });
            let path = format!("/host/hooks/{id}/call");
            let res = state
                .forward_agent_json(None, Method::POST, &path, Some(call))
                .await?;
            let status = res["status"]
                .as_u64()
                .and_then(|code| StatusCode::from_u16(u16::try_from(code).ok()?).ok())
                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            Ok(plain_status(status, &[]))
        }
        "git-webhook" => {
            let wid = path_param.ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "webhook id is required")
            })?;
            Ok(json_response(
                crate::account_git::webhook(state, wid, headers, query).await?,
            ))
        }
        "file-share-download" => {
            let tok = path_param.ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "share token is required")
            })?;
            let client = state.extract_client_ip(headers);
            let key = client.as_deref().unwrap_or("-");
            let misses = &state.gate_cache.share_misses;
            if misses.reached(key, SHARE_MISS_LIMIT).await {
                return Err(share_unavailable());
            }
            let answer = share_download(state, tok, client.clone()).await;
            if matches!(&answer, Err(e) if e.status == StatusCode::NOT_FOUND) {
                misses.add(key, SHARE_MISS_WINDOW_MS).await;
            }
            answer
        }
        "dav-authorize" => dav_authorize(state, headers).await,
        "whmcs-provision" => Ok(json_response(
            crate::billing::provision(state, headers, &body).await?,
        )),
        "cluster-dns-hello"
        | "cluster-dns-zones"
        | "cluster-dns-commit"
        | "cluster-dns-zone-get"
        | "cluster-dns-zone-put"
        | "cluster-dns-zone-delete" => cluster_dns_peer(state, op, headers, body, path_param).await,
        other => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("unsupported hook operation: {other}"),
        )),
    }
}

/// One answer for a link that is unknown, ended or revoked, and for a file that cannot be read.
fn share_unavailable() -> ApiError {
    ApiError::unchanged(ErrorCode::NotFound, "the shared file is not available")
}

/// The file of a share link while the login that made it is enabled. Each download is recorded
/// before its first byte is sent.
async fn share_download(
    state: &AppState,
    token: &str,
    client: Option<String>,
) -> Result<Response, ApiError> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    if token.len() != 43 || !token.bytes().all(plain) {
        return Err(share_unavailable());
    }
    let hash = sha256_hex(token);
    let saved = state
        .read_state_json("server/file-sharing/links.json")
        .await?;
    let link = saved
        .as_ref()
        .and_then(|s| s["links"].as_array())
        .and_then(|links| links.iter().find(|l| l["tokenHash"] == hash.as_str()))
        .ok_or_else(share_unavailable)?;
    let creator = link["createdById"].as_str().unwrap_or_default().to_owned();
    let db = state.require_db()?;
    tokio::task::spawn_blocking(move || get_principal(&db, &creator))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed"))?
        .map_err(ApiError::from_xpanel)?
        .filter(|c| !c.disabled)
        .ok_or_else(share_unavailable)?;
    let path = format!("/files/share/{token}");
    let reply = state
        .forward_agent_raw(None, Method::GET, &path, None, None)
        .await?;
    match reply.status() {
        StatusCode::NOT_FOUND => return Err(share_unavailable()),
        status if !status.is_success() => return Ok(reply),
        _ => {}
    }
    let text = |key: &str| link[key].as_str().unwrap_or_default().to_owned();
    state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: "anonymous".to_owned(),
                action: "file_share.link_used".to_owned(),
                target: format!("account:{}", text("username")),
                detail: [
                    ("link".to_owned(), Value::String(text("id"))),
                    ("file".to_owned(), Value::String(text("file"))),
                ]
                .into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: None,
                ip: client,
            },
            None,
        )
        .await?;
    Ok(reply)
}

/// Web Disk and calendar sign-in behind nginx `auth_request`. nginx turns every answer but 2xx,
/// 401 and 403 into a 500, so each refusal is one of those. The server block names the account
/// and the service: a login of another account is refused. A Web Disk login is the account itself
/// (its panel password, while two-factor sign-in is off) or a user with Web Disk on; the answer
/// names the Web Disk instance that serves the login's folder. A calendar login is a mailbox.
async fn dav_authorize(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let ask = dav_ask;
    let forbidden = || plain_status(StatusCode::FORBIDDEN, &[]);
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    let service = header("x-xpanel-dav-service");
    let account_name = header("x-xpanel-dav-account").to_owned();
    if !matches!(service, "webdisk" | "caldav") || account_name.is_empty() {
        return Ok(forbidden());
    }
    let Some(cred) = header("authorization")
        .strip_prefix("Basic ")
        .or_else(|| header("authorization").strip_prefix("basic "))
        .and_then(|b64| B64.decode(b64.trim().as_bytes()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return Ok(ask());
    };
    let Some((login, pass)) = cred.split_once(':') else {
        return Ok(ask());
    };
    let login = login.trim().to_ascii_lowercase();
    let ip = crate::auth::client_ip_or_loopback(state, headers);
    if crate::auth::check_login_lockout(state, &login, &ip)
        .await
        .is_err()
    {
        return Ok(forbidden());
    }
    let store = state.store.clone();
    let name = account_name.clone();
    let account = tokio::task::spawn_blocking(move || store.get_account(&name))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "account read failed"))?
        .map_err(ApiError::from_xpanel)?;
    let Some(account) = account else {
        return Ok(forbidden());
    };
    let (user, instance) = if service == "webdisk" && login == account.username {
        let db = state.require_db()?;
        let username = login.clone();
        let principal =
            tokio::task::spawn_blocking(move || find_principal_by_username(&db, &username))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?
                .filter(|p| {
                    p.account_id.as_deref() == Some(account.id.as_str())
                        && !p.disabled
                        && !p.totp_enabled
                });
        let Some(principal) = principal else {
            let _ = verify_password_argon2id(pass, crate::auth::DUMMY_PASSWORD_HASH).await;
            return Ok(dav_refused(
                state,
                LoginSurface::Panel,
                &login,
                &ip,
                "webdisk_unavailable",
            )
            .await);
        };
        if !verify_password_argon2id(pass, &principal.password_hash).await? {
            return Ok(dav_refused(state, LoginSurface::Panel, &login, &ip, "bad_password").await);
        }
        (
            account.username.clone(),
            xpanel_state::webdisk_instance_id("main", "", false),
        )
    } else {
        let found = if login.contains('@') {
            state.find_service_user_by_login(&login).await?
        } else {
            None
        };
        let Some(su) = found.filter(|su| {
            su.account_id == account.id
                && if service == "webdisk" {
                    su.services.webdisk
                } else {
                    su.services.email
                }
        }) else {
            let _ = verify_password_argon2id(pass, crate::auth::DUMMY_PASSWORD_HASH).await;
            return Ok(
                dav_refused(state, LoginSurface::Webmail, &login, &ip, "unknown_login").await,
            );
        };
        // The calendar and the contacts of a phone go with its mail: its own password opens both.
        let opens = match service {
            "webdisk" => verify_service_password(pass, &su.password_hash).await?,
            _ => crate::mailbox_access::opens_device(pass, &su).await?,
        };
        if !opens {
            return Ok(
                dav_refused(state, LoginSurface::Webmail, &login, &ip, "bad_password").await,
            );
        }
        let instance = xpanel_state::webdisk_instance_id(
            &su.id,
            su.ftp_dir.trim_matches('/'),
            su.webdisk_read_only.unwrap_or(false),
        );
        // The calendar service names a collection by the user's id, as webmail does.
        let user = if service == "caldav" { su.id } else { su.login };
        (user, instance)
    };
    if account.status != xpanel_core::AccountStatus::Active {
        return Ok(forbidden());
    }
    let mut extra = vec![
        ("x-xpanel-dav-user", user.as_str()),
        ("x-xpanel-dav-account", account.username.as_str()),
    ];
    if service == "webdisk" {
        extra.push(("x-xpanel-dav-instance", instance.as_str()));
    }
    Ok(plain_status(StatusCode::OK, &extra))
}

fn dav_ask() -> Response {
    plain_status(
        StatusCode::UNAUTHORIZED,
        &[(
            "www-authenticate",
            "Basic realm=\"xPanel DAV\", charset=\"UTF-8\"",
        )],
    )
}

async fn dav_refused(
    state: &AppState,
    surface: LoginSurface,
    login: &str,
    ip: &str,
    reason: &str,
) -> Response {
    crate::auth::record_failed_login(state, surface, login, ip, reason).await;
    dav_ask()
}

fn peer_answer(status: u16, body: Value) -> Response {
    let mut resp = json_response(body);
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// A call from another DNS cluster member. Its bearer token must match an inbound member's hash,
/// the call must come from that member's address (as the trusted ingress saw it), and the root
/// who issued the token must still be an active root. No session, cookie or browser reaches here.
async fn cluster_dns_peer(
    state: &AppState,
    op: &str,
    headers: &HeaderMap,
    body: Bytes,
    path_param: Option<&str>,
) -> Result<Response, ApiError> {
    let refused = |status: u16, code: &str| Ok(peer_answer(status, json!({ "code": code })));
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let store = state.store.clone();
    let admitted =
        tokio::task::spawn_blocking(move || crate::dns_cluster::inbound_for(&store, &token))
            .await
            .unwrap_or(Err("cluster_config_invalid"));
    let peer = match admitted {
        Ok(p) => p,
        Err("token_invalid") => return refused(401, "token_invalid"),
        Err("cluster_disabled") => return refused(403, "cluster_disabled"),
        Err(code) => return refused(503, code),
    };
    if state.extract_client_ip(headers).as_deref() != peer["address"].as_str() {
        return refused(403, "address_not_allowed");
    }
    let issuer = peer["issuedBy"].as_str().unwrap_or("").to_owned();
    let db = state.require_db()?;
    let active_root = tokio::task::spawn_blocking(move || {
        xpanel_db::repos::principals::get_principal(&db, &issuer)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
    .is_some_and(|p| p.kind == xpanel_db::repos::principals::PrincipalKind::Root && !p.disabled);
    if !active_root {
        return refused(403, "token_issuer_inactive");
    }
    let name = peer["name"].clone();
    if op == "cluster-dns-hello" {
        return Ok(peer_answer(
            200,
            json!({ "protocol": xpanel_os::dns_cluster::PROTOCOL, "member": name }),
        ));
    }
    let zone = match path_param {
        Some(z) => match xpanel_core::validation::validate_domain_name(z) {
            Ok(z) => Value::String(z),
            Err(_) => return refused(422, "zone_invalid"),
        },
        None => Value::Null,
    };
    let mut forwarded = json!({ "peer": name, "zone": zone, "op": match op {
        "cluster-dns-zones" => "zones",
        "cluster-dns-commit" => "commit",
        "cluster-dns-zone-get" => "zone",
        "cluster-dns-zone-put" => "put",
        _ => "delete",
    } });
    if op == "cluster-dns-zone-put" {
        if body.len() > xpanel_os::dns_cluster::MAX_ZONE_BYTES + 4096 {
            return refused(413, "zone_too_large");
        }
        let parsed: Option<Value> = serde_json::from_slice(&body).ok();
        let Some(b) = parsed.filter(|b| {
            b.as_object().is_some_and(|o| o.len() == 3)
                && b["text"].is_string()
                && b["force"].is_boolean()
                && b["serial"].is_u64()
        }) else {
            return refused(422, "body_invalid");
        };
        for k in ["text", "serial", "force"] {
            forwarded[k] = b[k].clone();
        }
    }
    state
        .forward_agent_raw(
            None,
            Method::POST,
            "/host/dns-cluster/peer",
            Some(Bytes::from(forwarded.to_string())),
            Some("application/json"),
        )
        .await
}
