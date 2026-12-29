//! HTTP, WebSocket, and public hook route modules for `xpanel-api`.
//!
//! Covers 100% of `/api/*`, `/share/*`, `/mail/unsubscribe`, `/nic/update`,
//! `/hook/*`, `/branding/*`, and `/login/{handoff,temporary/*}` endpoints across
//! the three isolated listeners (`xpanel` `:12083`, `xwhm` `:12087`, `xmail` `:12096`).
//!
//! ## `crate::AppState` Contract (Wave 2D9)
//! Every handler in `routes::{xpanel, xwhm, xmail, hooks}` expects `crate::AppState`
//! to be `Clone + Send + Sync + 'static` and expose:
//! - Listener & ingress inspection:
//!   - `entry_point(&self) -> Option<EntryPoint>`
//!   - `public_origin(&self) -> Option<&str>`
//!   - `mfa_mode(&self) -> &str`
//!   - `qualification_mode(&self) -> bool`
//!   - `is_valid_ingress_secret(&self, headers: &HeaderMap) -> bool`
//!   - `is_verified_https(&self, headers: &HeaderMap) -> bool`
//!   - `extract_client_ip(&self, headers: &HeaderMap) -> Option<String>`
//! - Authentication & authorization:
//!   - `authenticate(&self, headers: &HeaderMap, method: &Method, path: &str) -> impl Future<Output = Result<CallerContext, ApiError>> + Send`
//!   - `authenticate_allow_unverified(&self, headers: &HeaderMap, method: &Method, path: &str) -> impl Future<Output = Result<CallerContext, ApiError>> + Send`
//!   - `assert_root(&self, caller: &CallerContext, action: &str) -> impl Future<Output = Result<(), ApiError>> + Send`
//!   - `assert_can_access_account(&self, caller: &CallerContext, account_ref: &str, action: &str, allow_user_self: bool) -> impl Future<Output = Result<Account, ApiError>> + Send`
//!   - `assert_account_features(&self, caller: &CallerContext, account: &Account, tool_ids: &[&str]) -> impl Future<Output = Result<(), ApiError>> + Send`
//!   - `authorize_mailbox(&self, caller: &CallerContext, tool_ids: &[&str]) -> impl Future<Output = Result<MailboxContext, ApiError>> + Send`
//! - State store, SQLite DB, agent RPC, mailbox transport, reconcile & audit:
//!   - `read_state_json(&self, rel_path: &str) -> impl Future<Output = Result<Option<Value>, ApiError>> + Send`
//!   - `write_state_json(&self, rel_path: &str, value: &Value) -> impl Future<Output = Result<(), ApiError>> + Send`
//!   - `store_read(&self, op: &str, params: Value) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `store_mutate(&self, caller: &CallerContext, op: &str, params: Value) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `db_op(&self, caller: Option<&CallerContext>, op: &str, params: Value) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `forward_agent_json(&self, caller: Option<&CallerContext>, method: Method, agent_path: &str, body: Option<Value>) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `forward_agent_raw(&self, caller: Option<&CallerContext>, method: Method, agent_path: &str, body: Option<Bytes>, content_type: Option<&str>) -> impl Future<Output = Result<Response, ApiError>> + Send`
//!   - `mailbox_op(&self, caller: Option<&CallerContext>, op: &str, params: Value) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `reconcile(&self, caller: &CallerContext, force: bool, scope: Option<AuditScope>) -> impl Future<Output = Result<Value, ApiError>> + Send`
//!   - `emit_audit(&self, entry: NewAuditEntry, scope: Option<AuditScope>) -> impl Future<Output = Result<(), ApiError>> + Send`
//! - Auth, public hooks & WebSockets:
//!   - `handle_auth_op(&self, op: &str, headers: &HeaderMap, query: &str, body: Option<Value>) -> impl Future<Output = Result<Response, ApiError>> + Send`
//!   - `handle_hook_op(&self, op: &str, headers: &HeaderMap, query: &str, body: Bytes, path_param: Option<&str>) -> impl Future<Output = Result<Response, ApiError>> + Send`
//!   - `handle_ws_upgrade(&self, kind: WsKind, ws: WebSocketUpgrade, headers: &HeaderMap, query: &str) -> impl Future<Output = Result<Response, ApiError>> + Send`

