//! API shell (`/api/server/panel/developer/call`, `/api/account/developer/call`): one function of
//! the `xwhmapi` or `xuapi` catalog sent through the normal router with the caller's own session,
//! headers and request metadata, so authentication, CSRF, RBAC, feature gates and validation
//! decide it exactly as they decide a direct call. Only the signed-in interactive session may use
//! it, and root's Tweak Settings switch `security.apiShell` turns it off.
//!
//! The developer diagnostics (`POST /api/account/developer`, `POST /api/server/panel/developer`)
//! run one fixed read the same way and return only an explicit projection of its reply.

use std::sync::OnceLock;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, header};
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use xpanel_cli::functions::{CliApiCommand, CliApiFunction, functions_for};
use xpanel_core::ErrorCode;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};
use crate::session::RequestMeta;

const MAX_PARAMS: usize = 64;
const MAX_PARAM_BYTES: usize = 4096;
const MAX_REPLY_BYTES: usize = 256 * 1024;
const REPLY_HEADERS: [&str; 4] = ["content-type", "cache-control", "allow", "retry-after"];
const TWEAKS_FILE: &str = "tweak-settings.json";

static ROUTES: OnceLock<Router<AppState>> = OnceLock::new();

fn refused(code: ErrorCode, message: &str) -> ApiError {
    ApiError::unchanged(code, message)
}

/// Shell calls come from a live session; these move that session or re-enter the shell itself.
fn hidden(f: &CliApiFunction) -> bool {
    (f.path.starts_with("/api/auth/") && f.fn_name != "me") || f.path.contains("/developer")
}

fn path_params(path: &str) -> Vec<&str> {
    path.split('{')
        .skip(1)
        .filter_map(|p| p.split_once('}').map(|(name, _)| name))
        .map(|name| name.strip_prefix('*').unwrap_or(name))
        .collect()
}

/// The functions a surface lists: `{ module, fn, method, path, params }`.
pub(crate) fn functions(command: CliApiCommand) -> Vec<Value> {
    functions_for(command)
        .iter()
        .filter(|f| !hidden(f))
        .map(|f| {
            json!({
                "module": f.module, "fn": f.fn_name, "method": f.method.as_str(),
                "path": f.path, "params": path_params(f.path),
            })
        })
        .collect()
}

/// `encodeURIComponent`: a path parameter cannot leave its segment.
fn encode_segment(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The method, path, query and JSON body of one call.
type Call = (Method, String, String, Option<Map<String, Value>>);

/// One call from text parameters.
fn build_call(f: &CliApiFunction, params: &Map<String, Value>) -> Result<Call, ApiError> {
    let mut rest = params.clone();
    let mut path = String::new();
    let mut tail = f.path;
    while let Some((before, after)) = tail.split_once('{') {
        let (name, next) = after
            .split_once('}')
            .ok_or_else(|| refused(ErrorCode::Validation, "the function path is invalid"))?;
        // `{*name}` takes the rest of the path, its slashes included.
        let (segments, name) = match name.strip_prefix('*') {
            Some(name) => (usize::MAX, name),
            None => (1, name),
        };
        let value = rest
            .remove(name)
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(|| {
                refused(
                    ErrorCode::Validation,
                    &format!("parameter {name} is required"),
                )
            })?;
        let parts: Vec<&str> = value.splitn(segments, '/').collect();
        if parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
            return Err(refused(
                ErrorCode::Validation,
                &format!("parameter {name} is invalid"),
            ));
        }
        path.push_str(before);
        let encoded: Vec<String> = parts.into_iter().map(encode_segment).collect();
        path.push_str(&encoded.join("/"));
        tail = next;
    }
    path.push_str(tail);
    let method = Method::from_bytes(f.method.as_str().as_bytes())
        .map_err(|_| refused(ErrorCode::Validation, "the function method is invalid"))?;
    if method == Method::GET || method == Method::DELETE {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                rest.iter()
                    .map(|(k, v)| (k, v.as_str().unwrap_or_default())),
            )
            .finish();
        Ok((method, path, query, None))
    } else {
        Ok((
            method,
            path,
            String::new(),
            (!rest.is_empty()).then_some(rest),
        ))
    }
}

fn shell_enabled(state: &AppState) -> bool {
    state
        .store
        .server_settings()
        .read_value_if_exists(TWEAKS_FILE)
        .ok()
        .flatten()
        .and_then(|t| t.get("security.apiShell").cloned())
        != Some(Value::Bool(false))
}

