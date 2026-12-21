//! Fixed xWHM operations. Only the reviewed parameters survive preparation.
//! The normal routes recheck the caller and compare revisions at execution.
use axum::body::to_bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};
use xpanel_core::ErrorCode;
use xpanel_db::repos::reindex::ReindexResult;

use crate::AppState;
use crate::routes::{ApiError, is_canonical_uuid};
use crate::session::{RequestMeta, parse_iso_ms};

const INDEX: &str = "/api/server/search-index/rebuild";
const RUNS: &str = "/api/backups/workspace/runs";
pub(super) const SERVICE: &str = "/api/server/service-manager/action";
const PREVIEW: &str = "/api/server/repair/preview";
const REPAIR: &str = "/api/server/repair/run";

#[derive(serde::Serialize)]
pub(super) struct Plan {
    pub path: &'static str,
    pub body: Value,
}

pub(super) fn valid(action: &str) -> bool {
    match action {
        "rebuild-index"
        | "backup"
        | "repair:dpkg-configure"
        | "repair:apt-fix-broken"
        | "repair:dnf-cache-refresh" => true,
        _ => matches!(action.split_once(':'), Some(("restart" | "enable" | "disable", unit))
            if unit.len() <= 128 && unit.ends_with(".service")
                && unit.as_bytes()[0].is_ascii_alphanumeric() && !unit.contains("..")
                && unit.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))),
    }
}

pub(super) fn unavailable() -> ApiError {
    ApiError::unchanged(ErrorCode::PreconditionFailed, "operation unavailable")
}

// A lost or malformed reply after dispatch does not mean that nothing changed.
pub(super) fn unverified() -> ApiError {
    ApiError::new(ErrorCode::ServiceUnavailable, "operation unavailable")
}

pub(super) async fn request(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    path: &'static str,
    body: Option<&Value>,
) -> Result<Value, ApiError> {
    let meta = meta.ok_or_else(unavailable)?;
    let method = if body.is_some() {
        Method::POST
    } else {
        Method::GET
    };
    let body = body
        .map(|v| v.as_object().ok_or_else(unavailable))
        .transpose()?;
    let fail = if body.is_some() && path != PREVIEW {
        unverified
    } else {
        unavailable
    };
    let response = crate::api_shell::send(state, &method, path, headers, Some(meta), body)
        .await
        .map_err(|_| fail())?;
    let expected = if path == RUNS && body.is_some() {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    if response.status() != expected {
        return Err(fail());
    }
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| fail())?;
    serde_json::from_slice(&bytes).map_err(|_| fail())
}

pub(super) fn revision(view: &Value) -> Result<&str, ApiError> {
    view["revision"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unavailable)
}

fn configured_backup(workspace: &Value) -> bool {
    let schedule = &workspace["schedule"];
    // An unsaved default would silently select every account. A run with
    // neither accounts nor control data would report success without a backup.
    let accounts = match &schedule["selectedAccounts"] {
        Value::String(all) if all == "all" => workspace["accounts"].as_array(),
        Value::Array(names) => Some(names),
        _ => None,
    };
    let destinations = workspace["destinations"].as_array();
    let enabled = schedule["destinationIds"].as_array().is_some_and(|ids| {
        ids.iter().all(|id| {
            id.is_string()
                && destinations.is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row["id"] == *id && row["enabled"] == true)
                })
        })
    });
    enabled
        && schedule["strictRetention"] == false
        && schedule["updatedAt"]
            .as_str()
            .and_then(parse_iso_ms)
            .is_some()
        && accounts.is_some_and(|rows| !rows.is_empty() || schedule["includeControl"] == true)
}

pub(super) fn service_allowed(view: &Value, verb: &str, unit: &str) -> bool {
    view["state"] == "read"
        && view["manage"] == true
        && view["units"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["unit"] == unit
                    && row["load"] == "loaded"
                    && match verb {
                        "restart" => row["restart"] == true,
                        "enable" => row["bootEditable"] == true && row["boot"] == "disabled",
                        "disable" => row["bootEditable"] == true && row["boot"] == "enabled",
                        _ => false,
                    }
            })
        })
}

fn safe_preview(view: &Value, repair_id: &str) -> bool {
    view["repairId"] == repair_id
        && view["state"] == "ready"
        && view["remove"].as_array().is_some_and(Vec::is_empty)
        && view["counts"]["remove"] == 0
}