pub mod hooks;
pub mod xmail;
pub mod xpanel;
pub mod xwhm;

use crate::AppState;
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;
use xpanel_core::{Account, EntryPoint, ErrorCode, Locale, Principal, TeamPrincipal, XpanelError};

/// WebSocket channel selector (`GET /api/ws` vs `GET /api/terminal/ws`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsKind {
    Events,
    Terminal,
}

/// Optional account/reseller scope attached to audit log emissions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditScope {
    pub account_id: Option<String>,
    pub reseller_id: Option<String>,
}

/// Authenticated impersonation metadata for handed-off or temporary sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpersonatorInfo {
    pub login: String,
    pub target: Option<String>,
}

/// Authenticated caller context resolved by `AppState::authenticate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallerContext {
    pub principal: Principal,
    pub team: Option<TeamPrincipal>,
    pub session_id: Option<String>,
    pub api_token_id: Option<String>,
    pub scopes: Vec<String>,
    /// Account ids an API token is limited to; empty for every other caller.
    #[serde(default)]
    pub token_accounts: Vec<String>,
    #[serde(default)]
    pub token_domains: Vec<String>,
    #[serde(default)]
    pub mailbox_user_id: Option<String>,
    pub mfa_verified: bool,
    pub force_password_change: bool,
    pub totp_enabled: bool,
    pub is_mailbox: bool,
    pub mailbox: Option<String>,
    pub impersonator: Option<ImpersonatorInfo>,
    pub cli_peer: bool,
    /// The address the request came from, for the audit log; loopback for the server's own shell.
    #[serde(default)]
    pub ip: Option<String>,
}

impl CallerContext {
    /// A person acting now: a signed-in interactive session, or root on the server's own shell,
    /// proved by the kernel over the local socket. Never an API token or a borrowed session, so
    /// a stolen credential cannot issue further sign-ins, links or tokens.
    pub fn in_person(&self) -> bool {
        (self.session_id.is_some() || self.cli_peer)
            && self.api_token_id.is_none()
            && self.impersonator.is_none()
            && self.team.is_none()
    }

    pub fn principal_id(&self) -> &str {
        match &self.principal {
            Principal::Root { id, .. }
            | Principal::Reseller { id, .. }
            | Principal::User { id, .. } => id,
        }
    }

    pub fn username(&self) -> &str {
        match &self.principal {
            Principal::Root { username, .. }
            | Principal::Reseller { username, .. }
            | Principal::User { username, .. } => username,
        }
    }

    pub fn is_root(&self) -> bool {
        matches!(self.principal, Principal::Root { .. }) && !self.is_mailbox
    }

    pub fn is_reseller(&self) -> bool {
        matches!(self.principal, Principal::Reseller { .. }) && !self.is_mailbox
    }

    pub fn is_user(&self) -> bool {
        matches!(self.principal, Principal::User { .. }) && !self.is_mailbox
    }

    pub fn account_id(&self) -> Option<&str> {
        match &self.principal {
            Principal::User { account_id, .. } => Some(account_id.as_str()),
            _ => None,
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self.principal {
            Principal::Root { .. } => "root",
            Principal::Reseller { .. } => "reseller",
            Principal::User { .. } => "user",
        }
    }
}

/// Verified sealed mailbox binding resolved by `AppState::authorize_mailbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxContext {
    pub mailbox: String,
    pub account_id: String,
    pub service_user_id: String,
    pub account: Account,
}

/// Canonical aliases shared across `AppState` & route modules.
pub type AppResult<T> = std::result::Result<T, ApiError>;

/// Canonical RFC 9457 `application/problem+json` error returned by route handlers.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub detail: BTreeMap<String, Value>,
    pub extra_headers: Vec<(HeaderName, HeaderValue)>,
}