/// Only the signed-in interactive session may use the shell, and only while root allows it.
fn assert_shell_session(state: &AppState, caller: &CallerContext) -> Result<(), ApiError> {
    if caller.session_id.is_none() || caller.api_token_id.is_some() || caller.cli_peer {
        return Err(refused(
            ErrorCode::Forbidden,
            "the API shell requires the signed-in interactive session",
        ));
    }
    if !shell_enabled(state) {
        let mut err = refused(
            ErrorCode::Forbidden,
            "the API shell is turned off on this server",
        );
        err.detail
            .insert("reason".to_owned(), json!("api_shell_disabled"));
        return Err(err);
    }
    Ok(())
}

/// Sends one request through the normal router with the caller's own headers and metadata.
pub(crate) async fn send(
    state: &AppState,
    method: &Method,
    uri: &str,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    body: Option<&Map<String, Value>>,
) -> Result<axum::response::Response, ApiError> {
    let mut req = Request::builder().method(method.clone()).uri(uri);
    for (name, value) in headers {
        // The session-bound POST carries its CSRF proof; the selected verb keeps it.
        if name != header::CONTENT_LENGTH && name != header::CONTENT_TYPE {
            req = req.header(name, value);
        }
    }
    let req_body = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(Value::Object(b.clone()).to_string())
        }
        None => Body::empty(),
    };
    let mut inner = req
        .body(req_body)
        .map_err(|_| refused(ErrorCode::Validation, "the call could not be built"))?;
    if let Some(m) = meta {
        let mut m = m.clone();
        m.method = Some(method.to_string());
        m.path = Some(uri.split('?').next().unwrap_or(uri).to_owned());
        inner.extensions_mut().insert(m);
    }
    let router = ROUTES
        .get_or_init(crate::routes::router)
        .clone()
        .with_state(state.clone());
    router.oneshot(inner).await.map_err(|_| {
        let mut err = refused(
            ErrorCode::ServiceUnavailable,
            "the selected call did not complete",
        );
        err.detail
            .insert("stateChanged".to_owned(), json!(method != Method::GET));
        err
    })
}

/// Runs one listed function as the caller and returns the reply: its status, the allowed
/// headers, the JSON (or text) body, and whether the body was cut at 256 KiB.
pub(crate) async fn call(
    state: &AppState,
    caller: &CallerContext,
    command: CliApiCommand,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    assert_shell_session(state, caller)?;
    let (module, fn_name) = match (body.get("module"), body.get("fn")) {
        (Some(Value::String(m)), Some(Value::String(f))) => (m.as_str(), f.as_str()),
        _ => {
            return Err(refused(
                ErrorCode::Validation,
                "a function and text parameters are required",
            ));
        }
    };
    let empty = Map::new();
    let params = match body.get("params") {
        None => &empty,
        Some(Value::Object(p))
            if p.len() <= MAX_PARAMS
                && p.values()
                    .all(|v| v.as_str().is_some_and(|s| s.len() <= MAX_PARAM_BYTES)) =>
        {
            p
        }
        Some(_) => {
            return Err(refused(
                ErrorCode::Validation,
                "params must be at most 64 text values",
            ));
        }
    };
    let selected = functions_for(command)
        .iter()
        .find(|f| f.module == module && f.fn_name == fn_name && !hidden(f))
        .ok_or_else(|| {
            refused(
                ErrorCode::NotFound,
                "this function is not listed on this surface",
            )
        })?;
    let shape = parse_shape(body.get("shape"))?;
    let (method, path, query, call_body) = build_call(selected, params)?;
    let uri = if query.is_empty() {
        path.clone()
    } else {
        format!("{path}?{query}")
    };
    let reply = send(state, &method, &uri, headers, meta, call_body.as_ref()).await?;
    let status = reply.status().as_u16();
    let reply_headers: Vec<Value> = reply
        .headers()
        .iter()
        .filter(|(n, _)| REPLY_HEADERS.contains(&n.as_str()))
        .filter_map(|(n, v)| v.to_str().ok().map(|v| json!([n.as_str(), v])))
        .collect();
    let is_json = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("json"));
    let (bytes, truncated) = match to_bytes(reply.into_body(), MAX_REPLY_BYTES).await {
        Ok(b) => (b, false),
        Err(_) => (Default::default(), true),
    };
    let (parsed, pagination) = match (is_json && !truncated)
        .then(|| serde_json::from_slice::<Value>(&bytes).ok())
        .flatten()
    {
        Some(v) => {
            let (v, p) = shape_records(v, &shape);
            (Some(v), p)
        }
        None => (None, Value::Null),
    };
    let raw = match &parsed {
        Some(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "developer.shell.call".to_owned(),
                target: format!("{} {}", method, selected.path),
                detail: [
                    ("function".to_owned(), json!(format!("{module}.{fn_name}"))),
                    ("status".to_owned(), json!(status)),
                    ("parameters".to_owned(), json!(params.len())),
                ]
                .into(),
                outcome: if (200..300).contains(&status) {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Denied
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    Ok(json!({
        "request": { "method": method.as_str(), "path": path, "query": query, "body": call_body },
        "status": status,
        "truncated": truncated,
        "pagination": pagination,
        "headers": reply_headers,
        "json": parsed,
        "raw": raw,
    }))
}

const MAX_RULES: usize = 8;

/// How a call's record list is cut: start, limit (0 for all), filters, sorts and columns.
#[derive(Debug, Default)]
struct Shape {
    start: usize,
    limit: usize,
    filters: Vec<(String, String, String)>,
    sorts: Vec<(String, String, bool)>,
    columns: Vec<String>,
}

fn is_column(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    })
}

