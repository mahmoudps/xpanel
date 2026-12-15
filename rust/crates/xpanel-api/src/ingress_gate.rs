//! NGINX `auth_request` pre-authentication gate (`/api/internal/ingress-gate`),
//! panel access/entrance/Basic-Auth gates, public `/branding/{logo,favicon}` serving,
//! and public/machine hook dispatching (`handle_hook_op`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use xpanel_core::{EntryPoint, ErrorCode};

use crate::auth::{verify_password_argon2id, verify_service_password};
use crate::csrf::{constant_time_eq, has_valid_ingress_secret};
use crate::handoff::{
    consume_panel_handoff_login, handle_temporary_login,
};
use crate::routes::{ApiError, json_response};
use crate::session::{parse_cookies, sha256_hex};
use crate::{AppState, IngressGateOutcome};

const GATE_COOKIE_TTL_SEC: i64 = 12 * 3600;
const BASIC_FAILURE_LIMIT: usize = 10;
const BASIC_FAILURE_WINDOW_MS: i64 = 15 * 60_000;
const BASIC_FAILURE_TRACKED: usize = 4096;

#[derive(Debug, Clone)]
struct BasicFailureEntry {
    count: usize,
    until_ms: i64,
}

#[derive(Debug, Default)]
pub struct GateRuntimeCache {
    basic_failures: RwLock<HashMap<String, BasicFailureEntry>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateEntrancePolicy {
    pub path: String,
    #[serde(default)]
    pub listeners: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateBasicAuthPolicy {
    pub username: String,
    pub password_hash: String,
    #[serde(default)]
    pub listeners: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateResponsePolicy {
    pub kind: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGatePolicy {
    #[serde(default)]
    pub stopped: Vec<String>,
    #[serde(default)]
    pub entrance: Option<GateEntrancePolicy>,
    #[serde(default)]
    pub basic_auth: Option<GateBasicAuthPolicy>,
    pub response: GateResponsePolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecPanelAccessPolicy {
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
    #[serde(default)]
    pub block_cidrs: Vec<String>,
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
    let mut chars: Vec<char> = flags
        .chars()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    chars.sort_unstable();
    let sorted_flags: String = chars.into_iter().collect();
    let sig = sign_gate_cookie(secret, listener, policy, expires, &sorted_flags);
    let name = gate_cookie_name(listener, secure);
    if secure {
        format!("{name}={expires}.{sorted_flags}.{sig}; HttpOnly; SameSite=Lax; Path=/; Max-Age={GATE_COOKIE_TTL_SEC}; Secure")
    } else {
        format!("{name}={expires}.{sorted_flags}.{sig}; HttpOnly; SameSite=Lax; Path=/; Max-Age={GATE_COOKIE_TTL_SEC}")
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

fn has_own_credential(pathname: &str) -> bool {
    if matches!(
        pathname,
        "/api/health"
            | "/api/dav/authorize"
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
    let raw = state.read_state_json("extended/server/sec-panel-gate.json").await?;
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
    let Ok(Some(val)) = state
        .read_state_json("extended/server/sec-panel-access.json")
        .await
    else {
        return true;
    };
    let inner = val.get("policy").cloned().unwrap_or(val);
    let Ok(policy) = serde_json::from_value::<SecPanelAccessPolicy>(inner) else {
        return false;
    };
    if policy.block_cidrs.is_empty() && policy.allow_cidrs.is_empty() {
        return true;
    }
    let Some(ip_str) = client_ip else {
        return false;
    };
    let Ok(ip) = ip_str.parse::<std::net::IpAddr>() else {
        return false;
    };
    if policy
        .block_cidrs
        .iter()
        .any(|c| crate::session::cidr_contains(c, ip))
    {
        return false;
    }
    if !policy.allow_cidrs.is_empty() {
        return policy
            .allow_cidrs
            .iter()
            .any(|c| crate::session::cidr_contains(c, ip));
    }
    true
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
    policy: &GateBasicAuthPolicy,
    client: &str,
) -> bool {
    let Some(raw) = auth_header else {
        return false;
    };
    let Some(b64_part) = raw.strip_prefix("Basic ").or_else(|| raw.strip_prefix("basic ")) else {
        return false;
    };
    let trimmed = b64_part.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    let now = crate::session::now_ms();
    {
        let map = state.gate_cache.basic_failures.read().await;
        if let Some(seen) = map.get(client) {
            if seen.until_ms > now && seen.count >= BASIC_FAILURE_LIMIT {
                return false;
            }
        }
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
    let pw_ok = verify_password_argon2id(pass, &policy.password_hash)
        .await
        .unwrap_or(false);
    if name_matches && pw_ok {
        state.gate_cache.basic_failures.write().await.remove(client);
        return true;
    }
    let mut map = state.gate_cache.basic_failures.write().await;
    if map.len() >= BASIC_FAILURE_TRACKED {
        map.clear();
    }
    let prev = map.get(client).cloned();
    let count = match prev {
        Some(ref p) if p.until_ms > now => p.count + 1,
        _ => 1,
    };
    let until_ms = match prev {
        Some(p) if p.until_ms > now => p.until_ms,
        _ => now + BASIC_FAILURE_WINDOW_MS,
    };
    map.insert(client.to_owned(), BasicFailureEntry { count, until_ms });
    false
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
    if has_own_credential(pathname) {
        return Ok((IngressGateOutcome::Allow, None));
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

    let listener = gate_listener_name(state.entry_point().unwrap_or(EntryPoint::Xpanel));
    if policy.stopped.iter().any(|l| l == listener) {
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
        .filter(|e| e.listeners.iter().any(|l| l == listener));
    let basic = policy
        .basic_auth
        .as_ref()
        .filter(|b| b.listeners.iter().any(|l| l == listener));
    if entrance.is_none() && basic.is_none() {
        return Ok((IngressGateOutcome::Allow, None));
    }

    let secure = state.use_secure_cookies(headers, false, false);
    let cookie_hdr = headers.get("cookie").and_then(|v| v.to_str().ok());
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let now_sec = crate::session::now_ms() / 1000;
    let held = held_gate_flags(
        cookie_hdr,
        state.server_secret(),
        listener,
        &policy,
        secure,
        now_sec,
    );

    let has_valid_session = || async {
        let mut fake = HeaderMap::new();
        for name in [
            "cookie",
            "authorization",
            "x-xpanel-ingress-secret",
            "x-forwarded-proto",
            "x-forwarded-for",
            "x-real-ip",
            "host",
        ] {
            if let Some(val) = headers.get(name) {
                if let Ok(hn) = axum::http::HeaderName::from_bytes(name.as_bytes()) {
                    fake.insert(hn, val.clone());
                }
            }
        }
        state
            .authenticate_allow_unverified(&fake, &Method::GET, pathname)
            .await
            .is_ok()
    };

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
        if !held.contains('e') && !has_valid_session().await {
            return Ok((
                IngressGateOutcome::ProxyToBackend,
                Some(plain_status(
                    StatusCode::FORBIDDEN,
                    &[("x-xpanel-gate-action", "proxy")],
                )),
            ));
        }
    }

    if let Some(basic_pol) = basic {
        if !held.contains('b') {
            let bearer = auth_hdr
                .map(|a| a.to_ascii_lowercase().starts_with("bearer "))
                .unwrap_or(false);
            if bearer && has_valid_session().await {
                return Ok((IngressGateOutcome::Allow, None));
            }
            let client_key = client_ip.unwrap_or_else(|| "127.0.0.1".to_owned());
            if !basic_auth_accepted(state, auth_hdr, basic_pol, &client_key).await {
                return Ok((
                    IngressGateOutcome::BasicAuthChallenge,
                    Some(plain_status(
                        StatusCode::UNAUTHORIZED,
                        &[("www-authenticate", "Basic realm=\"Restricted\", charset=\"UTF-8\"")],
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
    }

    Ok((IngressGateOutcome::Allow, None))
}

async fn handle_ingress_gate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    if state.require_ingress_secret()
        && !has_valid_ingress_secret(headers, state.ingress_secret())
    {
        return Ok(plain_status(StatusCode::FORBIDDEN, &[]));
    }
    if state.entry_point.is_some()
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

async fn handle_branding_asset(
    state: &AppState,
    kind: &str,
) -> Result<Response, ApiError> {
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
    let Ok(Some(branding)) = state.read_state_json("extended/panel/branding.json").await else {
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
        .join("extended")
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
        HeaderValue::from_static("default-src 'none'"),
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
        "panel-branding-upload" => {
            let kind_str = path_param.unwrap_or("logo");
            let kind = match kind_str {
                "logo" => xpanel_state::BrandingAssetKind::Logo,
                "favicon" => xpanel_state::BrandingAssetKind::Favicon,
                _ => return Err(ApiError::unchanged(ErrorCode::Validation, "invalid branding asset kind")),
            };
            let declared_ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let ext = match (kind_str, declared_ct.as_str()) {
                ("logo", "image/png") | ("favicon", "image/png") => "png",
                ("logo", "image/jpeg") => "jpg",
                ("favicon", "image/x-icon") | ("favicon", "image/vnd.microsoft.icon") => "ico",
                _ => {
                    return Err(ApiError::unchanged(
                        ErrorCode::Validation,
                        "unsupported branding image content type",
                    ));
                }
            };
            let store = state.store.clone();
            let bytes_vec = body.to_vec();
            let byte_len = bytes_vec.len();
            let (sha, _path) = tokio::task::spawn_blocking(move || {
                store.save_branding_asset(kind, ext, &bytes_vec)
            })
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "branding save failed"))?
            .map_err(ApiError::from_xpanel)?;
            Ok(json_response(json!({
                "ok": true,
                "kind": kind_str,
                "sha256": sha,
                "bytes": byte_len,
                "contentType": declared_ct,
            })))
        }
        "panel-language-catalog-put" => {
            let tag = path_param.unwrap_or("").trim();
            if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(ApiError::unchanged(ErrorCode::Validation, "invalid language tag"));
            }
            let payload: Value = serde_json::from_slice(&body).map_err(|_| {
                ApiError::unchanged(ErrorCode::Validation, "language catalog must be valid JSON")
            })?;
            let rel = format!("extended/panel/languages/{tag}.json");
            state.write_state_json(&rel, &payload).await?;
            Ok(json_response(json!({ "ok": true, "tag": tag })))
        }
        "panel-whmcs-module" => {
            state
                .forward_agent_raw(None, Method::GET, "/integrations/whmcs/module", None, None)
                .await
        }
        "server-plugin-package" => {
            let name = path_param.unwrap_or("");
            state
                .forward_agent_raw(
                    None,
                    Method::GET,
                    &format!("/server/plugins/{name}/package"),
                    None,
                    None,
                )
                .await
        }
        "server-theme-package" => {
            let id = path_param.unwrap_or("");
            state
                .forward_agent_raw(
                    None,
                    Method::GET,
                    &format!("/server/themes/{id}/package"),
                    None,
                    None,
                )
                .await
        }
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
            let path = if query.is_empty() {
                "/mail/unsubscribe".to_owned()
            } else {
                format!("/mail/unsubscribe?{query}")
            };
            let method = if op.ends_with("post") {
                Method::POST
            } else {
                Method::GET
            };
            state
                .forward_agent_raw(None, method, &path, Some(body), None)
                .await
        }
        "nic-update-get" | "nic-update-post" => {
            let path = if query.is_empty() {
                "/nic/update".to_owned()
            } else {
                format!("/nic/update?{query}")
            };
            let method = if op.ends_with("post") {
                Method::POST
            } else {
                Method::GET
            };
            state
                .forward_agent_raw(None, method, &path, Some(body), None)
                .await
        }
        "inbound-hook-get" | "inbound-hook-post" => {
            let id = path_param.ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "hook id is required")
            })?;
            let path = if query.is_empty() {
                format!("/hook/{id}")
            } else {
                format!("/hook/{id}?{query}")
            };
            let method = if op.ends_with("post") {
                Method::POST
            } else {
                Method::GET
            };
            state
                .forward_agent_raw(None, method, &path, Some(body), None)
                .await
        }
        "git-webhook" => {
            let wid = path_param.ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "webhook id is required")
            })?;
            let sig = headers
                .get("x-hub-signature-256")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let agent_path = format!("/git/webhook/{wid}");
            let val = state
                .forward_agent_json(
                    None,
                    Method::POST,
                    &agent_path,
                    Some(json!({
                        "signature": sig,
                        "payload": String::from_utf8_lossy(&body),
                    })),
                )
                .await?;
            Ok(json_response(val))
        }
        "file-share-download" => {
            let tok = path_param.ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "share token is required")
            })?;
            let agent_path = if query.is_empty() {
                format!("/files/share/{tok}")
            } else {
                format!("/files/share/{tok}?{query}")
            };
            state
                .forward_agent_raw(None, Method::GET, &agent_path, None, None)
                .await
        }
        "dav-authorize" => {
            let auth_hdr = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let Some(b64) = auth_hdr
                .strip_prefix("Basic ")
                .or_else(|| auth_hdr.strip_prefix("basic "))
            else {
                return Ok(plain_status(
                    StatusCode::UNAUTHORIZED,
                    &[("www-authenticate", "Basic realm=\"xPanel DAV\", charset=\"UTF-8\"")],
                ));
            };
            let Ok(bytes) = B64.decode(b64.trim().as_bytes()) else {
                return Ok(plain_status(StatusCode::UNAUTHORIZED, &[]));
            };
            let Ok(cred) = String::from_utf8(bytes) else {
                return Ok(plain_status(StatusCode::UNAUTHORIZED, &[]));
            };
            let Some((login, pass)) = cred.split_once(':') else {
                return Ok(plain_status(StatusCode::UNAUTHORIZED, &[]));
            };
            let mailbox = login.trim().to_ascii_lowercase();
            let Some(su) = state.find_service_user_by_login(&mailbox).await? else {
                return Ok(plain_status(StatusCode::UNAUTHORIZED, &[]));
            };
            if !su.services.email || !verify_service_password(pass, &su.password_hash).await? {
                return Ok(plain_status(StatusCode::UNAUTHORIZED, &[]));
            }
            let Some(acct) = state.read_account_by_id(&su.account_id).await? else {
                return Ok(plain_status(StatusCode::FORBIDDEN, &[]));
            };
            if acct.status != xpanel_core::AccountStatus::Active {
                return Ok(plain_status(StatusCode::FORBIDDEN, &[]));
            }
            Ok(plain_status(
                StatusCode::OK,
                &[
                    ("x-xpanel-dav-user", &su.login),
                    ("x-xpanel-dav-account", &acct.username),
                ],
            ))
        }
        "whmcs-provision" => {
            let tok = headers
                .get("x-xpanel-whmcs-token")
                .or_else(|| headers.get("authorization"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .trim();
            let tok_clean = tok
                .strip_prefix("Bearer ")
                .or_else(|| tok.strip_prefix("bearer "))
                .unwrap_or(tok);
            let stored = state.read_state_json("extended/panel/whmcs.json").await?;
            let expected_hash = stored
                .as_ref()
                .and_then(|v| v.get("tokenHash"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if expected_hash.is_empty()
                || tok_clean.is_empty()
                || !constant_time_eq(sha256_hex(tok_clean).as_bytes(), expected_hash.as_bytes())
            {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "invalid WHMCS integration token",
                ));
            }
            let payload: Value = serde_json::from_slice(&body).map_err(|_| {
                ApiError::unchanged(ErrorCode::Validation, "WHMCS payload must be valid JSON")
            })?;
            let res = state
                .forward_agent_json(None, Method::POST, "/integrations/whmcs/provision", Some(payload))
                .await?;
            Ok(json_response(res))
        }
        "cluster-dns-hello"
        | "cluster-dns-zones"
        | "cluster-dns-commit"
        | "cluster-dns-zone-get"
        | "cluster-dns-zone-put"
        | "cluster-dns-zone-delete" => {
            verify_cluster_dns_peer_token(state, headers).await?;
            let (method, agent_path, payload) = match op {
                "cluster-dns-hello" => (Method::GET, "/cluster/dns/hello".to_owned(), None),
                "cluster-dns-zones" => (Method::GET, "/cluster/dns/zones".to_owned(), None),
                "cluster-dns-commit" => (
                    Method::POST,
                    "/cluster/dns/commit".to_owned(),
                    serde_json::from_slice::<Value>(&body).ok(),
                ),
                "cluster-dns-zone-get" => (
                    Method::GET,
                    format!("/cluster/dns/zones/{}", path_param.unwrap_or("")),
                    None,
                ),
                "cluster-dns-zone-put" => (
                    Method::PUT,
                    format!("/cluster/dns/zones/{}", path_param.unwrap_or("")),
                    serde_json::from_slice::<Value>(&body).ok(),
                ),
                _ => (
                    Method::DELETE,
                    format!("/cluster/dns/zones/{}", path_param.unwrap_or("")),
                    None,
                ),
            };
            let res = state
                .forward_agent_json(None, method, &agent_path, payload)
                .await?;
            Ok(json_response(res))
        }
        other => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("unsupported hook operation: {other}"),
        )),
    }
}

async fn verify_cluster_dns_peer_token(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let raw_tok = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Unauthenticated, "cluster peer token required")
        })?;
    let tok_hash = sha256_hex(raw_tok);
    let cfg = state
        .read_state_json("extended/dns/sec-cluster.json")
        .await?
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "DNS cluster is not configured")
        })?;
    let peers = cfg
        .get("policy")
        .unwrap_or(&cfg)
        .get("peers")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "no DNS cluster peers"))?;
    let matched = peers.iter().any(|p| {
        p.get("enabled").and_then(Value::as_bool) != Some(false)
            && p.get("tokenHash")
                .and_then(Value::as_str)
                .map(|h| constant_time_eq(h.as_bytes(), tok_hash.as_bytes()))
                .unwrap_or(false)
    });
    if !matched {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid cluster peer token",
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn _unused_status_check(s: StatusCode) -> u16 {
    s.as_u16()
}