pub(super) async fn prepare(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    action: &str,
) -> Result<(Plan, Value), ApiError> {
    if !valid(action) {
        return Err(unavailable());
    }
    let get = |path| request(state, headers, meta, path, None);
    let mut impact = Value::Null;
    let (path, body) = match action {
        "rebuild-index" => (INDEX, json!({})),
        "backup" => {
            let workspace = get("/api/backups/workspace").await?;
            if !configured_backup(&workspace) {
                return Err(unavailable());
            }
            let runs = get(RUNS).await?;
            let schedule = &workspace["schedule"];
            impact = json!({
                "accounts": schedule["selectedAccounts"].as_array().or_else(|| workspace["accounts"].as_array()).ok_or_else(unavailable)?.len(),
                "destinations": schedule["destinationIds"].as_array().ok_or_else(unavailable)?.len(),
                "control": schedule["includeControl"].as_bool().ok_or_else(unavailable)?,
            });
            (
                RUNS,
                json!({
                    "expectedRevision": revision(&workspace)?,
                    "expectedRunsRevision": revision(&runs)?,
                    "expectedScope": crate::workspace_views::backup_run_scope(&workspace),
                }),
            )
        }
        _ => {
            let (verb, target) = action.split_once(':').ok_or_else(unavailable)?;
            if verb == "repair" {
                let report = get("/api/server/repair/diagnostics").await?;
                if !report["diagnostics"].as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row["state"] == "problem"
                            && row["repair"]["kind"] == "job"
                            && row["repair"]["id"] == target
                            && row["repair"]["available"] == true
                    })
                }) {
                    return Err(unavailable());
                }
                let mut body =
                    json!({ "repairId": target, "expectedRevision": revision(&report)? });
                let preview = request(state, headers, meta, PREVIEW, Some(&body)).await?;
                if !safe_preview(&preview, target) {
                    return Err(unavailable());
                }
                body["expectedPlanRevision"] = json!(revision(&preview)?);
                impact = json!({
                    "install": preview["counts"]["install"].as_u64().ok_or_else(unavailable)?,
                    "configure": preview["counts"]["configure"].as_u64().ok_or_else(unavailable)?,
                });
                // Never grant acceptRemovals. The run repeats the preview and refuses new removals.
                (REPAIR, body)
            } else {
                let view = get("/api/server/service-manager").await?;
                if !service_allowed(&view, verb, target) {
                    return Err(unavailable());
                }
                (
                    SERVICE,
                    json!({
                        "action": verb, "unit": target, "expectedRevision": revision(&view)?,
                    }),
                )
            }
        }
    };
    Ok((Plan { path, body }, impact))
}

pub(super) async fn execute(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    plan: Plan,
) -> Result<&'static str, ApiError> {
    let response = request(state, headers, meta, plan.path, Some(&plan.body)).await?;
    outcome(&plan, &response)
}

