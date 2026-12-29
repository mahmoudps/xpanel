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
use xpanel_os::validate::PHP_FROM_SOURCE;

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
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    agent_reply(state, caller, headers, res?, StatusCode::OK).await
}

/// The caller of the routes of a run's accounts: the engine, which runs `xwhmapi` as root on this
/// server. No session or token reaches them.
async fn engine_caller(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: &Method,
    id: &str,
    user: Option<&str>,
) -> Result<CallerContext, ApiError> {
    let path = match user {
        Some(user) => format!("{RUNS}/{id}/accounts/{user}"),
        None => format!("{RUNS}/{id}/accounts"),
    };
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

/// The sites are stopped while their accounts are put into state, and a build of PHP 5.4 takes
/// minutes to an hour. A conversion that needs it builds it before its stop; where it is not here,
/// the other version for its sites takes the place of each in `wanted`, and the line says so.
fn without_the_build(wanted: &mut BTreeSet<String>, observed: &Value) -> Option<String> {
    if observed["state"] != "read" || crate::server_php::fpm_installed(observed, PHP_FROM_SOURCE) {
        return None;
    }
    let mut line = None;
    for version in wanted.clone() {
        let Some(other) = crate::server_php::other_choice(observed, &version) else {
            continue;
        };
        wanted.remove(&version);
        wanted.insert(other.to_owned());
        line = Some(format!(
            "this server builds PHP {} itself, which would have kept the sites stopped for minutes to an hour, so those that ran on PHP {version} run on PHP {other}: install PHP {} under Software, PHP, then choose it for a site that needs it",
            PHP_FROM_SOURCE, PHP_FROM_SOURCE
        ));
    }
    line
}

/// `PUT /api/server/inplace/runs/{id}/accounts/{user}`: saves the account the run adopted in
/// xPanel's state through the import (`uid`, `home`, and `read`, the reader's plan file with the
/// certificates and their keys in `read.certificates`). Each PHP version its sites ran on that
/// this system builds is installed first; one that could not be installed refuses the account.
/// The host serves the account once [`accounts_apply`] applied it, and [`account_settle`] ends its
/// import. Answers the account's import record. For an account already saved, the same request
/// binds the certificates a stopped one left and changes nothing else.
pub(crate) async fn account_put(
    State(state): State<AppState>,
    Path((id, user)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::PUT, &id, Some(&user)).await?;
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
    let mut wanted: BTreeSet<String> = parsed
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
    let observed = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/php/manage", None)
        .await
        .unwrap_or(Value::Null);
    if let Some(line) = without_the_build(&mut wanted, &observed) {
        lacking.push((crate::transfer_runs::PHP_VERSION, line));
    }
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
    let saved = match res {
        Ok(res) if res["cpanelImport"]["state"] == "imported" => Ok(res["cpanelImport"].clone()),
        Ok(res) => {
            let rid = res["cpanelImport"]["id"].as_str().unwrap_or_default();
            crate::cpanel_imports::inplace::certificates(&state, &caller, rid, &pairs).await
        }
        Err(err) => Err(err),
    };
    // The account may be saved all the same: the next request goes on from there.
    let kept = || crate::cpanel_imports::inplace::find(&state.store, &id, &user);
    if let Some(rid) = (kept().ok().flatten()).and_then(|r| r["id"].as_str().map(str::to_owned)) {
        crate::cpanel_imports::stop(&rid);
    }
    saved?;
    let kept = kept().map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "cpanelImport": kept })))
}

/// `POST /api/server/inplace/runs/{id}/accounts`: applies to the host in one go what the run saved
/// in xPanel's state or took out of it. `users` names the accounts saved since: what the host does
/// not take of one of them is a refusal that names it.
pub(crate) async fn accounts_apply(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::POST, &id, None).await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["users"], "the accounts to apply")?;
    let users: Vec<String> = parsed
        .get("users")
        .and_then(|u| serde_json::from_value(u.clone()).ok())
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "users is a list of names"))?;
    let store = state.store.clone();
    let accounts = tokio::task::spawn_blocking(move || {
        crate::cpanel_imports::inplace::accounts(&store, &id, &users)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "the import records are busy"))?
    .map_err(ApiError::from_xpanel)?;
    let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let applied = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/state/apply",
            Some(json!({ "accountIds": ids })),
        )
        .await?;
    let refused = crate::cpanel_imports::inplace::not_served(&accounts, &applied);
    if !refused.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            refused.join("; "),
        ));
    }
    Ok(json_response(json!({ "applied": ids.len() })))
}

/// `POST /api/server/inplace/runs/{id}/accounts/{user}`: ends the import of an account the host
/// serves: its leech protection, its webmail data and its suspension, which the next
/// [`accounts_apply`] brings to the host. Answers the account's import record with its mapping
/// (`result.mapping`); once ended, the same request answers it as it is.
pub(crate) async fn account_settle(
    State(state): State<AppState>,
    Path((id, user)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::POST, &id, Some(&user)).await?;
    if !body.is_empty() {
        no_fields(&body)?;
    }
    let rec = crate::cpanel_imports::inplace::find(&state.store, &id, &user)
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::NotFound,
                "the run put no such account into state",
            )
        })?;
    if rec["state"] == "imported" {
        return Ok(json_response(json!({ "cpanelImport": rec })));
    }
    let rid = rec["id"].as_str().unwrap_or_default();
    let done = crate::cpanel_imports::inplace::finish(&state, &caller, rid).await?;
    Ok(json_response(json!({ "cpanelImport": done })))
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
/// where they are; the host stops serving the account as xPanel's with the next
/// [`accounts_apply`]. Without such an account nothing changes.
pub(crate) async fn account_delete(
    State(state): State<AppState>,
    Path((id, user)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = engine_caller(&state, &headers, meta, &Method::DELETE, &id, Some(&user)).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversion_builds_no_php_while_the_sites_are_stopped() {
        let host = |installed: &[&str]| {
            let rows = installed.iter();
            let rows = rows.map(|v| json!({ "version": v, "fpmInstalled": true }));
            json!({ "state": "read", "installable": ["5.6", "8.4", "5.4"],
                    "versions": rows.collect::<Vec<_>>() })
        };
        let asked = |observed: &Value| {
            let mut wanted: BTreeSet<String> = ["5.4", "7.4"].map(str::to_owned).into();
            let line = without_the_build(&mut wanted, observed);
            (wanted.into_iter().collect::<Vec<_>>().join(" "), line)
        };
        let (wanted, line) = asked(&host(&["8.3"]));
        assert_eq!(wanted, "5.6 7.4");
        assert!(line.unwrap().contains("run on PHP 5.6: install PHP 5.4"));
        // Built before the stop, or a host that could not be read: nothing changes.
        assert_eq!(asked(&host(&["5.4", "8.3"])), ("5.4 7.4".to_owned(), None));
        assert_eq!(asked(&Value::Null), ("5.4 7.4".to_owned(), None));
    }
}
