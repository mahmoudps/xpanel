//! Root's site software offer (`/api/server/site-software`): which applications of the signed
//! catalog account owners may install. The agent keeps and verifies the signed catalog and the
//! release store (`/host/site-software`); only applications of the verified catalog can be
//! offered, and withdrawing never needs the catalog.
//!
//! Installs, updates, rollbacks and removals run on the agent as the account
//! (`site_applications`), each as a job the request starts. The database a release asks for is
//! desired state, so it is created here through the normal database path before the agent
//! renders the application's config, purged when the install did not happen, and moved to the
//! trash when its application is removed, once the job says so.

use std::time::Duration;

use axum::http::Method;
use base64::Engine as _;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::server_settings::revision_of;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const FILE: &str = "site-software.json";
const MAX_OFFERED: usize = 64;
/// How often the job of a change is read until it ends, and how many times at most: changes
/// run one at a time on a server, so a job may wait behind others.
const JOB_READ_INTERVAL: Duration = Duration::from_secs(2);
const JOB_READS: u32 = 3600;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn is_application_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// At most 64 distinct application ids, sorted.
fn parse_offered(raw: &Value) -> Option<Vec<String>> {
    let list = raw.as_array().filter(|l| l.len() <= MAX_OFFERED)?;
    let mut ids: Vec<String> = list
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| is_application_id(s))
                .map(str::to_owned)
        })
        .collect::<Option<_>>()?;
    ids.sort();
    ids.dedup();
    (ids.len() == list.len()).then_some(ids)
}

/// The saved record `{ version: 1, offered, updatedAt }` with `offered` already sorted.
fn parse_saved(raw: &Value) -> Option<Vec<String>> {
    let obj = raw.as_object().filter(|o| {
        o.len() == 3
            && o.get("version") == Some(&json!(1))
            && o.get("updatedAt").is_some_and(Value::is_string)
    })?;
    let offered = parse_offered(obj.get("offered")?)?;
    (json!(offered) == obj["offered"]).then_some(offered)
}

/// The `offer` part of `SiteSoftwareView`.
pub(crate) fn offer_view(store: &StateStore) -> Result<Value> {
    let raw = store.server_settings().read_value_if_exists(FILE)?;
    let saved = raw.as_ref().map(parse_saved);
    let (state, offered) = match &saved {
        None => ("default", Some(Vec::new())),
        Some(Some(ids)) => ("saved", Some(ids.clone())),
        Some(None) => ("invalid", None),
    };
    Ok(json!({
        "state": state,
        "offered": offered,
        "updatedAt": if state == "saved" { raw.as_ref().map_or(Value::Null, |r| r["updatedAt"].clone()) } else { Value::Null },
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
    }))
}

fn is_text(v: &Value, max: usize) -> bool {
    v.is_null()
        || v.as_str().is_some_and(|s| {
            s.len() <= max
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._:+-".contains(&b))
        })
}