pub(super) fn outcome(plan: &Plan, response: &Value) -> Result<&'static str, ApiError> {
    let job = &response["job"];
    let job_matches = |kind: &str, status: &str| {
        job["id"].as_str().is_some_and(is_canonical_uuid)
            && job["kind"] == kind
            && job["status"] == status
    };
    let result = match plan.path {
        INDEX => (response["ok"] == true
            && serde_json::from_value::<ReindexResult>(response["reindexed"].clone()).is_ok())
        .then_some("completed"),
        // The run goes on as a job; its page and the jobs list show how it ends.
        RUNS => (job_matches("backup.run", "running") || job_matches("backup.run", "queued"))
            .then_some("accepted"),
        SERVICE => {
            let action = plan.body["action"].as_str().ok_or_else(unverified)?;
            (response["action"] == action
                && response["unit"] == plan.body["unit"]
                && response["outcome"] == "submitted"
                && response["verificationRequired"] == true
                && job_matches(&format!("services.manager.{action}"), "succeeded"))
            .then_some("verify")
        }
        REPAIR => {
            let id = plan.body["repairId"].as_str().ok_or_else(unverified)?;
            (job_matches(&format!("repair.{id}"), "queued")
                && response["preview"]["revision"] == plan.body["expectedPlanRevision"]
                && safe_preview(&response["preview"], id))
            .then_some("accepted")
        }
        _ => None,
    };
    result.ok_or_else(unverified)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    #[test]
    fn grants_are_single_bounded_actions() {
        for id in [
            "rebuild-index",
            "backup",
            "restart:nginx.service",
            "enable:httpd.service",
            "disable:mysql.service",
            "repair:dpkg-configure",
            "repair:apt-fix-broken",
            "repair:dnf-cache-refresh",
        ] {
            assert!(valid(id), "{id}");
        }
        for id in [
            "",
            "*",
            "backup,rebuild-index",
            "reboot",
            "repair:rpmdb-rebuild",
            "restart:*",
            "restart:.service",
            "restart:x.timer",
            "restart:a:b.service",
            "restart:x/y.service",
            "restart:x..y.service",
            "restart:x;id.service",
            "restart:ç.service",
        ] {
            assert!(!valid(id), "{id}");
        }
        assert!(!valid(&format!("restart:{}.service", "x".repeat(121))));
    }

    #[test]
    fn backup_needs_a_saved_scope_and_real_revisions() {
        let mut view = json!({"schedule":{"selectedAccounts":"all","updatedAt":"","includeControl":false,"strictRetention":false,"destinationIds":[]},
            "accounts":[{"username":"example"}],"revision":"f".repeat(64)});
        assert!(!configured_backup(&view));
        view["schedule"]["updatedAt"] = json!("2026-01-01T00:00:00Z");
        assert!(configured_backup(&view));
        let scope = crate::workspace_views::backup_run_scope(&view);
        view["accounts"][0]["id"] = json!("replacement");
        assert_ne!(scope, crate::workspace_views::backup_run_scope(&view));
        view["schedule"]["strictRetention"] = json!(true);
        assert!(!configured_backup(&view));
        view["schedule"]["strictRetention"] = json!(false);
        view["schedule"]["destinationIds"] = json!(["absent"]);
        assert!(!configured_backup(&view));
        view["schedule"]["destinationIds"] = json!([]);
        view["schedule"]["selectedAccounts"] = json!([]);
        assert!(!configured_backup(&view));
        assert!(revision(&view).is_ok());
        assert!(revision(&json!({"revision":"g".repeat(64)})).is_err());
        assert!(revision(&json!({"revision":"ab"})).is_err());
    }

    #[test]
    fn service_requires_an_editable_observed_row_and_matching_success() {
        let unit = "nginx.service";
        let mut view = json!({"state":"read","manage":true,"units":[{"unit":unit,"load":"loaded",
            "restart":true,"bootEditable":true,"boot":"disabled"}]});
        assert!(service_allowed(&view, "restart", unit));
        assert!(service_allowed(&view, "enable", unit));
        assert!(!service_allowed(&view, "disable", unit));
        assert!(!service_allowed(&view, "restart", "httpd.service"));
        view["manage"] = json!(false);
        assert!(!service_allowed(&view, "restart", unit));
        let plan = Plan {
            path: SERVICE,
            body: json!({"action":"restart","unit":unit}),
        };
        let mut reply = json!({"action":"restart","unit":unit,"outcome":"submitted","verificationRequired":true,
            "job":{"id":ID,"kind":"services.manager.restart","status":"succeeded"}});
        assert_eq!(outcome(&plan, &reply).unwrap(), "verify");
        reply["unit"] = json!("httpd.service");
        assert!(outcome(&plan, &reply).is_err());
        reply["unit"] = json!(unit);
        reply["job"]["status"] = json!("failed");
        assert!(outcome(&plan, &reply).is_err());
    }

    #[test]
    fn repair_requires_matching_queued_job_and_no_removals() {
        let plan = Plan {
            path: REPAIR,
            body: json!({"repairId":"apt-fix-broken","expectedPlanRevision":"a".repeat(64)}),
        };
        let mut reply = json!({"job":{"id":ID,"kind":"repair.apt-fix-broken","status":"queued"},
            "preview":{"repairId":"apt-fix-broken","revision":"a".repeat(64),"state":"ready","counts":{"remove":0},"remove":[]}});
        assert_eq!(outcome(&plan, &reply).unwrap(), "accepted");
        assert!(!safe_preview(&reply["preview"], "dpkg-configure"));
        reply["preview"]["remove"] = json!(["example"]);
        assert!(outcome(&plan, &reply).is_err());
        reply["preview"]["remove"] = Value::Null;
        assert!(outcome(&plan, &reply).is_err());
    }

    #[test]
    fn a_success_status_alone_does_not_confirm_index_or_backup() {
        let index = Plan {
            path: INDEX,
            body: json!({}),
        };
        let counts = json!({"resellers":0,"plans":0,"accounts":0,"domains":0,"serviceUsers":0,"databases":0,"ftsEntries":0});
        assert_eq!(
            outcome(&index, &json!({"ok":true,"reindexed":counts})).unwrap(),
            "completed"
        );
        assert!(outcome(&index, &json!({"ok":true})).is_err());
        let backup = Plan {
            path: RUNS,
            body: json!({}),
        };
        let run = |id: &str, kind: &str, status: &str| json!({"job":{"id":id,"kind":kind,"status":status}});
        assert_eq!(
            outcome(&backup, &run(ID, "backup.run", "running")).unwrap(),
            "accepted"
        );
        for status in ["succeeded", "failed", "cancelled"] {
            assert!(outcome(&backup, &run(ID, "backup.run", status)).is_err());
        }
        assert!(outcome(&backup, &run("invalid", "backup.run", "running")).is_err());
        assert!(outcome(&backup, &run(ID, "backup.account", "running")).is_err());
    }
}
