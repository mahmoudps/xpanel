//! RFC 7807 Problem Details mapping matching `apps/agent/src/server.ts`.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use std::collections::BTreeMap;
use xpanel_core::{ErrorCode, XpanelError};

/// Agent HTTP status mapping from `apps/agent/src/server.ts` (`STATUS_BY_CODE`).
pub const fn agent_status_for_code(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::ServiceDisabled | ErrorCode::Conflict => StatusCode::CONFLICT,
        ErrorCode::Validation
        | ErrorCode::LimitExceeded
        | ErrorCode::OversellBlocked
        | ErrorCode::SelfLockout
        | ErrorCode::NoAuthMethod
        | ErrorCode::EngineUnavailable
        | ErrorCode::UnsupportedOs
        | ErrorCode::ConfigTestFailed => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::PreconditionFailed => StatusCode::PRECONDITION_FAILED,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: &'static str,
    pub status: u16,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    pub instance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Debug)]
pub struct AgentProblem {
    pub status: StatusCode,
    pub body: ProblemDetails,
    pub retry_after: Option<&'static str>,
    pub allow: Option<&'static str>,
}

impl AgentProblem {
    pub fn from_xpanel_error(err: &XpanelError, instance: impl Into<String>) -> Self {
        let status = agent_status_for_code(err.code);
        let code_str = err.code.as_str();
        let kebab = code_str.to_ascii_lowercase().replace('_', "-");
        let details = if err.detail.is_empty() {
            None
        } else {
            Some(err.detail.clone())
        };
        Self {
            status,
            body: ProblemDetails {
                problem_type: format!("https://xpanel.dev/problems/{kebab}"),
                title: code_str,
                status: status.as_u16(),
                detail: err.message.clone(),
                code: Some(code_str),
                instance: instance.into(),
                details,
            },
            retry_after: None,
            allow: None,
        }
    }

    pub fn internal(instance: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: ProblemDetails {
                problem_type: "https://xpanel.dev/problems/internal-error".to_string(),
                title: "INTERNAL_ERROR",
                status: 500,
                detail: "Internal agent error".to_string(),
                code: None,
                instance: instance.into(),
                details: None,
            },
            retry_after: None,
            allow: None,
        }
    }

    pub fn method_not_allowed(allow: &'static str, instance: impl Into<String>) -> Self {
        Self {
            status: StatusCode::METHOD_NOT_ALLOWED,
            body: ProblemDetails {
                problem_type: "https://xpanel.dev/problems/method-not-allowed".to_string(),
                title: "METHOD_NOT_ALLOWED",
                status: 405,
                detail: format!("Method not allowed; allowed: {allow}"),
                code: None,
                instance: instance.into(),
                details: None,
            },
            retry_after: None,
            allow: Some(allow),
        }
    }

    pub fn lifecycle_fenced() -> Response {
        let payload = serde_json::json!({
            "error": xpanel_core::protocol::PANEL_CLOSED
        });
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, payload.to_string()).into_response();
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    }

    pub fn lifecycle_busy() -> Response {
        let payload = serde_json::json!({
            "error": "Lifecycle maintenance is temporarily busy; retry shortly."
        });
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, payload.to_string()).into_response();
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    }
}

impl IntoResponse for AgentProblem {
    fn into_response(self) -> Response {
        let payload = serde_json::to_string(&self.body).unwrap_or_else(|_| {
            r#"{"type":"https://xpanel.dev/problems/internal-error","title":"INTERNAL_ERROR","status":500,"detail":"Internal agent error"}"#.to_string()
        });
        let mut resp = (self.status, payload).into_response();
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json; charset=utf-8"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(retry) = self.retry_after
            && let Ok(val) = HeaderValue::from_str(retry)
        {
            headers.insert(header::RETRY_AFTER, val);
        }
        if let Some(allow) = self.allow
            && let Ok(val) = HeaderValue::from_str(allow)
        {
            headers.insert(header::ALLOW, val);
        }
        resp
    }
}

pub fn xpanel_err(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::new(code, message)
}

pub fn xpanel_err_detail(
    code: ErrorCode,
    message: impl Into<String>,
    pairs: &[(&str, serde_json::Value)],
) -> XpanelError {
    let mut detail = BTreeMap::new();
    for (k, v) in pairs {
        detail.insert((*k).to_string(), v.clone());
    }
    XpanelError::with_detail(code, message, detail)
}

/// An account that has as much of one kind of work open as it may.
pub(crate) fn account_busy() -> XpanelError {
    xpanel_err_detail(
        ErrorCode::LimitExceeded,
        "this account has several requests of this kind open; try again in a moment",
        &[
            ("stateChanged", serde_json::json!(false)),
            ("reason", serde_json::json!("account_busy")),
        ],
    )
}

pub fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response {
    match serde_json::to_string(body) {
        Ok(json) => {
            let mut resp = (status, json).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            resp
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize agent JSON response");
            AgentProblem::internal("/").into_response()
        }
    }
}

pub fn json_no_store<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let mut resp = json_response(status, body);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// A change this server's xPanel does not make: the reply says so, and why.
pub fn host_gated(message: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::EngineUnavailable,
        message,
        &[("reason", serde_json::json!("host_gated"))],
    )
}
