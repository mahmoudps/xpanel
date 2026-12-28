//! xWHM's view of the in-place migrations of this server: the runs the engine's journal records,
//! each with its steps, checks and per-account mapping, and the verification, rollback and cleanup
//! the agent runs as host jobs. Root only; the agent reads the root-only journal.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};
use xpanel_core::ErrorCode;
use xpanel_db::NewAuditEntry;

use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, agent_reply, is_canonical_uuid, json_response, parse_json_object,
    reader_locale, reject_unknown_keys, translate_texts, xwhm::require_root_admin,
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

/// `GET /api/server/inplace/runs/{id}`: one run with its warnings, steps, checks and mapping report.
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/inplace/runs/{id}"),
            None,
        )
        .await?;
    translate_texts(&mut res, &["message", "detail"], reader_locale(&headers));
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
    act(&state, &caller, &headers, &id, "verify", json!({})).await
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
    act(&state, &caller, &headers, &id, "rollback", json!({})).await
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
        let mut res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/host/inplace/runs/{id}/cleanup"),
                Some(json!({ "dryRun": true })),
            )
            .await?;
        translate_texts(&mut res, &["message"], reader_locale(&headers));
        return Ok(json_response(res));
    }
    act(
        &state,
        &caller,
        &headers,
        &id,
        "cleanup",
        json!({ "dryRun": false }),
    )
    .await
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
    headers: &HeaderMap,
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
    agent_reply(state, caller, headers, res?, StatusCode::OK).await
}

/// The caller of an account's state routes: the engine, which runs `xwhmapi` as root on this
/// server. No session or token reaches them.
async fn engine_caller(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: &Method,
    id: &str,
    user: &str,
) -> Result<CallerContext, ApiError> {
    let path = format!("{RUNS}/{id}/accounts/{user}");
    let caller = require_root_admin(
        state,
        headers,
        meta.as_deref(),
        method,
        &path,
        "server.inplace.write",
    )
    .await?;
    if !caller.cli_peer || !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "only this server's own command line, as root, does this",
        ));
    }
    run_id(id)?;
    Ok(caller)
}

/// `PUT /api/server/inplace/runs/{id}/accounts/{user}`: puts the account the run adopted into
/// xPanel's state through the import (`uid`, `home`, and `read`, the reader's plan file with the
/// certificates and their keys in `read.certificates`), applies it to the host and runs the
/// import's host steps without its restore. Each PHP version its sites ran on that this system
/// builds is installed first; one that could not be installed refuses the account. Answers the
/// account's import record with its mapping (`result.mapping`). Once the account is in state, the
/// same request answers the record as it is.
pub(crate) async fn account_put(
    State(state): State<AppState>,
    Path((id, user)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::PUT, &id, &user).await?;
    let mut parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["uid", "home", "read"], "the account's state")?;
    let pairs = certificate_pairs(&mut parsed)?;
    let store = state.store.clone();
    let (run, name) = (id.clone(), user.clone());
    let found = tokio::task::spawn_blocking(move || {
        crate::cpanel_imports::inplace::find(&store, &run, &name)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "the import records are busy"))?
    .map_err(ApiError::from_xpanel)?;
    if let Some(rec) = found.filter(|r| r["state"] == "imported") {
        return Ok(json_response(json!({ "cpanelImport": rec })));
    }
    // Before the import settles each site on a version this host runs.
    let wanted: BTreeSet<String> = parsed
        .get("read")
        .map(|read| &read["plan"]["domains"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| d["phpVersion"].as_str())
        .map(str::to_owned)
        .collect();
    let extensions = parsed
        .get("read")
        .map(|read| read["plan"]["phpExtensions"].clone())
        .unwrap_or_default();
    let (mut missing, mut lacking) = (Vec::new(), Vec::new());
    for php in
        crate::transfer_runs::install_php_versions(&state, &caller, &wanted, &extensions, None)
            .await
    {
        match php.missing {
            // The sites answer without an extension as far as they do not call it.
            Some(line) if php.code == crate::transfer_runs::PHP_EXTENSIONS => {
                lacking.push((php.code, line));
            }
            other => missing.extend(other),
        }
    }
    if let Some(read) = parsed.get_mut("read") {
        crate::cpanel_imports::review_lines(read, lacking);
        crate::cpanel_imports::password_warning(&state.store, read)
            .map_err(ApiError::from_xpanel)?;
    }
    if !missing.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            format!("{}; the account was not put into state", missing.join("; ")),
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "transfers.inplace_imports.import",
            json!({ "run": id, "user": user, "body": parsed }),
        )
        .await;
    let res = match res {
        Ok(res) => res,
        Err(err) => {
            // The account may be in state while the host did not apply it: the next request goes on.
            if let Some(rec) = crate::cpanel_imports::inplace::find(&state.store, &id, &user)
                .ok()
                .flatten()
                && let Some(rid) = rec["id"].as_str()
            {
                crate::cpanel_imports::stop(rid);
            }
            return Err(err);
        }
    };
    let rec = &res["cpanelImport"];
    if rec["state"] == "imported" {
        return Ok(json_response(json!({ "cpanelImport": rec })));
    }
    let rid = rec["id"].as_str().unwrap_or_default().to_owned();
    let fresh = res["resumed"] != true;
    match crate::cpanel_imports::inplace::finish(&state, &caller, &rid, fresh, &pairs).await {
        Ok(done) => Ok(json_response(json!({ "cpanelImport": done }))),
        Err(err) => {
            crate::cpanel_imports::stop(&rid);
            Err(err)
        }
    }
}

/// Takes the certificates with their keys (`{domain, fullchainPem, privateKeyPem}` each) out of
/// the reader's answer: they go to the host's certificate store only, never into the record.
fn certificate_pairs(parsed: &mut Map<String, Value>) -> Result<Vec<Value>, ApiError> {
    let Some(read) = parsed.get_mut("read").and_then(Value::as_object_mut) else {
        return Ok(Vec::new());
    };
    let pairs = match read.remove("certificates") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(pairs)) => pairs,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "read.certificates is a list",
            ));
        }
    };
    let keys = ["domain", "fullchainPem", "privateKeyPem"];
    for pair in &pairs {
        let whole = pair.as_object().is_some_and(|o| {
            o.len() == keys.len() && keys.iter().all(|k| o.get(*k).is_some_and(Value::is_string))
        });
        if !whole {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "each certificate is its domain, fullchainPem and privateKeyPem",
            ));
        }
    }
    Ok(pairs)
}

/// `DELETE /api/server/inplace/runs/{id}/accounts/{user}`: takes the account the run put into
/// xPanel's state out of it again, as the run's rollback does. Its files, mail and databases stay
/// where they are; the host stops serving the account as xPanel's. Without such an account
/// nothing changes.
pub(crate) async fn account_delete(
    State(state): State<AppState>,
    Path((id, user)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::DELETE, &id, &user).await?;
    if !body.is_empty() {
        no_fields(&body)?;
    }
    let res = state
        .store_mutate(
            &caller,
            "transfers.inplace_imports.forget",
            json!({ "run": id, "user": user }),
        )
        .await?;
    Ok(json_response(res))
}