fn is_version(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let parts: Vec<&str> = s.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| (1..=6).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The agent's `{ trust, catalog }`, re-checked field by field; anything else reads as unavailable.
pub(crate) fn read_host(v: &Value) -> Option<Value> {
    let (trust, catalog) = (v.get("trust")?, v.get("catalog")?);
    let keys = trust["keyIds"].as_array().filter(|k| {
        k.len() <= 8
            && k.iter().all(|id| {
                id.as_str().is_some_and(|s| {
                    (1..=64).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            })
    })?;
    let apps = catalog["applications"]
        .as_array()
        .filter(|a| a.len() <= 64)?;
    let apps_ok = apps.iter().all(|a| {
        let versions = a["versions"]
            .as_array()
            .filter(|v| v.len() <= 8 && v.iter().all(is_version));
        a["id"].as_str().is_some_and(is_application_id)
            && a["name"].as_str().is_some_and(|n| n.chars().count() <= 120)
            && versions.is_some_and(|vs| {
                a["stored"]
                    .as_array()
                    .is_some_and(|st| st.iter().all(|s| vs.contains(s)))
            })
    });
    let revision_ok = catalog["revision"].is_null()
        || catalog["revision"]
            .as_str()
            .is_some_and(crate::mail_filters::is_revision);
    let ok = matches!(
        trust["state"].as_str(),
        Some("configured" | "missing" | "invalid")
    ) && is_text(&trust["reason"], 64)
        && matches!(catalog["state"].as_str(), Some("read" | "unavailable"))
        && is_text(&catalog["reason"], 64)
        && is_text(&catalog["keyId"], 64)
        && (catalog["sequence"].is_null() || catalog["sequence"].is_u64())
        && is_text(&catalog["issuedAt"], 32)
        && is_text(&catalog["expiresAt"], 32)
        && revision_ok
        && apps_ok;
    ok.then(|| {
        json!({
            "trust": { "state": trust["state"], "keyIds": keys, "reason": trust["reason"] },
            "catalog": {
                "state": catalog["state"], "reason": catalog["reason"], "keyId": catalog["keyId"],
                "sequence": catalog["sequence"], "issuedAt": catalog["issuedAt"],
                "expiresAt": catalog["expiresAt"], "revision": catalog["revision"],
                "applications": apps.iter().map(|a| json!({
                    "id": a["id"], "name": a["name"], "versions": a["versions"], "stored": a["stored"],
                })).collect::<Vec<_>>(),
            },
        })
    })
}

/// The ids of a read catalog, or `None` when the catalog is not verified.
pub(crate) fn catalog_ids(host: Option<&Value>) -> Value {
    host.filter(|h| h["catalog"]["state"] == "read")
        .map_or(Value::Null, |h| {
            json!(
                h["catalog"]["applications"]
                    .as_array()
                    .map(|a| a.iter().map(|x| x["id"].clone()).collect::<Vec<_>>())
                    .unwrap_or_default()
            )
        })
}

/// `SiteSoftwareView`: the host's trust and catalog (null when the agent could not answer),
/// what can run, and root's offer.
pub(crate) fn compose(offer: Value, host: Option<Value>) -> Value {
    let trusted = host
        .as_ref()
        .is_some_and(|h| h["trust"]["state"] == "configured");
    let read = host
        .as_ref()
        .is_some_and(|h| h["catalog"]["state"] == "read");
    json!({
        "host": host,
        "actions": { "importCatalog": trusted, "uploadRelease": read, "runJobs": read },
        "offer": offer,
    })
}

/// `PUT /api/server/site-software`: `offer` is the request body, exactly `offered` and
/// `expectedRevision`; `catalog` lists the ids of the verified signed catalog the route read
/// from the agent (null when unverified). Only those can be added.
pub(crate) fn put(store: &StateStore, payload: &Value) -> Result<Value> {
    let obj = payload["offer"]
        .as_object()
        .filter(|o| o.len() == 2 && o.contains_key("offered") && o.contains_key("expectedRevision"))
        .ok_or_else(|| invalid("exactly offered and expectedRevision are required"))?;
    let expected = obj["expectedRevision"]
        .as_str()
        .filter(|r| crate::mail_filters::is_revision(r))
        .ok_or_else(|| invalid("the observed revision is required"))?;
    let offered = parse_offered(&obj["offered"])
        .ok_or_else(|| invalid("offered lists at most 64 distinct application ids"))?;
    let ext = store.server_settings();
    let raw = ext.read_value_if_exists(FILE)?;
    if revision_of(raw.as_ref().unwrap_or(&Value::Null)) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the site software offer changed since it was read; reload before saving",
        ));
    }
    let before = raw.as_ref().and_then(parse_saved).unwrap_or_default();
    let catalog = payload["catalog"].as_array();
    if offered
        .iter()
        .any(|id| !before.contains(id) && !catalog.is_some_and(|c| c.contains(&json!(id))))
    {
        return Err(XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "only applications of the verified signed catalog can be offered",
            [("reason".to_owned(), json!("application_not_in_catalog"))].into(),
        ));
    }
    let next =
        json!({ "version": 1, "offered": offered, "updatedAt": xpanel_state::now_iso_utc() });
    ext.write_json(FILE, &next)?;
    if ext.read_value_if_exists(FILE)?.as_ref() != Some(&next) {
        return Err(XpanelError::with_detail(
            ErrorCode::ServiceUnavailable,
            "the saved offer could not be verified",
            [("stateChanged".to_owned(), json!(true))].into(),
        ));
    }
    offer_view(store)
}