impl ApiError {
    pub fn from_xpanel(err: XpanelError) -> Self {
        let locked_out = err.detail.get("lockedOut").and_then(Value::as_bool) == Some(true);
        let status = if locked_out {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::from_u16(err.status()).unwrap_or(StatusCode::BAD_REQUEST)
        };
        Self {
            status,
            code: err.code.as_str().to_owned(),
            message: err.message,
            detail: err.detail,
            extra_headers: Vec::new(),
        }
    }

    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::from_xpanel(XpanelError::new(code, message))
    }

    pub fn unchanged(code: ErrorCode, message: impl Into<String>) -> Self {
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_owned(), Value::Bool(false));
        Self::from_xpanel(XpanelError::with_detail(code, message, detail))
    }

    pub fn with_detail(
        code: ErrorCode,
        message: impl Into<String>,
        detail: BTreeMap<String, Value>,
    ) -> Self {
        Self::from_xpanel(XpanelError::with_detail(code, message, detail))
    }

    pub fn custom_status(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            detail: BTreeMap::new(),
            extra_headers: Vec::new(),
        }
    }

    pub fn method_not_allowed(allow: &'static str) -> Self {
        let mut err = Self::custom_status(
            StatusCode::METHOD_NOT_ALLOWED,
            "METHOD_NOT_ALLOWED",
            format!("method not allowed; allowed: {allow}"),
        );
        if let Ok(val) = HeaderValue::from_str(allow) {
            err.extra_headers.push((header::ALLOW, val));
        }
        err
    }
}

impl From<XpanelError> for ApiError {
    fn from(value: XpanelError) -> Self {
        Self::from_xpanel(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut obj = Map::new();
        obj.insert("type".to_owned(), json!("about:blank"));
        obj.insert("title".to_owned(), json!(self.code));
        obj.insert("status".to_owned(), json!(self.status.as_u16()));
        obj.insert("code".to_owned(), json!(self.code));
        obj.insert("detail".to_owned(), json!(self.message));
        obj.insert("message".to_owned(), json!(self.message));
        if !self.detail.is_empty() {
            const PROMOTED_KEYS: &[&str] = &[
                "mfaRequired",
                "unknownOutcome",
                "verificationRequired",
                "stateChanged",
                "lockedOut",
                "lockedUntil",
                "reason",
                "fields",
                "securityQuestionsRequired",
                "questions",
            ];
            let mut details_map = Map::new();
            for (k, v) in self.detail {
                if PROMOTED_KEYS.contains(&k.as_str()) {
                    obj.insert(k.clone(), v.clone());
                }
                details_map.insert(k, v);
            }
            // A refusal that names one field answers it in the same list as one that names several.
            if let (None, Some(field)) = (obj.get("fields"), details_map.get("field")) {
                obj.insert("fields".to_owned(), json!([{ "field": field }]));
            }
            obj.insert("details".to_owned(), Value::Object(details_map));
        }

        let body = serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| {
            r#"{"type":"about:blank","title":"INTERNAL","status":500,"code":"INTERNAL","detail":"serialization error"}"#.to_owned()
        });
        let mut response = (self.status, body).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json; charset=utf-8"),
        );
        apply_security_headers(headers);
        for (name, value) in self.extra_headers {
            headers.insert(name, value);
        }
        response
    }
}

/// Applies canonical private API security headers matching `apps/api/src/server.ts`.
pub fn apply_security_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
}

/// Serializes `body` as JSON with status `200` and canonical security headers.
/// The reader's language: the interface sends its locale as `Accept-Language`.
pub fn reader_locale(headers: &HeaderMap) -> Locale {
    xpanel_core::i18n::negotiate_locale(
        None,
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
    )
}