fn parse_shape(value: Option<&Value>) -> Result<Shape, ApiError> {
    let Some(value) = value else {
        return Ok(Shape::default());
    };
    let invalid = |m: &str| refused(ErrorCode::Validation, m);
    let obj = value
        .as_object()
        .ok_or_else(|| invalid("shape must be an object"))?;
    let count = |key: &str| match obj.get(key) {
        None => Some(0),
        Some(v) => v.as_u64().filter(|n| *n <= 9_007_199_254_740_991),
    };
    let list = |key: &str, max: usize| match obj.get(key) {
        None => Some(Vec::new()),
        Some(Value::Array(a)) if a.len() <= max => Some(a.clone()),
        _ => None,
    };
    let (Some(start), Some(limit), Some(filters), Some(sorts), Some(columns)) = (
        count("start"),
        count("limit"),
        list("filters", MAX_RULES),
        list("sorts", MAX_RULES),
        list("columns", 64),
    ) else {
        return Err(invalid("the result shape is invalid"));
    };
    if !columns.iter().all(is_column) {
        return Err(invalid("the result shape is invalid"));
    }
    let mut shape = Shape {
        start: start as usize,
        limit: limit as usize,
        columns: columns
            .iter()
            .filter_map(|c| c.as_str().map(str::to_owned))
            .collect(),
        ..Shape::default()
    };
    for rule in &filters {
        let kind = rule["type"].as_str().unwrap_or_default();
        let text = rule["value"].as_str().filter(|v| v.chars().count() <= 256);
        match text {
            Some(text)
                if is_column(&rule["column"])
                    && ["contains", "begins", "equals", "gt", "lt"].contains(&kind) =>
            {
                shape.filters.push((
                    rule["column"].as_str().unwrap_or_default().to_owned(),
                    kind.to_owned(),
                    text.to_owned(),
                ));
            }
            _ => return Err(invalid("a filter is invalid")),
        }
    }
    for rule in &sorts {
        let method = rule["method"].as_str().unwrap_or_default();
        match rule["reverse"].as_bool() {
            Some(reverse)
                if is_column(&rule["column"])
                    && ["text", "numeric", "numeric_zero_max", "ipv4"].contains(&method) =>
            {
                shape.sorts.push((
                    rule["column"].as_str().unwrap_or_default().to_owned(),
                    method.to_owned(),
                    reverse,
                ));
            }
            _ => return Err(invalid("a sort is invalid")),
        }
    }
    Ok(shape)
}

