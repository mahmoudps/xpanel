//! The public API platform: `GET /api/access` (who the caller is and how far its credential
//! reaches) and `POST /api/mcp`, the Model Context Protocol endpoint over streamable HTTP.
//!
//! The MCP endpoint takes only an API token. Each tool call is sent through the router as an
//! ordinary request carrying the caller's own headers and request metadata, so the bearer gate,
//! route policy, scopes, account limit, handler checks and audit decide it exactly as they decide
//! a direct call.

use axum::Extension;
use axum::body::{Bytes, to_bytes};
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use xpanel_contract::{AccessView, Surface};
use xpanel_core::{EntryPoint, ErrorCode, Principal};
use xpanel_mcp::{Dispatch, Reply, Server, ToolMode};

use crate::AppState;
use crate::routes::{ApiError, CallerContext, json_response, json_status};
use crate::session::RequestMeta;

/// The largest API reply a tool call reads back.
const MAX_TOOL_REPLY_BYTES: usize = 4 * 1024 * 1024;

pub(crate) async fn access_view(
    state: &AppState,
    caller: &CallerContext,
) -> Result<AccessView, ApiError> {
    let role = caller.token_role();
    let surface = match state.entry_point() {
        Some(EntryPoint::Xpanel) => Surface::Account,
        Some(EntryPoint::Xwhm) => Surface::Server,
        Some(EntryPoint::Xmail) => Surface::Mailbox,
        None => Surface::for_role(role),
    };
    let reseller_acl = match &caller.principal {
        Principal::Reseller { id, .. } => {
            let store = state.store.clone();
            let id = id.clone();
            let reseller = tokio::task::spawn_blocking(move || store.get_reseller(&id))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "reseller lookup failed")
                })?
                .map_err(ApiError::from_xpanel)?;
            Some(
                reseller
                    .map(|r| r.acl.iter().map(|a| a.as_str().to_owned()).collect())
                    .unwrap_or_default(),
            )
        }
        _ => None,
    };
    let via = if caller.api_token_id.is_some() {
        "token"
    } else if caller.cli_peer {
        "shell"
    } else {
        "session"
    };
    Ok(AccessView {
        role,
        username: caller.token_username().to_owned(),
        surface,
        via: via.to_owned(),
        token_id: caller.api_token_id.clone(),
        scopes: caller.scopes.clone(),
        accounts: caller.token_accounts.clone(),
        domains: caller.token_domains.clone(),
        team_roles: caller.token_team_roles().to_vec(),
        reseller_acl,
    })
}

pub(crate) async fn access_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let view = access_view(&state, &caller).await?;
    Ok(json_response(
        serde_json::to_value(view).unwrap_or_default(),
    ))
}

/// Sends a tool call through the router as the MCP request's own caller.
pub(crate) struct RouterDispatch<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) headers: &'a HeaderMap,
    pub(crate) meta: Option<&'a RequestMeta>,
}

impl Dispatch for RouterDispatch<'_> {
    async fn call(&self, method: &str, path: &str, body: Option<Map<String, Value>>) -> Reply {
        let failed = |message: &str| Reply {
            status: 503,
            body: json!({ "code": "SERVICE_UNAVAILABLE", "detail": message, "unknownOutcome": method != "GET" }),
        };
        let Ok(method) = Method::from_bytes(method.as_bytes()) else {
            return failed("unsupported method");
        };
        let response = match crate::api_shell::send(
            self.state,
            &method,
            path,
            self.headers,
            self.meta,
            body.as_ref(),
        )
        .await
        {
            Ok(r) => r,
            Err(err) => err.into_response(),
        };
        let status = response.status().as_u16();
        match to_bytes(response.into_body(), MAX_TOOL_REPLY_BYTES).await {
            Ok(bytes) if bytes.is_empty() => Reply {
                status,
                body: Value::Null,
            },
            Ok(bytes) => Reply {
                status,
                body: serde_json::from_slice(&bytes).unwrap_or_else(
                    |_| json!({ "text": String::from_utf8_lossy(&bytes).into_owned() }),
                ),
            },
            Err(_) => failed("the reply is larger than 4 MiB; call the API directly"),
        }
    }
}

fn rpc_status(answer: &Value) -> StatusCode {
    match answer.pointer("/error/code").and_then(Value::as_i64) {
        Some(xpanel_mcp::UNSUPPORTED_VERSION | xpanel_mcp::PARSE_ERROR) => StatusCode::BAD_REQUEST,
        Some(xpanel_mcp::INVALID_REQUEST) => StatusCode::BAD_REQUEST,
        _ => StatusCode::OK,
    }
}

fn rpc_reply(answer: Value) -> Response {
    let status = rpc_status(&answer);
    json_status(answer, status)
}

/// `POST /api/mcp[?tools=catalog|operations]`: one JSON-RPC message per request, answered as
/// `application/json`; a notification gets `202 Accepted`.
pub(crate) async fn mcp_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(query): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    // A web page may not drive the endpoint: any Origin it sends must be this panel's own.
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if let Some(origin) = origins.next()
        && (origins.next().is_some()
            || !state
                .allowed_origins_slice()
                .iter()
                .any(|o| o.as_bytes() == origin.as_bytes()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "request origin is not permitted",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.api_token_id.is_none() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "the MCP endpoint takes an API token",
        ));
    }
    let mode = match query.as_deref().unwrap_or_default() {
        "" | "tools=catalog" => ToolMode::Catalog,
        "tools=operations" => ToolMode::Operations,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "the only query is tools=catalog or tools=operations",
            ));
        }
    };
    let access = access_view(&state, &caller).await?;
    let message: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return Ok(rpc_reply(xpanel_mcp::error(
                Value::Null,
                xpanel_mcp::PARSE_ERROR,
                "Parse error",
                None,
            )));
        }
    };
    // The 2026-07-28 transport mirrors the method in a header; a mismatch is refused.
    if let (Some(said), Some(sent)) = (
        headers.get("mcp-method").and_then(|v| v.to_str().ok()),
        message.get("method").and_then(Value::as_str),
    ) && said != sent
    {
        return Ok(json_status(
            xpanel_mcp::error(
                message.get("id").cloned().unwrap_or(Value::Null),
                -32020,
                "Mcp-Method does not match the request body",
                None,
            ),
            StatusCode::BAD_REQUEST,
        ));
    }
    let dispatch = RouterDispatch {
        state: &state,
        headers: &headers,
        meta: meta.as_deref(),
    };
    let server = Server {
        access: &access,
        mode,
        dispatch: &dispatch,
    };
    Ok(match server.handle(&message).await {
        Some(answer) => rpc_reply(answer),
        None => StatusCode::ACCEPTED.into_response(),
    })
}

/// The endpoint keeps no session and opens no stream: GET and DELETE are not offered.
pub(crate) async fn mcp_other() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}
