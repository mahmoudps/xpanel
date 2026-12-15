//! Public hook, ingress-gate, branding, handoff, auth, cluster-peer, and WebSocket routes.

use crate::AppState;
use crate::config::is_mailbox_principal_username;
use crate::routes::{
    ApiError, WsKind, ensure_allowed_single_query, ensure_no_query, forbid_mailbox_principal,
    json_response, parse_json_object, require_any_entry_point, require_entry_point,
};
use crate::ws::{EventResyncOptions, EventSubscriber};
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{delete, get, post};
use serde_json::json;
use xpanel_core::{EntryPoint, ErrorCode, Principal};

pub fn router() -> Router<AppState> {
    Router::new()
        // Health, NGINX auth_request ingress gate, and branding assets
        .route("/api/health", get(health))
        .route("/api/internal/ingress-gate", get(ingress_gate))
        .route("/branding/logo", get(branding_logo))
        .route("/branding/favicon", get(branding_favicon))
        // Public hooks and external machine-authenticated endpoints
        .route(
            "/mail/unsubscribe",
            get(mail_unsubscribe_get).post(mail_unsubscribe_post),
        )
        .route("/nic/update", get(nic_update_get).post(nic_update_post))
        .route("/hook/{id}", get(inbound_hook_get).post(inbound_hook_post))
        .route("/api/account/git/webhook/{webhook_id}", post(git_webhook))
        .route("/share/{*token}", get(share_download))
        .route("/api/dav/authorize", get(dav_authorize))
        .route("/api/integrations/whmcs", post(whmcs_provision))
        .route("/api/integrations/whmcs/provision", post(whmcs_provision))
        // DNS cluster peer endpoints (`xwhm` only, bearer token + IP allowlist)
        .route("/api/cluster/dns/hello", get(cluster_dns_hello))
        .route("/api/cluster/dns/zones", get(cluster_dns_zones_list))
        .route("/api/cluster/dns/commit", post(cluster_dns_commit))
        .route(
            "/api/cluster/dns/zones/{zone_name}",
            get(cluster_dns_zone_get)
                .put(cluster_dns_zone_put)
                .delete(cluster_dns_zone_delete),
        )
        // Cross-panel handoffs & temporary technician login
        .route("/api/handoff/xpanel", post(handoff_xpanel))
        .route("/api/handoff/xmail", post(handoff_xmail))
        .route("/login/handoff", post(login_handoff))
        .route(
            "/login/temporary/{token}",
            get(temporary_login_get).post(temporary_login_post),
        )
        // Shared authentication, 2FA, team password, security questions, OIDC & external identities
        .route("/api/auth/context", get(auth_context))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/team/password", post(auth_team_password))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/change-password", post(auth_change_password))
        .route("/api/auth/password", post(auth_change_password))
        .route("/api/auth/2fa/setup", post(auth_2fa_setup))
        .route("/api/auth/2fa/enable", post(auth_2fa_enable))
        .route("/api/auth/2fa/disable", post(auth_2fa_disable))
        .route("/api/auth/2fa/verify", post(auth_2fa_verify))
        .route("/api/auth/mfa/setup", post(auth_2fa_setup))
        .route("/api/auth/mfa/enable", post(auth_2fa_enable))
        .route("/api/auth/mfa/disable", post(auth_2fa_disable))
        .route("/api/auth/mfa/verify", post(auth_2fa_verify))
        .route("/api/auth/mfa/recovery", post(auth_mfa_recovery))
        .route(
            "/api/auth/security-questions",
            get(auth_security_questions_get).put(auth_security_questions_put),
        )
        .route(
            "/api/auth/security-questions/addresses",
            post(auth_security_questions_addresses),
        )
        .route(
            "/api/auth/oidc/start",
            get(auth_oidc_start_get).post(auth_oidc_start_post),
        )
        .route("/api/auth/oidc/callback", get(auth_oidc_callback))
        .route(
            "/api/auth/oidc/pending",
            get(auth_oidc_pending_get).post(auth_oidc_pending_post),
        )
        .route(
            "/api/auth/external-identities",
            get(auth_external_identities_list),
        )
        .route(
            "/api/auth/external-identities/start",
            post(auth_external_identities_start),
        )
        .route(
            "/api/auth/external-identities/{id}",
            delete(auth_external_identities_delete),
        )
        // Shared event stream, catalog & WebSocket endpoints
        .route("/api/events/recent", get(events_recent))
        .route("/api/catalog", get(catalog_get))
        .route("/api/ws", get(ws_events))
        .route("/api/terminal/ws", get(ws_terminal))
}

