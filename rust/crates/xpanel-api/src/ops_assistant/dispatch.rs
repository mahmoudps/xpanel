//! An interactive command retains its session. An unattended rule has only
//! the granting principal's ID and a fixed set of agent operations.
use super::{
    actions::{self, unavailable, unverified},
    conflict, insights, inverse,
    ledger::Undo,
    native,
};
use crate::{
    AppState,
    routes::ApiError,
    session::{RequestMeta, parse_iso_ms, sha256_hex},
};
use axum::http::{HeaderMap, Method};
use serde::Serialize;
use serde_json::{Value, json};
use xpanel_state::AccountLogSettings;

#[derive(Clone, Copy)]
pub(super) struct Actor<'a> {
    pub principal: &'a str,
    pub owner: Option<&'a str>,
    pub locale: xpanel_core::Locale,
    pub name: &'a str,
    pub web: Option<(&'a HeaderMap, &'a RequestMeta)>,
}
impl Actor<'_> {
    fn session(&self) -> Result<(&HeaderMap, &RequestMeta), ApiError> {
        self.web.ok_or_else(unavailable)
    }
}

#[derive(Serialize)]
pub(super) enum Plan {
    Routed(actions::Plan),
    Native(Value),
    Insight,
    Hermes(Vec<(String, super::Mode, u64)>),
    Archive {
        before: Value,
        after: Value,
    },
    Local(String),
    Maintenance {
        path: &'static str,
        scope: String,
        restore: Option<String>,
    },
    Read,
}

impl Plan {
    pub fn digest(&self) -> Result<String, ApiError> {
        Ok(sha256_hex(
            &serde_json::to_string(self).map_err(|_| unavailable())?,
        ))
    }
}
pub(super) struct ResultData {
    pub status: &'static str,
    pub metrics: Value,
    pub advice: Option<super::delegation::Advice>,
    pub rollback: Option<Undo>,
}

const LOG_DEFAULTS: &str = "log-rotation.json";

fn defaults(state: &AppState) -> Result<Value, ApiError> {
    let value = state
        .store
        .server_settings()
        .read_or_default(
            LOG_DEFAULTS,
            json!({"archive":true,"removePreviousMonthArchive":false,"retentionDays":30}),
        )
        .map_err(|_| unavailable())?;
    let parsed: AccountLogSettings =
        serde_json::from_value(value.clone()).map_err(|_| unavailable())?;
    if json!(parsed) != value {
        return Err(unavailable());
    }
    Ok(value)
}

fn archive_plan(state: &AppState, undo: Option<&Value>) -> Result<(Plan, Value), ApiError> {
    let before = defaults(state)?;
    let preserve = json!({"archive":true,"removePreviousMonthArchive":false,"retentionDays":null});
    let after = match undo {
        Some(snapshot) if before == preserve => snapshot.clone(),
        Some(_) => return Err(conflict()),
        None => preserve,
    };
    if before == after {
        return Err(unavailable());
    }
    let _: AccountLogSettings = serde_json::from_value(after.clone()).map_err(|_| unavailable())?;
    let impact = json!({"archive":u8::from(after["archive"]==true),"retentionDays":after["retentionDays"].as_u64().unwrap_or(0),"removePrevious":u8::from(after["removePreviousMonthArchive"]==true)});
    Ok((Plan::Archive { before, after }, impact))
}

pub(super) async fn host(
    state: &AppState,
    actor: &Actor<'_>,
    path: &'static str,
    body: Option<Value>,
) -> Result<Value, ApiError> {
    let method = if body.is_some() {
        Method::POST
    } else {
        Method::GET
    };
    state
        .agent
        .call_json(method, path, Some(actor.principal), body)
        .await
        .map_err(|_| unavailable())
}