/// Puts the `field` of each item of the `list` array in `view` in the reader's language. The
/// agent sends that text as English messages (`msgid`); text it does not mark, such as a product
/// name, has no translation and stays as sent.
pub fn translate_items(view: &mut Value, list: &str, field: &str, locale: Locale) {
    let t = xpanel_core::translator(locale);
    for item in view
        .get_mut(list)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(text) = item.get(field).and_then(Value::as_str) {
            item[field] = json!(t.t(text));
        }
    }
}

/// Names the action of every audit entry in the reader's language, beside its stable id.
pub fn label_audit_entries(view: &mut Value, locale: Locale) {
    for entry in view["entries"].as_array_mut().into_iter().flatten() {
        let label = xpanel_core::audit::audit_action_label(
            entry["action"].as_str().unwrap_or_default(),
            locale,
            None,
            None,
        );
        entry["label"] = Value::String(label);
    }
}

/// Puts each `keys` text of `view`, or list of texts, at any depth, into the reader's language where the catalog
/// has it; text it does not know, such as a name a user typed, stays as written.
pub fn translate_texts(view: &mut Value, keys: &[&str], locale: Locale) {
    if locale == Locale::En {
        return;
    }
    let t = xpanel_core::translator(locale);
    fn put(text: &mut String, t: &xpanel_core::Translator<'_>) {
        if let Some(translated) = t.translation(text) {
            *text = translated;
        }
    }
    fn walk(v: &mut Value, keys: &[&str], t: &xpanel_core::Translator<'_>) {
        match v {
            Value::Object(map) => {
                for (key, value) in map.iter_mut() {
                    match value {
                        Value::String(text) if keys.contains(&key.as_str()) => put(text, t),
                        Value::Array(items) if keys.contains(&key.as_str()) => {
                            for item in items {
                                match item {
                                    Value::String(text) => put(text, t),
                                    _ => walk(item, keys, t),
                                }
                            }
                        }
                        _ => walk(value, keys, t),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| walk(item, keys, t)),
            _ => {}
        }
    }
    walk(view, keys, &t);
}

pub fn json_response(body: Value) -> Response {
    json_status(body, StatusCode::OK)
}

/// The job the agent started (`{"job": {"id": …}}`) as `/api/jobs/{id}` shows it; `None` when the
/// agent answered at once, or named a run that is no job row (a synchronous change's id).
pub async fn started_job(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    res: &Value,
) -> Result<Option<Value>, ApiError> {
    let Some(id) = res.pointer("/job/id").and_then(Value::as_str) else {
        return Ok(None);
    };
    match state
        .db_op(
            Some(caller),
            "jobs.get",
            json!({ "id": id, "locale": reader_locale(headers) }),
        )
        .await
    {
        Ok(mut read) => Ok(Some(read["job"].take())),
        Err(e) if e.code == ErrorCode::NotFound.as_str() => Ok(None),
        Err(e) => Err(e),
    }
}

/// How often a request that waits on an agent's job reads its row.
pub(crate) const JOB_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Waits for the job an agent reply started (`{"job": {"id": …}}`) to end and answers its result,
/// or the error its request would have answered. A job still running after `limit`, or one that
/// ended without a readable failure, has an unknown outcome.
pub async fn job_outcome(
    state: &AppState,
    caller: &CallerContext,
    reply: &Value,
    limit: std::time::Duration,
) -> Result<Value, ApiError> {
    let unverified = |message: String| {
        let mut e = ApiError::new(ErrorCode::ServiceUnavailable, message);
        e.detail
            .insert("verificationRequired".to_owned(), Value::Bool(true));
        e
    };
    let id = reply
        .pointer("/job/id")
        .and_then(Value::as_str)
        .ok_or_else(|| unverified("protected host response could not be verified".to_owned()))?;
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let mut read = state
            .db_op(Some(caller), "jobs.get", json!({ "id": id }))
            .await?;
        let job = read["job"].take();
        // The panel ends an import's job: its row says how the host's part ended.
        let ended = job.pointer("/detail/ended").unwrap_or(&job["status"]);
        match ended.as_str() {
            Some("succeeded") => return Ok(job["result"].clone()),
            Some("cancelled") if job["failure"].is_null() => {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "stopped as asked; nothing of it was kept",
                ));
            }
            Some("failed" | "cancelled") => {
                return Err(
                    match serde_json::from_value::<XpanelError>(job["failure"].clone()) {
                        Ok(failure) => ApiError::from_xpanel(failure),
                        Err(_) => unverified(
                            job["error"]
                                .as_str()
                                .unwrap_or("protected host response could not be verified")
                                .to_owned(),
                        ),
                    },
                );
            }
            _ if tokio::time::Instant::now() >= deadline => {
                return Err(unverified(format!(
                    "the operation did not finish within {} seconds",
                    limit.as_secs()
                )));
            }
            _ => tokio::time::sleep(JOB_POLL).await,
        }
    }
}