fn require_public_host_and_https(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if !state.is_verified_https(headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress and the configured host are required",
        ));
    }
    if let Some(origin) = state.public_origin() {
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let expected_host = url::Url::parse(origin)
            .ok()
            .and_then(|u| {
                u.host_str().map(|h| match u.port() {
                    Some(p) => format!("{h}:{p}"),
                    None => h.to_owned(),
                })
            })
            .unwrap_or_default();
        if expected_host.is_empty() || !host.eq_ignore_ascii_case(&expected_host) {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "verified HTTPS ingress and the configured host are required",
            ));
        }
    }
    Ok(())
}

async fn health() -> Response {
    json_response(json!({ "ok": true }))
}

async fn ingress_gate(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if !state.is_valid_ingress_secret(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "valid ingress authentication credential is required",
        ));
    }
    state
        .handle_hook_op(
            "ingress-gate",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            None,
        )
        .await
}

async fn branding_logo(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state
        .handle_hook_op("branding-logo", &headers, "", Bytes::new(), None)
        .await
}

async fn branding_favicon(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state
        .handle_hook_op("branding-favicon", &headers, "", Bytes::new(), None)
        .await
}

async fn mail_unsubscribe_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    state
        .handle_hook_op(
            "mail-unsubscribe-get",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            None,
        )
        .await
}

async fn mail_unsubscribe_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    state
        .handle_hook_op(
            "mail-unsubscribe-post",
            &headers,
            q.as_deref().unwrap_or(""),
            body,
            None,
        )
        .await
}

async fn nic_update_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    require_public_host_and_https(&state, &headers)?;
    state
        .handle_hook_op(
            "nic-update-get",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            None,
        )
        .await
}

async fn nic_update_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    require_public_host_and_https(&state, &headers)?;
    state
        .handle_hook_op(
            "nic-update-post",
            &headers,
            q.as_deref().unwrap_or(""),
            body,
            None,
        )
        .await
}

async fn inbound_hook_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    require_public_host_and_https(&state, &headers)?;
    state
        .handle_hook_op(
            "inbound-hook-get",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            Some(&id),
        )
        .await
}

async fn inbound_hook_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    require_public_host_and_https(&state, &headers)?;
    state
        .handle_hook_op(
            "inbound-hook-post",
            &headers,
            q.as_deref().unwrap_or(""),
            body,
            Some(&id),
        )
        .await
}

async fn git_webhook(
    State(state): State<AppState>,
    Path(webhook_id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    require_public_host_and_https(&state, &headers)?;
    if !(16..=64).contains(&webhook_id.len())
        || !webhook_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "git webhook not found",
        ));
    }
    state
        .handle_hook_op(
            "git-webhook",
            &headers,
            q.as_deref().unwrap_or(""),
            body,
            Some(&webhook_id),
        )
        .await
}

async fn share_download(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    state
        .handle_hook_op(
            "file-share-download",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            Some(&token),
        )
        .await
}

async fn dav_authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    state
        .handle_hook_op(
            "dav-authorize",
            &headers,
            q.as_deref().unwrap_or(""),
            Bytes::new(),
            None,
        )
        .await
}

async fn whmcs_provision(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    state
        .handle_hook_op(
            "whmcs-provision",
            &headers,
            q.as_deref().unwrap_or(""),
            body,
            None,
        )
        .await
}

async fn cluster_dns_hello(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op("cluster-dns-hello", &headers, "", Bytes::new(), None)
        .await
}

async fn cluster_dns_zones_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op("cluster-dns-zones", &headers, "", Bytes::new(), None)
        .await
}

async fn cluster_dns_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op("cluster-dns-commit", &headers, "", body, None)
        .await
}

async fn cluster_dns_zone_get(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op(
            "cluster-dns-zone-get",
            &headers,
            "",
            Bytes::new(),
            Some(&zone_name),
        )
        .await
}

async fn cluster_dns_zone_put(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op("cluster-dns-zone-put", &headers, "", body, Some(&zone_name))
        .await
}

async fn cluster_dns_zone_delete(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !state.is_verified_https(&headers) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "verified HTTPS ingress is required",
        ));
    }
    state
        .handle_hook_op(
            "cluster-dns-zone-delete",
            &headers,
            "",
            Bytes::new(),
            Some(&zone_name),
        )
        .await
}

async fn handoff_xpanel(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "handoff-xpanel",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn handoff_xmail(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "handoff-xmail",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn login_handoff(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xmail])?;
    state
        .handle_hook_op("login-handoff", &headers, "", body, None)
        .await
}

async fn temporary_login_get(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    state
        .handle_hook_op(
            "temporary-login-get",
            &headers,
            "",
            Bytes::new(),
            Some(&token),
        )
        .await
}

async fn temporary_login_post(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    state
        .handle_hook_op("temporary-login-post", &headers, "", body, Some(&token))
        .await
}