fn cell_text(row: &Value, column: &str) -> String {
    match &row[column] {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn number(text: &str) -> f64 {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

fn sort_key(row: &Value, column: &str, method: &str) -> f64 {
    let text = cell_text(row, column);
    match method {
        "ipv4" => text
            .split('.')
            .fold(0.0, |sum, part| sum * 256.0 + number(part)),
        "numeric_zero_max" if number(&text) == 0.0 => f64::INFINITY,
        _ => number(&text),
    }
}

/// The first array in the reply is the record list; pagination counts what the filters kept.
fn shape_records(body: Value, shape: &Shape) -> (Value, Value) {
    let key = match &body {
        Value::Array(_) => None,
        Value::Object(o) => match o.iter().find(|(_, v)| v.is_array()) {
            Some((k, _)) => Some(k.clone()),
            None => return (body, Value::Null),
        },
        _ => return (body, Value::Null),
    };
    let mut body = body;
    let slot = match &key {
        None => &mut body,
        Some(k) => &mut body[k.as_str()],
    };
    let mut rows = std::mem::take(slot.as_array_mut().expect("the record list is an array"));
    for (column, kind, value) in &shape.filters {
        rows.retain(|row| {
            let text = cell_text(row, column);
            match kind.as_str() {
                "contains" => text.contains(value.as_str()),
                "begins" => text.starts_with(value.as_str()),
                "equals" => text == *value,
                "gt" => number(&text) > number(value),
                _ => number(&text) < number(value),
            }
        });
    }
    for (column, method, reverse) in shape.sorts.iter().rev() {
        rows.sort_by(|a, b| {
            let order = if method == "text" {
                cell_text(a, column).cmp(&cell_text(b, column))
            } else {
                sort_key(a, column, method).total_cmp(&sort_key(b, column, method))
            };
            if *reverse { order.reverse() } else { order }
        });
    }
    let total = rows.len();
    let end = if shape.limit == 0 {
        total
    } else {
        shape.start.saturating_add(shape.limit).min(total)
    };
    let mut rows: Vec<Value> = rows.into_iter().take(end).skip(shape.start).collect();
    if !shape.columns.is_empty() {
        for row in rows.iter_mut().filter(|r| r.is_object()) {
            let picked: Map<String, Value> = shape
                .columns
                .iter()
                .filter_map(|c| row.get(c).map(|v| (c.clone(), v.clone())))
                .collect();
            *row = Value::Object(picked);
        }
    }
    let returned = rows.len();
    *slot = Value::Array(rows);
    let pagination = json!({
        "start": shape.start,
        "limit": shape.limit,
        "total": total,
        "returned": returned,
    });
    (body, pagination)
}

/// The developer console a diagnostic read belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeveloperSurface {
    Account,
    Administrator,
}

const READ_OPERATIONS: [&str; 3] = ["identity", "preferences", "tokens"];
const MAX_TOKENS: usize = 200;

/// The fixed reads of a surface: `{ operation, method, path }`.
pub(crate) fn read_descriptors(surface: DeveloperSurface) -> Vec<Value> {
    let preferences = match surface {
        DeveloperSurface::Account => "/api/account/preferences",
        DeveloperSurface::Administrator => "/api/admin/preferences",
    };
    let mut out = vec![("identity", "/api/auth/me"), ("preferences", preferences)];
    if surface == DeveloperSurface::Administrator {
        out.push(("tokens", "/api/auth/api-tokens"));
    }
    out.into_iter()
        .map(|(operation, path)| json!({ "operation": operation, "method": "GET", "path": path }))
        .collect()
}

fn unverified() -> ApiError {
    refused(
        ErrorCode::ServiceUnavailable,
        "the selected API read could not be verified",
    )
}

fn text(v: &Value, max: usize) -> Option<&str> {
    v.as_str()
        .filter(|s| s.len() <= max && !s.chars().any(char::is_control))
}

/// Explicit projection only: `/api/auth/me` also returns the CSRF token and principal ids, and a
/// token list its ids and addresses; none of them enter the result.
fn project(
    operation: &str,
    raw: &Value,
    caller: &CallerContext,
) -> Result<(Value, Value), ApiError> {
    let field = |key: &str, value: Option<&str>| json!({ "key": key, "value": value });
    match operation {
        "identity" => {
            let p = &raw["principal"];
            let same = p["id"] == json!(caller.principal_id())
                && p["kind"] == json!(caller.kind_str())
                && p["username"] == json!(caller.username())
                && caller
                    .account_id()
                    .is_none_or(|a| p["accountId"] == json!(a));
            let username = text(&p["username"], 64)
                .filter(|_| same)
                .ok_or_else(unverified)?;
            Ok((
                json!([
                    field("username", Some(username)),
                    field("role", Some(caller.kind_str()))
                ]),
                json!([]),
            ))
        }
        "preferences" => {
            if let Some(aid) = caller.account_id() {
                let email = text(&raw["preferences"]["contactEmail"], 254)
                    .filter(|_| raw["context"]["accountId"] == json!(aid))
                    .ok_or_else(unverified)?;
                return Ok((json!([field("contactEmail", Some(email))]), json!([])));
            }
            let state = raw["state"]
                .as_str()
                .filter(|s| ["default", "saved", "invalid"].contains(s))
                .ok_or_else(unverified)?;
            let p = &raw["preferences"];
            let pick =
                |key: &str, allowed: [&str; 2]| p[key].as_str().filter(|v| allowed.contains(v));
            Ok((
                json!([
                    field("preferenceState", Some(state)),
                    field("language", pick("language", ["en", "ar"])),
                    field("theme", pick("theme", ["light", "dark"])),
                    field("density", pick("density", ["comfortable", "compact"])),
                ]),
                json!([]),
            ))
        }
        _ => {
            let list = raw["tokens"]
                .as_array()
                .filter(|t| caller.is_root() && t.len() <= MAX_TOKENS)
                .ok_or_else(unverified)?;
            let tokens = list
                .iter()
                .map(|t| {
                    text(&t["name"], 64).map(|name| {
                        json!({ "name": name, "scopes": t["scopes"], "expiresAt": t["expiresAt"], "state": t["state"] })
                    })
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(unverified)?;
            Ok((
                json!([field("tokenCount", Some(&tokens.len().to_string()))]),
                json!(tokens),
            ))
        }
    }
}

/// Runs one fixed developer read (`{ "operation": "identity" | "preferences" | "tokens" }`) as
/// the caller and returns `{ operation, request, state, status, observedAt, fields, tokens }`.
/// A refused read reports its status with no content. Only the operation and outcome are audited.
pub(crate) async fn read(
    state: &AppState,
    caller: &CallerContext,
    surface: DeveloperSurface,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    assert_shell_session(state, caller)?;
    let operation = match body.get("operation") {
        Some(Value::String(op)) if body.len() == 1 && READ_OPERATIONS.contains(&op.as_str()) => {
            op.as_str()
        }
        _ => {
            return Err(refused(
                ErrorCode::Validation,
                "exactly one supported operation is required",
            ));
        }
    };
    let descriptors = read_descriptors(surface);
    let path = descriptors
        .iter()
        .find(|d| d["operation"] == operation)
        .and_then(|d| d["path"].as_str())
        .ok_or_else(|| {
            refused(
                ErrorCode::Forbidden,
                "this operation is outside the current explorer surface",
            )
        })?
        .to_owned();
    let reply = send(state, &Method::GET, &path, headers, meta, None).await?;
    let status = reply.status().as_u16();
    if (300..400).contains(&status) {
        return Err(unverified());
    }
    let read_ok = reply.status().is_success();
    let (fields, tokens) = if read_ok {
        let bytes = to_bytes(reply.into_body(), MAX_REPLY_BYTES)
            .await
            .map_err(|_| unverified())?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| unverified())?;
        project(operation, &raw, caller)?
    } else {
        (json!([]), json!([]))
    };
    let outcome = if read_ok { "read" } else { "refused" };
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "developer.explorer.read".to_owned(),
                target: path.clone(),
                detail: [
                    ("operation".to_owned(), json!(operation)),
                    ("status".to_owned(), json!(status)),
                    ("state".to_owned(), json!(outcome)),
                ]
                .into(),
                outcome: if read_ok {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Denied
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    Ok(json!({
        "operation": operation,
        "request": { "method": "GET", "path": path },
        "state": outcome,
        "status": status,
        "observedAt": xpanel_state::now_iso_utc(),
        "fields": fields,
        "tokens": tokens,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_cli::functions::CliApiMethod;
    use xpanel_core::{EntryPoint, authz::entry_point_allows_api_route};

    #[test]
    fn path_parameters_stay_in_their_segment_and_the_rest_goes_to_query_or_body() {
        let get = CliApiFunction {
            module: "m",
            fn_name: "f",
            method: CliApiMethod::Get,
            path: "/api/accounts/{username}/x",
        };
        let params = json!({ "username": "a/../b", "q": "x y" });
        let (method, path, query, body) = build_call(&get, params.as_object().unwrap()).unwrap();
        assert_eq!(
            (method, path.as_str(), query.as_str(), body),
            (Method::GET, "/api/accounts/a%2F..%2Fb/x", "q=x+y", None)
        );
        let post = CliApiFunction {
            method: CliApiMethod::Post,
            ..get
        };
        let (_, _, query, body) = build_call(&post, params.as_object().unwrap()).unwrap();
        assert_eq!(
            (query.as_str(), body),
            ("", Some(json!({ "q": "x y" }).as_object().unwrap().clone()))
        );
        assert!(build_call(&get, json!({ "username": ".." }).as_object().unwrap()).is_err());
        assert!(build_call(&get, &Map::new()).is_err());
    }

    #[test]
    fn the_call_of_every_function_is_open_on_its_entrance() {
        let mut closed = Vec::new();
        for (command, entrance) in [
            (CliApiCommand::Xuapi, EntryPoint::Xpanel),
            (CliApiCommand::Xwhmapi, EntryPoint::Xwhm),
        ] {
            for f in functions_for(command) {
                let params: Map<String, Value> = path_params(f.path)
                    .into_iter()
                    .map(|name| {
                        let rest = f.path.contains(&format!("{{*{name}}}"));
                        let value = match (rest, f.path) {
                            (true, _) => "first/second",
                            (_, "/api/account/email/connect-devices/{kind}") => {
                                if f.method.as_str() == "GET" {
                                    "autoconfig.xml"
                                } else {
                                    "send-instructions"
                                }
                            }
                            _ => "0b8a3f4e-6c1d-4e2a-9f57-2d1c7b9e4a10",
                        };
                        (name.to_owned(), json!(value))
                    })
                    .collect();
                let (method, path, query, body) = build_call(f, &params).unwrap();
                assert!(!path.contains(['{', '*']), "{path}");
                assert!(!f.path.contains("{*") || path.ends_with("/first/second"));
                assert!(
                    query.is_empty() && body.is_none(),
                    "{path} left a parameter"
                );
                if !entry_point_allows_api_route(entrance, &path, method.as_str()) {
                    closed.push(format!("{method} {path}"));
                }
            }
        }
        assert!(closed.is_empty(), "closed on their entrance: {closed:#?}");
        let rest = find(CliApiCommand::Xwhmapi, "server", "php_get");
        for outside in ["../settings", "8.3/..", "/8.3", ""] {
            let params = json!({ "rest": outside });
            assert!(build_call(rest, params.as_object().unwrap()).is_err());
        }
    }

    fn find(command: CliApiCommand, module: &str, name: &str) -> &'static CliApiFunction {
        functions_for(command)
            .iter()
            .find(|f| f.module == module && f.fn_name == name)
            .unwrap()
    }

    #[test]
    fn auth_and_shell_functions_are_not_listed() {
        let listed = functions(CliApiCommand::Xwhmapi);
        assert!(!listed.is_empty());
        assert!(listed.iter().all(|f| {
            let p = f["path"].as_str().unwrap();
            !p.contains("/developer") && (!p.starts_with("/api/auth/") || f["fn"] == "me")
        }));
    }

    #[test]
    fn a_shape_limits_filters_sorts_and_picks_columns_of_the_record_list() {
        let body = json!({ "total": 3, "items": [
            { "name": "b", "size": 2, "x": 1 },
            { "name": "a", "size": 10, "x": 1 },
            { "name": "c", "size": 5, "x": 1 },
        ]});
        let shape = parse_shape(Some(&json!({
            "start": 0, "limit": 2,
            "filters": [{ "column": "size", "type": "gt", "value": "3" }],
            "sorts": [{ "column": "size", "method": "numeric", "reverse": true }],
            "columns": ["name"],
        })))
        .unwrap();
        let (out, pagination) = shape_records(body, &shape);
        assert_eq!(out["items"], json!([{ "name": "a" }, { "name": "c" }]));
        assert_eq!(out["total"], 3);
        assert_eq!(
            pagination,
            json!({ "start": 0, "limit": 2, "total": 2, "returned": 2 })
        );
        let all = parse_shape(Some(&json!({ "start": 1, "limit": 0 }))).unwrap();
        assert_eq!(shape_records(json!([1, 2, 3]), &all).0, json!([2, 3]));
        assert_eq!(shape_records(json!({ "a": 1 }), &all).1, Value::Null);
        assert!(parse_shape(Some(&json!({ "limit": -1 }))).is_err());
        assert!(
            parse_shape(Some(
                &json!({ "sorts": [{ "column": "a", "method": "x", "reverse": true }] })
            ))
            .is_err()
        );
    }
}