/// Answers what the agent answered: `202` with the job it started as `/api/jobs/{id}` shows it,
/// beside the reply's other fields, which pages and the CLI follow; or its reply with `ok`.
pub async fn agent_reply(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    mut res: Value,
    ok: StatusCode,
) -> Result<Response, ApiError> {
    Ok(match started_job(state, caller, headers, &res).await? {
        Some(job) => {
            res["job"] = job;
            json_status(res, StatusCode::ACCEPTED)
        }
        None => json_status(res, ok),
    })
}

/// Answers a job the agent changed (a stop request) as `/api/jobs/{id}` shows it.
pub async fn job_reply(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    res: Value,
) -> Result<Response, ApiError> {
    let job = started_job(state, caller, headers, &res).await?;
    Ok(json_response(
        json!({ "job": job.unwrap_or_else(|| res["job"].clone()) }),
    ))
}

/// Serializes `body` as JSON with the given `StatusCode` and canonical security headers.
pub fn json_status(body: Value, status: StatusCode) -> Response {
    let serialized = serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_owned());
    let mut response = (status, serialized).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    apply_security_headers(headers);
    response
}

/// Returns an empty `405 Method Not Allowed` response with `Allow` and `Cache-Control: no-store`.
pub fn method_not_allowed(allow: &'static str) -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    let headers = response.headers_mut();
    if let Ok(val) = HeaderValue::from_str(allow) {
        headers.insert(header::ALLOW, val);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Parses raw request body bytes into a JSON object (empty bytes -> `{}`).
pub fn parse_json_object(bytes: &Bytes) -> Result<Map<String, Value>, ApiError> {
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    let parsed: Value = serde_json::from_slice(bytes).map_err(|_| {
        ApiError::unchanged(ErrorCode::Validation, "request body must be valid JSON")
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::unchanged(
            ErrorCode::Validation,
            "request body must be a JSON object",
        )),
    }
}

/// Parses raw request body bytes into any JSON value (rejects invalid JSON).
pub fn parse_json_value(bytes: &Bytes) -> Result<Value, ApiError> {
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(bytes)
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "request body must be valid JSON"))
}

/// Rejects any keys in `map` that are not present in `allowed`.
pub fn reject_unknown_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), ApiError> {
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        let message = match allowed {
            [] => format!("{what} takes no fields"),
            _ => format!("{what} accepts only {}", allowed.join(", ")),
        };
        return Err(ApiError::unchanged(ErrorCode::Validation, message));
    }
    Ok(())
}

