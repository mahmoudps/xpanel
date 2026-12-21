//! xWHM's view of the in-place migrations of this server: the runs the engine's journal records,
//! each with its steps, checks and per-account mapping, and the verification, rollback and cleanup
//! the agent runs as host jobs. Root only; the agent reads the root-only journal.

use std::collections::BTreeMap;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use serde_json::{Value, json};
use xpanel_core::ErrorCode;
use xpanel_db::NewAuditEntry;

use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, is_canonical_uuid, json_response, parse_json_object,
    reject_unknown_keys, xwhm::require_root_admin,
};
use crate::session::RequestMeta;

const RUNS: &str = "/api/server/inplace/runs";

fn run_id(id: &str) -> Result<(), ApiError> {
    if is_canonical_uuid(id) {
        Ok(())
    } else {
        Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "no migration run has this id",
        ))
    }
}

fn no_fields(body: &Bytes) -> Result<(), ApiError> {
    if parse_json_object(body)?.is_empty() {
        Ok(())
    } else {
        Err(ApiError::unchanged(
            ErrorCode::Validation,
            "this action takes no fields",
        ))
    }
}

/// `GET /api/server/inplace/runs`: every run, newest first; none on a server never migrated.
pub(crate) async fn runs(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        RUNS,
        "server.inplace.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/inplace/runs", None)
        .await?;
    Ok(json_response(res))
}

/// `GET /api/server/inplace/runs/{id}`: one run with its steps, checks and mapping report.
pub(crate) async fn run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let path = format!("{RUNS}/{id}");
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &path,
        "server.inplace.read",
    )
    .await?;
    run_id(&id)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/inplace/runs/{id}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

/// `POST /api/server/inplace/runs/{id}/verify`: the checks run again as a host job.
pub(crate) async fn verify(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = act_caller(&state, &headers, meta, &id, "verify").await?;
    no_fields(&body)?;
    act(&state, &caller, &id, "verify", json!({})).await
}

/// `POST /api/server/inplace/runs/{id}/rollback`: the old panel comes back and xPanel stops.
pub(crate) async fn rollback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = act_caller(&state, &headers, meta, &id, "rollback").await?;
    no_fields(&body)?;
    act(&state, &caller, &id, "rollback", json!({})).await
}

/// `POST /api/server/inplace/runs/{id}/cleanup`: `{dryRun: true}` lists what the cleanup removes
/// and changes nothing; `{dryRun: false}` removes the old panel as a host job.
pub(crate) async fn cleanup(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = act_caller(&state, &headers, meta, &id, "cleanup").await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["dryRun"], "cleanup")?;
    let Some(dry_run) = parsed.get("dryRun").and_then(Value::as_bool) else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "choose whether the cleanup is a dry run",
        ));
    };
    if dry_run {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/host/inplace/runs/{id}/cleanup"),
                Some(json!({ "dryRun": true })),
            )
            .await?;
        return Ok(json_response(res));
    }
    act(&state, &caller, &id, "cleanup", json!({ "dryRun": false })).await
}

async fn act_caller(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    id: &str,
    action: &str,
) -> Result<CallerContext, ApiError> {
    let path = format!("{RUNS}/{id}/{action}");
    let caller = require_root_admin(
        state,
        headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        "server.inplace.write",
    )
    .await?;
    run_id(id)?;
    Ok(caller)
}

/// Hands the action to the agent, which queues its job, and records the request.
async fn act(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    action: &str,
    body: Value,
) -> Result<Response, ApiError> {
    let res = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/host/inplace/runs/{id}/{action}"),
            Some(body),
        )
        .await;
    let mut detail = BTreeMap::new();
    if let Some(job) = res.as_ref().ok().and_then(|r| r["job"]["id"].as_str()) {
        detail.insert("jobId".to_owned(), json!(job));
    }
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: format!("server.inplace.{action}_requested"),
                target: format!("inplace-run:{id}"),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: None,
            },
            None,
        )
        .await;
    Ok(json_response(res?))
}
