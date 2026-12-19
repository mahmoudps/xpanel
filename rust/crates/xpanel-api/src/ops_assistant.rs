//! xWHM operations. The explanation only sees measurements. Mutations use separate,
//! operator-selected plans and the same authenticated routes as the native tools.
mod actions;
mod assessment;
mod collect;

use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, ensure_no_query, json_response, reader_locale,
    xwhm::require_root_admin,
};
use crate::session::RequestMeta;
use assessment::{Endpoint, Summary};
use axum::{
    Extension,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, Method},
    response::Response,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode};

pub(crate) fn enabled(state: &AppState, caller: &CallerContext) -> bool {
    state.config.ops_assistant
        && state.entry_point() == Some(EntryPoint::Xwhm)
        && caller.is_root()
        && caller.mfa_verified
        && !caller.force_password_change
        && caller.session_id.is_some()
        && caller.team.is_none()
        && caller.impersonator.is_none()
        && caller.api_token_id.is_none()
        && !caller.cli_peer
}

pub(crate) fn grants(raw: &str) -> Vec<String> {
    let mut ids: Vec<_> = raw.split(',').map(str::trim).map(str::to_owned).collect();
    if ids.len() > 64 || !ids.iter().all(|id| actions::valid(id)) {
        return Vec::new();
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    query: Option<&str>,
    method: Method,
) -> Result<CallerContext, ApiError> {
    let caller = require_root_admin(
        state,
        headers,
        Some(meta),
        &method,
        meta.path.as_deref().unwrap_or_default(),
        "server.ops",
    )
    .await?;
    if !enabled(state, &caller) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "operation unavailable",
        ));
    }
    ensure_no_query(query, "operation unavailable")?;
    Ok(caller)
}

pub(crate) async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, &meta, q.as_deref(), Method::GET).await?;
    let summary = collect::collect(
        &state,
        meta.trusted_ingress && meta.is_tls && meta.cli_peer.is_none(),
    )
    .await;
    let assessment = assessment::assess(
        &summary,
        time::OffsetDateTime::now_utc().unix_timestamp(),
        &assessment::Local(reader_locale(&headers)),
    );
    Ok(json_response(json!({
        "summary": summary,
        "overall": assessment.overall,
        "checks": assessment.checks,
        "explanation": assessment.explanation,
        "actions": state.config.ops_actions,
    })))
}

struct Preview {
    id: Uuid,
    expires: Instant,
    action: String,
    plan: actions::Plan,
}

// One pending operation per session. A new review replaces the old one.
#[derive(Default)]
pub(crate) struct Previews(Mutex<HashMap<String, Preview>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    action: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    preview: Uuid,
    confirm: String,
}

fn permitted(state: &AppState, id: &str) -> Result<(), ApiError> {
    if !state.config.ops_actions.iter().any(|a| a == id) || !actions::valid(id) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "operation unavailable",
        ));
    }
    Ok(())
}

pub(crate) async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = authorize(&state, &headers, &meta, q.as_deref(), Method::POST).await?;
    let Selection { action } = serde_json::from_slice(&body)
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "operation unavailable"))?;
    permitted(&state, &action)?;
    let (plan, impact) = actions::prepare(&state, &headers, Some(&meta), &action).await?;
    let id = Uuid::new_v4();
    let mut previews = state
        .ops_previews
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    previews.retain(|_, p| p.expires > now);
    previews.insert(
        caller.session_id.expect("interactive session"),
        Preview {
            id,
            action: action.clone(),
            plan,
            expires: now + Duration::from_secs(60),
        },
    );
    Ok(json_response(
        json!({"action":action,"preview":id,"impact":impact}),
    ))
}

async fn audit(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    event: &str,
    outcome: AuditOutcome,
) -> Result<(), ApiError> {
    state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                principal_id: Some(caller.principal_id().to_owned()),
                action: format!("ops.{event}"),
                target: format!("host:{action}"),
                detail: Default::default(),
                outcome,
                ip: None,
            },
            None,
        )
        .await
}

pub(crate) async fn execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = authorize(&state, &headers, &meta, q.as_deref(), Method::POST).await?;
    let Confirmation { preview, confirm } = serde_json::from_slice(&body)
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "operation unavailable"))?;
    permitted(&state, &confirm)?;
    let session = caller.session_id.as_deref().expect("interactive session");
    // Match and consume under the same lock, before any await or possible side effect.
    let plan = {
        let mut previews = state
            .ops_previews
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !previews
            .get(session)
            .is_some_and(|p| p.id == preview && p.action == confirm && p.expires > Instant::now())
        {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "review the operation again",
            ));
        }
        previews.remove(session).expect("matched preview").plan
    };
    audit(&state, &caller, &confirm, "approved", AuditOutcome::Ok).await?;
    let result = actions::execute(&state, &headers, Some(&meta), plan).await;
    let (event, outcome) = match &result {
        Ok(status) => (*status, AuditOutcome::Ok),
        Err(_) => ("unconfirmed", AuditOutcome::Failed),
    };
    if audit(&state, &caller, &confirm, event, outcome)
        .await
        .is_err()
        || result.is_err()
    {
        return Err(ApiError::new(
            ErrorCode::ServiceUnavailable,
            "check the operation outcome before retrying",
        ));
    }
    Ok(json_response(json!({"status":event})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_invalid_grant_disables_all_execution() {
        for setting in [
            "",
            "backup,*",
            "rebuild-index,",
            "restart:*.service",
            "repair:any",
        ] {
            assert!(grants(setting).is_empty());
        }
        assert_eq!(
            grants("backup, rebuild-index,backup"),
            ["backup", "rebuild-index"]
        );
    }
}