/// Parses raw query string into `(key, value)` pairs, rejecting malformed percent-encoding.
pub fn parse_query_pairs(raw_query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = raw_query else {
        return Vec::new();
    };
    if q.is_empty() {
        return Vec::new();
    }
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Rejects any query string parameters on routes that accept no query selectors.
pub fn ensure_no_query(raw_query: Option<&str>, message: &str) -> Result<(), ApiError> {
    if let Some(q) = raw_query
        && !q.is_empty()
    {
        return Err(ApiError::unchanged(ErrorCode::Validation, message));
    }
    Ok(())
}

/// The part of a job's log a request asks for and the reader's language, as the agent's query
/// string.
pub fn job_log_query(raw_query: Option<&str>, headers: &HeaderMap) -> Result<String, ApiError> {
    let mut asked = ensure_allowed_single_query(
        raw_query,
        &["offset", "limit"],
        "the job log takes offset and limit",
    )?;
    let locale = reader_locale(headers);
    if locale != Locale::En {
        asked.insert("locale".to_owned(), locale.as_str().to_owned());
    }
    let query = asked
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::session::urlencoding_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    Ok(if query.is_empty() {
        query
    } else {
        format!("?{query}")
    })
}

/// Validates that every query parameter belongs to `allowed` and appears at most once.
pub fn ensure_allowed_single_query(
    raw_query: Option<&str>,
    allowed: &[&str],
    message: &str,
) -> Result<BTreeMap<String, String>, ApiError> {
    let mut out = BTreeMap::new();
    for (k, v) in parse_query_pairs(raw_query) {
        if !allowed.contains(&k.as_str()) || out.contains_key(&k) {
            return Err(ApiError::unchanged(ErrorCode::Validation, message));
        }
        out.insert(k, v);
    }
    Ok(out)
}

/// Enforces listener entry-point confinement when the server is bound to a specific entry point.
pub fn require_entry_point(state: &AppState, expected: EntryPoint) -> Result<(), ApiError> {
    if let Some(ep) = state.entry_point()
        && ep != expected
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    Ok(())
}

/// Enforces that the current listener is one of `allowed`.
pub fn require_any_entry_point(state: &AppState, allowed: &[EntryPoint]) -> Result<(), ApiError> {
    if let Some(ep) = state.entry_point()
        && !allowed.contains(&ep)
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "route is unavailable on this entry point",
        ));
    }
    Ok(())
}

/// Validates a canonical lowercase hyphenated UUID string.
pub fn is_canonical_uuid(input: &str) -> bool {
    let Ok(parsed) = Uuid::parse_str(input) else {
        return false;
    };
    parsed.hyphenated().to_string() == input
}

/// Validates an account username (`^[a-z][a-z0-9]{0,15}$`).
pub fn is_valid_username(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() > xpanel_core::rules::USERNAME_MAX {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Validates an ASCII hostname / domain name (`<= 253` chars, non-empty labels).
pub fn normalize_domain_name(input: &str) -> Result<String, ApiError> {
    let trimmed = input.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > xpanel_core::rules::DOMAIN_MAX
        || !trimmed.contains('.')
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "domain name must be a valid FQDN",
        ));
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > xpanel_core::rules::DOMAIN_LABEL_MAX {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "domain label length is invalid",
            ));
        }
        let b = label.as_bytes();
        if !b[0].is_ascii_alphanumeric() || !b[b.len() - 1].is_ascii_alphanumeric() {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "domain label must start and end with alphanumeric ASCII",
            ));
        }
        if !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-') {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "domain label contains invalid characters",
            ));
        }
    }
    Ok(trimmed)
}

/// Rejects mailbox principals from non-webmail control-plane routes.
pub fn forbid_mailbox_principal(caller: &CallerContext, message: &str) -> Result<(), ApiError> {
    if caller.is_mailbox {
        return Err(ApiError::unchanged(ErrorCode::Forbidden, message));
    }
    Ok(())
}

/// Validates a control-plane text token (bounded length, no ASCII control bytes).
pub fn is_safe_bounded_text(s: &str, max_len: usize) -> bool {
    !s.is_empty() && s.len() <= max_len && !s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Composes the complete Axum router covering 100% of `/api/*` and public hook routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(hooks::router())
        .merge(xpanel::router())
        .merge(xwhm::router())
        .merge(xmail::router())
}

#[cfg(test)]
mod reader_language_tests {
    use super::*;