/// The ids root offers to account owners; none when the saved offer cannot be verified.
pub(crate) async fn offered(state: &AppState) -> std::result::Result<Vec<String>, ApiError> {
    let offer = state
        .store_read("server.site_software.get", json!({}))
        .await?;
    Ok(offer["offered"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// Keeps only the offered applications of an account's applications view.
pub(crate) fn keep_offered(view: &mut Value, offered: &[String]) {
    if let Some(apps) = view["catalog"]["applications"].as_array_mut() {
        apps.retain(|a| {
            a["id"]
                .as_str()
                .is_some_and(|id| offered.iter().any(|o| o == id))
        });
    }
}

fn database_names(v: &Value) -> Option<(String, String)> {
    Some((
        v["name"].as_str()?.to_owned(),
        v["user"].as_str()?.to_owned(),
    ))
}

async fn application_database(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    account_id: &str,
    (name, user): &(String, String),
    auth_string: Option<String>,
) -> std::result::Result<Value, ApiError> {
    let mut params =
        json!({ "accountId": account_id, "action": action, "name": name, "user": user });
    if let Some(a) = auth_string {
        params["authString"] = json!(a);
    }
    state
        .store_mutate(caller, "databases.application", params)
        .await
}

/// Starts one application change on the agent at `agent_path`, which answers its job. When the
/// release asks for a database, the agent names it; it is created here with a generated password
/// that only the agent's request body carries, and purged again when the change did not happen.
/// A removal moves the database it returns to the trash.
pub(crate) async fn run_job(
    state: &AppState,
    caller: &CallerContext,
    agent_path: &str,
    body: Value,
) -> std::result::Result<Value, ApiError> {
    let removal = body["action"] == "remove";
    let first = state
        .forward_agent_json(Some(caller), Method::POST, agent_path, Some(body.clone()))
        .await;
    let (reply, created) = match first {
        Ok(r) => (r, None),
        Err(e) if e.detail.get("reason") == Some(&json!("application_database_required")) => {
            let account_id = e
                .detail
                .get("accountId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let names = e.detail.get("database").and_then(database_names);
            let (Some(account_id), Some(names)) = (account_id, names) else {
                return Err(e);
            };
            let mut raw = [0u8; 24];
            rand::RngExt::fill(&mut rand::rng(), &mut raw[..]);
            let password = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
            let hash = xpanel_os::db::mysql_native_password_hash(&password)?;
            application_database(state, caller, "create", &account_id, &names, Some(hash)).await?;
            let mut body = body;
            body["database"] = json!({
                "name": names.0, "user": names.1, "password": password, "host": "localhost",
            });
            match state
                .forward_agent_json(Some(caller), Method::POST, agent_path, Some(body))
                .await
            {
                Ok(r) => (r, Some((account_id, names))),
                Err(err) => {
                    if err.detail.get("stateChanged") == Some(&json!(false)) {
                        let _ = application_database(
                            state,
                            caller,
                            "discard",
                            &account_id,
                            &names,
                            None,
                        )
                        .await;
                    }
                    return Err(err);
                }
            }
        }
        Err(e) => return Err(e),
    };
    if let Some(job) = reply["job"]["id"].as_str()
        && (created.is_some() || removal)
    {
        settle_database(state, caller, job, created);
    }
    Ok(reply)
}

/// Settles the database of a change once its job ended: an install that did not happen purges
/// the database created for it, and a removal moves the one it returned to the trash. A database
/// left unsettled (the API stopped first) stays on the account's Databases page.
fn settle_database(
    state: &AppState,
    caller: &CallerContext,
    job: &str,
    created: Option<(String, (String, String))>,
) {
    let Some(db) = state.db.clone() else {
        return;
    };
    let (state, caller, job) = (state.clone(), caller.clone(), job.to_owned());
    tokio::spawn(async move {
        let mut ended = None;
        for _ in 0..JOB_READS {
            let (db, id) = (db.clone(), job.clone());
            match tokio::task::spawn_blocking(move || xpanel_db::repos::jobs::get_job(&db, &id))
                .await
            {
                Ok(Ok(Some(row)))
                    if !matches!(
                        row.status,
                        xpanel_db::repos::jobs::JobStatus::Queued
                            | xpanel_db::repos::jobs::JobStatus::Running
                    ) =>
                {
                    ended = Some(row);
                    break;
                }
                Ok(Ok(Some(_))) => tokio::time::sleep(JOB_READ_INTERVAL).await,
                _ => return,
            }
        }
        let Some(row) = ended else {
            tracing::warn!(job = %job, "an application job did not end; its database stays as it is");
            return;
        };
        let detail = |key: &str| row.detail.get(key).cloned().unwrap_or(Value::Null);
        let settled = match (row.status, created) {
            (xpanel_db::repos::jobs::JobStatus::Failed, Some((account_id, names)))
                if detail("failure")["detail"]["stateChanged"] == false =>
            {
                Some(
                    application_database(&state, &caller, "discard", &account_id, &names, None)
                        .await,
                )
            }
            (xpanel_db::repos::jobs::JobStatus::Succeeded, _) => {
                match (
                    database_names(&detail("result")["retired"]),
                    &row.account_id,
                ) {
                    (Some(names), Some(account_id)) => Some(
                        application_database(&state, &caller, "retire", account_id, &names, None)
                            .await,
                    ),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(Err(e)) = settled {
            tracing::warn!(job = %job, error = %e.message, "an application database was not settled");
        }
    });
}

/// Recovers an interrupted change on the agent, then purges the databases of the installs it
/// rolled back.
pub(crate) async fn recover(
    state: &AppState,
    caller: &CallerContext,
    account_id: &str,
    agent_path: &str,
    body: Value,
) -> std::result::Result<Value, ApiError> {
    let mut reply = state
        .forward_agent_json(Some(caller), Method::POST, agent_path, Some(body))
        .await?;
    let discard = reply
        .as_object_mut()
        .and_then(|o| o.remove("discard"))
        .and_then(|d| d.as_array().cloned())
        .unwrap_or_default();
    for names in discard.iter().filter_map(database_names) {
        let _ = application_database(state, caller, "discard", account_id, &names, None).await;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offered_ids_are_distinct_application_ids_and_saved_sorted() {
        assert_eq!(
            parse_offered(&json!(["wordpress", "drupal"])),
            Some(vec!["drupal".to_owned(), "wordpress".to_owned()])
        );
        assert!(parse_offered(&json!(["wordpress", "wordpress"])).is_none());
        assert!(parse_offered(&json!(["Word"])).is_none());
        let saved =
            json!({ "version": 1, "offered": ["a", "b"], "updatedAt": "2026-12-16T00:00:00.000Z" });
        assert_eq!(parse_saved(&saved), Some(vec!["a".into(), "b".into()]));
        let unsorted = json!({ "version": 1, "offered": ["b", "a"], "updatedAt": "x" });
        assert!(parse_saved(&unsorted).is_none());
        let other = json!({ "release": 1, "offered": [], "updatedAt": "2026-12-16T00:00:00.000Z" });
        assert!(parse_saved(&other).is_none(), "a damaged file is invalid");
    }
}