pub(super) async fn prepare(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
    undo: Option<&Value>,
) -> Result<(Plan, Value), ApiError> {
    if action == "hermes-review" {
        let grants = super::delegation::grants(state, &super::Ledger::load(state).await?);
        let impact = json!({"actions":grants.len()});
        return Ok((Plan::Hermes(grants), impact));
    }
    if insights::valid(action) {
        return Ok((Plan::Insight, Value::Null));
    }
    if native::module(action).is_some() {
        if actor.web.is_none() {
            let (plan, impact) = native::worker_prepare(state, actor, action).await?;
            return Ok((Plan::Native(plan), impact));
        }
        let (headers, meta) = actor.session()?;
        let (plan, impact) = if let Some(original) = undo {
            if !native::reversible_traffic(action) {
                return Err(unavailable());
            }
            native::prepare_restore(state, headers, meta, action, original).await?
        } else {
            native::prepare(state, headers, meta, action).await?
        };
        return Ok((Plan::Native(plan), impact));
    }
    match action {
        "archive-logs" => archive_plan(state, undo),
        "panel-certificate" | "verify-archive" | "linux-health" => Ok((Plan::Read, Value::Null)),
        "renew-panel-tls" | "quarantine-temp" => {
            let restore = undo
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(unavailable))
                .transpose()?;
            let tls = action == "renew-panel-tls";
            let path = if tls {
                "/host/ops/renew-panel-tls"
            } else {
                "/host/ops/quarantine-temp"
            };
            let view = host(state, actor, path, Some(json!({"restore":restore}))).await?;
            let scope = actions::revision(&view)?.to_owned();
            let impact = if tls {
                json!({"expiresAt":view["expiresAt"].as_i64().ok_or_else(unavailable)?})
            } else {
                json!({"ageDays":view["ageDays"].as_u64().ok_or_else(unavailable)?,"bytes":view["bytes"].as_u64().ok_or_else(unavailable)?})
            };
            Ok((
                Plan::Maintenance {
                    path,
                    scope,
                    restore,
                },
                impact,
            ))
        }
        "local-backup" => {
            let view = host(state, actor, "/host/backups/local", None).await?;
            let count = view["accounts"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(unavailable)?;
            Ok((
                Plan::Local(actions::revision(&view)?.to_owned()),
                json!({"accounts":count}),
            ))
        }
        _ => {
            let (plan, impact) = if let Some(unit) = action.strip_prefix("restart:")
                && actor.web.is_none()
            {
                let view = host(state, actor, "/host/service-manager", None).await?;
                if !failed_service(&view, unit) {
                    return Err(unavailable());
                }
                (
                    actions::Plan {
                        path: actions::SERVICE,
                        body: json!({"action":"restart","unit":unit,"expectedRevision":actions::revision(&view)?}),
                    },
                    Value::Null,
                )
            } else {
                let (headers, meta) = actor.session()?;
                actions::prepare(state, headers, Some(meta), action).await?
            };
            if let Some(snapshot) = undo
                && plan.body["expectedRevision"] != *snapshot
            {
                return Err(conflict());
            }
            Ok((Plan::Routed(plan), impact))
        }
    }
}

pub(super) fn failed_service(view: &Value, unit: &str) -> bool {
    actions::service_allowed(view, "restart", unit)
        && view["units"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["unit"] == unit && r["active"] == "failed" && r["boot"] == "enabled")
        })
}

pub(super) fn panel_certificate(view: &Value) -> Result<Value, ApiError> {
    let at = view["observedAt"]
        .as_str()
        .and_then(parse_iso_ms)
        .ok_or_else(unavailable)?
        / 1000;
    if !(0..=300).contains(&(super::now() - at)) {
        return Err(unavailable());
    }
    let panel = view["endpoints"]
        .as_array()
        .and_then(|r| {
            r.iter()
                .find(|p| p["id"] == "panel" && p["state"] == "observed")
        })
        .ok_or_else(unavailable)?;
    let expires = panel["certificate"]["notAfter"]
        .as_str()
        .and_then(parse_iso_ms)
        .ok_or_else(unavailable)?
        / 1000;
    let ports = panel["ports"].as_array().ok_or_else(unavailable)?;
    let warnings = panel["warnings"].as_array().ok_or_else(unavailable)?;
    let mut mask = 0;
    for (i, p) in [2083, 2087, 2096].iter().enumerate() {
        if ports.contains(&json!(p)) {
            mask |= 1 << i
        }
    }
    if mask == 0 {
        return Err(unavailable());
    }
    Ok(json!({"expiresAt":expires,"ports":ports.len(),"warnings":warnings.len(),"listeners":mask}))
}