async fn auth_context(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    state
        .handle_auth_op("context", &headers, q.as_deref().unwrap_or(""), None)
        .await
}

async fn auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "login accepts no query parameters")?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "login",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_team_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "team-password",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.handle_auth_op("logout", &headers, "", None).await
}

async fn auth_me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    state.handle_auth_op("me", &headers, "", None).await
}

async fn auth_change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "change-password",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_2fa_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "2fa-setup",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_2fa_enable(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "2fa-enable",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_2fa_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "2fa-disable",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_2fa_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "2fa-verify",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_mfa_recovery(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "mfa-recovery",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_security_questions_get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op("security-questions-get", &headers, "", None)
        .await
}

async fn auth_security_questions_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "security-questions-put",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_security_questions_addresses(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "security-questions-addresses",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_oidc_start_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op("oidc-start-get", &headers, q.as_deref().unwrap_or(""), None)
        .await
}

async fn auth_oidc_start_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "oidc-start-post",
            &headers,
            q.as_deref().unwrap_or(""),
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op("oidc-callback", &headers, q.as_deref().unwrap_or(""), None)
        .await
}

async fn auth_oidc_pending_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op(
            "oidc-pending-get",
            &headers,
            q.as_deref().unwrap_or(""),
            None,
        )
        .await
}

async fn auth_oidc_pending_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "oidc-pending-post",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_external_identities_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op("external-identities-list", &headers, "", None)
        .await
}

async fn auth_external_identities_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let parsed = parse_json_object(&body)?;
    state
        .handle_auth_op(
            "external-identities-start",
            &headers,
            "",
            Some(serde_json::Value::Object(parsed)),
        )
        .await
}

async fn auth_external_identities_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_auth_op(
            "external-identities-delete",
            &headers,
            "",
            Some(json!({ "id": id })),
        )
        .await
}

async fn events_recent(
    State(state): State<AppState>,
    meta: Option<Extension<crate::session::RequestMeta>>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox principals cannot access panel events")?;
    if caller.kind_str() == "user" && is_mailbox_principal_username(caller.username()) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "mailbox principals cannot access panel events",
        ));
    }
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["limit", "afterSeq", "cursor", "afterId"],
        "events/recent accepts only limit, afterSeq, cursor, and afterId",
    )?;
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0 && n <= 500)
        .unwrap_or(100);
    let after_seq = query
        .get("afterSeq")
        .or_else(|| query.get("cursor"))
        .and_then(|s| s.parse::<u64>().ok());
    let after_id = query.get("afterId").cloned();
    let mut res = state
        .db_op(
            Some(&caller),
            "events.recent",
            json!({
                "limit": limit,
                "afterSeq": after_seq,
                "afterId": after_id,
            }),
        )
        .await?;
    let subscriber = match &caller.principal {
        Principal::Root { id, username } => EventSubscriber::Root {
            id: id.clone(),
            username: username.clone(),
        },
        Principal::Reseller { id, username } => {
            let owned = state
                .list_reseller_active_account_ids(id)
                .await
                .unwrap_or_default();
            EventSubscriber::Reseller {
                id: id.clone(),
                username: username.clone(),
                owned_account_ids: owned.into_iter().collect(),
            }
        }
        Principal::User {
            id,
            username,
            account_id,
        } => EventSubscriber::User {
            id: id.clone(),
            username: username.clone(),
            account_id: account_id.clone(),
            mailbox_login: None,
        },
    };
    let resync = state.hub.resync_for(
        &subscriber,
        &EventResyncOptions {
            limit: Some(limit),
            after_seq,
            after_id,
        },
    );
    if let Some(obj) = res.as_object_mut() {
        obj.insert(
            "events".to_owned(),
            serde_json::to_value(resync.events).unwrap_or_else(|_| json!([])),
        );
        obj.insert("cursor".to_owned(), json!(resync.cursor));
        obj.insert(
            "oldestRetainedSeq".to_owned(),
            json!(resync.oldest_retained_seq),
        );
        obj.insert("resyncRequired".to_owned(), json!(resync.resync_required));
    }
    Ok(json_response(res))
}

async fn catalog_get(
    State(state): State<AppState>,
    meta: Option<Extension<crate::session::RequestMeta>>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    ensure_no_query(q.as_deref(), "catalog accepts no query parameters")?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox principals cannot read panel catalog")?;
    let res = state
        .store_read("catalog.visible", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn ws_events(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    state
        .handle_ws_upgrade(WsKind::Events, ws, &headers, q.as_deref().unwrap_or(""))
        .await
}

async fn ws_terminal(
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    state
        .handle_ws_upgrade(WsKind::Terminal, ws, &headers, q.as_deref().unwrap_or(""))
        .await
}