    #[test]
    fn a_known_text_is_put_in_the_reader_language_and_a_typed_one_stays() {
        let mut view = json!({
            "accounts": { "reason": "disk quotas are not enabled on the filesystem that holds the account homes" },
            "vendors": [{ "description": "my own rules", "name": "disk quotas are not enabled on the filesystem that holds the account homes" }],
        });
        translate_texts(&mut view, &["reason", "description"], Locale::Ar);
        assert_eq!(
            view["accounts"]["reason"],
            json!("حصص القرص غير مفعّلة على نظام الملفات الذي يحوي مجلدات الحسابات")
        );
        assert_eq!(view["vendors"][0]["description"], json!("my own rules"));
        assert_eq!(
            view["vendors"][0]["name"],
            json!("disk quotas are not enabled on the filesystem that holds the account homes")
        );
    }

    #[test]
    fn the_reader_language_comes_from_accept_language() {
        let mut headers = HeaderMap::new();
        assert_eq!(reader_locale(&headers), Locale::En);
        headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("ar"));
        assert_eq!(reader_locale(&headers), Locale::Ar);
    }

    #[test]
    fn import_review_lines_are_served_in_the_reader_language() {
        let mut ws = json!({ "cpanelImports": [{ "plan": { "warnings": [
            { "code": "cron-paused", "message": "2 cron jobs imported and paused until the owner reviews them" },
            { "code": "ftp-account-skipped", "message": "FTP account dev@a.example is not on a domain of this account" },
            { "code": "x", "message": "a name the owner typed" },
        ] } }] });
        translate_texts(&mut ws, &["message"], Locale::Ar);
        let w = &ws["cpanelImports"][0]["plan"]["warnings"];
        assert_eq!(
            w[0]["message"],
            "استُوردت 2 من مهام cron وهي متوقفة حتى يراجعها المالك"
        );
        assert_eq!(
            w[1]["message"],
            "حساب FTP \u{200f}dev@a.example ليس على نطاق من نطاقات هذا الحساب"
        );
        assert_eq!(w[2]["message"], "a name the owner typed");
    }

    #[test]
    fn marked_item_text_is_served_in_the_reader_language() {
        let mut view = json!({ "components": [
            { "id": "diagnostics", "name": "Diagnostic tools" },
            { "id": "git", "name": "Git" },
            { "id": "broken" },
        ] });
        translate_items(&mut view, "components", "name", Locale::Ar);
        assert_eq!(view["components"][0]["name"], "أدوات التشخيص");
        assert_eq!(view["components"][1]["name"], "Git");
        assert!(view["components"][2].get("name").is_none());

        let mut report = json!({ "diagnostics": [
            { "cause": "APT reported no broken package dependencies." },
        ] });
        translate_items(&mut report, "diagnostics", "cause", Locale::Ar);
        assert_eq!(
            report["diagnostics"][0]["cause"],
            "لم يُبلّغ APT عن اعتماديات حزم معطوبة."
        );
    }
}

#[cfg(test)]
mod in_person_tests {
    use super::*;

    fn root(session: bool, cli: bool) -> CallerContext {
        CallerContext {
            principal: Principal::Root {
                id: "root-1".to_owned(),
                username: "root".to_owned(),
            },
            team: None,
            session_id: session.then(|| "s1".to_owned()),
            api_token_id: None,
            scopes: vec!["*".to_owned()],
            token_accounts: Vec::new(),
            token_domains: Vec::new(),
            mailbox_user_id: None,
            mfa_verified: true,
            force_password_change: false,
            totp_enabled: false,
            is_mailbox: false,
            mailbox: None,
            impersonator: None,
            cli_peer: cli,
            ip: None,
        }
    }

    #[test]
    fn only_a_signed_in_session_or_the_servers_own_shell_acts_in_person() {
        assert!(root(true, false).in_person(), "a signed-in session");
        assert!(root(false, true).in_person(), "root on the server's shell");
        assert!(!root(false, false).in_person(), "neither");
        let token = CallerContext {
            api_token_id: Some("t1".to_owned()),
            ..root(false, false)
        };
        assert!(!token.in_person(), "an API token never issues credentials");
        let token_on_shell = CallerContext {
            api_token_id: Some("t1".to_owned()),
            ..root(false, true)
        };
        assert!(!token_on_shell.in_person());
    }
}