pub(super) async fn execute(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
    plan: Plan,
) -> Result<ResultData, ApiError> {
    let mut rollback = None;
    let mut advice = None;
    let (status, metrics) = match plan {
        Plan::Hermes(grants) => {
            let reply = super::delegation::analyze(state, actor, grants).await?;
            let status = if reply.problem.is_some() {
                "unavailable"
            } else {
                "completed"
            };
            advice = Some(reply);
            (status, json!({}))
        }
        Plan::Read if action == "linux-health" => (
            "completed",
            super::hermes::host_metrics(&host(state, actor, "/host/ops/health", None).await?)?,
        ),
        Plan::Insight => ("completed", insights::run(state, actor, action).await?),
        Plan::Read if action == "panel-certificate" => (
            "completed",
            panel_certificate(&host(state, actor, "/host/services/certificates", None).await?)?,
        ),
        Plan::Read => {
            let reply = host(state, actor, "/host/backups/verify", Some(json!({}))).await?;
            if !["archives", "files", "directories", "links", "bytesRead"]
                .iter()
                .all(|k| reply[*k].is_u64())
                || reply["archives"] != 1
            {
                return Err(unavailable());
            }
            ("completed", reply)
        }
        Plan::Maintenance {
            path,
            scope,
            restore,
        } => {
            let reply = host(
                state,
                actor,
                path,
                Some(json!({"expected":scope,"restore":restore})),
            )
            .await?;
            if action == "renew-panel-tls" {
                if reply["submitted"] != true {
                    return Err(unverified());
                }
                ("verify", json!({}))
            } else {
                if reply["revision"] != scope || reply["moved"] != true {
                    return Err(unverified());
                }
                rollback = Some(Undo {
                    action: action.to_owned(),
                    snapshot: json!(scope),
                });
                (
                    "completed",
                    json!({"bytes":reply["bytes"].as_u64().ok_or_else(unverified)?}),
                )
            }
        }
        Plan::Local(digest) => {
            let reply = host(
                state,
                actor,
                "/host/backups/local",
                Some(json!({"expectedScope":digest})),
            )
            .await?;
            if reply["state"] != "succeeded"
                || !reply["runId"]
                    .as_str()
                    .is_some_and(crate::routes::is_canonical_uuid)
            {
                return Err(unverified());
            }
            ("completed", json!({}))
        }
        Plan::Archive { before, after } => {
            let st = state.clone();
            let snapshot = before.clone();
            tokio::task::spawn_blocking(move || {
                let mut lease = st.store.acquire_writer_lease().map_err(|_| unavailable())?;
                if defaults(&st)? != before {
                    return Err(conflict());
                }
                st.store
                    .server_settings()
                    .write_json_under(&mut lease, LOG_DEFAULTS, &after)
                    .map_err(|_| unverified())?;
                if defaults(&st)? != after {
                    return Err(unverified());
                }
                Ok(())
            })
            .await
            .map_err(|_| unverified())??;
            rollback = Some(Undo {
                action: action.to_owned(),
                snapshot,
            });
            ("completed", json!({}))
        }
        Plan::Native(value) if actor.web.is_none() => {
            native::worker_execute(state, actor, action, &value).await?
        }
        Plan::Native(value) => {
            let (headers, meta) = actor.session()?;
            let done = native::execute(state, headers, meta, action, &value).await?;
            if native::reversible_traffic(action) && value.get("restore").is_none() {
                rollback = Some(Undo {
                    action: action.to_owned(),
                    snapshot: value,
                })
            }
            done
        }
        Plan::Routed(plan) => {
            let Some((headers, meta)) = actor.web else {
                if plan.path != actions::SERVICE || plan.body["action"] != "restart" {
                    return Err(unavailable());
                }
                let reply = host(
                    state,
                    actor,
                    "/host/service-manager/action",
                    Some(plan.body.clone()),
                )
                .await?;
                return Ok(ResultData {
                    status: actions::outcome(&plan, &reply)?,
                    metrics: json!({}),
                    rollback: None,
                    advice: None,
                });
            };
            let status = actions::execute(state, headers, Some(meta), plan).await?;
            if let Some(reverse) = inverse(action)
                && let Some((verb, unit)) = reverse.split_once(':')
                && let Ok(view) = actions::request(
                    state,
                    headers,
                    Some(meta),
                    "/api/server/service-manager",
                    None,
                )
                .await
                && actions::service_allowed(&view, verb, unit)
                && let Ok(revision) = actions::revision(&view)
            {
                rollback = Some(Undo {
                    action: reverse,
                    snapshot: json!(revision),
                })
            }
            (status, json!({}))
        }
    };
    if !metrics
        .as_object()
        .is_some_and(|m| m.len() <= 40 && m.values().all(Value::is_number))
    {
        return Err(unverified());
    }
    Ok(ResultData {
        status,
        metrics,
        advice,
        rollback,
    })
}
